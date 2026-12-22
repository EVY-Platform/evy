//! The hooks of one launch: which sessions attached, the record of each call it allowed, and
//! the tool calls the ACP stream shows that no check allowed.
//!
//! - **Launch.** Every start issues the runtime's hook a fresh token ([`Core::issue_hook`]) and
//!   pins what its file tools resolve paths against. A call is acted on only when it carries
//!   this launch ([`Core::hook_is`]); the token of an earlier launch stopped opening the route
//!   when this one was issued.
//! - **Attach.** A session is loaded in this connection, and prompted, only once its hook
//!   attached for the ACP open that admitted it. Each open is an attempt of its own: an attach
//!   counts for the open in flight when the route stamped it after that open started. An open
//!   that is abandoned or fails admits nothing.
//! - **Calls.** Each allowed call has one record ([`Call`]) until its report: it is all that
//!   accepts the report, shapes what the owner is shown of the call in its own session and
//!   turn, and lets a runtime question use the allow. A check of a call id whose record in the
//!   same session still waits for its report is refused, whatever the turn.
//! - **Report.** A report counts only from the launch that was given the key, once. Its outcome
//!   is recorded before anything is learned from it: the grants the owner asked to remember,
//!   whether the browser server could not reach the browser (the owner is then shown the one
//!   step that fixes it, once in a turn), the open pages from the session's latest listing, and
//!   whether the turn's latest write of the requested file holds its content, which EVY hashes
//!   itself off the loop. The report of that write is answered once the hash is known, so the
//!   runtime cannot end the turn before EVY saw what was written.
//! - **Unchecked calls.** A tool call the stream shows in a live turn with no allowed check
//!   stops the runtime: Hermes starts only calls its hook let through, and Pi reports every
//!   call completed. Pi hides the end of a call with an empty id, so one still open when the
//!   turn ends that was never checked counts too. EVY revokes the token, cancels the turn,
//!   stops the connection and the adapter, and tells the owner how the stop went.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use agent_client_protocol_schema::v1::ToolCallStatus;
use serde_json::Value;
use tokio::sync::oneshot;

use super::approval::{runtime_stops, turn_errors};
use super::facts::{self, TOOL_FACTS, ToolRule};
use super::grants::NewGrant;
use super::operations;
use super::policy::Operation;
use super::turn::{TurnEnd, TurnPhase};
use super::{Core, Runtime, TaskMsg};
use crate::acp::{PermissionRequest, Stopped};
use crate::api::ToolActivity;
use crate::config::Component;
use crate::contracts::wire_name;
use crate::runtime::browser::FirstStep;
use crate::runtime::{LeftRunning, RuntimeKind};
use crate::tools::permissions::{AttachReply, Outcome, ReportReply, ReportRequest, Stamp};

/// The launch whose runtime is running or starting, as its hook sees it.
pub(super) struct Launched {
    /// Unique among launches: the route stamps this launch's requests with it.
    pub number: u64,
    /// What its file tools resolve paths against, pinned when it started.
    pub paths: Arc<facts::PathContext>,
    /// The native tools it turned on.
    pub enabled: BTreeSet<String>,
    /// The sessions loaded in this connection, each admitted by an open its hook attached for,
    /// oldest first. Bounded by `tools.max_attached_sessions`.
    pub sessions: Vec<Session>,
    /// The ACP open in flight.
    pub opening: Option<Opening>,
    /// The allowed calls whose report has not arrived, oldest first. Bounded by
    /// `tools.max_unreported_calls`.
    pub calls: Vec<Call>,
    /// What goes before a command of this launch, once the runtime started. Without it no
    /// command runs.
    pub command_prefix: Option<String>,
    /// What the owner does once so this launch's browser server can attach.
    pub first_step: Option<FirstStep>,
}

/// One ACP open: the attempt the route's requests are compared with, and the sessions whose
/// hook attached for it (bounded by `tools.max_attached_sessions`).
pub(super) struct Opening {
    attempt: u64,
    attached: HashSet<String>,
}

/// A session loaded in this connection, and the pages its browser has open.
pub(super) struct Session {
    id: String,
    pages: facts::Pages,
    /// The key of the latest listing allowed in the session, until its report arrives: no page
    /// is known meanwhile, and only that report says which are open.
    listing: Option<String>,
}

/// One call this launch allowed, until its report.
pub(super) struct Call {
    pub key: String,
    pub generation: u64,
    pub session: String,
    pub tool_call_id: String,
    /// `None` for one of EVY's own tools, which runs under its own rules.
    pub allowed: Option<Allowed>,
}

/// What EVY allowed a call of the runtime's own tools to do.
pub(super) struct Allowed {
    /// The operation's id in the store.
    pub operation: String,
    /// Recorded in the store (not memory only).
    pub recorded: bool,
    /// Saved when the report proves the hook received the allow.
    pub staged: Vec<NewGrant>,
    pub runtime: RuntimeKind,
    pub tool: String,
    /// The arguments the call runs with: the model's, with EVY's replacements.
    pub arguments: Value,
    /// The file a file tool acts on, as EVY checked it.
    pub target: Option<facts::Target>,
    /// The text put before a command.
    pub prefix: Option<String>,
    /// The hash of the content of the turn's expected write, when it is that write.
    pub writes: Option<String>,
    pub state: CallState,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CallState {
    Running,
    /// A runtime question used its allow.
    Questioned,
    /// The stream showed it end.
    Ended,
}

impl Allowed {
    /// For a command EVY put its prefix before: the argument holding it, the prefix and the
    /// command as sent.
    pub(super) fn command(&self) -> Option<(&str, &str, &str)> {
        let Some(ToolRule::Shell { command, .. }) = TOOL_FACTS.rule(self.runtime, &self.tool)
        else {
            return None;
        };
        let sent = self.arguments.get(command)?.as_str()?;
        Some((command, self.prefix.as_deref()?, sent))
    }

    /// What the owner is shown of `activity`, an update of this call: its command without the
    /// prefix EVY put before it (only where the command argument starts with it, or where a
    /// text quotes the exact command sent, and then also as its title), and the file a file
    /// tool acts on as EVY checked it, without a change shown for another path.
    fn shown(&self, mut activity: ToolActivity) -> ToolActivity {
        if let Some((field, prefix, sent)) = self.command() {
            let original = crate::runtime::commands::shown(sent, prefix);
            let mut quoted = None;
            if let Some(Value::String(text)) =
                activity.input.as_mut().and_then(|i| i.get_mut(field))
                && let Some(own) = text.strip_prefix(prefix)
            {
                *text = own.to_owned();
                quoted = Some(text.clone());
            }
            let items = activity.output.as_mut().and_then(Value::as_array_mut);
            for item in items.into_iter().flatten() {
                if let Some(Value::String(text)) = item.pointer_mut("/content/text")
                    && text.contains(sent)
                {
                    *text = text.replace(sent, original);
                    quoted.get_or_insert_with(|| original.to_owned());
                }
            }
            if activity.title.is_some() && quoted.is_some() {
                activity.title = quoted;
            }
        } else if let Some(ToolRule::File { path, .. }) = TOOL_FACTS.rule(self.runtime, &self.tool)
            && let Some(target) = &self.target
        {
            if let Some(named) = activity.input.as_mut().and_then(|i| i.get_mut(path))
                && named.is_string()
            {
                *named = target.path.clone().into();
            }
            if let Some(items) = activity.output.as_mut().and_then(Value::as_array_mut) {
                items.retain(|item| item.get("path").is_none_or(|p| *p == *target.path));
            }
        }
        activity
    }
}

/// Each tool call id of a turn: the checks its hook asked for and the occurrences the stream
/// showed, counted one by one.
#[derive(Default)]
pub(super) struct ToolCalls(HashMap<String, Occurrences>);

#[derive(Default)]
struct Occurrences {
    /// Checks that reached the turn, refused ones included.
    checks: usize,
    /// Checks that were allowed (EVY's own tools included): one occurrence each.
    allows: usize,
    starts: usize,
    completed: usize,
    /// Occurrences that ended, completed or failed.
    ended: usize,
}

impl ToolCalls {
    /// Records a check of `id`; whether it is the first in this turn.
    pub(super) fn check(&mut self, id: &str) -> bool {
        let calls = self.0.entry(id.to_owned()).or_default();
        calls.checks += 1;
        calls.checks == 1
    }

    pub(super) fn allow(&mut self, id: &str) {
        self.0.entry(id.to_owned()).or_default().allows += 1;
    }

    /// Counts one stream event for `id`; whether it shows an occurrence no allow covers.
    /// Hermes starts only what its hook let through, one start per allow. Pi reports every
    /// call it ran completed, one per allow.
    fn saw(
        &mut self,
        runtime: RuntimeKind,
        id: &str,
        started: bool,
        end: Option<ToolCallStatus>,
    ) -> bool {
        let calls = self.0.entry(id.to_owned()).or_default();
        calls.starts += usize::from(started);
        if matches!(
            end,
            Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
        ) {
            calls.ended += 1;
        }
        calls.completed += usize::from(end == Some(ToolCallStatus::Completed));
        match runtime {
            RuntimeKind::Hermes => started && calls.starts > calls.allows,
            RuntimeKind::Pi => calls.completed > calls.allows,
        }
    }

    /// A call still open with more starts than checks: pi-acp hides the end of a call with an
    /// empty id, so only its start shows.
    fn open_unchecked(&self) -> Option<&str> {
        (self.0.iter())
            .find(|(_, c)| c.starts > c.ended && c.starts > c.checks)
            .map(|(id, _)| id.as_str())
    }
}

/// The hash of the whole content of `op`, a write of `tool`.
pub(super) fn written(op: &Operation, tool: &str) -> Option<String> {
    let Some(ToolRule::File {
        content: Some(content),
        ..
    }) = TOOL_FACTS.rule(op.runtime(), tool)
    else {
        return None;
    };
    let text = op.parameters().get(content)?.as_str()?;
    Some(crate::runtime::install::sha256_hex(text.as_bytes()))
}

/// The terminal statuses of a tool call on the ACP stream.
fn status(activity: &ToolActivity) -> Option<ToolCallStatus> {
    serde_json::from_value(Value::String(activity.status.clone()?)).ok()
}

impl Core {
    /// A fresh token for `kind`'s hook on the launch that starts now, which pins its session
    /// folder's workspace. Whatever an earlier launch's hook still had in flight reaches nothing.
    pub(super) fn issue_hook(&mut self, kind: RuntimeKind) -> crate::runtime::policy::HookEndpoint {
        let adapter = self.adapter(kind);
        let cwd = std::path::PathBuf::from(adapter.describe().session_cwd);
        let max = self.config.settings.tools().limits.max_observed_bytes;
        let paths = facts::PathContext {
            runtime: kind,
            workspace: facts::pin_workspace(&cwd),
            cwd,
            home: adapter.file_home(),
            data: self.config.data_dir.clone(),
            max_bytes: u64::try_from(max).unwrap_or(u64::MAX),
        };
        let number = self.next_op();
        let groups = self.config.settings.native_tools(kind);
        self.launched = Some(Launched {
            number,
            paths: Arc::new(paths),
            enabled: crate::runtime::policy::tools(kind, groups)
                .into_iter()
                .collect(),
            sessions: Vec::new(),
            opening: None,
            calls: Vec::new(),
            command_prefix: None,
            first_step: None,
        });
        self.tool_server.issue_hook(number)
    }

    /// What the launch's file tools resolve paths against.
    pub(super) fn path_context(&self) -> Option<Arc<facts::PathContext>> {
        Some(self.launched.as_ref()?.paths.clone())
    }

    /// Keeps `call` until its report, forgetting the oldest call past the limit. An allowed
    /// listing makes its session's pages unknown until its report.
    pub(super) fn remember_call(&mut self, call: Call) {
        let max = self.config.settings.tools().limits.max_unreported_calls;
        let Some(hook) = self.launched.as_mut() else {
            return;
        };
        let lists = (call.allowed.as_ref()).is_some_and(|allowed| {
            matches!(
                TOOL_FACTS.rule(allowed.runtime, &allowed.tool),
                Some(ToolRule::Browser {
                    lists_pages: true,
                    ..
                })
            )
        });
        if lists && let Some(session) = hook.sessions.iter_mut().find(|s| s.id == call.session) {
            session.pages = facts::Pages::default();
            session.listing = Some(call.key.clone());
        }
        if hook.calls.len() >= max {
            hook.calls.remove(0);
        }
        hook.calls.push(call);
    }

    /// Whether `session`'s call `tool_call_id` was allowed on this launch and has not been
    /// reported.
    pub(super) fn unreported(&self, session: &str, tool_call_id: &str) -> bool {
        (self.launched.as_ref()).is_some_and(|hook| {
            (hook.calls.iter()).any(|c| c.session == session && c.tool_call_id == tool_call_id)
        })
    }

    /// The calls the live turn allowed in its session, by tool call id.
    pub(super) fn turn_calls(&mut self) -> impl Iterator<Item = (&str, &mut Allowed)> {
        let live = self.turn.as_ref().and_then(|turn| match &turn.phase {
            TurnPhase::Streaming { session_id, .. } => Some((turn.generation, session_id.clone())),
            _ => None,
        });
        (self.launched.as_mut().map(|hook| hook.calls.iter_mut()))
            .into_iter()
            .flatten()
            .filter(move |call| {
                (live.as_ref()).is_some_and(|(g, s)| call.generation == *g && call.session == *s)
            })
            .filter_map(|call| Some((call.tool_call_id.as_str(), call.allowed.as_mut()?)))
    }

    pub(super) fn hook_is(&self, stamp: Stamp) -> bool {
        (self.launched.as_ref()).is_some_and(|launched| launched.number == stamp.launch)
    }

    /// An attach counts for a session loaded in this connection, or for the open in flight when
    /// the route stamped it after that open started. Anything else is refused.
    pub(super) fn on_attach(
        &mut self,
        stamp: Stamp,
        session_id: &str,
        reply: oneshot::Sender<AttachReply>,
    ) {
        let max = self.config.settings.tools().limits.max_attached_sessions;
        let current = self.hook_is(stamp);
        let counted = (self.launched.as_mut().filter(|_| current)).is_some_and(|hook| {
            if hook.sessions.iter().any(|s| s.id == session_id) {
                return true;
            }
            match &mut hook.opening {
                Some(open)
                    if stamp.open >= open.attempt
                        && (open.attached.len() < max || open.attached.contains(session_id)) =>
                {
                    open.attached.insert(session_id.to_owned());
                    true
                }
                _ => false,
            }
        });
        if !counted {
            let _ = reply.send(AttachReply::Refused);
            return;
        }
        let _ = reply.send(AttachReply::Attached);
        self.on_session_attached(session_id);
    }

    /// The engine starts the ACP open `op` (`reloading` a session no longer loaded): attaches
    /// the route stamps from now on count for it.
    pub(super) fn begin_open(&mut self, op: u64, reloading: Option<&str>) {
        let Some(hook) = self.launched.as_mut() else {
            return;
        };
        self.tool_server.publish(|stamp| stamp.open = op);
        hook.opening = Some(Opening {
            attempt: op,
            attached: HashSet::new(),
        });
        hook.sessions.retain(|s| Some(s.id.as_str()) != reloading);
    }

    /// Whether an attach counted for the open in flight.
    pub(super) fn open_attached(&self) -> bool {
        (self.launched.as_ref())
            .and_then(|hook| hook.opening.as_ref())
            .is_some_and(|open| !open.attached.is_empty())
    }

    /// The open in flight admits nothing any more.
    pub(super) fn abandon_open(&mut self) {
        if let Some(hook) = self.launched.as_mut() {
            hook.opening = None;
        }
    }

    pub(super) fn session_loaded(&self, session: &str) -> bool {
        (self.launched.as_ref()).is_some_and(|hook| hook.sessions.iter().any(|s| s.id == session))
    }

    /// Whether `session` is loaded in this connection, or now admitted because its hook
    /// attached for the open in flight (which then ends). The oldest session makes room.
    pub(super) fn admit(&mut self, session: &str) -> bool {
        let max = self.config.settings.tools().limits.max_attached_sessions;
        let Some(hook) = self.launched.as_mut() else {
            return false;
        };
        if hook.sessions.iter().any(|s| s.id == session) {
            return true;
        }
        if !(hook.opening.as_ref()).is_some_and(|open| open.attached.contains(session)) {
            return false;
        }
        hook.opening = None;
        if hook.sessions.len() >= max {
            hook.sessions.remove(0);
        }
        hook.sessions.push(Session {
            id: session.to_owned(),
            pages: facts::Pages::default(),
            listing: None,
        });
        true
    }

    /// `session` is no longer loaded in this connection.
    pub(super) fn forget_session(&mut self, session: &str) {
        if let Some(hook) = self.launched.as_mut() {
            hook.sessions.retain(|s| s.id != session);
        }
    }

    /// The launch's connection is gone: its hook reaches nothing any more.
    pub(super) fn forget_hook(&mut self) {
        if let Some(launched) = self.launched.take() {
            self.tool_server.revoke_hook(launched.number);
        }
    }

    pub(super) fn on_report(
        &mut self,
        stamp: Stamp,
        request: &ReportRequest,
        reply: oneshot::Sender<ReportReply>,
    ) {
        let current = self.hook_is(stamp);
        let found = (self.launched.as_mut().filter(|_| current)).and_then(|hook| {
            let at = hook.calls.iter().position(|c| c.key == request.operation)?;
            Some(hook.calls.remove(at))
        });
        let Some(call) = found else {
            let _ = reply.send(ReportReply::NotRecorded);
            return;
        };
        let Some(allowed) = call.allowed else {
            let _ = reply.send(ReportReply::Recorded);
            return;
        };
        let completed = request.outcome == Outcome::Completed;
        if allowed.recorded {
            let outcome = if completed {
                operations::Outcome::Completed { provider_ref: None }
            } else {
                // A failure the hook reports may still have had an effect.
                operations::Outcome::Failed { no_effect: false }
            };
            let recorded = match self.permissions.as_ref() {
                Some(store) => store
                    .record_outcome(&allowed.operation, &outcome, self.clock.now_ms())
                    .map_err(|e| e.to_string()),
                None => Err("the permission store is unavailable".to_owned()),
            };
            if let Err(e) = recorded {
                self.log.warn(
                    Component::Engine,
                    format!(
                        "outcome of operation {} not recorded: {e}",
                        allowed.operation
                    ),
                );
                let _ = reply.send(ReportReply::NotRecorded);
                return;
            }
        }
        self.save_staged(&allowed.staged);
        let max = self.config.settings.tools().limits.max_result_bytes;
        let result = request.result.as_deref().filter(|r| r.len() <= max);
        if let Some(ToolRule::Browser { lists_pages, .. }) =
            TOOL_FACTS.rule(allowed.runtime, &allowed.tool)
        {
            if *lists_pages {
                let whole = result.filter(|_| completed && !request.truncated);
                let listing = whole.and_then(|result| result_text(allowed.runtime, result, true));
                self.receive_listing(&call.session, &call.key, listing.as_deref());
            }
            if !completed {
                let text = match result {
                    Some(result) if request.truncated => Some(result.to_owned()),
                    Some(result) => result_text(allowed.runtime, result, false),
                    None => None,
                };
                self.show_first_step(call.generation, text.as_deref());
            }
        }
        let expected = (self.turn.as_mut())
            .filter(|turn| turn.generation == call.generation)
            .and_then(|turn| turn.write_verification.as_mut())
            .is_some_and(|write| completed && write.write.hash(&call.key));
        if let (Some(sha), Some(target), true) = (allowed.writes, allowed.target, expected) {
            let written = (call.generation, call.key);
            self.hash_write(written, (target, sha), reply);
        } else {
            let _ = reply.send(ReportReply::Recorded);
        }
    }

    /// The pages `session`'s browser has open, from the report of the listing `key`: believed
    /// only from the session's latest listing. A listing that is missing, cut or not a whole
    /// list leaves no page known.
    fn receive_listing(&mut self, session: &str, key: &str, listing: Option<&str>) {
        let Some(known) = (self.launched.as_mut())
            .and_then(|hook| hook.sessions.iter_mut().find(|s| s.id == session))
            .filter(|s| s.listing.as_deref() == Some(key))
        else {
            return;
        };
        known.listing = None;
        known.pages = listing
            .and_then(facts::Pages::from_listing)
            .unwrap_or_default();
    }

    /// Shows the owner the browser's first-time step, once in the turn `generation`, when a
    /// failed browser step's result `text` says the server could not reach the browser. The
    /// step is an entry of the turn's tool activity of its own, so it is saved with the turn.
    fn show_first_step(&mut self, generation: u64, text: Option<&str>) {
        let Some(step) = self
            .launched
            .as_ref()
            .and_then(|hook| hook.first_step.clone())
        else {
            return;
        };
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.generation != generation
            || turn.first_step_shown
            || !text.is_some_and(|text| step.needed_for(text))
        {
            return;
        }
        turn.first_step_shown = true;
        self.show_tool_activity(ToolActivity {
            id: FIRST_STEP_ACTIVITY.to_owned(),
            title: Some(step.text),
            status: Some(wire_name(&ToolCallStatus::Failed)),
            input: None,
            output: None,
        });
    }

    pub(super) fn session_pages(&self, session: &str) -> Option<&facts::Pages> {
        let hook = self.launched.as_ref()?;
        Some(&hook.sessions.iter().find(|s| s.id == session)?.pages)
    }

    /// EVY hashes the file of the turn's expected write itself, off the loop, within
    /// `tools.observe_wait` (a file it cannot read in that time is not verified), then answers
    /// the write's report, so the runtime cannot end the turn before EVY saw what was written.
    fn hash_write(
        &mut self,
        (generation, key): (u64, String),
        (target, sha): (facts::Target, String),
        reply: oneshot::Sender<ReportReply>,
    ) {
        let Some(paths) = self.path_context() else {
            let _ = reply.send(ReportReply::Recorded);
            return self.on_write_hashed(generation, &key, false);
        };
        let wait = self.config.settings.tools().observe_wait;
        let gate = self.hooks.write_hash_gate.clone();
        let failed = key.clone();
        self.spawn_task(
            async move {
                let found = facts::within(wait, move || {
                    if let Some(gate) = gate {
                        gate.pass();
                    }
                    facts::written_digest(&target, &paths)
                });
                let found = found.await.flatten();
                let _ = reply.send(ReportReply::Recorded);
                TaskMsg::WriteHashed {
                    generation,
                    key,
                    verified: found.is_some_and(|found| found == sha),
                }
            },
            move |_| TaskMsg::WriteHashed {
                generation,
                key: failed,
                verified: false,
            },
        );
    }

    /// The hash of the expected write `key` is known, or ran out of time: the turn learns
    /// whether the file holds its content.
    pub(super) fn on_write_hashed(&mut self, generation: u64, key: &str, verified: bool) {
        if let Some(turn) = self.turn.as_mut()
            && turn.generation == generation
            && let Some(write) = &mut turn.write_verification
        {
            write.write.hashed(key, verified);
        }
        self.settle_turn(generation);
    }

    /// A tool call on the stream of the live turn, cancelling or not: started (`started`) or
    /// updated. The owner is shown what [`Self::shown_activity`] makes of it.
    pub(super) fn on_tool_activity(&mut self, activity: ToolActivity, started: bool) {
        let end = status(&activity);
        if matches!(
            end,
            Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
        ) {
            for (_, call) in self.turn_calls().filter(|(id, _)| *id == activity.id) {
                call.state = CallState::Ended;
            }
        }
        if let Some(turn) = self.turn.as_mut()
            && turn.calls.saw(turn.runtime, &activity.id, started, end)
        {
            self.stop_unchecked(&activity.id);
        }
        let shown = self.shown_activity(activity);
        self.show_tool_activity(shown);
    }

    /// What the owner is shown of a tool call update of the live turn ([`Allowed::shown`]),
    /// bounded.
    fn shown_activity(&mut self, activity: ToolActivity) -> ToolActivity {
        let limits = self.config.settings.engine().acp.limits;
        let shaped = match self.turn_calls().find(|(id, _)| *id == activity.id) {
            Some((_, call)) => call.shown(activity),
            None => activity,
        };
        ToolActivity {
            title: (shaped.title).map(|title| crate::acp::clip(&title, limits.clip_bytes)),
            input: crate::acp::tool_payload(shaped.input.as_ref(), limits.tool_payload_bytes),
            output: crate::acp::tool_payload(shaped.output.as_ref(), limits.tool_payload_bytes),
            ..shaped
        }
    }

    /// What the owner is shown of a runtime question: each command the live turn allowed in
    /// its session, where the question quotes it as sent, without the prefix EVY put before it.
    pub(super) fn shown_question(&mut self, mut request: PermissionRequest) -> PermissionRequest {
        let commands: Vec<(String, String)> = (self.turn_calls())
            .filter_map(|(_, call)| {
                let (_, prefix, sent) = call.command()?;
                let original = crate::runtime::commands::shown(sent, prefix);
                Some((sent.to_owned(), original.to_owned()))
            })
            .collect();
        for (sent, original) in commands {
            request.title = (request.title).map(|title| title.replace(&sent, &original));
            request.preview = request.preview.replace(&sent, &original);
        }
        request
    }

    /// A Pi turn that ends normally with a call still open that was never checked.
    pub(super) fn unchecked_at_end(&mut self) -> bool {
        let pi = self
            .turn
            .as_ref()
            .filter(|turn| turn.runtime == RuntimeKind::Pi);
        let Some(id) = pi.and_then(|turn| turn.calls.open_unchecked().map(str::to_owned)) else {
            return false;
        };
        self.stop_unchecked(&id);
        true
    }

    fn stop_unchecked(&mut self, id: &str) {
        let kind = self.kind;
        self.log.warn(
            Component::Engine,
            format!("{kind} ran tool call {id:?}, which EVY did not check; stopping {kind}"),
        );
        let error = (turn_errors().unchecked_call).replace("{runtime}", kind.display_name());
        self.stop_runtime_itself(&error, &runtime_stops().unchecked);
    }

    /// Stop the runtime for a reason of EVY's own: revoke the hook's token, cancel and end the
    /// turn with `error`, then stop the connection and the adapter. Once that ended the runtime
    /// stays failed with `why` until the owner restarts it.
    pub(super) fn stop_runtime_itself(&mut self, error: &str, why: &str) {
        let kind = self.kind;
        self.forget_hook();
        if let Some(turn) = self.turn.as_mut() {
            turn.approvals.interrupted = true;
            turn.approvals.end_error = Some(error.to_owned());
        }
        self.cancel_turn();
        self.finish_turn(TurnEnd::Failed {
            error: error.to_owned(),
            cancelled: false,
        });
        let conn = self.take_conn();
        self.snap.runtime.agent = None;
        self.snap.runtime.started_at_ms = None;
        let op = self.next_op();
        self.runtime = Runtime::Halting {
            op,
            why: why.to_owned(),
            restart: false,
        };
        let adapter = self.adapter(kind);
        let grace = self.config.settings.engine().stop_grace;
        self.spawn_task(
            async move {
                let stopped = match conn {
                    Some(conn) => Some(conn.shutdown(grace).await),
                    None => None,
                };
                let (left, cleanup) = match adapter.stop().await {
                    Ok(left) => (left, None),
                    Err(e) => (LeftRunning::default(), Some(format!("{e:#}"))),
                };
                TaskMsg::StoppedItself {
                    op,
                    kind,
                    stopped,
                    left,
                    cleanup,
                }
            },
            move |panic| TaskMsg::StoppedItself {
                op,
                kind,
                stopped: None,
                left: LeftRunning::default(),
                cleanup: Some(panic),
            },
        );
    }

    /// The text of a stop EVY made itself for `why`, with how it went (`stop`).
    pub(super) fn stopped_text(&self, why: &str, stop: &str) -> String {
        why.replace("{runtime}", self.kind.display_name())
            .replace("{stop}", stop)
    }

    /// How the stop `op` went: exited, killed or unknown, what its commands left running, and
    /// whether cleaning up failed. Then the runtime stays failed, or starts again when the owner
    /// asked for that meanwhile.
    pub(super) fn on_stopped_itself(
        &mut self,
        op: u64,
        kind: RuntimeKind,
        stopped: Option<Stopped>,
        left: &LeftRunning,
        cleanup: Option<String>,
    ) {
        let Runtime::Halting {
            op: current,
            why,
            restart,
        } = &self.runtime
        else {
            return;
        };
        if *current != op || kind != self.kind {
            return;
        }
        let (why, restart) = (why.clone(), *restart);
        let stops = runtime_stops();
        let mut stop = match stopped {
            Some(Stopped::Killed) => stops.killed.clone(),
            Some(Stopped::Exited) => stops.exited.clone(),
            None => stops.unknown.clone(),
        };
        if !left.0.is_empty() {
            let ids: Vec<String> = left.0.iter().map(u32::to_string).collect();
            stop = (stops.left_running.replace("{stop}", &stop)).replace("{ids}", &ids.join(", "));
        }
        if let Some(error) = cleanup {
            stop = (stops.cleanup_failed.replace("{stop}", &stop)).replace("{error}", &error);
        }
        let text = self.stopped_text(&why, &stop);
        self.log.warn(Component::Engine, text.clone());
        self.runtime = Runtime::Failed { error: text };
        if restart {
            self.restart_runtime();
        }
    }
}

/// The id of the tool activity entry that shows the owner the browser's first-time step. No
/// runtime's tool call id has this form.
pub(crate) const FIRST_STEP_ACTIVITY: &str = "evy:browser-first-step";

/// The text of a browser tool's result: Pi's as it is, Hermes' from inside its envelope. A
/// `completed` result has one only when the envelope holds nothing but a text result; a failed
/// one reads the error, or the result when there is none.
fn result_text(runtime: RuntimeKind, result: &str, completed: bool) -> Option<String> {
    if runtime == RuntimeKind::Pi {
        return Some(result.to_owned());
    }
    let envelope = &TOOL_FACTS.browser.result_envelope;
    let parsed: serde_json::Map<String, Value> = serde_json::from_str(result).ok()?;
    if completed {
        let only = parsed.get(&envelope.result).filter(|_| parsed.len() == 1)?;
        return only.as_str().map(str::to_owned);
    }
    let value = (parsed.get(&envelope.error)).or_else(|| parsed.get(&envelope.result))?;
    Some(
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned),
    )
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn allowed(
        tool: &str,
        arguments: Value,
        target: Option<&str>,
        prefix: Option<&str>,
    ) -> Allowed {
        Allowed {
            operation: String::new(),
            recorded: false,
            staged: Vec::new(),
            runtime: RuntimeKind::Pi,
            tool: tool.to_owned(),
            arguments,
            target: target.map(|path| facts::Target {
                path: path.to_owned(),
                version: None,
                outside: false,
                protected: false,
            }),
            prefix: prefix.map(str::to_owned),
            writes: None,
            state: CallState::Running,
        }
    }

    fn activity(title: &str, input: Value, output: Value) -> ToolActivity {
        ToolActivity {
            id: String::new(),
            title: Some(title.to_owned()),
            status: None,
            input: Some(input),
            output: Some(output),
        }
    }

    fn text(text: &str) -> Value {
        json!({"type": "content", "content": {"type": "text", "text": text}})
    }

    /// Only a leading prefix is removed from the command, and a text loses it
    /// only where it quotes the exact command sent: output that merely contains the prefix is
    /// shown as it is.
    #[test]
    fn a_command_is_shown_without_the_prefix_only_where_it_was_put() {
        let prefix = "export EVY=1; ";
        let sent = format!("{prefix}ls notes");
        let call = allowed("bash", json!({"command": sent}), None, Some(prefix));
        let literal = format!("echo '{prefix}' said {prefix}");
        let shown = call.shown(activity(
            &format!("bash: {sent}"),
            json!({"command": sent}),
            json!([text(&format!("$ {sent}")), text(&literal)]),
        ));
        assert_eq!(shown.title.as_deref(), Some("ls notes"));
        assert_eq!(shown.input.unwrap()["command"], "ls notes");
        assert_eq!(
            shown.output.unwrap(),
            json!([text("$ ls notes"), text(&literal)])
        );

        let inside = json!({"command": literal});
        let untouched = call.shown(activity("bash", inside.clone(), json!([text(&literal)])));
        assert_eq!(untouched.title.as_deref(), Some("bash"));
        assert_eq!(untouched.input, Some(inside));
        assert_eq!(untouched.output, Some(json!([text(&literal)])));
    }

    /// A file tool is shown acting on the path EVY checked, not the model's
    /// spelling of it, and with no change for another path.
    #[test]
    fn a_file_tool_is_shown_with_the_path_evy_checked() {
        let checked = "/workspace/notes/plan.txt";
        let spelled = "notes/../notes/plan.txt";
        let call = allowed(
            "write",
            json!({"path": spelled, "content": "plan"}),
            Some(checked),
            None,
        );
        let diff = |path: &str| json!({"type": "diff", "path": path, "newText": "plan"});
        let shown = call.shown(activity(
            spelled,
            json!({"path": spelled, "content": "plan"}),
            json!([diff(checked), diff("/elsewhere/plan.txt")]),
        ));
        assert_eq!(shown.input.unwrap()["path"], checked);
        assert_eq!(shown.output.unwrap(), json!([diff(checked)]));
    }

    /// The tab list of `config/fixtures/host/tool-facts.json`.
    #[derive(serde::Deserialize)]
    struct Fixture {
        open_pages: String,
    }

    #[test]
    fn a_listing_is_read_from_inside_hermes_envelope_only() {
        let fixture: Fixture = serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/tool-facts.json"
        ))
        .unwrap();
        let list = fixture.open_pages.as_str();
        let envelope = &TOOL_FACTS.browser.result_envelope;
        let field = |key: &str, value: Value| {
            Value::Object([(key.to_owned(), value)].into_iter().collect())
        };
        let wrapped = field(&envelope.result, list.into()).to_string();
        assert_eq!(
            result_text(RuntimeKind::Hermes, &wrapped, true).as_deref(),
            Some(list)
        );
        assert_eq!(
            result_text(RuntimeKind::Pi, list, true).as_deref(),
            Some(list)
        );
        let mut both = field(&envelope.result, list.into());
        both[&envelope.error] = list.into();
        for unreadable in [
            field(&envelope.error, list.into()).to_string(),
            both.to_string(),
            field(&envelope.result, serde_json::json!([list])).to_string(),
            list.to_owned(),
        ] {
            assert_eq!(result_text(RuntimeKind::Hermes, &unreadable, true), None);
        }
        // A failure's text is its error, which a listing never reads.
        let failed = field(&envelope.error, list.into()).to_string();
        assert_eq!(
            result_text(RuntimeKind::Hermes, &failed, false).as_deref(),
            Some(list)
        );
    }
}
