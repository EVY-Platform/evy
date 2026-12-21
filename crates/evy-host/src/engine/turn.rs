//! One turn: ensure-session + prompt + record.
//!
//! 1. **Admit** ([`Core::admit_prompt`]): capture `base` = the conversation's ordered canonical
//!    turn IDs and choose a [`SessionPlan`] for (conversation, runtime):
//!
//!    | Native session row | Action before prompting |
//!    | --- | --- |
//!    | none (or not clean), conversation has no turns | `session/new` |
//!    | `seen_hash == history_hash(base)`, not dirty, loaded in this ACP connection | none |
//!    | `seen_hash` matches, not dirty, not loaded (runtime restarted) | `session/load`, then import if that fails |
//!    | missing, `seen_hash` differs, or dirty | `import_history` under a fresh `evy-<uuid>`, then `session/load`; the mapping is saved only if the load succeeds, then the old session is discarded (best effort) |
//!
//!    The plan runs in a spawned [`SessionJob`]; a new or imported session's row is saved clean
//!    (it holds exactly `base`). The turn's id is allocated here too: `TurnStarted`, the committed
//!    turn and `TurnFinished` all carry it, so the UI can tell this turn's saved copy from others.
//!
//!    Each ACP open (`session/new`, `session/load`, the load of an import) is one attempt
//!    ([`super::hooks`]): a session is loaded in this connection, and prompted, only once its
//!    hook attached for the open that admitted it. An open that is abandoned leaves nothing, so
//!    the chat opens again next time. A session whose hook does not attach within
//!    `approvals.attach_wait_ms` stops the runtime, and so does a Pi open that failed with no
//!    answer, or with the agent failing inside, before its hook attached: its `pi` did not get
//!    as far as the hook.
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

use std::sync::Arc;
use tokio::time::Instant;

use anyhow::{Context, Result};
use tokio::sync::mpsc;

use super::approval::{Approvals, runtime_stops, turn_errors};
use super::hooks::ToolCalls;
use super::intent::Selection;
use super::scheduler::ScheduledTurn;
use super::write_verification::{Expected, WriteVerification};
use super::{Core, Exit, Runtime, TaskMsg, hook_set};
use crate::acp::{AcpConnection, TurnEvent, TurnOutcome};
use crate::api::{ChunkKind, Event, LogSink, ToolActivity};
use crate::config::Component;
use crate::contracts::RUNTIMES;
use crate::record::{ConversationBody, TurnBody, new_id, title_from_prompt};
use crate::runtime::{HistoryTurn, RuntimeAdapter, RuntimeKind};
use crate::store::{RuntimeSession, Store};
use crate::tools::Change;
use crate::tools::permissions::CheckReply;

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
    /// The tool calls the stream showed, to find one no check allowed.
    pub calls: ToolCalls,
    /// The owner was shown the browser's first-time step in this turn.
    pub first_step_shown: bool,
}

pub(super) enum TurnPhase {
    Session {
        op: u64,
    },
    /// The session is ready; its hook has not attached on this launch yet.
    Attaching {
        session_id: String,
        deadline: Instant,
    },
    Streaming {
        session_id: String,
        /// `None` once the runtime ended the turn while EVY still hashes a write it reported.
        stream: Option<mpsc::UnboundedReceiver<TurnEvent>>,
    },
}

impl Turn {
    /// Whether EVY hashes the file of the expected write's report.
    fn hashing(&self) -> bool {
        (self.write_verification.as_ref()).is_some_and(|write| write.write.hashing())
    }

    fn write_reply_error(&self) -> Option<String> {
        let write = self.write_verification.as_ref()?;
        let errors = turn_errors();
        let verified = write.write == Expected::Verified;
        if verified && write.overflowed {
            Some(errors.buffered_reply_too_large.clone())
        } else if !verified {
            Some(if write.declined && write.write == Expected::None {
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
        Vec<&mut tokio::sync::oneshot::Sender<CheckReply>>,
    ) {
        let stream = match &mut self.phase {
            TurnPhase::Streaming { stream, .. } => stream.as_mut(),
            TurnPhase::Session { .. } | TurnPhase::Attaching { .. } => None,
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

/// `base_hash` is [`Store::history_hash`] of `base`; `loaded` says whether a session is loaded
/// in this connection.
pub(super) fn plan_session(
    row: Option<&RuntimeSession>,
    base: &[String],
    base_hash: &str,
    loaded: impl Fn(&str) -> bool,
) -> SessionPlan {
    match row {
        Some(r) if !r.dirty && r.seen_hash == base_hash => {
            if loaded(&r.session_id) {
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

/// Why a session could not be opened.
pub(super) struct OpenFailed {
    pub error: anyhow::Error,
    /// The ACP open got no answer, or the agent failed inside: the runtime's process for the
    /// session may be gone. A refusal (of an unknown session, say) is not that.
    pub died: bool,
    /// The import that replaces a load that failed.
    pub fallback: Option<Box<SessionJob>>,
}

impl OpenFailed {
    /// The ACP open itself failed.
    fn open(error: anyhow::Error) -> OpenFailed {
        let answered = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<crate::acp::AgentError>());
        OpenFailed {
            died: answered.is_none_or(crate::acp::AgentError::is_internal),
            error,
            fallback: None,
        }
    }

    /// Something around the open failed: an import or saving the mapping.
    fn other(error: anyhow::Error) -> OpenFailed {
        OpenFailed {
            error,
            died: false,
            fallback: None,
        }
    }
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
    /// One ACP open at most. A load that fails returns the import to try instead.
    pub async fn run(mut self) -> Result<SessionReady, OpenFailed> {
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
                        let mut failed =
                            OpenFailed::open(e.context(format!("loading {session_id}")));
                        self.plan = SessionPlan::Import {
                            old: Some(session_id),
                        };
                        failed.fallback = Some(Box::new(self));
                        Err(failed)
                    }
                }
            }
            SessionPlan::Import { old } => self.import(old).await,
            SessionPlan::New { old } => {
                let session_id = (self.conn.new_session(&self.cwd).await)
                    .map_err(|e| OpenFailed::open(e.context("starting a new session")))?;
                self.save(&session_id).map_err(OpenFailed::other)?;
                let discarded = self.discard(old, &session_id).await;
                Ok(SessionReady {
                    session_id,
                    discarded,
                })
            }
        }
    }

    /// Import under a fresh id, load it, and only then save the mapping.
    async fn import(&self, old: Option<String>) -> Result<SessionReady, OpenFailed> {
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
        (self
            .adapter
            .import_history(&session_id, &self.history)
            .await)
            .map_err(|e| OpenFailed::other(e.context("importing the conversation")))?;
        (self.conn.load_session(&session_id, &self.cwd).await)
            .map_err(|e| OpenFailed::open(e.context("loading the imported conversation")))?;
        self.save(&session_id).map_err(OpenFailed::other)?;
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
            Runtime::Halting { why, .. } => Some(format!(
                "EVY can't answer right now: {}",
                self.stopped_text(why, &runtime_stops().stopping)
            )),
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
        let conn = self
            .running()
            .expect("admission checked Running")
            .conn
            .clone();
        let plan = plan_session(row.as_ref(), &base, &base_hash, |session| {
            self.session_loaded(session)
        });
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
            // EVY checks a write on its path after links, so the requested one is compared so.
            let workspace = std::fs::canonicalize(&cwd)
                .map_or_else(|_| cwd.clone(), |path| path.display().to_string());
            WriteVerification::from_prompt(&text, &workspace, limits.write_request_bytes)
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
        let op = self.open_session(job);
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
            calls: ToolCalls::default(),
            first_step_shown: false,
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
    /// Runs `job` for the live turn, as an open of its own when it opens a session.
    fn open_session(&mut self, job: SessionJob) -> u64 {
        match &job.plan {
            SessionPlan::Reuse(_) => {}
            SessionPlan::Load(session_id) => self.begin_open(Some(session_id)),
            SessionPlan::New { .. } | SessionPlan::Import { .. } => self.begin_open(None),
        }
        let op = self.next_op();
        let work = async move {
            let result = job.run().await;
            TaskMsg::Session { op, result }
        };
        self.spawn_task(work, move |panic| TaskMsg::Session {
            op,
            result: Err(OpenFailed::other(anyhow::anyhow!("panicked: {panic}"))),
        });
        if let Some(turn) = self.turn.as_mut() {
            turn.phase = TurnPhase::Session { op };
        }
        op
    }

    pub(super) fn on_session(&mut self, op: u64, result: Result<SessionReady, OpenFailed>) {
        let wanted = self
            .turn
            .as_ref()
            .is_some_and(|t| matches!(t.phase, TurnPhase::Session { op: o } if o == op));
        if !wanted {
            return;
        }
        let attached = self.open_attached();
        let ready = match result {
            Ok(ready) => ready,
            Err(failed) if failed.died && !attached && self.kind == RuntimeKind::Pi => {
                let (kind, e) = (self.kind, failed.error);
                self.log.warn(
                    Component::Engine,
                    format!("{kind} failed opening the session before its hook attached ({e:#}); stopping {kind}"),
                );
                let error = (turn_errors().not_attached).replace("{runtime}", kind.display_name());
                self.stop_runtime_itself(&error, &runtime_stops().not_attached);
                return;
            }
            Err(OpenFailed {
                error,
                fallback: Some(job),
                ..
            }) if !self.turn.as_ref().is_some_and(|t| t.cancelling) => {
                self.log.warn(
                    Component::Engine,
                    format!("{error:#}; importing the conversation instead"),
                );
                self.open_session(*job);
                return;
            }
            Err(failed) => {
                let e = failed.error;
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
        if self.running().is_none() {
            // The runtime is gone (its exit already failed the turn, or this is unreachable).
            self.finish_turn(TurnEnd::Failed {
                error: "EVY stopped before answering.".to_owned(),
                cancelled: false,
            });
            return;
        }
        if let Some(old) = &ready.discarded {
            self.forget_session(old);
        }
        if self.admit(&ready.session_id) {
            self.prompt_session(ready.session_id);
        } else {
            let deadline = self.clock.now() + self.config.settings.engine().approvals.attach_wait;
            self.snap.runtime.session_id = Some(ready.session_id.clone());
            let turn = self.turn.as_mut().expect("checked above");
            turn.phase = TurnPhase::Attaching {
                session_id: ready.session_id,
                deadline,
            };
        }
    }

    /// The hook of `session_id` attached: a turn waiting for it is prompted, unless its time
    /// ran out already.
    pub(super) fn on_session_attached(&mut self, session_id: &str) {
        let waiting = self.turn.as_ref().and_then(|turn| match &turn.phase {
            TurnPhase::Attaching {
                session_id: s,
                deadline,
            } if s == session_id => Some(*deadline),
            _ => None,
        });
        let Some(deadline) = waiting else {
            return;
        };
        if deadline <= self.clock.now() {
            return self.expire_attach();
        }
        if self.admit(session_id) {
            self.prompt_session(session_id.to_owned());
        }
    }

    pub(super) fn attach_deadline(&self) -> Option<Instant> {
        match self.turn.as_ref()?.phase {
            TurnPhase::Attaching { deadline, .. } => Some(deadline),
            _ => None,
        }
    }

    /// No hook attached the session in time: the runtime runs without EVY deciding its steps.
    pub(super) fn expire_attach(&mut self) {
        if self
            .attach_deadline()
            .is_none_or(|deadline| deadline > self.clock.now())
        {
            return;
        }
        let kind = self.kind;
        self.log.warn(
            Component::Engine,
            format!("{kind}'s hook did not attach the session in time; stopping {kind}"),
        );
        let error = (turn_errors().not_attached).replace("{runtime}", kind.display_name());
        self.stop_runtime_itself(&error, &runtime_stops().not_attached);
    }

    fn prompt_session(&mut self, session_id: String) {
        let Some(conn) = self.running().map(|r| r.conn.clone()) else {
            self.finish_turn(TurnEnd::Failed {
                error: "EVY stopped before answering.".to_owned(),
                cancelled: false,
            });
            return;
        };
        let turn = self.turn.as_ref().expect("a turn waits for its session");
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
        self.snap.runtime.session_id = Some(session_id.clone());
        self.tool_server.set_turn(Some(generation));
        let stream = conn.prompt(&session_id, &prompt);
        let turn = self
            .turn
            .as_mut()
            .expect("session prepared for the active turn");
        turn.phase = TurnPhase::Streaming {
            session_id,
            stream: Some(stream),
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
            Some(TurnEvent::ToolStarted(activity)) => {
                self.watch_tool_call(&activity, true);
                let shown = self.shown_activity(activity);
                self.show_tool_activity(shown);
            }
            Some(TurnEvent::ToolActivity(activity)) => {
                self.watch_tool_call(&activity, false);
                let shown = self.shown_activity(activity);
                self.show_tool_activity(shown);
            }
            Some(TurnEvent::PermissionRequested(request)) => self.on_native_request(request),
            Some(TurnEvent::PermissionOverflow) => self.overflow(),
            Some(TurnEvent::PermissionWithdrawn(key)) => self.on_native_withdrawn(&key),
            Some(TurnEvent::Done(TurnOutcome::EndTurn)) => {
                if hook_set(&self.hooks.die_before_commit) {
                    return Some(Exit::Abort("test hook: dying before the commit"));
                }
                // A check Pi withdrew when the turn was cancelled may never have arrived.
                if !turn.cancelling && self.unchecked_at_end() {
                    return None;
                }
                let turn = self.turn.as_mut()?;
                if turn.hashing() {
                    if let TurnPhase::Streaming { stream, .. } = &mut turn.phase {
                        *stream = None;
                    }
                    return None;
                }
                self.end_normally();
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

    /// The runtime ended the turn and the hash of every write it reported is known.
    fn end_normally(&mut self) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        // An accepted Stop, or a reply that went on after its questions were cancelled, is not
        // committed. A late normal end still loses.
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

    /// `generation`'s turn ends once the runtime ended it and no write it reported is still
    /// being hashed.
    pub(super) fn settle_turn(&mut self, generation: u64) {
        let ended = self.turn.as_ref().is_some_and(|turn| {
            turn.generation == generation
                && matches!(turn.phase, TurnPhase::Streaming { stream: None, .. })
                && !turn.hashing()
        });
        if ended {
            self.end_normally();
        }
    }

    /// A tool call's start or progress, as the owner sees it.
    pub(super) fn show_tool_activity(&mut self, activity: ToolActivity) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let conversation_id = turn.conversation_id.clone();
        let stored = (turn.tool_activity.iter_mut()).find(|previous| previous.id == activity.id);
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
            return;
        };
        self.emit(Event::ToolActivity {
            conversation_id,
            activity,
        });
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
        // No grant outlives the stop: waiting checks are denied and native requests answered
        // `cancelled` before the runtime is told to stop.
        self.cancel_approvals();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        match (&turn.phase, conn) {
            (
                TurnPhase::Streaming {
                    session_id,
                    stream: Some(_),
                },
                Some(conn),
            ) => conn.cancel(session_id),
            // The runtime already ended the turn; only EVY's hash of a write was awaited.
            (TurnPhase::Streaming { stream: None, .. }, _) => self.end_normally(),
            // Nothing was prompted, so nothing else ends this turn.
            (TurnPhase::Attaching { .. }, _) => {
                let end = stopped(turn.approvals.end_error.take());
                self.finish_turn(end);
            }
            _ => {}
        }
    }

    /// Where a turn ends. The one exception is a scheduled turn withdrawn before its claim.
    pub(super) fn finish_turn(&mut self, end: TurnEnd) {
        self.cancel_approvals();
        self.abandon_open();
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
    use std::collections::HashSet;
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
        let plan_session = |row: Option<&RuntimeSession>, base: &[String], loaded: &HashSet<_>| {
            plan_session(row, base, &Store::history_hash(base), |s| {
                loaded.contains(s)
            })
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
