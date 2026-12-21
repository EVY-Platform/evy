//! The private permission route: how the EVY hook inside a runtime (a Pi extension, a Hermes
//! plugin) asks the host before each tool call, and tells it what happened after.
//!
//! - **Private.** The route shares the MCP listener and is no part of MCP: it is not in the tool
//!   list, it answers none of MCP's methods and the MCP credential does not open it. The hook's
//!   token is issued for one launch of one runtime ([`super::ToolServer::issue_hook`]); the next
//!   launch, or a revocation, ends it at once. A request with an `Origin` header, a wrong token,
//!   an oversized or slow body, another protocol version, an unknown verb or an unknown field is
//!   refused with an HTTP error and reaches nothing.
//! - **Three calls** (`config/contracts/preflight.json`), each a JSON object naming the protocol
//!   version and its verb beside its own fields:
//!   1. `attach` when a session opens, with its id. EVY prompts a session only once its hook has
//!      attached on this launch.
//!   2. `check` before a tool runs, with the runtime's own tool name and the arguments as the
//!      model wrote them. The host reads what a file tool names on disk first, off the engine
//!      loop ([`crate::engine::facts::observe`]). The answer is allow (with the operation's key,
//!      the arguments to overwrite and whether to report the result text) or deny with a
//!      sentence for the model. The owner may be answering a question meanwhile, so the call
//!      stays open for up to [`ToolSettings::check_wait`](crate::config::ToolSettings).
//!   3. `report` after an allowed call, with the key and the outcome. It is answered recorded or
//!      not recorded, never with silence.
//! - **Bound to the launch.** Every call carries the launch its token proved ([`Caller`]); the
//!   engine compares it with the launch it holds when it acts on the call, so a request
//!   authenticated under an older launch reaches nothing. A `check` also captures the
//!   generation of the streaming turn when it arrives and is refused here outside a turn.
//! - **Fail closed.** The engine receives each call as an [`ExecutorRequest`] on a bounded queue
//!   and answers through its one-shot reply with a typed answer. A full queue, a stopped engine
//!   or no answer in time is a denial (`check`), a refusal (`attach`) or "not recorded"
//!   (`report`). Nothing here ever allows by default.
//! - **Withdrawal.** When the hook hangs up or the wait runs out, the reply's receiving end is
//!   dropped: the engine sees `reply.is_closed()` and withdraws the check.
//!
//! The requests and replies keep their payloads out of `Debug`: arguments and results never
//! reach a log through them.

use std::fmt;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use super::{ActiveGeneration, HookSlot, read_body};
use crate::config::ToolSettings;
use crate::contracts::PREFLIGHT;
use crate::engine::facts::{Observation, observe};
use crate::runtime::RuntimeKind;

/// The engine's end of the route: every authenticated, well-formed call, in arrival order.
pub(crate) type PermissionReceiver = mpsc::Receiver<ExecutorRequest>;

/// Whose hook made a call: the runtime and the launch its token was issued for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) struct Caller {
    pub runtime: RuntimeKind,
    pub launch: u64,
    /// The launch's open attempts when the request was authenticated, before its body was read.
    pub opens: u64,
}

/// One call from a runtime's hook. The engine owns the decision and every effect of it.
pub(crate) enum ExecutorRequest {
    Attach {
        caller: Caller,
        session_id: String,
        reply: oneshot::Sender<AttachReply>,
    },
    /// Before a tool runs. `reply.is_closed()` turns true when the hook stops waiting.
    Check {
        caller: Caller,
        /// Generation of the turn that was active when the call arrived.
        generation: u64,
        /// On the engine's clock, when the call was queued.
        deadline: Instant,
        request: CheckRequest,
        /// What the host found on disk for a file tool, read before the call was queued.
        observed: Observation,
        reply: oneshot::Sender<CheckReply>,
    },
    /// After an allowed call.
    Report {
        caller: Caller,
        request: ReportRequest,
        reply: oneshot::Sender<ReportReply>,
    },
}

crate::contracts::wire_enum! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Verb {
        Attach => "attach",
        Check => "check",
        Report => "report",
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AttachRequest {
    session_id: String,
}

/// `check`: one tool call the runtime is about to execute.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CheckRequest {
    /// The runtime's session the call belongs to.
    pub session_id: String,
    /// The id the runtime's ACP stream shows the same call under.
    pub tool_call_id: String,
    pub tool: String,
    pub arguments: Value,
}

impl fmt::Debug for CheckRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CheckRequest")
            .field("session_id", &self.session_id)
            .field("tool_call_id", &self.tool_call_id)
            .field("tool", &self.tool)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReportRequest {
    /// The key the allow carried.
    pub operation: String,
    pub outcome: Outcome,
    /// The tool's result text, cut to the length the allow asked for. Kept in memory only,
    /// never logged or recorded.
    #[serde(default)]
    pub result: Option<String>,
    /// The hook cut the result.
    #[serde(default)]
    pub truncated: bool,
}

impl fmt::Debug for ReportRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReportRequest")
            .field("operation", &self.operation)
            .field("outcome", &self.outcome)
            .field("result", &self.result.as_ref().map(String::len))
            .field("truncated", &self.truncated)
            .finish()
    }
}

crate::contracts::wire_enum! {
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Outcome {
        Completed => "completed",
        Failed => "failed",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttachReply {
    Attached,
    Refused,
}

/// The answer to `check`.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub(crate) enum CheckReply {
    /// The tool may run once, with `arguments` overwriting the keys they name.
    Allow {
        /// The operation's key, for `report`. Fresh and unpredictable for every allow.
        operation: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        arguments: Option<Map<String, Value>>,
        /// How many bytes of the tool's result text the report carries (none for 0).
        result: usize,
    },
    /// The tool must not run. `reason` is what the model is shown ([`CheckReply::denied`]).
    Deny { reason: String },
}

impl CheckReply {
    /// A denial for the reason word `reason`.
    pub(crate) fn denied(reason: &str) -> CheckReply {
        CheckReply::Deny {
            reason: denial(reason),
        }
    }
}

/// What a hook shows the model for the reason word `reason`.
pub fn denial(reason: &str) -> String {
    let denials = &PREFLIGHT.denials;
    match denials.get(reason) {
        Some(text) => text.clone(),
        None => format!("{} ({reason})", denials["default"]),
    }
}

impl fmt::Debug for CheckReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CheckReply::Allow {
                operation, result, ..
            } => f
                .debug_struct("Allow")
                .field("operation", operation)
                .field("result", result)
                .finish_non_exhaustive(),
            CheckReply::Deny { reason } => f.debug_struct("Deny").field("reason", reason).finish(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ReportReply {
    Recorded,
    NotRecorded,
}

#[derive(Clone)]
pub(crate) struct PermissionEndpoint {
    url: String,
    token: String,
}

impl PermissionEndpoint {
    pub(super) fn new(url: String, token: String) -> Self {
        Self { url, token }
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    pub(crate) fn token(&self) -> &str {
        &self.token
    }

    #[cfg(test)]
    pub(crate) fn authorization(&self) -> String {
        format!("{} {}", PREFLIGHT.authorization_scheme, self.token)
    }

    /// The endpoint in `config/fixtures/host/tools.json` (profile tests).
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self::from_fixture("current")
    }

    #[cfg(test)]
    pub(crate) fn rotated_fixture() -> Self {
        Self::from_fixture("rotated")
    }

    #[cfg(test)]
    fn from_fixture(which: &str) -> Self {
        let f: Value =
            serde_json::from_str(include_str!("../../../../config/fixtures/host/tools.json"))
                .expect("tools fixture");
        let f = &f["permissions"];
        Self {
            url: f["url"].as_str().expect("fixture url").to_owned(),
            token: f["tokens"][which]
                .as_str()
                .expect("fixture token")
                .to_owned(),
        }
    }
}

#[derive(Clone)]
pub(super) struct PermissionState {
    pub tools: ToolSettings,
    /// The launch whose hook may call. Never the MCP credentials.
    pub hooks: HookSlot,
    pub requests: mpsc::Sender<ExecutorRequest>,
    pub active_turn: ActiveGeneration,
}

pub(super) fn router(state: PermissionState) -> Router {
    Router::new()
        .route(&PREFLIGHT.route, post(permissions))
        .with_state(state)
}

enum Call {
    Attach(AttachRequest),
    Check(CheckRequest),
    Report(ReportRequest),
}

impl Call {
    /// `None` for anything but one request of this protocol version, exactly as declared.
    fn parse(body: &[u8]) -> Option<Call> {
        let mut fields: Map<String, Value> = serde_json::from_slice(body).ok()?;
        let envelope = &PREFLIGHT.envelope;
        if fields.remove(&envelope.version)? != PREFLIGHT.version {
            return None;
        }
        let verb: Verb = serde_json::from_value(fields.remove(&envelope.verb)?).ok()?;
        let request = Value::Object(fields);
        Some(match verb {
            Verb::Attach => Call::Attach(serde_json::from_value(request).ok()?),
            Verb::Check => Call::Check(serde_json::from_value(request).ok()?),
            Verb::Report => Call::Report(serde_json::from_value(request).ok()?),
        })
    }
}

async fn permissions(State(state): State<PermissionState>, request: Request) -> Response {
    let hook = match super::hook_caller(&state.hooks, request.headers()) {
        Ok(hook) => hook,
        Err(status) => return status.into_response(),
    };
    let caller = Caller {
        runtime: hook.runtime,
        launch: hook.launch,
        opens: hook.opens,
    };
    let generation = *state.active_turn.lock().expect("tool turn lock");
    let limit = state.tools.limits.max_permission_bytes;
    let body = match read_body(request, limit, state.tools.body_wait).await {
        Ok(body) => body,
        Err(status) => return status.into_response(),
    };
    let Some(call) = Call::parse(&body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    match call {
        Call::Attach(AttachRequest { session_id }) => {
            let attached = state
                .ask(state.tools.tool_wait, |reply| ExecutorRequest::Attach {
                    caller,
                    session_id,
                    reply,
                })
                .await;
            match attached {
                Ok(AttachReply::Attached) => Json(json!({})).into_response(),
                Ok(AttachReply::Refused) | Err(_) => {
                    (StatusCode::FORBIDDEN, Json(json!({}))).into_response()
                }
            }
        }
        Call::Check(request) => {
            let Some(generation) = generation else {
                return Json(CheckReply::denied(&PREFLIGHT.reasons.no_active_turn)).into_response();
            };
            let paths = hook.paths.clone();
            let (tool, arguments) = (request.tool.clone(), request.arguments.clone());
            let observed = tokio::time::timeout(
                state.tools.observe_wait,
                tokio::task::spawn_blocking(move || observe(&tool, &arguments, &paths)),
            )
            .await;
            let Ok(Ok(observed)) = observed else {
                return Json(CheckReply::denied(&PREFLIGHT.reasons.unavailable)).into_response();
            };
            let deadline = hook.clock.now() + state.tools.check_wait;
            let answer = state
                .ask(state.tools.check_wait, |reply| ExecutorRequest::Check {
                    caller,
                    generation,
                    deadline,
                    request,
                    observed,
                    reply,
                })
                .await
                .unwrap_or_else(|reason| CheckReply::denied(&reason));
            Json(answer).into_response()
        }
        Call::Report(request) => {
            let recorded = state
                .ask(state.tools.tool_wait, |reply| ExecutorRequest::Report {
                    caller,
                    request,
                    reply,
                })
                .await;
            match recorded {
                Ok(ReportReply::Recorded) => Json(json!({})).into_response(),
                Ok(ReportReply::NotRecorded) | Err(_) => {
                    (StatusCode::SERVICE_UNAVAILABLE, Json(json!({}))).into_response()
                }
            }
        }
    }
}

impl PermissionState {
    /// Hand one call to the engine and wait for its answer. `Err` is the reason word there is
    /// none: the caller turns it into a refusal, never into an answer the engine did not give.
    async fn ask<T>(
        &self,
        wait: Duration,
        call: impl FnOnce(oneshot::Sender<T>) -> ExecutorRequest,
    ) -> Result<T, String> {
        let (reply, answer) = oneshot::channel();
        if self.requests.try_send(call(reply)).is_err() {
            return Err(PREFLIGHT.reasons.unavailable.clone());
        }
        // Dropping `answer` here, or with this whole future when the hook hangs up, is what
        // closes the engine's reply handle.
        match tokio::time::timeout(wait, answer).await {
            Ok(Ok(answer)) => Ok(answer),
            _ => Err(PREFLIGHT.reasons.no_answer.clone()),
        }
    }
}

#[cfg(test)]
mod tests;
