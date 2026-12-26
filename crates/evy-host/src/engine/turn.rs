//! One turn: ensure-session + prompt + record.
//!
//! Messages sent while one runs are in [`super::steer`].
//!
//! [`super::admission`] captures `base`, the conversation's ordered canonical turn ids, and chooses a
//! [`SessionPlan`], which a spawned [`SessionJob`] runs.
//! [`Core::stream_prompt`] marks the session row dirty and only then sends the prompt,
//! [`Core::on_turn_event`] forwards the stream to the UI in order, and [`Core::commit`] records a
//! turn that ended normally.
//!
//! The session row is clean only while the native session holds exactly the recorded turns. A
//! cancelled or failed turn commits no chat reply and leaves it dirty, so the next prompt imports
//! the chat again.

use std::sync::Arc;
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};

use anyhow::{Context, Result};
use evy_contracts::record::{
    ConversationBody, SteeringMessage, ToolActivity, TurnBody, said, title_from_prompt,
};
use evy_contracts::runtime_names::{RUNTIMES, RuntimeKind};

use super::approval::Approvals;
use super::launched::{Launched, ToolCalls};
use super::steer_state::Steering;
use super::texts::TEXT;
use super::turn_state::{ScheduledTurn, TaskLife, TurnEnd, TurnPhase};
use super::{Core, Exit, TaskMsg, hook_set};
use crate::acp::{AcpConnection, PromptStream, TurnEvent, TurnOutcome};
use crate::api::{ChunkKind, Event, StoreName, ToolView};
use crate::config::Component;
use crate::fresh::new_id;
use crate::log::LogSink;
use crate::runtime::{HistoryTurn, RuntimeAdapter};
use crate::store::{RuntimeSession, Store, database_failed};
use crate::tools::Change;
use crate::tools::ingress::Stamp;
use crate::tools::permissions::CheckReply;

pub(super) struct Turn {
    pub conversation_id: String,
    /// The task's id for its whole life: `TurnStarted`, the rows of its messages, the committed
    /// `TurnBody` and `TurnFinished` share it, and it outlives a crash.
    pub turn_id: String,
    /// The message that started it. `None` for a scheduled turn.
    pub message_id: Option<String>,
    pub user_text: String,
    /// The title a new conversation gets from this turn's prompt.
    pub title: String,
    pub runtime: RuntimeKind,
    /// The model its agent runs.
    pub model: String,
    pub started_at_ms: i64,
    /// Ordered canonical turn IDs at admission.
    pub base: Vec<String>,
    pub cancelling: bool,
    pub reply: String,
    pub phase: TurnPhase,
    pub generation: u64,
    pub scheduled: Option<ScheduledTurn>,
    pub tool_activity: Vec<ToolActivity>,
    /// The latest schedule change made in this turn (tool and arguments) with its result.
    pub last_change: Option<((Change, String), serde_json::Value)>,
    pub approvals: Approvals,
    /// Why EVY ended it, when a message in its chat says so.
    pub told: Option<String>,
    /// The tool calls the stream showed, to find one no check allowed.
    pub calls: ToolCalls,
    /// The messages I sent about this task while it runs.
    pub steering: Steering,
    pub life: TaskLife,
}

impl Turn {
    /// Whether it is replying, and a tool call with `stamp` is its own, from the launch that runs now.
    pub(super) fn asks(&self, stamp: Stamp, launched: Option<&Launched>) -> bool {
        launched.is_some_and(|launched| launched.number == stamp.launch)
            && Some(self.generation) == stamp.turn
            && !self.cancelling
            && matches!(self.phase, TurnPhase::Streaming { .. })
    }

    /// The session whose prompt is streaming.
    pub(super) fn streaming_session(&self) -> Option<&str> {
        match &self.phase {
            TurnPhase::Streaming { session_id, .. } => Some(session_id),
            _ => None,
        }
    }

    pub(super) fn started_event(&self) -> Event {
        Event::TurnStarted {
            conversation_id: self.conversation_id.clone(),
            turn_id: self.turn_id.clone(),
            message_id: self.message_id.clone(),
            user_text: self.user_text.clone(),
            runtime: self.runtime,
            scheduled: self.scheduled.is_some(),
            started_at_ms: self.started_at_ms,
            title: self.title.clone(),
        }
    }

    /// A message of mine that this turn takes where its reply stands now.
    pub(super) fn steering_message(&self, text: String) -> SteeringMessage {
        SteeringMessage {
            text,
            reply_bytes: self.reply.len(),
            tool_calls: self.tool_activity.len(),
        }
    }

    /// All I asked for in this turn so far.
    pub(super) fn said(&self) -> String {
        said(&self.user_text, &self.steering.taken)
    }

    /// [`said`](Self::said), had the message `text` joined the turn.
    pub(super) fn said_with(&self, text: &str) -> String {
        let mut taken = self.steering.taken.clone();
        taken.push(self.steering_message(text.to_owned()));
        said(&self.user_text, &taken)
    }

    /// The chat this turn belongs to, as it is saved if this turn is the first to write there.
    pub(super) fn conversation_body(&self) -> ConversationBody {
        ConversationBody {
            id: self.conversation_id.clone(),
            title: self.title.clone(),
            created_at_ms: self.started_at_ms,
        }
    }

    pub(super) fn watch(
        &mut self,
    ) -> (
        Option<&mut PromptStream>,
        Vec<&mut tokio::sync::oneshot::Sender<CheckReply>>,
    ) {
        let stream = match &mut self.phase {
            TurnPhase::Streaming { stream, .. } => Some(stream),
            _ => None,
        };
        (stream, self.approvals.waiting_replies())
    }
}

/// What to do before prompting, by the native session row of (conversation, runtime):
///
/// | Row | Plan |
/// | --- | --- |
/// | none, or not clean, and the conversation has no turns | `New`: `session/new` |
/// | `seen_hash == history_hash(base)`, not dirty, loaded in this ACP connection | `Reuse`: nothing |
/// | `seen_hash` matches, not dirty, not loaded (runtime restarted) | `Load`: `session/load`, then import if that fails |
/// | missing, `seen_hash` differs, or dirty | `Import`: `import_history` under a fresh `evy-<uuid>`, then `session/load` |
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SessionPlan {
    New {
        old: Option<String>,
    },
    Reuse(String),
    Load(String),
    /// `session/load` of the chat a paused task goes on in, and nothing else if that fails.
    Resume(String),
    Import {
        old: Option<String>,
    },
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
        Some(r) if r.holds(base_hash) => {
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
    pub(super) fn open(error: anyhow::Error) -> OpenFailed {
        let answered = error
            .chain()
            .find_map(|cause| cause.downcast_ref::<crate::acp::AgentError>());
        OpenFailed {
            died: answered.is_none_or(crate::acp::AgentError::is_internal),
            error,
            fallback: None,
        }
    }
}

/// Something around the open failed: an import or saving the mapping.
impl From<anyhow::Error> for OpenFailed {
    fn from(error: anyhow::Error) -> OpenFailed {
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
    /// Cancelled when the turn stops waiting for this open.
    pub over: CancellationToken,
}

impl SessionJob {
    /// One ACP open at most. A load that fails returns the import to try instead.
    pub(super) async fn run(mut self) -> Result<SessionReady, OpenFailed> {
        match self.plan.clone() {
            SessionPlan::Reuse(session_id) => Ok(SessionReady {
                session_id,
                discarded: None,
            }),
            SessionPlan::Resume(session_id) => {
                (self.conn.load_session(&session_id, &self.cwd).await)
                    .map_err(|e| OpenFailed::open(e.context(format!("loading {session_id}"))))?;
                Ok(SessionReady {
                    session_id,
                    discarded: None,
                })
            }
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
                self.opened(session_id, old).await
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
            .context("importing the conversation")?;
        (self.conn.load_session(&session_id, &self.cwd).await)
            .map_err(|e| OpenFailed::open(e.context("loading the imported conversation")))?;
        self.opened(session_id, old).await
    }

    /// The new native session holds exactly `base`: save it clean, then discard `old`.
    async fn opened(
        &self,
        session_id: String,
        old: Option<String>,
    ) -> Result<SessionReady, OpenFailed> {
        let row = RuntimeSession {
            conversation_id: self.conversation_id.clone(),
            runtime: self.runtime,
            session_id: session_id.clone(),
            seen_hash: self.base_hash.clone(),
            dirty: false,
        };
        if self.over.is_cancelled() {
            return Err(anyhow::anyhow!("the turn no longer waits for this session").into());
        }
        (self.store.put_runtime_session(&row)).context("saving the session mapping")?;
        let discarded = old.filter(|old| *old != session_id);
        if let Some(old) = &discarded {
            self.adapter.discard_session(&self.conn, old).await;
        }
        Ok(SessionReady {
            session_id,
            discarded,
        })
    }
}

impl Core {
    /// Opens the session of a prompt in the chat `conversation_id`, whose turns are `history`.
    pub(super) fn session_job(
        &self,
        conversation_id: &str,
        history: Vec<TurnBody>,
        row: Option<&RuntimeSession>,
        base_hash: String,
    ) -> SessionJob {
        let kind = self.kind;
        let conn = self
            .conn()
            .expect("nothing blocks, so the agent runs")
            .clone();
        let base: Vec<String> = history.iter().map(|t| t.id.clone()).collect();
        let plan = plan_session(row, &base, &base_hash, |session| {
            (self.launched.as_ref()).is_some_and(|launched| launched.has_loaded(session))
        });
        self.log.info(
            Component::Engine,
            format!(
                "turn in {conversation_id} on {kind} (connection {}): {plan:?}, {} turns",
                conn.id(),
                base.len()
            ),
        );
        let paths = self
            .path_context()
            .expect("nothing blocks, so the agent runs");
        SessionJob {
            cwd: paths.cwd.display().to_string(),
            adapter: self.adapter(kind),
            conn,
            store: self.store.clone(),
            log: self.log.clone(),
            conversation_id: conversation_id.to_owned(),
            runtime: kind,
            plan,
            history: history.into_iter().map(HistoryTurn::from).collect(),
            base_hash,
            over: CancellationToken::new(),
        }
    }

    /// The running turn, for an answer meant for the turn `generation` on the connection `conn_id`.
    /// `None` when that one is gone: the answer is stale.
    pub(super) fn turn_of(&mut self, generation: u64, conn_id: Option<u64>) -> Option<&mut Turn> {
        let current = self.conn().map(|conn| conn.id());
        (self.turn.as_mut()).filter(|turn| turn.generation == generation && current == conn_id)
    }

    /// A turn for `text` in `phase`.
    pub(super) fn new_turn(
        &self,
        turn_id: String,
        conversation_id: String,
        text: String,
        base: Vec<String>,
        generation: u64,
        phase: TurnPhase,
    ) -> Turn {
        Turn {
            conversation_id,
            turn_id,
            message_id: None,
            title: title_from_prompt(&text, self.config.settings.engine().limits.title_chars),
            user_text: text,
            runtime: self.kind,
            model: (self.launched.as_ref())
                .and_then(|launched| launched.model.clone())
                .expect("nothing blocks, so the agent runs"),
            started_at_ms: self.clock.now_ms(),
            base,
            cancelling: false,
            reply: String::new(),
            phase,
            generation,
            scheduled: None,
            tool_activity: Vec::new(),
            last_change: None,
            approvals: Approvals::default(),
            told: None,
            calls: ToolCalls::default(),
            steering: Steering::default(),
            life: TaskLife::default(),
        }
    }

    /// Runs `job`, as an open of its own when it opens a session, while its guard is kept.
    pub(super) fn open_session(&mut self, mut job: SessionJob) -> (u64, DropGuard) {
        let op = self.next_op();
        // One of its own: the guard of an open that this one replaces is dropped after this.
        job.over = CancellationToken::new();
        let open = job.over.clone().drop_guard();
        match &job.plan {
            SessionPlan::Reuse(_) => {}
            SessionPlan::Load(session_id) | SessionPlan::Resume(session_id) => {
                self.begin_open(op, Some(session_id));
            }
            SessionPlan::New { .. } | SessionPlan::Import { .. } => self.begin_open(op, None),
        }
        let work = async move {
            let result = job.run().await;
            TaskMsg::Session { op, result }
        };
        self.spawn_task(work, move |panic| TaskMsg::Session {
            op,
            result: Err(anyhow::anyhow!("panicked: {panic}").into()),
        });
        (op, open)
    }

    pub(super) fn on_session(&mut self, op: u64, result: Result<SessionReady, OpenFailed>) {
        let wanted = self
            .turn
            .as_ref()
            .is_some_and(|t| matches!(t.phase, TurnPhase::Session { op: o, .. } if o == op));
        if !wanted {
            return;
        }
        let ready = match result {
            Ok(ready) => ready,
            Err(failed) if self.loads_own_chat() => return self.start_again(&failed.error),
            Err(failed)
                if failed.died
                    && (self.launched.as_ref()).is_some_and(Launched::open_died_without_hook) =>
            {
                let e = failed.error;
                return self.stop_not_attached(&format!(
                    "{} failed opening the session before its hook attached ({e:#})",
                    self.kind
                ));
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
                let (op, open) = self.open_session(*job);
                if let Some(turn) = self.turn.as_mut() {
                    turn.phase = TurnPhase::Session { op, _open: open };
                }
                return;
            }
            Err(OpenFailed { error: e, .. }) => {
                let kind = self.kind;
                return self
                    .check_then_fail(format!("EVY couldn't open this chat in {kind}: {e:#}"));
            }
        };
        if self.turn.as_ref().is_some_and(|turn| turn.cancelling) {
            return self.finish_turn(stopped(None));
        }
        if let (Some(launched), Some(old)) = (self.launched.as_mut(), &ready.discarded) {
            launched.forget_session(old);
        }
        if (self.launched.as_mut()).is_some_and(|launched| launched.admit(&ready.session_id)) {
            self.stream_prompt(ready.session_id);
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
        if (self.launched.as_mut()).is_some_and(|launched| launched.admit(session_id)) {
            self.stream_prompt(session_id.to_owned());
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
        let why = format!("{}'s hook did not attach the session in time", self.kind);
        self.stop_not_attached(&why);
    }

    /// The runtime would run a session EVY does not decide the steps of (`what`): it is
    /// stopped.
    pub(super) fn stop_not_attached(&mut self, what: &str) {
        self.stop_runtime_itself(what, &TEXT.own_stops.not_attached);
    }

    /// Marks the session dirty, then sends the prompt. If that write fails the prompt is not sent.
    fn stream_prompt(&mut self, session_id: String) {
        let Some(conn) = self.conn().cloned() else {
            self.fail_turn("EVY stopped before answering.".to_owned());
            return;
        };
        let turn = self.turn.as_ref().expect("a turn waits for its session");
        let (conversation_id, text) = (turn.conversation_id.clone(), turn.said());
        let generation = turn.generation;
        let claimed = turn.scheduled.as_ref().is_some_and(|run| run.claimed);
        // Claim before the session is marked dirty, so a withdrawn claim leaves it clean.
        let scheduled = turn.scheduled.as_ref().map(|run| run.occurrence.clone());
        let prompt = if turn.life.carries_on {
            let Some(text) = self.carry_on_text() else {
                return;
            };
            text
        } else if let Some(occurrence) = scheduled.as_ref().filter(|_| claimed) {
            occurrence.prompt_text(&text)
        } else if let Some(occurrence) = &scheduled {
            match self.claim_scheduled_turn() {
                Ok(true) => {}
                Ok(false) => {
                    self.retire_turn();
                    return;
                }
                Err(error) if database_failed(&error) => {
                    return self.store_failed(StoreName::Chat, &error);
                }
                Err(error) => {
                    return self.fail_turn(format!("EVY could not begin this run: {error:#}"));
                }
            }
            occurrence.prompt_text(&text)
        } else {
            text
        };
        // Dirty before send: if the host dies from here on, the next prompt re-imports.
        if let Err(e) = self
            .store
            .mark_runtime_session_dirty(&conversation_id, self.kind)
        {
            return self.store_failed(StoreName::Chat, &e);
        }
        self.snap.runtime.session_id = Some(session_id.clone());
        self.tool_server
            .publish(|stamp| stamp.turn = Some(generation));
        let stream = conn.prompt(&session_id, &prompt);
        let turn = self
            .turn
            .as_mut()
            .expect("session prepared for the active turn");
        turn.life.chat = Some(session_id.clone());
        turn.phase = TurnPhase::Streaming { session_id, stream };
        if turn.scheduled.is_some() && !claimed {
            let event = turn.started_event();
            self.emit(event);
        }
    }

    pub(super) fn on_turn_event(&mut self, event: Option<TurnEvent>) -> Option<Exit> {
        let turn = self.turn.as_mut()?;
        let conversation_id = turn.conversation_id.clone();
        match event {
            Some(TurnEvent::MessageChunk(text)) => {
                turn.reply.push_str(&text);
                self.emit(Event::Chunk {
                    conversation_id,
                    kind: ChunkKind::Message,
                    text,
                });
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
            Some(TurnEvent::ToolStarted(activity)) => self.on_tool_activity(activity, true),
            Some(TurnEvent::ToolActivity(activity)) => self.on_tool_activity(activity, false),
            Some(TurnEvent::PermissionRequested(request)) => self.on_native_request(request),
            Some(TurnEvent::PermissionOverflow) => self.overflow(),
            Some(TurnEvent::PermissionWithdrawn(key)) => self.on_native_withdrawn(&key),
            Some(TurnEvent::Steered(steered)) => self.on_steered(steered),
            Some(TurnEvent::Done(TurnOutcome::EndTurn)) => {
                if hook_set(&self.hooks.die_before_commit) {
                    return Some(Exit::Abort("test hook: dying before the commit"));
                }
                if self.unchecked_at_end() {
                    return None;
                }
                let turn = self.turn.as_mut()?;
                // An accepted Stop, or a reply that went on after its questions were cancelled,
                // is not committed. A late normal end still loses.
                if turn.cancelling || turn.approvals.interrupted {
                    let end = stopped(turn.approvals.end_error.take());
                    self.finish_turn(end);
                } else {
                    self.commit();
                }
            }
            Some(TurnEvent::Done(TurnOutcome::Cancelled)) => {
                let end = stopped(turn.approvals.end_error.take());
                self.finish_turn(end);
            }
            Some(TurnEvent::Done(TurnOutcome::Failed(reason))) => self.fail_reply(&reason),
            // Told with what becomes of the turn, so that nothing is sent to an agent that is gone.
            Some(TurnEvent::Done(TurnOutcome::Closed(reason))) => {
                if turn.cancelling || turn.approvals.end_error.is_some() {
                    self.fail_reply(&format!("connection closed: {reason}"));
                }
                if let Some(conn_id) = self.conn().map(|conn| conn.id()) {
                    self.on_conn_closed(conn_id, &reason);
                }
            }
            None => self.fail_reply("the reply stream ended early."),
        }
        None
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
            ToolView::from(&*stored)
        } else if turn.tool_activity.len()
            < self.config.settings.engine().limits.max_tool_activities
        {
            let shown = ToolView::from(&activity);
            turn.tool_activity.push(activity);
            shown
        } else {
            return;
        };
        self.emit(Event::ToolActivity {
            conversation_id,
            activity,
        });
    }

    /// Atomic commit of the finished turn; `TurnFinished` only after it.
    ///
    /// One store transaction writes the conversation record (if this is its first turn), the turn
    /// record, the projections and the session row, which is clean only if nothing else arrived
    /// since admission.
    fn commit(&mut self) {
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        let Some(session_id) = turn.streaming_session() else {
            return;
        };
        let completed_at_ms = self.clock.now_ms().max(turn.started_at_ms);
        let body = TurnBody {
            id: turn.turn_id.clone(),
            conversation_id: turn.conversation_id.clone(),
            parent_turn_id: turn.base.last().cloned(),
            runtime: turn.runtime,
            model: turn.model.clone(),
            user_text: turn.user_text.clone(),
            assistant_text: turn.reply.clone(),
            started_at_ms: turn.started_at_ms,
            completed_at_ms,
            tool_activity: turn.tool_activity.clone(),
            steering: turn.steering.taken.clone(),
            scheduled: (turn.scheduled.as_ref()).map(|run| run.occurrence.clone()),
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
                self.finish_turn(TurnEnd::Committed { turn_id: body.id });
            }
            Err(e) if database_failed(&e) => {
                self.store_failed(StoreName::Chat, &e.context("committing the turn"));
            }
            // The store refuses it, such as a reply that is too large.
            Err(e) => {
                self.log
                    .error(Component::Engine, format!("committing the turn: {e:#}"));
                self.fail_turn(format!("EVY couldn't save this reply: {e:#}"));
            }
        }
    }

    pub(super) fn cancel_turn(&mut self) {
        let conn = self.conn().cloned();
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
            (TurnPhase::Streaming { session_id, .. }, Some(conn)) => conn.cancel(session_id),
            // No prompt is out, so nothing else ends this turn.
            (TurnPhase::Attaching { .. } | TurnPhase::Paused { .. }, _) => {
                let end = stopped(turn.approvals.end_error.take());
                self.finish_turn(end);
            }
            _ => {}
        }
    }

    /// The agent ended the reply for `reason`.
    pub(super) fn fail_reply(&mut self, reason: &str) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if let Some(error) = turn.approvals.end_error.take() {
            return self.fail_turn(error);
        }
        let error = format!("EVY couldn't finish this reply: {reason}");
        if turn.cancelling {
            return self.finish_turn(TurnEnd::Failed {
                error,
                cancelled: true,
            });
        }
        self.check_then_fail(error);
    }

    /// Ends the turn as failed with `error`, not stopped by the owner.
    pub(super) fn fail_turn(&mut self, error: String) {
        self.finish_turn(TurnEnd::Failed {
            error,
            cancelled: false,
        });
    }

    /// Takes the turn out of the engine with everything that acts for it: its checks, the open
    /// in flight, its stamp on the tool routes, what its calls kept and its messages' place in the
    /// saved line. Reports nothing: [`Self::finish_turn`] does that, except for a scheduled turn
    /// withdrawn before its claim, which nobody saw, and at shutdown, which sends its own event.
    pub(super) fn retire_turn(&mut self) -> Option<Turn> {
        self.cancel_approvals();
        // An open that runs while the turn is paused is of the agent's check.
        let paused = self.turn.as_ref().is_some_and(Turn::paused);
        if let Some(launched) = self.launched.as_mut().filter(|_| !paused) {
            launched.abandon_open();
        }
        let mut turn = self.turn.take()?;
        if let Some((message_id, true)) = turn.steering.landed() {
            self.drop_withdrawn(&message_id);
        }
        self.tool_server.publish(|stamp| stamp.turn = None);
        self.end_calls_of(turn.generation);
        let settled = self.waiting.settle(&turn.turn_id);
        self.line_saved(settled);
        self.close_unsure(&turn.conversation_id);
        Some(turn)
    }

    /// Ends the active turn as `end`: retires it, closes its scheduled run and tells the owner.
    pub(super) fn finish_turn(&mut self, end: TurnEnd) {
        let Some(turn) = self.retire_turn() else {
            return;
        };
        let conversation_id = turn.conversation_id;
        let prompted = matches!(
            turn.phase,
            TurnPhase::Streaming { .. } | TurnPhase::Paused { .. }
        );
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
                self.log.info(
                    Component::Engine,
                    format!(
                        "turn in {conversation_id} {}: {error}",
                        if cancelled { "cancelled" } else { "failed" }
                    ),
                );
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
                self.emit(Event::TurnFailed {
                    conversation_id,
                    said: turn.told.as_ref() == Some(&error),
                    error,
                    cancelled,
                    returned: turn.approvals.returned,
                });
            }
        }
    }
}

/// A turn the owner stopped, unless EVY ended it with `error`.
fn stopped(error: Option<String>) -> TurnEnd {
    TurnEnd::Failed {
        cancelled: error.is_none(),
        error: error.unwrap_or_else(|| "Stopped.".to_owned()),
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
