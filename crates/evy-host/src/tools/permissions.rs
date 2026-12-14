//! The private permission route: how the EVY-owned gate inside a runtime (a Pi extension, a
//! Hermes policy module) asks the host before a native tool runs, whether or not the runtime
//! itself would have asked anyone.
//!
//! - **Private.** The route shares the MCP listener and is no part of MCP: it is not in the tool
//!   list, it answers none of MCP's methods and the MCP credential does not open it. Each
//!   runtime's gate has its own credential, issued when the tool server starts. An adapter
//!   restart rewrites that credential with the existing token. A request with an `Origin`
//!   header, a wrong credential, an oversized or slow body, another protocol version, an unknown
//!   verb or an unknown field is refused with an HTTP error and reaches nothing.
//! - **Three calls** (`config/contracts/preflight.json`), each a JSON object naming the protocol
//!   version and its verb beside its own fields:
//!   1. `prepare` before the tool runs, with the runtime's own tool name and resolved arguments
//!      and what only the gate can observe ([`Observed`]). The answer is proceed (with the
//!      operation's id and a one-time permit), deny or pause. The owner may be answering a
//!      question meanwhile, so the call stays open for up to
//!      [`ToolSettings::prepare_wait`](crate::config::ToolSettings).
//!   2. `claim` immediately before the effect, with the permit and the final arguments. Only the
//!      caller that is told `ok` may act, once, and passes the idempotency key on where the
//!      provider takes one.
//!   3. `complete` after the attempt, with what was observed. It is delivered even when the turn
//!      has ended meanwhile, because an effect that happened must still be recorded.
//! - **Bound to the turn.** A call captures the generation of the streaming turn when it arrives
//!   and carries the runtime its credential proved. `prepare` and `claim` outside a turn are
//!   refused here. The engine compares the generation and the session id with the turn it holds.
//! - **Fail closed.** The engine receives each call as an [`ExecutorRequest`] on a bounded queue
//!   and answers through its one-shot reply. A full queue, a stopped engine, a dropped reply or
//!   no answer in time is a denial (`prepare`), a refusal (`claim`) or an HTTP error
//!   (`complete`). Nothing here ever allows by default: a gate proceeds only on a `proceed`
//!   decision followed by an `ok` claim.
//! - **Withdrawal.** When the gate hangs up or the wait runs out, the reply's receiving end is
//!   dropped: the engine sees `reply.is_closed()` (or awaits `reply.closed()`) and retires the
//!   question. A `send` that fails means the same.
//!
//! The requests and replies keep their payloads out of `Debug`: arguments, observed pages and
//! permits never reach a log through them.

use std::fmt;
use std::time::Duration;

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::sync::{mpsc, oneshot};

use super::{ActiveGeneration, Tokens, read_body};
use crate::config::ToolSettings;
use crate::contracts::PREFLIGHT;
use crate::runtime::RuntimeKind;

/// The engine's end of the route: every authenticated, well-formed call, in arrival order.
pub(crate) type PermissionReceiver = mpsc::Receiver<ExecutorRequest>;

/// One call from a runtime's gate. The engine owns the decision and every effect of it.
pub(crate) enum ExecutorRequest {
    /// Before a native tool runs. `reply.is_closed()` turns true when the gate stops waiting.
    Prepare {
        /// The runtime whose adapter credential the call carried.
        runtime: RuntimeKind,
        /// Generation of the turn that was active when the call arrived.
        generation: u64,
        deadline: tokio::time::Instant,
        request: PreflightRequest,
        reply: oneshot::Sender<PrepareReply>,
    },
    /// Immediately before the effect, with the final arguments.
    Claim {
        runtime: RuntimeKind,
        generation: u64,
        request: ClaimRequest,
        reply: oneshot::Sender<ClaimReply>,
    },
    /// After the attempt. Answer once the outcome is recorded; dropping the reply tells the gate
    /// it was not.
    Complete {
        runtime: RuntimeKind,
        /// `None` when no turn was active any more: the outcome is recorded all the same.
        generation: Option<u64>,
        request: CompleteRequest,
        reply: oneshot::Sender<()>,
    },
}

impl ExecutorRequest {
    /// Answer without allowing anything, when the engine cannot decide this call.
    pub(crate) fn refuse(self) {
        let reason = || PREFLIGHT.reasons.unavailable.clone();
        match self {
            ExecutorRequest::Prepare { reply, .. } => {
                let _ = reply.send(PrepareReply::Deny { reason: reason() });
            }
            ExecutorRequest::Claim { reply, .. } => {
                let _ = reply.send(ClaimReply::Refused { reason: reason() });
            }
            // Dropping the reply says the outcome was not recorded.
            ExecutorRequest::Complete { .. } => {}
        }
    }
}

/// What a gate may ask.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Verb {
    Prepare,
    Claim,
    Complete,
}

impl Verb {
    pub(crate) const ALL: [Verb; 3] = [Verb::Prepare, Verb::Claim, Verb::Complete];
}

/// `prepare`: one native tool call the runtime is about to execute.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PreflightRequest {
    /// The runtime's session the call belongs to, checked against the streaming turn's.
    pub session_id: String,
    /// The runtime's own id of this tool call.
    pub tool_call_id: String,
    /// The runtime's native tool name.
    pub tool: String,
    /// The arguments as the runtime resolved them.
    pub arguments: Value,
    /// The directory relative paths resolve against, as the runtime sees it.
    pub cwd: Option<String>,
    pub observed: Option<Observed>,
}

impl fmt::Debug for PreflightRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreflightRequest")
            .field("session_id", &self.session_id)
            .field("tool_call_id", &self.tool_call_id)
            .field("tool", &self.tool)
            .finish_non_exhaustive()
    }
}

/// What only the gate can see and the host cannot derive from the arguments. The engine turns it
/// into policy facts; nothing in it is trusted to name a category or a risk.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Observed {
    pub browser: Option<BrowserObserved>,
}

/// A browser step as the gate saw it at navigation or submission.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BrowserObserved {
    /// Where the request finally goes, after every redirect.
    pub final_url: Option<String>,
    pub navigation: Option<Navigation>,
    /// The form a submission would send.
    pub form: Option<FormObserved>,
    /// Whether the page is shown to a signed-in account.
    pub authenticated: Option<bool>,
    /// Stable principal verified by the adapter for this origin. Never a page label or URL.
    /// Without it a signed-in operation cannot use or create a remembered grant.
    pub account_id: Option<String>,
}

/// How a browser came to load a page.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Navigation {
    /// The tool call named this address.
    Direct,
    /// Another address sent the browser here.
    Redirect,
    /// The page opened a new window or tab.
    Popup,
}

impl Navigation {
    pub(crate) const ALL: [Navigation; 3] =
        [Navigation::Direct, Navigation::Redirect, Navigation::Popup];
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormObserved {
    /// The resolved address the form posts to.
    pub action: String,
    pub method: String,
    /// The fields that say who receives the submission, with their current values.
    #[serde(default)]
    pub recipients: Vec<FormField>,
    /// What submitting it charges, as the page states it at submission.
    pub charge: Option<Box<ChargeObserved>>,
}

/// A charge a form commits the owner to: an exact amount, its currency and how often.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChargeObserved {
    /// A plain decimal, such as `15.00`.
    pub amount: String,
    /// ISO 4217 code.
    pub currency: String,
    pub recurrence: crate::engine::policy::Recurrence,
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FormField {
    pub name: String,
    pub value: String,
}

/// `claim`: the gate is about to act on a permitted operation.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClaimRequest {
    /// The id `prepare` answered with.
    pub operation: String,
    /// The one-time permit `prepare` answered with.
    pub permit: String,
    /// The arguments the effect will really use. Any difference from what was prepared is a
    /// different operation.
    pub arguments: Value,
    /// Fresh adapter observations at dispatch. Must agree with prepare.
    pub observed: Option<Observed>,
}

impl fmt::Debug for ClaimRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ClaimRequest")
            .field("operation", &self.operation)
            .finish_non_exhaustive()
    }
}

/// `complete`: what the gate observed after a claimed operation.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct CompleteRequest {
    pub operation: String,
    pub outcome: Outcome,
    /// For a failure: whether the gate verified that nothing happened.
    pub no_effect: Option<bool>,
    /// The provider's own id of the result, for later reconciliation.
    pub provider_ref: Option<String>,
    /// A browser step's reply text, for the tools whose reply lists the open pages: EVY learns
    /// each page's address from it. Kept in memory only, never logged or recorded.
    #[serde(default)]
    pub reply: Option<String>,
}

/// The reply stays out of logs.
impl fmt::Debug for CompleteRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompleteRequest")
            .field("operation", &self.operation)
            .field("outcome", &self.outcome)
            .field("no_effect", &self.no_effect)
            .field("reply", &self.reply.as_ref().map(String::len))
            .finish_non_exhaustive()
    }
}

/// What a gate reports about an effect it was allowed to attempt.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Outcome {
    Completed,
    Failed,
    /// It may have happened: the result never arrived. Never a reason to try again.
    Unknown,
}

impl Outcome {
    pub(crate) const ALL: [Outcome; 3] = [Outcome::Completed, Outcome::Failed, Outcome::Unknown];
}

/// The answer to `prepare`.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "decision", rename_all = "snake_case")]
pub(crate) enum PrepareReply {
    /// The tool may run once, after a successful `claim` with this permit.
    Proceed {
        /// The host's id of the operation, for `claim` and `complete`.
        operation: String,
        /// Opaque and usable once, for this operation only.
        permit: String,
    },
    /// The tool must not run.
    Deny { reason: String },
    /// The tool must not run now: a fact is missing. Never a reason to guess.
    Pause { reason: String },
}

impl fmt::Debug for PrepareReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PrepareReply::Proceed { operation, .. } => f
                .debug_struct("Proceed")
                .field("operation", operation)
                .finish_non_exhaustive(),
            PrepareReply::Deny { reason } => {
                f.debug_struct("Deny").field("reason", reason).finish()
            }
            PrepareReply::Pause { reason } => {
                f.debug_struct("Pause").field("reason", reason).finish()
            }
        }
    }
}

/// The answer to `claim`: `{"ok": true, "idempotency_key": …}` or `{"ok": false, "reason": …}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClaimReply {
    /// This caller, and no other, may perform the effect now.
    Claimed { idempotency_key: String },
    /// The arguments changed, the permit expired or was revoked, or it was already claimed.
    Refused { reason: String },
}

impl Serialize for ClaimReply {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Wire<'a> {
            ok: bool,
            #[serde(skip_serializing_if = "Option::is_none")]
            idempotency_key: Option<&'a str>,
            #[serde(skip_serializing_if = "Option::is_none")]
            reason: Option<&'a str>,
        }
        match self {
            ClaimReply::Claimed { idempotency_key } => Wire {
                ok: true,
                idempotency_key: Some(idempotency_key),
                reason: None,
            },
            ClaimReply::Refused { reason } => Wire {
                ok: false,
                idempotency_key: None,
                reason: Some(reason),
            },
        }
        .serialize(serializer)
    }
}

/// How one runtime's gate reaches the permission route and proves which runtime it is.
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

    pub(crate) fn authorization(&self) -> String {
        format!("{} {}", PREFLIGHT.authorization_scheme, self.token)
    }

    /// The endpoint in `config/fixtures/host/tools.json` (profile tests).
    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self::from_fixture("current")
    }

    /// The same endpoint after a restart rotated its credential.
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
    /// The adapter credentials. Never the MCP ones.
    pub tokens: Tokens,
    pub requests: mpsc::Sender<ExecutorRequest>,
    pub active_turn: ActiveGeneration,
}

/// The route, for the listener the MCP server binds.
pub(super) fn router(state: PermissionState) -> Router {
    Router::new()
        .route(&PREFLIGHT.route, post(preflight))
        .with_state(state)
}

/// One well-formed request.
enum Call {
    Prepare(PreflightRequest),
    Claim(ClaimRequest),
    Complete(CompleteRequest),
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
            Verb::Prepare => Call::Prepare(serde_json::from_value(request).ok()?),
            Verb::Claim => Call::Claim(serde_json::from_value(request).ok()?),
            Verb::Complete => Call::Complete(serde_json::from_value(request).ok()?),
        })
    }
}

async fn preflight(State(state): State<PermissionState>, request: Request) -> Response {
    let runtime = match state
        .tokens
        .native_caller(request.headers(), &PREFLIGHT.authorization_scheme)
    {
        Ok(runtime) => runtime,
        Err(status) => return status.into_response(),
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
    let out_of_turn = || PREFLIGHT.reasons.no_active_turn.clone();
    match call {
        Call::Prepare(request) => {
            let answer = match generation {
                Some(generation) => state
                    .ask(state.tools.prepare_wait, |reply, deadline| {
                        ExecutorRequest::Prepare {
                            deadline,
                            runtime,
                            generation,
                            request,
                            reply,
                        }
                    })
                    .await
                    .unwrap_or_else(|reason| PrepareReply::Deny { reason }),
                None => PrepareReply::Deny {
                    reason: out_of_turn(),
                },
            };
            Json(answer).into_response()
        }
        Call::Claim(request) => {
            let answer = match generation {
                Some(generation) => state
                    .ask(state.tools.tool_wait, |reply, _| ExecutorRequest::Claim {
                        runtime,
                        generation,
                        request,
                        reply,
                    })
                    .await
                    .unwrap_or_else(|reason| ClaimReply::Refused { reason }),
                None => ClaimReply::Refused {
                    reason: out_of_turn(),
                },
            };
            Json(answer).into_response()
        }
        Call::Complete(request) => {
            let recorded = state
                .ask(state.tools.tool_wait, |reply, _| {
                    ExecutorRequest::Complete {
                        runtime,
                        generation,
                        request,
                        reply,
                    }
                })
                .await;
            match recorded {
                Ok(()) => Json(json!({})).into_response(),
                Err(_) => StatusCode::SERVICE_UNAVAILABLE.into_response(),
            }
        }
    }
}

impl PermissionState {
    /// Hand one call to the engine and wait for its answer. `Err` is the reason there is none:
    /// the caller turns it into a refusal, never into an answer the engine did not give.
    async fn ask<T>(
        &self,
        wait: Duration,
        call: impl FnOnce(oneshot::Sender<T>, tokio::time::Instant) -> ExecutorRequest,
    ) -> Result<T, String> {
        let (reply, answer) = oneshot::channel();
        let deadline = tokio::time::Instant::now() + wait;
        if self.requests.try_send(call(reply, deadline)).is_err() {
            return Err(PREFLIGHT.reasons.unavailable.clone());
        }
        // Dropping `answer` here, or with this whole future when the gate hangs up, is what
        // closes the engine's reply handle.
        match tokio::time::timeout_at(deadline, answer).await {
            Ok(Ok(answer)) => Ok(answer),
            _ => Err(PREFLIGHT.reasons.no_answer.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use axum::http::header;
    use serde::de::IgnoredAny;

    use super::*;
    use crate::config::Settings;
    use crate::config::operational::millis;
    use crate::contracts::{MCP, RPC};
    use crate::tools::{ToolRequest, ToolServer};

    /// `config/fixtures/host/tools.json`.
    #[derive(Deserialize)]
    struct ToolsFixture {
        foreign_origin: String,
        request_id: u64,
        permissions: Fixture,
    }

    /// Its `permissions` section (`url` and `tokens` feed [`PermissionEndpoint::fixture`]).
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        url: String,
        tokens: FixtureTokens,
        /// The turn the scripted engine is in.
        generation: u64,
        /// A wait short enough to run out in a test.
        #[serde(rename = "short_wait_ms", deserialize_with = "millis")]
        short_wait: Duration,
        /// A queue that one unanswered call fills.
        small_queue: usize,
        /// A browser step with everything a gate can observe.
        prepare: Value,
        /// A tool call with the required fields only.
        minimal_prepare: Value,
        claim: Value,
        complete: Value,
        failed_complete: Value,
        /// The exact body of every answer.
        replies: Replies,
        /// Bodies the route refuses, by what is wrong with them. A string is sent as it is.
        malformed: std::collections::BTreeMap<String, Value>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FixtureTokens {
        current: String,
        rotated: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Replies {
        proceed: Value,
        deny: Value,
        pause: Value,
        claimed: Value,
        refused: Value,
        completed: Value,
    }

    static TOOLS: LazyLock<ToolsFixture> = LazyLock::new(|| {
        #[derive(Deserialize)]
        struct Checked {
            #[serde(flatten)]
            fixture: ToolsFixture,
            #[serde(flatten)]
            _rest: std::collections::BTreeMap<String, IgnoredAny>,
        }
        let checked: Checked =
            serde_json::from_str(include_str!("../../../../config/fixtures/host/tools.json"))
                .unwrap();
        checked.fixture
    });

    fn fx() -> &'static Fixture {
        &TOOLS.permissions
    }

    /// A running server with the engine's two queues, and a gate for Pi.
    struct Harness {
        server: ToolServer,
        tools: mpsc::Receiver<ToolRequest>,
        engine: PermissionReceiver,
        client: reqwest::Client,
        url: String,
    }

    impl Harness {
        fn start() -> Harness {
            Harness::with(|_| {})
        }

        fn with(adjust: impl FnOnce(&mut ToolSettings)) -> Harness {
            let settings = Settings::defaults();
            let mut tools = settings.tools();
            adjust(&mut tools);
            let (server, tool_requests, engine) =
                ToolServer::bind(settings.host().tool_bind(), tools).unwrap();
            let url = server.permission_endpoint(RuntimeKind::Pi).url().to_owned();
            Harness {
                server,
                tools: tool_requests,
                engine,
                client: reqwest::Client::new(),
                url,
            }
        }

        fn in_turn(self) -> Harness {
            self.server.set_turn(Some(fx().generation));
            self
        }

        fn authorization(&self, runtime: RuntimeKind) -> String {
            self.server.permission_endpoint(runtime).authorization()
        }

        /// A request as `runtime`'s gate sends it.
        fn gate(&self, runtime: RuntimeKind, body: &Value) -> reqwest::RequestBuilder {
            let text = match body {
                Value::String(raw) => raw.clone(),
                other => other.to_string(),
            };
            self.client
                .post(&self.url)
                .header(header::AUTHORIZATION, self.authorization(runtime))
                .body(text)
        }

        async fn send(&self, body: &Value) -> (StatusCode, Value) {
            answer(self.gate(RuntimeKind::Pi, body)).await
        }
    }

    async fn answer(request: reqwest::RequestBuilder) -> (StatusCode, Value) {
        let response = request.send().await.unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        let body = if text.is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text).unwrap()
        };
        (status, body)
    }

    fn denied(reason: &str) -> Value {
        json!({"decision": "deny", "reason": reason})
    }

    fn refused(reason: &str) -> Value {
        json!({"ok": false, "reason": reason})
    }

    fn parsed<T: serde::de::DeserializeOwned>(body: &Value) -> T {
        let mut fields = body.as_object().unwrap().clone();
        fields.remove(&PREFLIGHT.envelope.version);
        fields.remove(&PREFLIGHT.envelope.verb);
        serde_json::from_value(Value::Object(fields)).unwrap()
    }

    #[test]
    fn the_fixture_endpoint_is_on_the_private_route_with_its_own_credential() {
        let current = PermissionEndpoint::fixture();
        let rotated = PermissionEndpoint::rotated_fixture();
        assert_eq!(current.url(), fx().url);
        assert!(current.url().ends_with(PREFLIGHT.route.as_str()));
        assert_ne!(current.url(), crate::tools::ToolEndpoint::fixture().url());
        let scheme = &PREFLIGHT.authorization_scheme;
        assert_eq!(
            current.authorization(),
            format!("{scheme} {}", fx().tokens.current)
        );
        assert_eq!(
            rotated.authorization(),
            format!("{scheme} {}", fx().tokens.rotated)
        );
        assert_ne!(
            current.authorization(),
            crate::tools::ToolEndpoint::fixture().authorization()
        );
    }

    #[tokio::test]
    async fn each_route_has_its_own_address_and_credentials() {
        let h = Harness::start();
        let loopback = Settings::defaults().host().tool_bind().ip();
        let mut credentials = Vec::new();
        for kind in RuntimeKind::ALL {
            let gate = h.server.permission_endpoint(kind);
            let mcp = h.server.endpoint(kind);
            assert!(gate.url().ends_with(PREFLIGHT.route.as_str()));
            assert_ne!(gate.url(), mcp.url());
            // Both routes are the loopback listener itself: nothing reaches it from elsewhere.
            for url in [gate.url(), mcp.url()] {
                let url = url::Url::parse(url).unwrap();
                assert_eq!(url.host_str(), Some(loopback.to_string().as_str()));
            }
            credentials.push(gate.authorization());
            credentials.push(h.server.endpoint(kind).authorization());
        }
        let distinct: std::collections::BTreeSet<_> = credentials.iter().collect();
        assert_eq!(distinct.len(), credentials.len());
    }

    #[tokio::test]
    async fn only_a_gate_with_its_own_credential_is_heard() {
        let mut h = Harness::start().in_turn();
        let body = fx().minimal_prepare.to_string();
        let post = || h.client.post(&h.url).body(body.clone());

        let (status, _) = answer(post()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // The credential the model's MCP client holds does not open the private route.
        for kind in RuntimeKind::ALL {
            let mcp = h.server.endpoint(kind).authorization();
            let (status, _) = answer(post().header(header::AUTHORIZATION, mcp)).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }

        let (status, _) = answer(
            h.gate(RuntimeKind::Pi, &fx().minimal_prepare)
                .header(header::ORIGIN, TOOLS.foreign_origin.as_str()),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        assert!(h.engine.try_recv().is_err());
    }

    #[tokio::test]
    async fn the_adapter_credential_does_not_open_mcp_and_mcp_does_not_know_the_route() {
        let mut h = Harness::start().in_turn();
        let mcp_url = h.server.endpoint(RuntimeKind::Pi).url().to_owned();
        let list = json!({
            "jsonrpc": RPC.jsonrpc,
            "method": MCP.methods.tools_list,
            "id": TOOLS.request_id,
        });
        for kind in RuntimeKind::ALL {
            let (status, _) = answer(
                h.client
                    .post(&mcp_url)
                    .header(header::AUTHORIZATION, h.authorization(kind))
                    .json(&list),
            )
            .await;
            assert_eq!(status, StatusCode::UNAUTHORIZED);
        }

        let mcp = |body: &Value| {
            h.client
                .post(&mcp_url)
                .header(
                    header::AUTHORIZATION,
                    h.server.endpoint(RuntimeKind::Pi).authorization(),
                )
                .json(body)
        };
        // The list is the contract's tools and nothing else.
        let (_, listed) = answer(mcp(&list)).await;
        let names: Vec<&str> = listed["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect();
        let declared: Vec<&str> = MCP.tools.iter().map(|tool| tool.name.as_str()).collect();
        assert_eq!(names, declared);
        assert_eq!(listed["result"]["tools"], json!(crate::tools::tool_list()));
        for verb in &PREFLIGHT.verbs {
            assert!(!names.contains(&verb.as_str()));
            // Nor can a verb be called as a tool.
            let call = json!({
                "jsonrpc": RPC.jsonrpc,
                "method": MCP.methods.tools_call,
                "id": TOOLS.request_id,
                "params": {"name": verb, "arguments": {}},
            });
            let (_, called) = answer(mcp(&call)).await;
            assert_eq!(called["error"]["code"], RPC.codes.invalid_params);
        }
        // A permission request on the MCP route is not a decision.
        let (_, misdirected) = answer(mcp(&fx().minimal_prepare)).await;
        assert_eq!(misdirected["error"]["code"], RPC.codes.invalid_request);
        assert!(misdirected.get("decision").is_none());

        assert!(h.engine.try_recv().is_err());
        assert!(h.tools.try_recv().is_err());
    }

    #[tokio::test]
    async fn an_oversized_body_is_refused() {
        let mut h = Harness::start().in_turn();
        let limit = h.server_limit();
        let mut body = fx().minimal_prepare.clone();
        body["arguments"] = json!({"content": "x".repeat(limit)});
        let (status, _) = h.send(&body).await;
        assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
        assert!(h.engine.try_recv().is_err());
    }

    impl Harness {
        fn server_limit(&self) -> usize {
            Settings::defaults().tools().limits.max_permission_bytes
        }
    }

    #[tokio::test]
    async fn a_malformed_request_is_refused() {
        let mut h = Harness::start().in_turn();
        assert!(!fx().malformed.is_empty());
        for (what, body) in &fx().malformed {
            let (status, answer) = h.send(body).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{what}");
            assert_eq!(answer, Value::Null, "{what}");
        }
        assert!(h.engine.try_recv().is_err());
    }

    #[tokio::test]
    async fn outside_a_turn_nothing_is_permitted_and_an_outcome_is_still_recorded() {
        let mut h = Harness::start();
        let reason = &PREFLIGHT.reasons.no_active_turn;
        assert_eq!(
            h.send(&fx().prepare).await,
            (StatusCode::OK, denied(reason))
        );
        assert_eq!(h.send(&fx().claim).await, (StatusCode::OK, refused(reason)));
        assert!(h.engine.try_recv().is_err());

        let engine = tokio::spawn(async move {
            let Some(ExecutorRequest::Complete {
                generation,
                request,
                reply,
                ..
            }) = h.engine.recv().await
            else {
                panic!("expected the outcome");
            };
            reply.send(()).unwrap();
            (generation, request)
        });
        let complete = answer(
            h.client
                .post(&h.url)
                .header(
                    header::AUTHORIZATION,
                    h.server
                        .permission_endpoint(RuntimeKind::Hermes)
                        .authorization(),
                )
                .body(fx().failed_complete.to_string()),
        )
        .await;
        assert_eq!(complete, (StatusCode::OK, fx().replies.completed.clone()));
        let (generation, request) = engine.await.unwrap();
        assert_eq!(generation, None);
        assert_eq!(request, parsed(&fx().failed_complete));
        assert_eq!(request.outcome, Outcome::Failed);
        assert_eq!(request.no_effect, Some(true));
    }

    #[tokio::test]
    async fn a_full_queue_or_a_stopped_engine_is_a_refusal() {
        let h =
            Harness::with(|tools| tools.limits.pending_permissions = fx().small_queue).in_turn();
        let reason = &PREFLIGHT.reasons.unavailable;
        // Nothing takes the calls: the first ones fill the queue and stay open.
        let waiting: Vec<_> = (0..fx().small_queue)
            .map(|_| tokio::spawn(h.gate(RuntimeKind::Pi, &fx().prepare).send()))
            .collect();
        while h.engine.len() < fx().small_queue {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            h.send(&fx().prepare).await,
            (StatusCode::OK, denied(reason))
        );
        assert_eq!(h.send(&fx().claim).await, (StatusCode::OK, refused(reason)));
        let (status, _) = h.send(&fx().complete).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        for call in waiting {
            call.abort();
        }

        // The engine is gone.
        let Harness {
            server,
            engine,
            client,
            url,
            ..
        } = h;
        drop(engine);
        let authorization = server.permission_endpoint(RuntimeKind::Pi).authorization();
        let send = |body: &Value| {
            answer(
                client
                    .post(&url)
                    .header(header::AUTHORIZATION, authorization.clone())
                    .body(body.to_string()),
            )
        };
        assert_eq!(send(&fx().prepare).await, (StatusCode::OK, denied(reason)));
        assert_eq!(send(&fx().claim).await, (StatusCode::OK, refused(reason)));
        let (status, _) = send(&fx().complete).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    #[tokio::test]
    async fn no_answer_in_time_is_a_refusal_and_the_engine_sees_the_gate_leave() {
        let mut h = Harness::with(|tools| {
            tools.prepare_wait = fx().short_wait;
            tools.tool_wait = fx().short_wait;
        })
        .in_turn();
        let reason = &PREFLIGHT.reasons.no_answer;
        let patience = Settings::defaults().tools().tool_wait;

        let call = tokio::spawn(answer(h.gate(RuntimeKind::Pi, &fx().prepare)));
        let Some(ExecutorRequest::Prepare { mut reply, .. }) = h.engine.recv().await else {
            panic!("expected the prepare");
        };
        assert!(!reply.is_closed());
        assert_eq!(call.await.unwrap(), (StatusCode::OK, denied(reason)));
        tokio::time::timeout(patience, reply.closed())
            .await
            .unwrap();
        // An answer that comes too late reaches nobody, and the engine can tell.
        assert!(reply.send(parsed_reply_proceed()).is_err());

        let call = tokio::spawn(answer(h.gate(RuntimeKind::Pi, &fx().claim)));
        let Some(ExecutorRequest::Claim { reply, .. }) = h.engine.recv().await else {
            panic!("expected the claim");
        };
        assert_eq!(call.await.unwrap(), (StatusCode::OK, refused(reason)));
        assert!(reply.is_closed());

        // A reply the engine drops is no answer either.
        let call = tokio::spawn(answer(h.gate(RuntimeKind::Pi, &fx().prepare)));
        drop(h.engine.recv().await);
        assert_eq!(call.await.unwrap(), (StatusCode::OK, denied(reason)));

        let call = tokio::spawn(answer(h.gate(RuntimeKind::Pi, &fx().complete)));
        drop(h.engine.recv().await);
        let (status, _) = call.await.unwrap();
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    }

    fn parsed_reply_proceed() -> PrepareReply {
        let want = &fx().replies.proceed;
        PrepareReply::Proceed {
            operation: want["operation"].as_str().unwrap().to_owned(),
            permit: want["permit"].as_str().unwrap().to_owned(),
        }
    }

    #[tokio::test]
    async fn the_engine_sees_a_gate_that_hangs_up_while_the_owner_decides() {
        let mut h = Harness::start().in_turn();
        let patience = h.server_patience();
        let call = tokio::spawn(h.gate(RuntimeKind::Pi, &fx().prepare).send());
        let Some(ExecutorRequest::Prepare { mut reply, .. }) = h.engine.recv().await else {
            panic!("expected the prepare");
        };
        assert!(!reply.is_closed());
        call.abort();
        let _ = call.await;
        tokio::time::timeout(patience, reply.closed())
            .await
            .unwrap();
        assert!(reply.is_closed());
    }

    impl Harness {
        fn server_patience(&self) -> Duration {
            Settings::defaults().tools().tool_wait
        }
    }

    #[tokio::test]
    async fn a_scripted_engine_permits_claims_and_records_one_operation() {
        let mut h = Harness::start().in_turn();
        let replies = &fx().replies;
        let proceed = parsed_reply_proceed();
        let key = replies.claimed["idempotency_key"].as_str().unwrap();
        let claimed = ClaimReply::Claimed {
            idempotency_key: key.to_owned(),
        };

        let script = tokio::spawn(async move {
            let Some(ExecutorRequest::Prepare {
                runtime,
                generation,
                request,
                reply,
                ..
            }) = h.engine.recv().await
            else {
                panic!("expected the prepare");
            };
            assert_eq!(
                (runtime, generation),
                (RuntimeKind::Hermes, fx().generation)
            );
            reply.send(proceed).unwrap();
            let prepared = request;

            let Some(ExecutorRequest::Claim {
                runtime,
                generation,
                request,
                reply,
                ..
            }) = h.engine.recv().await
            else {
                panic!("expected the claim");
            };
            assert_eq!(
                (runtime, generation),
                (RuntimeKind::Hermes, fx().generation)
            );
            reply.send(claimed).unwrap();
            let claim = request;

            let Some(ExecutorRequest::Complete {
                runtime,
                generation,
                request,
                reply,
                ..
            }) = h.engine.recv().await
            else {
                panic!("expected the outcome");
            };
            assert_eq!(
                (runtime, generation),
                (RuntimeKind::Hermes, Some(fx().generation))
            );
            reply.send(()).unwrap();
            (prepared, claim, request, h.engine)
        });

        let client = reqwest::Client::new();
        let authorization = h
            .server
            .permission_endpoint(RuntimeKind::Hermes)
            .authorization();
        let send = |body: &Value| {
            answer(
                client
                    .post(&h.url)
                    .header(header::AUTHORIZATION, authorization.clone())
                    .body(body.to_string()),
            )
        };
        let ok = |body: &Value| (StatusCode::OK, body.clone());
        assert_eq!(send(&fx().prepare).await, ok(&replies.proceed));
        assert_eq!(send(&fx().claim).await, ok(&replies.claimed));
        assert_eq!(send(&fx().complete).await, ok(&replies.completed));

        let (prepared, claim, complete, mut engine) = script.await.unwrap();
        assert_eq!(prepared, parsed(&fx().prepare));
        let sent = &fx().prepare;
        assert_eq!(prepared.session_id, sent["session_id"]);
        assert_eq!(prepared.tool_call_id, sent["tool_call_id"]);
        assert_eq!(prepared.tool, sent["tool"]);
        assert_eq!(prepared.arguments, sent["arguments"]);
        assert_eq!(prepared.cwd.as_deref(), sent["cwd"].as_str());
        let browser = prepared.observed.unwrap().browser.unwrap();
        let seen = &sent["observed"]["browser"];
        assert_eq!(browser.final_url.as_deref(), seen["final_url"].as_str());
        assert_eq!(browser.navigation, Some(Navigation::Redirect));
        assert_eq!(browser.authenticated, seen["authenticated"].as_bool());
        let form = browser.form.unwrap();
        assert_eq!(form.action, seen["form"]["action"]);
        assert_eq!(form.method, seen["form"]["method"]);
        let recipients: Vec<Value> = form
            .recipients
            .iter()
            .map(|field| json!({"name": field.name, "value": field.value}))
            .collect();
        assert_eq!(json!(recipients), seen["form"]["recipients"]);

        assert_eq!(claim, parsed(&fx().claim));
        assert_eq!(claim.permit, replies.proceed["permit"]);
        assert_eq!(claim.arguments, fx().claim["arguments"]);
        assert_eq!(complete, parsed(&fx().complete));
        assert_eq!(complete.outcome, Outcome::Completed);
        assert_eq!(
            complete.provider_ref.as_deref(),
            fx().complete["provider_ref"].as_str()
        );

        // A call with only the required fields is as well formed.
        let minimal = tokio::spawn(async move {
            let Some(ExecutorRequest::Prepare { request, reply, .. }) = engine.recv().await else {
                panic!("expected the prepare");
            };
            let pause = PrepareReply::Pause {
                reason: fx().replies.pause["reason"].as_str().unwrap().to_owned(),
            };
            reply.send(pause).unwrap();
            request
        });
        assert_eq!(send(&fx().minimal_prepare).await, ok(&replies.pause));
        let request = minimal.await.unwrap();
        assert!(request.cwd.is_none() && request.observed.is_none());
    }

    #[test]
    fn answers_are_spelled_as_the_fixture_records_them() {
        let replies = &fx().replies;
        let text = |value: &Value, key: &str| value[key].as_str().unwrap().to_owned();
        assert_eq!(json!(parsed_reply_proceed()), replies.proceed);
        assert_eq!(
            json!(PrepareReply::Deny {
                reason: text(&replies.deny, "reason")
            }),
            replies.deny
        );
        assert_eq!(
            json!(PrepareReply::Pause {
                reason: text(&replies.pause, "reason")
            }),
            replies.pause
        );
        assert_eq!(
            json!(ClaimReply::Claimed {
                idempotency_key: text(&replies.claimed, "idempotency_key")
            }),
            replies.claimed
        );
        assert_eq!(
            json!(ClaimReply::Refused {
                reason: text(&replies.refused, "reason")
            }),
            replies.refused
        );
    }

    #[tokio::test]
    async fn a_refused_call_allows_nothing() {
        let (prepare, prepared) = oneshot::channel();
        let (claim, claimed) = oneshot::channel();
        let (complete, completed) = oneshot::channel();
        let runtime = RuntimeKind::Pi;
        let generation = fx().generation;
        ExecutorRequest::Prepare {
            runtime,
            generation,
            request: parsed(&fx().prepare),
            reply: prepare,
            deadline: tokio::time::Instant::now(),
        }
        .refuse();
        ExecutorRequest::Claim {
            runtime,
            generation,
            request: parsed(&fx().claim),
            reply: claim,
        }
        .refuse();
        ExecutorRequest::Complete {
            runtime,
            generation: Some(generation),
            request: parsed(&fx().complete),
            reply: complete,
        }
        .refuse();
        let reason = PREFLIGHT.reasons.unavailable.clone();
        assert_eq!(
            prepared.await.unwrap(),
            PrepareReply::Deny {
                reason: reason.clone()
            }
        );
        assert_eq!(claimed.await.unwrap(), ClaimReply::Refused { reason });
        assert!(completed.await.is_err());
    }

    #[test]
    fn payloads_stay_out_of_debug_output() {
        let prepare: PreflightRequest = parsed(&fx().prepare);
        let claim: ClaimRequest = parsed(&fx().claim);
        let shown = format!("{prepare:?} {claim:?} {:?}", parsed_reply_proceed());
        let secret = |value: &Value| value.as_str().unwrap().to_owned();
        for hidden in [
            secret(&fx().prepare["arguments"]["url"]),
            secret(&fx().prepare["observed"]["browser"]["final_url"]),
            secret(&fx().prepare["observed"]["browser"]["form"]["recipients"][0]["value"]),
            secret(&fx().claim["permit"]),
        ] {
            assert!(!shown.contains(&hidden), "{hidden} is shown");
        }
        assert!(shown.contains(prepare.tool.as_str()));
    }
}
