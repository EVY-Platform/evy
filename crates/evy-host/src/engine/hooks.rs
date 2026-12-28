//! The hooks of one launch ([`Launched`]): their attaches and reports, and the tool calls the ACP
//! stream shows that no check allowed.
//!
//! Every start issues the runtime's hook a fresh token ([`Core::issue_launch`]), and a call is acted
//! on only when it carries this launch ([`Core::launched_for`]). A session is loaded in this
//! connection, and prompted, only once its hook attached for the ACP open that admitted it
//! ([`Opening`]).
//!
//! A tool call the stream shows in a live turn with no allowed check stops the runtime
//! ([`Core::stop_runtime_itself`]).

use std::collections::HashSet;
use std::sync::Arc;

use agent_client_protocol_schema::v1::ToolCallStatus;
use evy_contracts::os::Os;
use evy_contracts::record::ToolActivity;
use evy_contracts::runtime_names::{ResultEnvelope, RuntimeKind};
use evy_contracts::{Denial, Outcome, fill, wire_name};
use serde_json::Value;
use tokio::sync::oneshot;

use super::audit::Code;
use super::facts;
use super::facts::contract::{ToolRule, google_tools};
use super::launched::{Call, CallState, Detail, Launched, OpenPages, Opening, has_ended};
use super::texts::{OwnStop, TEXT};
use super::{AfterStop, Core};
use crate::channel;
use crate::config::Component;
use crate::runtime::browser::Hint;
use crate::runtime::native_tools;
use crate::tools::ingress::Stamp;
use crate::tools::permissions::{AttachReply, ReportReply, ReportRequest};

/// The status of a tool call on the ACP stream.
fn status(activity: &ToolActivity) -> Option<ToolCallStatus> {
    serde_json::from_value(Value::String(activity.status.clone()?)).ok()
}

impl Core {
    /// Fresh tokens for the launch of `kind` that starts now, which pins its session folder's
    /// workspace. Whatever an earlier launch still had in flight reaches nothing.
    pub(super) fn issue_launch(
        &mut self,
        kind: RuntimeKind,
    ) -> crate::runtime::endpoints::LaunchEndpoints {
        let adapter = self.adapter(kind);
        let cwd = std::path::PathBuf::from(adapter.describe().session_cwd);
        let limits = self.config.settings.tools().limits;
        let paths = facts::PathContext {
            runtime: kind,
            workspace: facts::pin_workspace(&cwd),
            cwd,
            home: adapter.file_home(),
            data: self.config.data_dir.clone(),
            max_bytes: u64::try_from(limits.max_observed_bytes).unwrap_or(u64::MAX),
        };
        let number = self.next_op();
        let groups = self.config.settings.native_tools(kind);
        // A system EVY does not know has no Notes app either.
        let notes = Os::current().map(native_tools::notes_tools);
        let account = (self.accounts.given.clone())
            .map(|address| facts::listed::Account::new(address, limits.max_listed));
        self.launched = Some(Launched {
            number,
            stream: adapter.stream(),
            paths: Arc::new(paths),
            enabled: (native_tools::tools(kind, groups).into_iter())
                .chain(notes.into_iter().flatten())
                .chain(account.iter().flat_map(|_| google_tools().cloned()))
                .collect(),
            sessions: Vec::new(),
            opening: None,
            calls: Vec::new(),
            limits,
            programs: Vec::new(),
            browser: None,
            lacked_server: false,
            model: None,
            account,
        });
        let endpoints = self.tool_server.issue_launch(number);
        self.tool_server.lend_account(self.accounts.given.clone());
        endpoints
    }

    /// What the launch's file tools resolve paths against.
    pub(super) fn path_context(&self) -> Option<Arc<facts::PathContext>> {
        Some(self.launched.as_ref()?.paths.clone())
    }

    /// Keeps `call` until its report, forgetting the oldest call past the limit. An allowed
    /// listing makes its session's pages unknown until its report.
    pub(super) fn remember_call(&mut self, call: Call) {
        let Some(launched) = self.launched.as_mut() else {
            return;
        };
        let lists = (call.allowed.as_ref()).is_some_and(|allowed| {
            matches!(
                allowed.rule,
                Some(ToolRule::Browser {
                    lists_pages: true,
                    ..
                })
            )
        });
        if lists && let Some(session) = launched.session_mut(&call.session) {
            session.pages = OpenPages::Awaiting {
                key: call.key.clone(),
            };
        }
        if let Some(allowed) = &call.allowed
            && let Some(detail) = &allowed.detail
        {
            launched.may_change(allowed.rule, &detail.arguments);
        }
        if launched.calls.len() >= launched.limits.max_unreported_calls {
            launched.calls.remove(0);
        }
        launched.calls.push(call);
    }

    /// The turn `generation` ended: its unreported calls keep only what their reports need.
    pub(super) fn end_calls_of(&mut self, generation: u64) {
        let calls = self
            .launched
            .iter_mut()
            .flat_map(|launched| launched.calls.iter_mut());
        for call in calls.filter(|call| call.generation == generation) {
            if let Some(allowed) = &mut call.allowed {
                allowed.detail = None;
            }
        }
    }

    /// The calls the live turn allowed in its session: tool call id, state, the command line of a
    /// command, and detail.
    pub(super) fn turn_calls(
        &mut self,
    ) -> impl Iterator<Item = (&str, &mut CallState, Option<&str>, &Detail)> {
        let live = (self.turn.as_ref())
            .and_then(|turn| Some((turn.generation, turn.streaming_session()?.to_owned())));
        (self
            .launched
            .as_mut()
            .map(|launched| launched.calls.iter_mut()))
        .into_iter()
        .flatten()
        .filter(move |call| {
            (live.as_ref()).is_some_and(|(g, s)| call.generation == *g && call.session == *s)
        })
        .filter_map(|call| {
            let allowed = call.allowed.as_mut()?;
            let detail = allowed.detail.as_ref()?;
            let command = facts::command(allowed.rule, &detail.arguments);
            let id = call.tool_call_id.as_str();
            Some((id, &mut allowed.state, command, detail))
        })
    }

    /// The launch, when it is the one the route stamped the request with.
    pub(super) fn launched_for(&mut self, stamp: Stamp) -> Option<&mut Launched> {
        (self.launched.as_mut()).filter(|launched| launched.number == stamp.launch)
    }

    /// An id a runtime chose, short enough for a log line.
    pub(super) fn clip_id(&self, id: &str) -> String {
        crate::text::clip(id, self.config.settings.engine().acp.limits.clip_bytes)
    }

    /// An attach that does not count ([`Launched::attach`]) is refused.
    pub(super) fn on_attach(
        &mut self,
        stamp: Stamp,
        session_id: &str,
        reply: oneshot::Sender<AttachReply>,
    ) {
        if self.attaches_trial(stamp, session_id) {
            channel::answer(reply, AttachReply::Attached);
            return;
        }
        let refused = match self.launched_for(stamp) {
            None => Some("other_launch"),
            Some(launched) => (!launched.attach(session_id, stamp.open)).then_some("no_open"),
        };
        if let Some(why) = refused {
            self.log.warn(
                Component::Engine,
                format!(
                    "attach of session {:?} refused: {why}",
                    self.clip_id(session_id)
                ),
            );
            channel::answer(reply, AttachReply::Refused);
            return;
        }
        channel::answer(reply, AttachReply::Attached);
        self.on_session_attached(session_id);
        self.admit_check_session(session_id);
    }

    /// The engine starts the ACP open `op` (`reloading` a session no longer loaded): attaches
    /// the route stamps from now on count for it.
    pub(super) fn begin_open(&mut self, op: u64, reloading: Option<&str>) {
        let Some(launched) = self.launched.as_mut() else {
            return;
        };
        self.tool_server.publish(|stamp| stamp.open = op);
        launched.opening = Some(Opening {
            attempt: op,
            attached: HashSet::new(),
        });
        launched
            .sessions
            .retain(|s| Some(s.id.as_str()) != reloading);
    }

    /// The launch's connection is gone: nothing of it reaches EVY any more.
    pub(super) fn revoke_launch(&mut self) {
        if let Some(launched) = self.launched.take() {
            self.tool_server.revoke_launch(launched.number);
        }
    }

    /// A report counts once, and only from the launch that was given the key; it may come after the
    /// turn ended. Its outcome is recorded before anything is learned from it: the grants the owner
    /// asked to remember, the session's open pages, and whether the browser server could not reach
    /// the browser.
    pub(super) fn on_report(
        &mut self,
        stamp: Stamp,
        request: &ReportRequest,
        reply: oneshot::Sender<ReportReply>,
    ) {
        let found = self.launched_for(stamp).and_then(|launched| {
            let at = (launched.calls.iter()).position(|c| c.key == request.operation)?;
            Some((launched.stream, launched.calls.remove(at)))
        });
        let Some((stream, call)) = found else {
            channel::answer(reply, ReportReply::NotRecorded);
            return;
        };
        let Some(allowed) = call.allowed else {
            channel::answer(reply, ReportReply::Recorded);
            return;
        };
        let completed = request.outcome == Outcome::Completed;
        if !self.record_outcome(&allowed.recorded, request.outcome) {
            channel::answer(reply, ReportReply::NotRecorded);
            return;
        }
        self.save_staged(&allowed.staged);
        if completed
            && let (Some(launched), Some(detail)) = (self.launched.as_mut(), &allowed.detail)
        {
            let whole = request.result.as_deref().filter(|_| !request.truncated);
            launched.learn(allowed.rule, &detail.arguments, whole);
        }
        if let Some(ToolRule::Browser { lists_pages, .. }) = allowed.rule {
            let max = self.config.settings.tools().limits.max_result_bytes;
            let result = request.result.as_deref().filter(|r| r.len() <= max);
            if *lists_pages && let Some(launched) = self.launched.as_mut() {
                let whole = result.filter(|_| completed && !request.truncated);
                launched.receive_listing(&call.session, &call.key, whole);
            }
            if !completed {
                let text = match result {
                    Some(result) if request.truncated => Some(result.to_owned()),
                    Some(result) => failure_text(stream.result_envelope.as_ref(), result),
                    None => None,
                };
                self.show_browser_step(call.generation, text.as_deref());
            }
        }
        channel::answer(reply, ReportReply::Recorded);
    }

    /// Shows the owner what the browser needs of them, once in the turn `generation`, when a failed
    /// browser step's result `text` says the server could not attach. Each step is an entry of the
    /// turn's tool activity of its own, so it is saved with the turn. Nobody is at the browser of a
    /// scheduled turn to answer its prompt, so that ends.
    fn show_browser_step(&mut self, generation: u64, text: Option<&str>) {
        let server =
            (self.launched.as_ref()).and_then(|launched| launched.browser.as_ref()?.server());
        let hint = (server.zip(text)).and_then(|(server, text)| server.needed_for(text));
        let (Some(hint), Some(turn)) = (hint, self.turn.as_ref()) else {
            return;
        };
        let (id, step) = match hint {
            Hint::First(step) => (FIRST_STEP_ACTIVITY, step),
            Hint::Blocked(step) => (BLOCKED_ACTIVITY, step),
            Hint::Waiting(step) => (WAITING_ACTIVITY, step),
        };
        let shown = (turn.tool_activity.iter()).any(|shown| shown.id == id);
        if turn.generation != generation || shown {
            return;
        }
        let ends = matches!(hint, Hint::Waiting(_)) && turn.scheduled.is_some();
        self.show_failed(id.to_owned(), Some(step.to_owned()));
        if ends {
            self.stop_turn(step, Denial::Cancelled, Code::Cancelled);
        }
    }

    /// A tool call on the stream of the live turn, cancelling or not: started (`started`) or
    /// updated. The owner is shown what [`Self::shown_activity`] makes of it.
    pub(super) fn on_tool_activity(&mut self, activity: ToolActivity, started: bool) {
        let end = status(&activity);
        if has_ended(end) {
            for (_, state, ..) in self.turn_calls().filter(|(id, ..)| *id == activity.id) {
                *state = CallState::Ended;
            }
        }
        let ran = self.launched.as_ref().map(|launched| launched.stream.ran);
        if let (Some(turn), Some(ran)) = (self.turn.as_mut(), ran)
            && turn.calls.saw(ran, &activity.id, started, end)
        {
            self.stop_unchecked(&activity.id);
        }
        let shown = self.shown_activity(activity);
        self.show_tool_activity(shown);
    }

    /// The agent ends with its steps under way, so nothing more is heard of them: each is shown as failed.
    pub(super) fn end_open_steps(&mut self) {
        let shown = self.turn.iter().flat_map(|turn| &turn.tool_activity);
        let open = shown.filter(|activity| !has_ended(status(activity)));
        let ids: Vec<String> = open.map(|activity| activity.id.clone()).collect();
        for id in ids {
            self.show_failed(id, None);
        }
    }

    /// Shows the activity `id` as failed, under `title` when it has none yet.
    fn show_failed(&mut self, id: String, title: Option<String>) {
        self.show_tool_activity(ToolActivity {
            id,
            title,
            status: Some(wire_name(&ToolCallStatus::Failed)),
            input: None,
            output: None,
        });
    }

    fn shown_activity(&self, activity: ToolActivity) -> ToolActivity {
        let limits = self.config.settings.engine().acp.limits;
        let clip = |text: String| crate::text::clip(&text, limits.clip_bytes);
        ToolActivity {
            id: activity.id,
            title: activity.title.map(clip),
            status: activity.status.map(clip),
            input: crate::acp::tool_payload(activity.input, limits.tool_payload_bytes),
            output: crate::acp::tool_payload(activity.output, limits.tool_payload_bytes),
        }
    }

    /// A turn that ends normally with a call still open that was never checked, on a stream
    /// that hides the end of a call with an empty id. Not one being cancelled: the runtime
    /// withdraws its checks, so one may never have arrived.
    pub(super) fn unchecked_at_end(&mut self) -> bool {
        let hides =
            (self.launched.as_ref()).is_some_and(|launched| launched.stream.hides_empty_id_ends);
        let turn = (self.turn.as_ref()).filter(|turn| hides && !turn.cancelling);
        let Some(id) = turn.and_then(|turn| turn.calls.open_unchecked().map(str::to_owned)) else {
            return false;
        };
        self.stop_unchecked(&id);
        true
    }

    /// What each runtime's stream shows of a call is in [`StreamFacts`](evy_contracts::runtime_names::StreamFacts).
    fn stop_unchecked(&mut self, id: &str) {
        let what = format!(
            "{} ran tool call {:?}, which EVY did not check",
            self.kind,
            self.clip_id(id)
        );
        self.stop_runtime_itself(&what, &TEXT.own_stops.unchecked);
    }

    /// Stop the runtime for a reason of EVY's own, `what` happened: revoke the hook's token,
    /// cancel and end the turn with `why`'s text for it, then stop the connection and the
    /// adapter. Once that ended the runtime stays failed with `why`'s text for it until the owner
    /// restarts it.
    pub(super) fn stop_runtime_itself(&mut self, what: &str, why: &OwnStop) {
        let kind = self.kind;
        (self.log).warn(Component::Engine, format!("{what}; stopping {kind}"));
        let error = fill(&why.turn, &[("runtime", kind.display_name())]);
        self.revoke_launch();
        // A paused turn has no agent of its own to stop, and waits for the next one.
        if let Some(turn) = self.turn.as_mut().filter(|turn| !turn.paused()) {
            turn.approvals.interrupted = true;
            turn.approvals.end_error = Some(error.clone());
            self.cancel_turn();
            self.fail_turn(error);
        }
        let conn = self.take_conn();
        let why = why.runtime.clone();
        self.stop(conn, kind, AfterStop::Fail { why });
    }

    /// The text of a stop EVY made itself for `why`, with how it went (`stop`).
    pub(super) fn stopped_text(&self, why: &str, stop: &str) -> String {
        fill(
            why,
            &[("runtime", self.kind.display_name()), ("stop", stop)],
        )
    }
}

/// The ids of the tool activity entries that show the owner what the browser needs of them. No
/// runtime's tool call id has this form.
const FIRST_STEP_ACTIVITY: &str = "evy:browser-first-step";
const BLOCKED_ACTIVITY: &str = "evy:browser-blocked";
const WAITING_ACTIVITY: &str = "evy:browser-waiting";

/// The text of a failed browser step's result: as it is without an envelope, else the error
/// from inside the envelope, or its result when there is none.
fn failure_text(envelope: Option<&ResultEnvelope>, result: &str) -> Option<String> {
    let Some(envelope) = envelope else {
        return Some(result.to_owned());
    };
    let parsed: serde_json::Map<String, Value> = serde_json::from_str(result).ok()?;
    let value = (parsed.get(&envelope.error)).or_else(|| parsed.get(&envelope.result))?;
    Some(
        value
            .as_str()
            .map_or_else(|| value.to_string(), str::to_owned),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failures_text_is_read_from_inside_an_envelope() {
        let text = "Error: no page";
        let hermes = evy_contracts::runtime_names::RUNTIMES.streams[&RuntimeKind::Hermes]
            .result_envelope
            .as_ref();
        let envelope = hermes.expect("Hermes wraps a result");
        for key in [&envelope.error, &envelope.result] {
            let failed = serde_json::json!({ key: text }).to_string();
            assert_eq!(failure_text(hermes, &failed).as_deref(), Some(text));
        }
        assert_eq!(failure_text(hermes, text), None);
        assert_eq!(failure_text(None, text).as_deref(), Some(text));
    }
}
