//! One turn: ensure-session + prompt + record.
//!
//! 1. **Admit** ([`Core::admit_prompt`]): capture `base` = the conversation's ordered canonical
//!    turn IDs and choose a [`SessionPlan`] for (conversation, runtime):
//!
//!    | Native session row | Action before prompting |
//!    | --- | --- |
//!    | none (or not clean), conversation has no turns | `session/new` |
//!    | `seen_hash == history_hash(base)`, not dirty, loaded in this ACP connection | none |
//!    | `seen_hash` matches, not dirty, not loaded (runtime restarted) | `session/load` (falls back to import if that fails) |
//!    | missing, `seen_hash` differs, or dirty | `import_history` under a fresh `evy-<uuid>`, then `session/load`; the mapping is saved only if the load succeeds, then the old session is discarded (best effort) |
//!
//!    The plan runs in a spawned [`SessionJob`]; a new or imported session's row is saved clean
//!    (it holds exactly `base`). The turn's id is allocated here too: `TurnStarted`, the committed
//!    turn and `TurnFinished` all carry it, so the UI can tell this turn's saved copy from others.
//! 2. **Mark dirty** (`Store::mark_runtime_session_dirty`) in the loop *before* sending the
//!    prompt. If that write fails the prompt is not sent.
//! 3. Send the prompt; forward chunks to the UI in order. For a covered write request, hold
//!    message chunks until the matching native write completes and the reply commits.
//! 4. On `Done(EndTurn)`: `Store::commit_turn` (conversation record if this is its first turn,
//!    turn record, projections, session row clean only if nothing else arrived since admission).
//!    Only then publish `TurnFinished`.
//! 5. A cancelled or failed turn commits no chat reply; the row stays dirty. So does a turn
//!    whose permission questions were cancelled or expired, even if the runtime still ends it
//!    normally ([`super::approval`]).

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::sync::mpsc;

use super::approval::{Approvals, turn_errors};
use super::intent::Selection;
use super::scheduler::ScheduledTurn;
use super::write_verification::WriteVerification;
use super::{Core, Exit, Runtime, TaskMsg, hook_set};
use crate::acp::{AcpConnection, TurnEvent, TurnOutcome};
use crate::api::{ChunkKind, Event, LogSink, ToolActivity};
use crate::config::Component;
use crate::contracts::RUNTIMES;
use crate::record::{ConversationBody, TurnBody, new_id, title_from_prompt};
use crate::runtime::{HistoryTurn, RuntimeAdapter, RuntimeKind};
use crate::store::{RuntimeSession, Store};
use crate::tools::Change;

pub(super) struct Turn {
    pub conversation_id: String,
    /// Allocated at admission; `TurnStarted`, the committed `TurnBody` and `TurnFinished` share it.
    pub turn_id: String,
    pub user_text: String,
    /// The title a new conversation gets from this turn's prompt.
    pub title: String,
    pub runtime: RuntimeKind,
    pub started_at_ms: i64,
    /// Ordered canonical turn IDs at admission.
    pub base: Vec<String>,
    pub cancelling: bool,
    pub reply: String,
    pub write_verification: Option<WriteVerification>,
    pub phase: TurnPhase,
    pub generation: u64,
    pub scheduled: Option<ScheduledTurn>,
    pub tool_activity: Vec<ToolActivity>,
    /// The latest schedule change made in this turn (tool and arguments) with its result.
    pub last_change: Option<((Change, String), serde_json::Value)>,
    pub approvals: Approvals,
}

pub(super) enum TurnPhase {
    Session {
        op: u64,
    },
    Streaming {
        session_id: String,
        stream: mpsc::UnboundedReceiver<TurnEvent>,
    },
}

impl Turn {
    fn write_reply_error(&self) -> Option<String> {
        let write = self.write_verification.as_ref()?;
        let errors = turn_errors();
        if write.completed && write.overflowed {
            Some(errors.buffered_reply_too_large.clone())
        } else if !write.completed {
            Some(if write.declined && !self.approvals.claimed_write(write) {
                errors.declined_write.clone()
            } else {
                errors.unverified_write.clone()
            })
        } else {
            None
        }
    }

    fn started_event(&self) -> Event {
        Event::TurnStarted {
            conversation_id: self.conversation_id.clone(),
            turn_id: self.turn_id.clone(),
            user_text: self.user_text.clone(),
            runtime: self.runtime,
            scheduled: self.scheduled.is_some(),
            title: self.title.clone(),
        }
    }

    /// The chat this turn belongs to, as it is saved if this turn is the first to write there.
    pub fn conversation_body(&self) -> ConversationBody {
        ConversationBody {
            id: self.conversation_id.clone(),
            title: self.title.clone(),
            created_at_ms: self.started_at_ms,
        }
    }

    pub fn watch(
        &mut self,
    ) -> (
        Option<&mut mpsc::UnboundedReceiver<TurnEvent>>,
        Vec<&mut tokio::sync::oneshot::Sender<crate::tools::permissions::PrepareReply>>,
    ) {
        let stream = match &mut self.phase {
            TurnPhase::Streaming { stream, .. } => Some(stream),
            TurnPhase::Session { .. } => None,
        };
        (stream, self.approvals.waiting_replies())
    }
}

pub(super) enum TurnEnd {
    Committed { turn_id: String },
    Failed { error: String, cancelled: bool },
}

/// What to do before prompting (see the table in the module docs).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SessionPlan {
    New { old: Option<String> },
    Reuse(String),
    Load(String),
    Import { old: Option<String> },
}

/// `base_hash` is [`Store::history_hash`] of `base`.
pub(super) fn plan_session(
    row: Option<&RuntimeSession>,
    base: &[String],
    base_hash: &str,
    loaded: &HashSet<String>,
) -> SessionPlan {
    match row {
        Some(r) if !r.dirty && r.seen_hash == base_hash => {
            if loaded.contains(&r.session_id) {
                SessionPlan::Reuse(r.session_id.clone())
            } else {
                SessionPlan::Load(r.session_id.clone())
            }
        }
        _ => {
            let old = row.map(|r| r.session_id.clone());
            if base.is_empty() {
                SessionPlan::New { old }
            } else {
                SessionPlan::Import { old }
            }
        }
    }
}

pub(super) struct SessionReady {
    pub session_id: String,
    pub discarded: Option<String>,
}

/// Runs a [`SessionPlan`] outside the loop (import and load can take seconds).
pub(super) struct SessionJob {
    pub adapter: Arc<dyn RuntimeAdapter>,
    pub conn: Arc<AcpConnection>,
    pub store: Arc<Store>,
    pub log: LogSink,
    pub conversation_id: String,
    pub runtime: RuntimeKind,
    pub cwd: String,
    pub plan: SessionPlan,
    /// Canonical history matching `base`.
    pub history: Vec<HistoryTurn>,
    pub base_hash: String,
}

impl SessionJob {
    pub async fn run(self) -> Result<SessionReady> {
        match self.plan.clone() {
            SessionPlan::Reuse(session_id) => Ok(SessionReady {
                session_id,
                discarded: None,
            }),
            SessionPlan::Load(session_id) => {
                match self.conn.load_session(&session_id, &self.cwd).await {
                    Ok(_) => Ok(SessionReady {
                        session_id,
                        discarded: None,
                    }),
                    Err(e) => {
                        self.log.warn(
                            Component::Engine,
                            format!("loading {session_id} failed ({e:#}); importing instead"),
                        );
                        self.import(Some(session_id)).await
                    }
                }
            }
            SessionPlan::Import { old } => self.import(old).await,
            SessionPlan::New { old } => {
                let session_id = self
                    .conn
                    .new_session(&self.cwd)
                    .await
                    .context("starting a new session")?;
                self.save(&session_id)?;
                let discarded = self.discard(old, &session_id).await;
                Ok(SessionReady {
                    session_id,
                    discarded,
                })
            }
        }
    }

    /// Import under a fresh id, load it, and only then save the mapping.
    async fn import(&self, old: Option<String>) -> Result<SessionReady> {
        let session_id = format!("{}{}", RUNTIMES.imported_session_prefix, new_id());
        self.log.info(
            Component::Engine,
            format!(
                "importing {} turns of {} into {} session {session_id}",
                self.history.len(),
                self.conversation_id,
                self.runtime
            ),
        );
        self.adapter
            .import_history(&session_id, &self.history)
            .await
            .context("importing the conversation")?;
        self.conn
            .load_session(&session_id, &self.cwd)
            .await
            .context("loading the imported conversation")?;
        self.save(&session_id)?;
        let discarded = self.discard(old, &session_id).await;
        Ok(SessionReady {
            session_id,
            discarded,
        })
    }

    /// The new native session holds exactly `base`: save it clean.
    fn save(&self, session_id: &str) -> Result<()> {
        self.store
            .put_runtime_session(&RuntimeSession {
                conversation_id: self.conversation_id.clone(),
                runtime: self.runtime,
                session_id: session_id.to_owned(),
                seen_hash: self.base_hash.clone(),
                dirty: false,
            })
            .context("saving the session mapping")
    }

    async fn discard(&self, old: Option<String>, new: &str) -> Option<String> {
        let old = old.filter(|o| o != new)?;
        self.adapter.discard_session(&self.conn, &old).await;
        Some(old)
    }
}

impl Core {
    pub(super) fn admission_error(&self) -> Option<String> {
        if self.closing.is_some() {
            return Some("EVY is closing.".to_owned());
        }
        if let Some(s) = &self.switch
            && s.admission_closed()
        {
            return Some(format!(
                "EVY is switching to {}. Try again in a moment.",
                s.to
            ));
        }
        if self.turn.is_some() {
            return Some("EVY is still answering. Wait for the reply or stop it first.".to_owned());
        }
        match &self.runtime {
            Runtime::Running(_) => None,
            Runtime::Failed { error } => Some(format!("EVY can't answer right now: {error}")),
            _ => Some("EVY is getting ready. Try again in a moment.".to_owned()),
        }
    }

    pub(super) fn admit_prompt(
        &mut self,
        conversation_id: Option<String>,
        text: String,
        selections: Vec<Selection>,
        scheduled: Option<ScheduledTurn>,
    ) {
        let conversation_id = conversation_id.unwrap_or_else(new_id);
        if let Some(error) = self.admission_error() {
            self.log
                .info(Component::Engine, format!("prompt refused: {error}"));
            self.emit(Event::TurnFailed {
                conversation_id,
                error,
                cancelled: false,
            });
            return;
        }
        let kind = self.kind;
        let loaded = (
            self.store.turns(&conversation_id),
            self.store.runtime_session(&conversation_id, kind),
        );
        let (history, row) = match loaded {
            (Ok(history), Ok(row)) => (history, row),
            (Err(e), _) | (_, Err(e)) => {
                self.log.error(
                    Component::Engine,
                    format!("reading {conversation_id}: {e:#}"),
                );
                self.emit(Event::TurnFailed {
                    conversation_id,
                    error: format!("EVY couldn't read this chat: {e:#}"),
                    cancelled: false,
                });
                return;
            }
        };
        let base: Vec<String> = history.iter().map(|t| t.id.clone()).collect();
        let base_hash = Store::history_hash(&base);
        let running = self.running().expect("admission checked Running");
        let plan = plan_session(row.as_ref(), &base, &base_hash, &running.loaded);
        let conn = running.conn.clone();
        let conn_id = conn.id();
        self.log.info(
            Component::Engine,
            format!(
                "turn in {conversation_id} on {kind} (connection {conn_id}): {plan:?}, {} turns",
                base.len()
            ),
        );
        let adapter = self.adapter(kind);
        let cwd = adapter.describe().session_cwd;
        let limits = self.config.settings.engine().limits;
        let write_verification = if scheduled.is_none() {
            WriteVerification::from_prompt(&text, &cwd, limits.write_request_bytes)
        } else {
            None
        };
        let job = SessionJob {
            cwd,
            adapter,
            conn,
            store: self.store.clone(),
            log: self.log.clone(),
            conversation_id: conversation_id.clone(),
            runtime: kind,
            plan,
            history: history.into_iter().map(HistoryTurn::from).collect(),
            base_hash,
        };
        let op = self.next_op();
        let work = async move {
            let result = job.run().await;
            TaskMsg::Session {
                op,
                conn_id,
                result,
            }
        };
        self.spawn_task(work, move |panic| TaskMsg::Session {
            op,
            conn_id,
            result: Err(anyhow::anyhow!("panicked: {panic}")),
        });
        let is_scheduled = scheduled.is_some();
        let title = title_from_prompt(&text, self.config.settings.engine().limits.title_chars);
        let _ = self.turn.insert(Turn {
            conversation_id,
            turn_id: new_id(),
            title,
            user_text: text.clone(),
            runtime: kind,
            started_at_ms: self.clock.now_ms(),
            base,
            cancelling: false,
            reply: String::new(),
            write_verification,
            phase: TurnPhase::Session { op },
            generation: op,
            scheduled,
            tool_activity: Vec::new(),
            last_change: None,
            approvals: Approvals::default(),
        });
        // Scheduled turns carry no owner instruction, so nothing is extracted for them.
        if !is_scheduled {
            self.defer_intent(text, selections);
            let event = self
                .turn
                .as_ref()
                .expect("the turn was just admitted")
                .started_event();
            self.emit(event);
        }
    }
    pub(super) fn on_session(&mut self, op: u64, conn_id: u64, result: Result<SessionReady>) {
        // Track what the connection holds, whether or not the turn still wants it.
        if let Ok(ready) = &result
            && let Runtime::Running(running) = &mut self.runtime
            && running.conn.id() == conn_id
        {
            if let Some(old) = &ready.discarded {
                running.loaded.remove(old);
            }
            running.loaded.insert(ready.session_id.clone());
        }
        let wanted = self
            .turn
            .as_ref()
            .is_some_and(|t| matches!(t.phase, TurnPhase::Session { op: o } if o == op));
        if !wanted {
            return;
        }
        let ready = match result {
            Ok(ready) => ready,
            Err(e) => {
                self.log
                    .warn(Component::Engine, format!("turn not started: {e:#}"));
                let kind = self.kind;
                self.finish_turn(TurnEnd::Failed {
                    error: format!("EVY couldn't open this chat in {kind}: {e:#}"),
                    cancelled: false,
                });
                return;
            }
        };
        let turn = self.turn.as_ref().expect("checked above");
        if turn.cancelling {
            self.finish_turn(TurnEnd::Failed {
                error: "Stopped.".to_owned(),
                cancelled: true,
            });
            return;
        }
        let Some(conn) = self.running().map(|r| r.conn.clone()) else {
            // The runtime is gone (its exit already failed the turn, or this is unreachable).
            self.finish_turn(TurnEnd::Failed {
                error: "EVY stopped before answering.".to_owned(),
                cancelled: false,
            });
            return;
        };
        let (conversation_id, text) = (turn.conversation_id.clone(), turn.user_text.clone());
        let generation = turn.generation;
        // Claim before the session is marked dirty, so a withdrawn claim leaves it clean.
        let scheduled = turn.scheduled.as_ref().map(|run| run.occurrence.clone());
        let prompt = if let Some(occurrence) = &scheduled {
            match self.claim_scheduled_turn() {
                Ok(true) => {}
                Ok(false) => {
                    self.turn = None;
                    return;
                }
                Err(error) => {
                    self.finish_turn(TurnEnd::Failed {
                        error: format!("EVY couldn't record this scheduled run: {error:#}"),
                        cancelled: false,
                    });
                    return;
                }
            }
            occurrence.prompt_text(&text)
        } else if let Some(write) = &turn.write_verification
            && self
                .config
                .settings
                .native_tools(turn.runtime)
                .contains(&crate::runtime::policy::ToolGroup::Files)
        {
            write.runtime_prompt(&text)
        } else {
            text
        };
        // Dirty before send: if the host dies from here on, the next prompt re-imports.
        if let Err(e) = self
            .store
            .mark_runtime_session_dirty(&conversation_id, self.kind)
        {
            self.log.error(
                Component::Engine,
                format!("marking the session dirty: {e:#}"),
            );
            self.finish_turn(TurnEnd::Failed {
                error: format!("EVY couldn't save this chat: {e:#}"),
                cancelled: false,
            });
            return;
        }
        self.snap.runtime.session_id = Some(ready.session_id.clone());
        self.tool_server.set_turn(Some(generation));
        let stream = conn.prompt(&ready.session_id, &prompt);
        let turn = self
            .turn
            .as_mut()
            .expect("session prepared for the active turn");
        turn.phase = TurnPhase::Streaming {
            session_id: ready.session_id,
            stream,
        };
        if turn.scheduled.is_some() {
            let event = turn.started_event();
            self.emit(event);
        }
    }

    pub(super) fn on_turn_event(&mut self, event: Option<TurnEvent>) -> Option<Exit> {
        let turn = self.turn.as_mut()?;
        let conversation_id = turn.conversation_id.clone();
        match event {
            Some(TurnEvent::MessageChunk(text)) => {
                if let Some(write) = &mut turn.write_verification {
                    let limit = self.config.settings.engine().limits.buffered_reply_bytes;
                    if !write.overflowed {
                        if text.len() <= limit.saturating_sub(turn.reply.len()) {
                            turn.reply.push_str(&text);
                        } else {
                            turn.reply.clear();
                            write.overflowed = true;
                        }
                    }
                } else {
                    turn.reply.push_str(&text);
                    self.emit(Event::Chunk {
                        conversation_id,
                        kind: ChunkKind::Message,
                        text,
                    });
                }
            }
            Some(TurnEvent::ThoughtChunk(text)) => self.emit(Event::Chunk {
                conversation_id,
                kind: ChunkKind::Thought,
                text,
            }),
            Some(TurnEvent::Usage { used, size }) => {
                self.snap.runtime.context_used = Some(used);
                self.snap.runtime.context_size = Some(size);
            }
            Some(TurnEvent::ToolActivity(activity)) => {
                let stored = turn
                    .tool_activity
                    .iter_mut()
                    .find(|previous| previous.id == activity.id);
                let activity = if let Some(stored) = stored {
                    stored.title = activity.title.or_else(|| stored.title.take());
                    stored.status = activity.status.or_else(|| stored.status.take());
                    stored.input = activity.input.or_else(|| stored.input.take());
                    stored.output = activity.output.or_else(|| stored.output.take());
                    stored.clone()
                } else if turn.tool_activity.len()
                    < self.config.settings.engine().limits.max_tool_activities
                {
                    turn.tool_activity.push(activity.clone());
                    activity
                } else {
                    return None;
                };
                self.emit(Event::ToolActivity {
                    conversation_id,
                    activity,
                });
            }
            Some(TurnEvent::PermissionRequested(request)) => self.on_native_request(request),
            Some(TurnEvent::PermissionOverflow) => self.overflow(),
            Some(TurnEvent::PermissionWithdrawn(key)) => self.on_native_withdrawn(&key),
            Some(TurnEvent::Done(TurnOutcome::EndTurn)) => {
                if hook_set(&self.hooks.die_before_commit) {
                    return Some(Exit::Abort("test hook: dying before the commit"));
                }
                // An accepted Stop, or a reply that went on after its questions were
                // cancelled, is not committed. A late normal end still loses.
                if turn.cancelling || turn.approvals.interrupted {
                    let end = stopped(turn.approvals.end_error.take());
                    self.finish_turn(end);
                } else if let Some(error) = turn.write_reply_error() {
                    self.finish_turn(TurnEnd::Failed {
                        error,
                        cancelled: false,
                    });
                } else {
                    self.commit();
                }
            }
            Some(TurnEvent::Done(TurnOutcome::Cancelled)) => {
                let end = stopped(turn.approvals.end_error.take());
                self.finish_turn(end);
            }
            Some(TurnEvent::Done(TurnOutcome::Failed(reason))) => {
                let end = match turn.approvals.end_error.take() {
                    Some(error) => TurnEnd::Failed {
                        error,
                        cancelled: false,
                    },
                    None => TurnEnd::Failed {
                        error: format!("EVY couldn't finish this reply: {reason}"),
                        cancelled: turn.cancelling,
                    },
                };
                self.finish_turn(end);
            }
            None => self.finish_turn(TurnEnd::Failed {
                error: "EVY couldn't finish this reply: the reply stream ended early.".to_owned(),
                cancelled: false,
            }),
        }
        None
    }

    /// Atomic commit of the finished turn; `TurnFinished` only after it.
    fn commit(&mut self) {
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        let TurnPhase::Streaming { session_id, .. } = &turn.phase else {
            return;
        };
        let completed_at_ms = self.clock.now_ms().max(turn.started_at_ms);
        let body = TurnBody {
            id: turn.turn_id.clone(),
            conversation_id: turn.conversation_id.clone(),
            parent_turn_id: turn.base.last().cloned(),
            runtime: turn.runtime,
            model: self.snap.model.model.clone(),
            user_text: turn.user_text.clone(),
            assistant_text: turn.reply.clone(),
            started_at_ms: turn.started_at_ms,
            completed_at_ms,
            tool_activity: turn.tool_activity.clone(),
            scheduled: turn
                .scheduled
                .as_ref()
                .map(|scheduled| scheduled.occurrence.clone()),
        };
        // The store writes the conversation only if nothing has saved it yet.
        let result = self.store.commit_turn(
            &self.host_id,
            Some(&turn.conversation_body()),
            &body,
            &turn.base,
            session_id,
            turn.scheduled.as_ref().map(|run| run.version.as_str()),
        );
        match result {
            Ok(_) => {
                self.snap.runtime.last_turn_ms =
                    Some((body.completed_at_ms - body.started_at_ms) as u64);
                if turn.write_verification.is_some() && !body.assistant_text.is_empty() {
                    self.emit(Event::Chunk {
                        conversation_id: body.conversation_id,
                        kind: ChunkKind::Message,
                        text: body.assistant_text,
                    });
                }
                self.finish_turn(TurnEnd::Committed { turn_id: body.id });
            }
            Err(e) => {
                self.log
                    .error(Component::Engine, format!("committing the turn: {e:#}"));
                self.finish_turn(TurnEnd::Failed {
                    error: format!("EVY couldn't save this reply: {e:#}"),
                    cancelled: false,
                });
            }
        }
    }

    pub(super) fn cancel_turn(&mut self) {
        let conn = self.running().map(|r| r.conn.clone());
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.cancelling {
            return;
        }
        turn.cancelling = true;
        self.log.info(
            Component::Engine,
            format!("cancelling the turn in {}", turn.conversation_id),
        );
        // No grant outlives the stop: waiting gates are denied, unclaimed permits cancelled and
        // native requests answered `cancelled` before the runtime is told to stop.
        self.cancel_approvals();
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        if let (TurnPhase::Streaming { session_id, .. }, Some(conn)) = (&turn.phase, conn) {
            conn.cancel(session_id);
        }
    }

    /// Where a turn ends. The one exception is a scheduled turn withdrawn before its claim.
    pub(super) fn finish_turn(&mut self, end: TurnEnd) {
        self.cancel_approvals();
        let Some(turn) = self.turn.take() else {
            return;
        };
        self.tool_server.set_turn(None);
        let conversation_id = turn.conversation_id;
        let prompted = matches!(turn.phase, TurnPhase::Streaming { .. });
        match end {
            TurnEnd::Committed { turn_id } => {
                self.log.info(
                    Component::Engine,
                    format!("turn {turn_id} committed in {conversation_id}"),
                );
                self.emit(Event::TurnFinished {
                    conversation_id,
                    turn_id,
                });
            }
            TurnEnd::Failed { error, cancelled } => {
                if let Some(run) = turn.scheduled {
                    if !run.claimed && !cancelled && self.defer_scheduled_setup(&run) {
                        return;
                    }
                    self.close_scheduled_turn(&run, &error, cancelled);
                    // The chat has not shown this turn yet, so there is no reply to mark failed.
                    if !prompted {
                        self.emit(Event::ScheduledRunFailed {
                            conversation_id,
                            error,
                        });
                        return;
                    }
                }
                self.log.info(
                    Component::Engine,
                    format!(
                        "turn in {conversation_id} {}: {error}",
                        if cancelled { "cancelled" } else { "failed" }
                    ),
                );
                self.emit(Event::TurnFailed {
                    conversation_id,
                    error,
                    cancelled,
                });
            }
        }
    }
}

fn stopped(error: Option<String>) -> TurnEnd {
    match error {
        Some(error) => TurnEnd::Failed {
            error,
            cancelled: false,
        },
        None => TurnEnd::Failed {
            error: "Stopped.".to_owned(),
            cancelled: true,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use super::*;

    /// `config/fixtures/host/turn.json`.
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        conversation: String,
        session: String,
        turns: [String; 2],
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../../config/fixtures/host/turn.json")).unwrap()
    });

    fn row(session: &str, ids: &[&str], dirty: bool) -> RuntimeSession {
        let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
        RuntimeSession {
            conversation_id: FX.conversation.clone(),
            runtime: RuntimeKind::Pi,
            session_id: session.into(),
            seen_hash: Store::history_hash(&ids),
            dirty,
        }
    }

    #[test]
    fn session_plans_follow_the_table() {
        let [t1, t2] = FX.turns.each_ref().map(String::as_str);
        let s1 = FX.session.as_str();
        let base: Vec<String> = vec![t1.into(), t2.into()];
        let loaded: HashSet<String> = [s1.to_string()].into();
        let none = HashSet::new();
        let plan_session = |row: Option<&RuntimeSession>, base: &[String], loaded| {
            plan_session(row, base, &Store::history_hash(base), loaded)
        };

        assert_eq!(
            plan_session(None, &[], &none),
            SessionPlan::New { old: None }
        );
        assert_eq!(
            plan_session(Some(&row(s1, &[t1, t2], false)), &base, &loaded),
            SessionPlan::Reuse(s1.into())
        );
        assert_eq!(
            plan_session(Some(&row(s1, &[t1, t2], false)), &base, &none),
            SessionPlan::Load(s1.into())
        );
        assert_eq!(
            plan_session(None, &base, &none),
            SessionPlan::Import { old: None }
        );
        assert_eq!(
            plan_session(Some(&row(s1, &[t1], false)), &base, &loaded),
            SessionPlan::Import {
                old: Some(s1.into())
            }
        );
        assert_eq!(
            plan_session(Some(&row(s1, &[t2, t1], false)), &base, &loaded),
            SessionPlan::Import {
                old: Some(s1.into())
            }
        );
        assert_eq!(
            plan_session(Some(&row(s1, &[t1, t2], true)), &base, &loaded),
            SessionPlan::Import {
                old: Some(s1.into())
            }
        );
        assert_eq!(
            plan_session(Some(&row(s1, &[], true)), &[], &loaded),
            SessionPlan::New {
                old: Some(s1.into())
            }
        );
    }
}
