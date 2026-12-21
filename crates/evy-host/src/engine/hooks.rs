//! The hooks of one launch: which sessions attached, which allowed calls await their report,
//! and the tool calls the ACP stream shows that no check allowed.
//!
//! - **Launch.** Every start issues the runtime's hook a fresh token ([`Core::issue_hook`]).
//!   A call is acted on only when it carries this launch ([`Core::hook_is`]); the token of an
//!   earlier launch stopped opening the route when this one was issued (audit 1, review 7).
//! - **Attach.** A session is prompted only after its hook attached on this launch. Attaches
//!   arrive before the runtime answers `session/new` or `session/load`; a session about to be
//!   loaded attaches again, so its earlier attach is forgotten first.
//! - **Report.** A report counts only from the launch that was given the key, once. Its outcome
//!   is recorded before anything is learned from it: the grants the owner asked to remember,
//!   the open pages, whether the browser server could not reach the browser (the owner is then
//!   shown the one step that fixes it, once in a turn), and the evidence of a write, which EVY
//!   hashes itself off the loop. The
//!   report of a write is answered once the hash is known, so the runtime cannot end the turn
//!   before EVY saw what was written.
//! - **Unchecked calls.** A tool call the stream shows in a live turn with no allowed check
//!   stops the runtime: Hermes starts only calls its hook let through, and Pi reports every
//!   call completed. Pi hides the end of a call with an empty id, so one still open when the
//!   turn ends that was never checked counts too. EVY revokes the token, cancels the turn,
//!   stops the connection and the adapter, and tells the owner how the stop went (audit 2,
//!   reviews 5 and 8).

use std::collections::{HashMap, HashSet};

use agent_client_protocol_schema::v1::ToolCallStatus;
use tokio::sync::oneshot;

use super::approval::turn_errors;
use super::facts::{self, TOOL_FACTS, ToolRule};
use super::grants::NewGrant;
use super::operations::Outcome as Observed;
use super::policy::Operation;
use super::turn::{TurnEnd, TurnPhase};
use super::{Core, Runtime, TaskMsg};
use crate::acp::Stopped;
use crate::api::ToolActivity;
use crate::config::Component;
use crate::contracts::wire_name;
use crate::runtime::browser::FirstStep;
use crate::runtime::policy::CommandEnvironment;
use crate::runtime::{LeftRunning, RuntimeKind};
use crate::tools::permissions::{AttachReply, Caller, Outcome, ReportReply, ReportRequest};

/// The hook of the launch that is running or starting.
pub(super) struct HookState {
    pub launch: u64,
    pub runtime: RuntimeKind,
    /// What the hook attached on this launch: sessions admitted, and early attaches for the
    /// open in flight. Bounded by `tools.max_attached_sessions`.
    pub attached: HashMap<String, Attach>,
    /// The open in flight: the attempt number the route's requests are compared with.
    pub opening: Option<u64>,
    /// The attempt each session was last forgotten at: an attach captured before it is stale.
    pub forgotten: HashMap<String, u64>,
    /// How many attaches were recorded: their age.
    pub attaches: u64,
    /// Allowed calls whose report has not arrived, by key. Bounded by
    /// `tools.max_unreported_calls`.
    pub dispatched: HashMap<String, Dispatched>,
    /// Keys of EVY's own tools' calls, which have no record.
    pub own: HashSet<String>,
    /// What a command of this launch runs with, once the runtime started.
    pub commands: Option<CommandEnvironment>,
    /// What the owner does once so this launch's browser server can attach.
    pub first_step: Option<FirstStep>,
    /// Reports of writes whose file EVY is hashing, by key: answered when the hash is known or
    /// `tools.observe_wait` ran out.
    pub hashing: HashMap<String, Hashing>,
    /// How many calls this launch allowed: each allowed call's order.
    pub dispatches: u64,
}

/// The report of a write whose file EVY is hashing, and the turn that allowed it.
pub(super) struct Hashing {
    generation: u64,
    reply: oneshot::Sender<ReportReply>,
}

/// A reported whole-file write whose content EVY checked: who allowed it, and its order.
#[derive(Debug)]
pub(super) struct WriteReport {
    pub generation: u64,
    pub connection: u64,
    pub session: String,
    pub operation: String,
    /// The key the report came under.
    pub key: String,
    pub order: u64,
}

/// One attach of a session.
pub(super) struct Attach {
    /// The session was opened on this launch and the attach counted for it.
    admitted: bool,
    age: u64,
}

/// The pages one session's browser has open, and the order of the allowed call they were
/// last learned from (or of the last call allowed before the session was loaded again).
#[derive(Default)]
pub(super) struct SessionPages {
    since: u64,
    pages: facts::Pages,
}

/// An allowed call, as its report needs it.
pub(super) struct Dispatched {
    pub operation: String,
    pub generation: u64,
    pub connection: u64,
    pub session: String,
    pub runtime: RuntimeKind,
    /// Allowed after every call of this launch with a lower order.
    pub order: u64,
    pub tool: String,
    /// The arguments of a browser step, which its report may teach the open pages from.
    pub parameters: Option<serde_json::Value>,
    /// Recorded in the store (not memory only).
    pub recorded: bool,
    /// Saved when the report proves the hook received the allow.
    pub staged: Vec<NewGrant>,
    /// For the write the turn must verify: the checked target and the hash of the content.
    pub write: Option<(facts::Target, String)>,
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

fn write_report(call: &Dispatched, key: &str) -> WriteReport {
    WriteReport {
        generation: call.generation,
        connection: call.connection,
        session: call.session.clone(),
        operation: call.operation.clone(),
        key: key.to_owned(),
        order: call.order,
    }
}

/// The checked target and the hash of the whole content of `op`, a write of `tool`.
pub(super) fn written(
    op: &Operation,
    tool: &str,
    target: Option<&facts::Target>,
) -> Option<(facts::Target, String)> {
    let Some(ToolRule::File {
        content: Some(content),
        ..
    }) = TOOL_FACTS.rule(op.runtime(), tool)
    else {
        return None;
    };
    let text = op.parameters().get(content)?.as_str()?;
    Some((
        target?.clone(),
        crate::runtime::install::sha256_hex(text.as_bytes()),
    ))
}

/// The terminal statuses of a tool call on the ACP stream.
fn status(activity: &ToolActivity) -> Option<ToolCallStatus> {
    serde_json::from_value(serde_json::Value::String(activity.status.clone()?)).ok()
}

impl Core {
    /// A fresh token for `kind`'s hook on the launch that starts now. Whatever an earlier
    /// launch's hook still had in flight reaches nothing.
    pub(super) fn issue_hook(
        &mut self,
        kind: RuntimeKind,
    ) -> crate::tools::permissions::PermissionEndpoint {
        let paths = self.path_context(kind);
        let (launch, endpoint) = self.tool_server.issue_hook(paths, self.clock.clone());
        self.hook = Some(HookState {
            launch,
            runtime: kind,
            attached: HashMap::new(),
            opening: None,
            forgotten: HashMap::new(),
            attaches: 0,
            dispatched: HashMap::new(),
            own: HashSet::new(),
            commands: None,
            first_step: None,
            hashing: HashMap::new(),
            dispatches: 0,
        });
        endpoint
    }

    /// Waits for the report of the call allowed under `key`, forgetting the oldest one past the
    /// limit.
    pub(super) fn await_report(&mut self, key: String, call: Dispatched) {
        let max = self.config.settings.tools().limits.max_unreported_calls;
        let Some(hook) = self.hook.as_mut() else {
            return;
        };
        if hook.dispatched.len() >= max
            && let Some(oldest) = (hook.dispatched.iter())
                .min_by_key(|(_, call)| call.order)
                .map(|(key, _)| key.clone())
        {
            hook.dispatched.remove(&oldest);
        }
        hook.dispatched.insert(key, call);
    }

    pub(super) fn hook_is(&self, caller: Caller) -> bool {
        (self.hook.as_ref())
            .is_some_and(|hook| hook.launch == caller.launch && hook.runtime == caller.runtime)
    }

    /// An attach counts for an admitted session, or as early evidence for the open in flight
    /// when it was authenticated after that open started and after the session was last
    /// forgotten. Anything else is refused and kept nowhere.
    pub(super) fn on_attach(
        &mut self,
        caller: Caller,
        session_id: &str,
        reply: oneshot::Sender<AttachReply>,
    ) {
        let max = self.config.settings.tools().limits.max_attached_sessions;
        let current = self.hook_is(caller);
        let live = self.turn_session().map(str::to_owned);
        let Some(hook) = self.hook.as_mut().filter(|_| current) else {
            let _ = reply.send(AttachReply::Refused);
            return;
        };
        let stale = hook
            .forgotten
            .get(session_id)
            .is_some_and(|at| caller.opens < *at);
        let admitted = hook.attached.get(session_id).is_some_and(|a| a.admitted);
        let opening = hook.opening.filter(|attempt| caller.opens >= *attempt);
        if stale || (!admitted && opening.is_none()) {
            let _ = reply.send(AttachReply::Refused);
            return;
        }
        if !admitted {
            let mut evicted = None;
            if !hook.attached.contains_key(session_id) && hook.attached.len() >= max {
                // The oldest early attach goes first, then the oldest admitted session other
                // than the live turn's, which is then loaded again when it is next used.
                let oldest = (hook.attached.iter())
                    .filter(|(id, _)| Some(id.as_str()) != live.as_deref())
                    .min_by_key(|(_, attach)| (attach.admitted, attach.age))
                    .map(|(id, _)| id.clone());
                let Some(oldest) = oldest else {
                    let _ = reply.send(AttachReply::Refused);
                    return;
                };
                hook.attached.remove(&oldest);
                evicted = Some(oldest);
            }
            hook.attaches += 1;
            let age = hook.attaches;
            hook.attached.insert(
                session_id.to_owned(),
                Attach {
                    admitted: false,
                    age,
                },
            );
            if let Some(evicted) = evicted
                && let Runtime::Running(running) = &mut self.runtime
            {
                running.loaded.remove(&evicted);
            }
        }
        let _ = reply.send(AttachReply::Attached);
        self.on_session_attached(session_id);
    }

    /// The session the live turn opened or prompted.
    fn turn_session(&self) -> Option<&str> {
        match &self.turn.as_ref()?.phase {
            TurnPhase::Attaching { session_id, .. } | TurnPhase::Streaming { session_id, .. } => {
                Some(session_id)
            }
            TurnPhase::Session { .. } => None,
        }
    }

    /// The engine starts opening a session (`forgetting` one it loads again): attaches the
    /// route authenticates from now on count for it.
    pub(super) fn start_open(&mut self, forgetting: Option<&str>) {
        let Some(launch) = self.hook.as_ref().map(|hook| hook.launch) else {
            return;
        };
        let attempt = self.tool_server.open_attempt(launch);
        if let Some(hook) = self.hook.as_mut() {
            hook.opening = Some(attempt);
            if let Some(session) = forgetting {
                hook.attached.remove(session);
                hook.forgotten.insert(session.to_owned(), attempt);
            }
        }
        if let Some(session) = forgetting {
            self.forget_pages(session);
        }
    }

    /// Whether an attach counted for the open in flight.
    pub(super) fn open_attached(&self) -> bool {
        (self.hook.as_ref()).is_some_and(|hook| hook.attached.values().any(|a| !a.admitted))
    }

    /// The open ended: `session` (if it succeeded) is admitted once its attach counted, the
    /// session it replaced is forgotten, and every other early attach is dropped.
    pub(super) fn end_open(&mut self, session: Option<&str>, replaced: Option<&str>) {
        let Some(hook) = self.hook.as_mut() else {
            return;
        };
        if session.is_none() {
            hook.opening = None;
        }
        hook.attached
            .retain(|id, attach| attach.admitted || Some(id.as_str()) == session);
        if let Some(replaced) = replaced {
            hook.attached.remove(replaced);
        }
    }

    /// Admits `session` when an attach for the open in flight counted: the open is over.
    pub(super) fn admit(&mut self, session: &str) -> bool {
        let Some(hook) = self.hook.as_mut() else {
            return false;
        };
        let Some(attach) = hook.attached.get_mut(session) else {
            return false;
        };
        attach.admitted = true;
        hook.opening = None;
        true
    }

    /// The launch's connection is gone: its hook reaches nothing any more.
    pub(super) fn forget_hook(&mut self) {
        if let Some(hook) = self.hook.take() {
            self.tool_server.revoke_hook(hook.launch);
        }
    }

    /// A session loaded again has no browser pages known until a call allowed after the load
    /// lists them.
    fn forget_pages(&mut self, session_id: &str) {
        let since = self.hook.as_ref().map_or(0, |hook| hook.dispatches);
        if let Runtime::Running(running) = &mut self.runtime {
            running.pages.insert(
                session_id.to_owned(),
                SessionPages {
                    since,
                    pages: facts::Pages::default(),
                },
            );
        }
    }

    pub(super) fn on_report(
        &mut self,
        caller: Caller,
        request: &ReportRequest,
        reply: oneshot::Sender<ReportReply>,
    ) {
        let current = self.hook_is(caller);
        let Some(hook) = self.hook.as_mut().filter(|_| current) else {
            let _ = reply.send(ReportReply::NotRecorded);
            return;
        };
        if hook.own.remove(&request.operation) {
            let _ = reply.send(ReportReply::Recorded);
            return;
        }
        let Some(call) = hook.dispatched.remove(&request.operation) else {
            let _ = reply.send(ReportReply::NotRecorded);
            return;
        };
        let completed = request.outcome == Outcome::Completed;
        if call.recorded {
            let outcome = if completed {
                Observed::Completed { provider_ref: None }
            } else {
                // A failure the hook reports may still have had an effect.
                Observed::Failed { no_effect: false }
            };
            let recorded = match self.permissions.as_ref() {
                Some(store) => store
                    .record_outcome(&call.operation, &outcome, self.clock.now_ms())
                    .map_err(|e| e.to_string()),
                None => Err("the permission store is unavailable".to_owned()),
            };
            if let Err(e) = recorded {
                self.log.warn(
                    Component::Engine,
                    format!("outcome of operation {} not recorded: {e}", call.operation),
                );
                let _ = reply.send(ReportReply::NotRecorded);
                return;
            }
        }
        if let Some(turn) = self.turn.as_mut()
            && turn.generation == call.generation
        {
            turn.approvals.reported(&call.operation);
        }
        self.save_staged(&call.staged);
        self.learn_pages(&call, completed, request.result.as_deref());
        if !completed {
            self.show_first_step(&call, request.result.as_deref());
        }
        match call.write.clone() {
            Some(write) if completed => {
                if let Some(hook) = self.hook.as_mut() {
                    let generation = call.generation;
                    hook.hashing
                        .insert(request.operation.clone(), Hashing { generation, reply });
                }
                self.hash_write(&call, &request.operation, write);
            }
            Some(_) => {
                let _ = reply.send(ReportReply::Recorded);
                // A failed write of the target may still have changed it.
                self.settle_write(&write_report(&call, &request.operation), false);
            }
            None => {
                let _ = reply.send(ReportReply::Recorded);
            }
        }
    }

    /// Shows the owner the browser's first-time step, once in the turn that allowed `call`, when
    /// the failed browser step's result says the server could not reach the browser. The step
    /// is an entry of the turn's tool activity of its own, so it is saved with the turn.
    fn show_first_step(&mut self, call: &Dispatched, result: Option<&str>) {
        let max = self.config.settings.tools().limits.max_result_bytes;
        let Some(step) = self.hook.as_ref().and_then(|hook| hook.first_step.clone()) else {
            return;
        };
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.generation != call.generation || turn.first_step_shown {
            return;
        }
        let reply = result
            .filter(|r| r.len() <= max)
            .and_then(|result| reply_text(call.runtime, result));
        if !reply.is_some_and(|reply| step.needed_for(&reply)) {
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

    /// Whether a report of `generation`'s turn waits for the hash of its write.
    pub(super) fn evidence_pending(&self, generation: u64) -> bool {
        (self.hook.as_ref())
            .is_some_and(|hook| hook.hashing.values().any(|h| h.generation == generation))
    }

    /// What a browser step teaches about the open pages of its session, when it was allowed
    /// after whatever they were last learned from and after the session was last loaded. A
    /// listing that is too long, not decodable or not a whole list leaves no pages known (audit
    /// 9, review 11).
    fn learn_pages(&mut self, call: &Dispatched, completed: bool, result: Option<&str>) {
        let max = self.config.settings.tools().limits.max_result_bytes;
        let Runtime::Running(running) = &mut self.runtime else {
            return;
        };
        if running.conn.id() != call.connection {
            return;
        }
        let known = running.pages.entry(call.session.clone()).or_default();
        if call.order <= known.since {
            return;
        }
        known.since = call.order;
        let text = completed
            .then(|| result.filter(|r| r.len() <= max))
            .flatten()
            .and_then(|result| result_text(call.runtime, result));
        let Some(parameters) = &call.parameters else {
            return;
        };
        known.pages.learn(
            call.runtime,
            &call.tool,
            parameters,
            completed,
            text.as_deref(),
        );
    }

    pub(super) fn session_pages(&self, session: &str) -> Option<&facts::Pages> {
        Some(&self.running()?.pages.get(session)?.pages)
    }

    /// EVY hashes the written file itself, off the loop, within `tools.observe_wait`: a file it
    /// cannot read in that time is not verified.
    fn hash_write(&mut self, call: &Dispatched, key: &str, (target, sha): (facts::Target, String)) {
        let paths = self.path_context(call.runtime);
        let wait = self.config.settings.tools().observe_wait;
        let gate = self.hooks.write_hash_gate.clone();
        let report = write_report(call, key);
        let failed = write_report(call, key);
        self.spawn_task(
            async move {
                let hash = tokio::task::spawn_blocking(move || {
                    if let Some(gate) = gate {
                        gate.pass();
                    }
                    facts::written_digest(&target, &paths)
                });
                let found = tokio::time::timeout(wait, hash).await;
                TaskMsg::WriteHashed {
                    report,
                    verified: matches!(found, Ok(Ok(Some(found))) if found == sha),
                }
            },
            move |_| TaskMsg::WriteHashed {
                report: failed,
                verified: false,
            },
        );
    }

    /// The hash of a reported write is known, or ran out of time: its report is answered (its
    /// outcome is recorded either way), and its turn learns whether the file holds the content.
    pub(super) fn on_write_hashed(&mut self, report: &WriteReport, verified: bool) {
        if let Some(hashing) =
            (self.hook.as_mut()).and_then(|hook| hook.hashing.remove(&report.key))
        {
            let _ = hashing.reply.send(ReportReply::Recorded);
        }
        self.settle_write(report, verified);
        self.settle_turn(report.generation);
    }

    /// The latest whole-file write of the requested file decides whether the turn wrote it.
    /// Only the live turn that allowed the write, on the same connection and session, uses it.
    fn settle_write(&mut self, report: &WriteReport, verified: bool) {
        let live_connection = self.running().map(|r| r.conn.id());
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let streaming = matches!(&turn.phase,
            TurnPhase::Streaming { session_id, .. } if *session_id == report.session);
        if turn.generation != report.generation
            || turn.cancelling
            || !streaming
            || live_connection != Some(report.connection)
            || !turn.approvals.was_reported(&report.operation)
        {
            return;
        }
        if let Some(write) = &mut turn.write_verification
            && report.order > write.latest
        {
            write.latest = report.order;
            write.completed = verified;
        }
    }

    /// A tool call on the stream of the live turn, cancelling or not: started (`started`) or
    /// updated.
    pub(super) fn watch_tool_call(&mut self, activity: &ToolActivity, started: bool) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let end = status(activity);
        if matches!(
            end,
            Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
        ) {
            turn.approvals.ended(&activity.id);
        }
        if turn.calls.saw(turn.runtime, &activity.id, started, end) {
            self.stop_unchecked(&activity.id);
        }
    }

    /// A Pi turn that ends normally with a call still open that was never checked.
    pub(super) fn unchecked_at_end(&mut self) -> bool {
        let Some(turn) = self.turn.as_ref() else {
            return false;
        };
        if turn.runtime != RuntimeKind::Pi {
            return false;
        }
        let Some(id) = turn.calls.open_unchecked().map(str::to_owned) else {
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
        let error = turn_errors()
            .unchecked_call
            .replace("{runtime}", kind.display_name());
        let stops = &super::approval::runtime_stops();
        self.stop_runtime_itself(&error, &stops.unchecked);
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
        let stops = super::approval::runtime_stops();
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

/// The text of a failed tool's result: Pi's as it is, Hermes' from inside its envelope (the
/// error, or the result when there is none). Anything else has no text to read.
fn reply_text(runtime: RuntimeKind, result: &str) -> Option<String> {
    match runtime {
        RuntimeKind::Pi => Some(result.to_owned()),
        RuntimeKind::Hermes => {
            let envelope = &TOOL_FACTS.browser.result_envelope;
            let parsed: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(result).ok()?;
            let value = parsed
                .get(&envelope.error)
                .or_else(|| parsed.get(&envelope.result))?;
            Some(match value {
                serde_json::Value::String(text) => text.clone(),
                other => other.to_string(),
            })
        }
    }
}

/// The text of a listing tool's result: Pi's as it is, Hermes' from inside its envelope. An
/// error, or anything else, has no listing to read.
pub(crate) fn result_text(runtime: RuntimeKind, result: &str) -> Option<String> {
    match runtime {
        RuntimeKind::Pi => Some(result.to_owned()),
        RuntimeKind::Hermes => {
            let envelope = &TOOL_FACTS.browser.result_envelope;
            let parsed: serde_json::Map<String, serde_json::Value> =
                serde_json::from_str(result).ok()?;
            if parsed.contains_key(&envelope.error) || parsed.len() != 1 {
                return None;
            }
            Some(parsed.get(&envelope.result)?.as_str()?.to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let field = |key: &str, value: serde_json::Value| {
            serde_json::Value::Object([(key.to_owned(), value)].into_iter().collect())
        };
        let wrapped = field(&envelope.result, list.into()).to_string();
        assert_eq!(
            result_text(RuntimeKind::Hermes, &wrapped).as_deref(),
            Some(list)
        );
        assert_eq!(result_text(RuntimeKind::Pi, list).as_deref(), Some(list));
        let mut both = field(&envelope.result, list.into());
        both[&envelope.error] = list.into();
        for unreadable in [
            field(&envelope.error, list.into()).to_string(),
            both.to_string(),
            field(&envelope.result, serde_json::json!([list])).to_string(),
            list.to_owned(),
        ] {
            assert_eq!(result_text(RuntimeKind::Hermes, &unreadable), None);
        }
    }
}
