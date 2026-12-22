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
//!      model wrote them. The answer is allow (with the operation's key, the arguments to
//!      overwrite and how much of the result text to report) or deny with a sentence for the
//!      model. The owner may be answering a question meanwhile, so the call stays open for up to
//!      [`ToolSettings::check_wait`](crate::config::ToolSettings).
//!   3. `report` after an allowed call, with the key and the outcome. It is answered recorded or
//!      not recorded, never with silence.
//! - **Stamped.** The route only authenticates, parses and queues. Every call carries the
//!   [`Stamp`] the engine had published when its token was checked: the launch, the streaming
//!   turn and the latest session open. The engine compares it with what it holds when it acts,
//!   so a request authenticated under an older launch, outside the turn or before an open
//!   reaches nothing.
//! - **Fail closed.** The engine receives each call as a [`HookRequest`] on a bounded queue
//!   (a full one holds the call until there is room) and answers through its one-shot reply
//!   with a typed answer. A stopped engine or no answer in time is a denial (`check`), a
//!   refusal (`attach`) or "not recorded" (`report`). Nothing here ever allows by default.
//! - **Withdrawal.** When the hook hangs up or the wait runs out, the reply's receiving end is
//!   dropped: the engine sees `reply.is_closed()` and withdraws the check.
//!
//! A refused call is logged with its status and a reason word (`PermissionState::refuse`), each
//! reason once per launch, so a hook that keeps asking does not fill the log.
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

use super::{IngressSlot, read_body};
use crate::api::LogSink;
use crate::config::{Component, ToolSettings};
use crate::contracts::PREFLIGHT;

/// The engine's end of the route: every authenticated, well-formed call, in arrival order.
pub(crate) type PermissionReceiver = mpsc::Receiver<HookRequest>;

/// What the engine had published when a request's token was checked, before its body was read.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stamp {
    /// The launch the token was issued for.
    pub launch: u64,
    /// The generation of the turn whose prompt was streaming.
    pub turn: Option<u64>,
    /// The latest session open the engine started.
    pub open: u64,
}

/// One call from a runtime's hook. The engine owns the decision and every effect of it.
pub(crate) enum HookRequest {
    Attach {
        stamp: Stamp,
        session_id: String,
        reply: oneshot::Sender<AttachReply>,
    },
    /// Before a tool runs. `reply.is_closed()` turns true when the hook stops waiting.
    Check {
        stamp: Stamp,
        request: CheckRequest,
        reply: oneshot::Sender<CheckReply>,
    },
    /// After an allowed call.
    Report {
        stamp: Stamp,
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
    /// A denial for `why`.
    pub(crate) fn denied(why: impl Into<Why>) -> CheckReply {
        CheckReply::Deny {
            reason: denial(&why.into().word()),
        }
    }
}

crate::contracts::wire_enum! {
    /// A reason of EVY's own to deny a check. `preflight.json`'s `denials` holds the text a hook
    /// shows the model for each of these words, and for nothing else but its default.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Denial {
        Declined => "declined",
        Expired => "expired",
        Cancelled => "cancelled",
        TooManyQuestions => "too_many_questions",
        /// No turn is streaming, so the call belongs to nothing the owner asked for.
        NoActiveTurn => "no_active_turn",
        /// The engine cannot take the call, or could not look at its file in time.
        Unavailable => "unavailable",
        /// The engine took the call and did not answer in time.
        NoAnswer => "no_answer",
        /// A tool outside the enabled groups, the browser and EVY's own.
        NotEnabled => "not_enabled",
        /// A session EVY did not open on this launch.
        UnknownSession => "unknown_session",
        /// An empty tool call id, or one already checked this turn.
        RepeatedCall => "repeated_call",
        /// The target changed between the decision and the commit.
        Changed => "changed",
        /// A change to EVY's own folder.
        Protected => "protected",
        /// An argument no checked path binds.
        Unbound => "unbound",
        StoreUnavailable => "store_unavailable",
    }
}

/// Why a check is denied: a reason of EVY's own, a rule of the decision table, or the store's
/// refusal to record the operation. Each is shown by its word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Why {
    Evy(Denial),
    Policy(crate::engine::policy::Reason),
    Store(crate::engine::operations::Code),
}

impl Why {
    fn word(self) -> String {
        match self {
            Why::Evy(denial) => denial.as_str().to_owned(),
            Why::Policy(reason) => crate::contracts::wire_name(&reason),
            Why::Store(code) => crate::contracts::wire_name(&code),
        }
    }
}

impl From<Denial> for Why {
    fn from(denial: Denial) -> Why {
        Why::Evy(denial)
    }
}

impl From<crate::engine::policy::Reason> for Why {
    fn from(reason: crate::engine::policy::Reason) -> Why {
        Why::Policy(reason)
    }
}

impl From<crate::engine::operations::Code> for Why {
    fn from(code: crate::engine::operations::Code) -> Why {
        Why::Store(code)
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
pub(super) struct PermissionState {
    pub tools: ToolSettings,
    pub ingress: IngressSlot,
    pub requests: mpsc::Sender<HookRequest>,
    pub log: LogSink,
}

pub(super) fn router(state: PermissionState) -> Router {
    Router::new()
        .route(&PREFLIGHT.route, post(permissions))
        .with_state(state)
}

enum Body {
    Attach(AttachRequest),
    Check(CheckRequest),
    Report(ReportRequest),
}

impl Body {
    /// Only one request of this protocol version, exactly as declared. `Err` is the reason word
    /// for anything else.
    fn parse(body: &[u8]) -> Result<Body, &'static str> {
        let malformed = Err("malformed");
        let Ok(mut fields) = serde_json::from_slice::<Map<String, Value>>(body) else {
            return malformed;
        };
        let version = fields.remove(&PREFLIGHT.envelope.version);
        if version.is_none_or(|version| version != PREFLIGHT.version) {
            return Err("other_version");
        }
        Body::of(fields).map_or(malformed, Ok)
    }

    fn of(mut fields: Map<String, Value>) -> Option<Body> {
        let envelope = &PREFLIGHT.envelope;
        let verb = Verb::deserialize(fields.remove(&envelope.verb)?).ok()?;
        Some(match verb {
            Verb::Attach => Body::Attach(AttachRequest::deserialize(fields).ok()?),
            Verb::Check => Body::Check(CheckRequest::deserialize(fields).ok()?),
            Verb::Report => Body::Report(ReportRequest::deserialize(fields).ok()?),
        })
    }
}

async fn permissions(State(state): State<PermissionState>, request: Request) -> Response {
    let stamp = match super::hook_caller(&state.ingress, request.headers()) {
        Ok(stamp) => stamp,
        Err(status) => return state.refuse(status, reason_word(status)),
    };
    let limit = state.tools.limits.max_permission_bytes;
    let body = match read_body(request, limit, state.tools.body_wait).await {
        Ok(body) => body,
        Err(status) => return state.refuse(status, reason_word(status)),
    };
    let call = match Body::parse(&body) {
        Ok(call) => call,
        Err(why) => return state.refuse(StatusCode::BAD_REQUEST, why),
    };
    match call {
        Body::Attach(AttachRequest { session_id }) => {
            let attached = state
                .ask(state.tools.tool_wait, |reply| HookRequest::Attach {
                    stamp,
                    session_id,
                    reply,
                })
                .await;
            match attached {
                Ok(AttachReply::Attached) => Json(json!({})).into_response(),
                refused => {
                    if let Err(why) = refused {
                        state.log_refusal(StatusCode::FORBIDDEN, why.as_str());
                    }
                    (StatusCode::FORBIDDEN, Json(json!({}))).into_response()
                }
            }
        }
        Body::Check(request) => {
            let answer = state
                .ask(state.tools.check_wait, |reply| HookRequest::Check {
                    stamp,
                    request,
                    reply,
                })
                .await
                .unwrap_or_else(CheckReply::denied);
            Json(answer).into_response()
        }
        Body::Report(request) => {
            let recorded = state
                .ask(state.tools.tool_wait, |reply| HookRequest::Report {
                    stamp,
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

/// Why [`super::hook_caller`] or [`read_body`] refused a call with `status`.
fn reason_word(status: StatusCode) -> &'static str {
    match status {
        StatusCode::FORBIDDEN => "browser_origin",
        StatusCode::PAYLOAD_TOO_LARGE => "oversized",
        StatusCode::REQUEST_TIMEOUT => "slow_body",
        _ => "wrong_token",
    }
}

impl PermissionState {
    /// Refuses a call the engine never sees.
    fn refuse(&self, status: StatusCode, why: &'static str) -> Response {
        self.log_refusal(status, why);
        status.into_response()
    }

    fn log_refusal(&self, status: StatusCode, why: &'static str) {
        let first = (self.ingress.lock().expect("ingress lock").refused).insert(why);
        if first {
            self.log.warn(
                Component::Engine,
                format!(
                    "the permission route refused a hook's call: {} {why} (logged once per launch)",
                    status.as_u16()
                ),
            );
        }
    }

    /// Hand one call to the engine, once the queue has room, and wait for its answer, all
    /// within `wait`. `Err` is why there is none: the caller turns it into a refusal, never
    /// into an answer the engine did not give.
    async fn ask<T>(
        &self,
        wait: Duration,
        call: impl FnOnce(oneshot::Sender<T>) -> HookRequest,
    ) -> Result<T, Denial> {
        let (reply, answer) = oneshot::channel();
        // Dropping `answer` here, or with this whole future when the hook hangs up, is what
        // closes the engine's reply handle.
        let asked = async {
            if self.requests.send(call(reply)).await.is_err() {
                return Err(Denial::Unavailable);
            }
            (answer.await.ok()).ok_or(Denial::NoAnswer)
        };
        (tokio::time::timeout(wait, asked).await).unwrap_or(Err(Denial::NoAnswer))
    }
}

#[cfg(test)]
mod tests;
