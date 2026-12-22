//! EVY's local streamable HTTP MCP server, used by both runtime profiles, and the private
//! permission route beside it ([`permissions`]). The two share one loopback listener and the
//! active turn, and nothing else: each has its own route and its own credentials.

pub(crate) mod permissions;

use std::collections::HashSet;
use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::body::{Bytes, to_bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use self::permissions::{PermissionReceiver, PermissionState, Stamp};
use crate::api::LogSink;
use crate::config::endpoints::{mcp_url, permission_url};
use crate::config::{Settings, ToolSettings};
use crate::contracts::{MCP, McpTool, PREFLIGHT, RPC, ToolAction};
use crate::record::secret;
use crate::runtime::RuntimeKind;
use crate::runtime::native_tools::HookEndpoint;
use crate::schedule::ScheduleStatus;

/// One authenticated invocation. The engine binds it to the active turn and owns its effects.
pub(crate) struct ToolRequest {
    pub runtime: RuntimeKind,
    /// Generation of the turn that was active when the call arrived.
    pub generation: u64,
    pub tool: Tool,
    pub arguments: Value,
    pub reply: oneshot::Sender<Result<Value, String>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tool {
    Time,
    List,
    Change(Change),
}

/// A tool that changes schedules. Only a turn the user started may call one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Create,
    Update,
    Run,
    Status(ScheduleStatus),
}

#[derive(Clone)]
pub(crate) struct ToolEndpoint {
    url: String,
    token: String,
}

impl ToolEndpoint {
    pub(crate) fn url(&self) -> &str {
        &self.url
    }

    pub(crate) fn authorization(&self) -> String {
        format!("{} {}", MCP.authorization_scheme, self.token)
    }

    pub(crate) fn server_name(&self) -> &str {
        &MCP.server_name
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
            serde_json::from_str(include_str!("../../../config/fixtures/host/tools.json"))
                .expect("tools fixture");
        Self {
            url: f["url"].as_str().expect("fixture url").to_owned(),
            token: f["tokens"][which]
                .as_str()
                .expect("fixture token")
                .to_owned(),
        }
    }
}

pub(crate) struct ToolServer {
    /// The bound listener (loopback, port assigned by the OS unless configured).
    local: SocketAddr,
    /// What a runtime's MCP client presents. The model can use it, so it opens the MCP route
    /// only.
    tokens: Tokens,
    ingress: IngressSlot,
    _shutdown: oneshot::Sender<()>,
}

/// What both routes stamp a request with when it arrives, as the engine published it.
type IngressSlot = Arc<Mutex<Ingress>>;

#[derive(Default)]
struct Ingress {
    /// The token of the launch whose hook may call the permission route. Never one of the
    /// MCP credentials.
    token: Option<String>,
    stamp: Stamp,
    /// The reasons the permission route logged a refusal for since that launch started.
    refused: HashSet<&'static str>,
}

/// A request refused before anything acts on it.
struct Refused {
    status: StatusCode,
    /// The reason word the permission route logs.
    why: &'static str,
}

/// The stamp of a hook whose token the `Authorization` header carries, compared without
/// stopping at the first difference.
fn hook_caller(ingress: &IngressSlot, headers: &HeaderMap) -> Result<Stamp, Refused> {
    refuse_browser(headers).map_err(|status| Refused {
        status,
        why: "browser_origin",
    })?;
    let candidate = bearer(headers, &PREFLIGHT.authorization_scheme);
    let ingress = ingress.lock().expect("ingress lock");
    match (candidate, &ingress.token) {
        (Some(candidate), Some(token)) if same_secret(candidate, token) => Ok(ingress.stamp),
        _ => Err(Refused {
            status: StatusCode::UNAUTHORIZED,
            why: "wrong_token",
        }),
    }
}

/// Only native clients can call either route: a request from a browser page is refused before
/// its credential is looked at.
fn refuse_browser(headers: &HeaderMap) -> Result<(), StatusCode> {
    if headers.contains_key(header::ORIGIN) {
        Err(StatusCode::FORBIDDEN)
    } else {
        Ok(())
    }
}

fn bearer<'a>(headers: &'a HeaderMap, scheme: &str) -> Option<&'a str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix(scheme)?
        .strip_prefix(' ')
}

fn same_secret(candidate: &str, expected: &str) -> bool {
    candidate.len() == expected.len()
        && candidate
            .bytes()
            .zip(expected.bytes())
            .fold(0, |difference, (a, b)| difference | (a ^ b))
            == 0
}

impl ToolServer {
    /// Bind `bind` (loopback only) before the runtime profiles start. The runtimes run on this
    /// machine and reach the listener itself. The tool route takes the per-runtime credentials
    /// issued when this server starts; the permission route takes only the token of the
    /// current launch's hook ([`Self::issue_hook`]).
    pub(crate) fn start(
        settings: &Settings,
        log: LogSink,
    ) -> Result<(Self, mpsc::Receiver<ToolRequest>, PermissionReceiver)> {
        Self::bind(settings.host().tool_bind(), settings.tools(), log)
    }

    fn bind(
        bind: SocketAddr,
        tools: ToolSettings,
        log: LogSink,
    ) -> Result<(Self, mpsc::Receiver<ToolRequest>, PermissionReceiver)> {
        anyhow::ensure!(
            bind.ip().is_loopback(),
            "the EVY tool server must bind a loopback address"
        );
        let listener =
            TcpListener::bind(bind).context("binding the EVY tool server on loopback")?;
        let local = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let tokens = Tokens::fresh();
        let ingress = IngressSlot::default();
        let (requests, receiver) = mpsc::channel(tools.limits.pending_requests);
        let (permission_requests, permission_receiver) =
            mpsc::channel(tools.limits.pending_permissions);
        let router = Router::new()
            .route(&MCP.route, post(rpc))
            .with_state(RpcState {
                tools,
                tokens: tokens.clone(),
                requests,
                ingress: ingress.clone(),
            })
            .merge(permissions::router(PermissionState {
                tools,
                ingress: ingress.clone(),
                requests: permission_requests,
                log,
            }));
        let (shutdown, closed) = oneshot::channel();
        tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = closed.await;
                })
                .await;
        });
        Ok((
            Self {
                local,
                tokens,
                ingress,
                _shutdown: shutdown,
            },
            receiver,
            permission_receiver,
        ))
    }

    pub(crate) fn endpoint(&self, runtime: RuntimeKind) -> ToolEndpoint {
        ToolEndpoint {
            url: mcp_url(self.local).into(),
            token: self.tokens.get(runtime).to_owned(),
        }
    }

    /// A fresh token for the hook of the launch `launch`, whose requests carry it from now on.
    /// The token of any earlier launch stops opening the route at once.
    pub(crate) fn issue_hook(&self, launch: u64) -> HookEndpoint {
        let mut ingress = self.ingress.lock().expect("ingress lock");
        let token = secret();
        ingress.token = Some(token.clone());
        ingress.stamp = Stamp {
            launch,
            ..Stamp::default()
        };
        ingress.refused.clear();
        HookEndpoint::new(permission_url(self.local), token)
    }

    /// Where the current launch's hook asks, when one holds a token.
    #[cfg(feature = "test-support")]
    pub(crate) fn hook_watch(&self) -> Box<dyn Fn() -> Option<HookEndpoint> + Send + Sync> {
        let ingress = self.ingress.clone();
        let url = permission_url(self.local).to_string();
        Box::new(move || {
            let token = ingress.lock().expect("ingress lock").token.clone()?;
            Some(HookEndpoint::new(url.clone(), token))
        })
    }

    /// `launch`'s token stops opening the route. A later launch's stays.
    pub(crate) fn revoke_hook(&self, launch: u64) {
        let mut ingress = self.ingress.lock().expect("ingress lock");
        if ingress.stamp.launch == launch {
            ingress.token = None;
        }
    }

    /// Each request is stamped with what the engine publishes here when it arrives. The engine
    /// compares the stamp with what it holds when it acts, so a call queued by an ended turn or
    /// before an open started reaches neither.
    pub(crate) fn publish(&self, change: impl FnOnce(&mut Stamp)) {
        change(&mut self.ingress.lock().expect("ingress lock").stamp);
    }
}

#[derive(Clone)]
struct Tokens {
    pi: String,
    hermes: String,
}

impl Tokens {
    fn fresh() -> Tokens {
        Tokens {
            pi: secret(),
            hermes: secret(),
        }
    }

    fn get(&self, runtime: RuntimeKind) -> &str {
        match runtime {
            RuntimeKind::Pi => &self.pi,
            RuntimeKind::Hermes => &self.hermes,
        }
    }

    /// The runtime whose credential the `Authorization` header carries, compared without stopping
    /// at the first difference.
    fn native_caller(&self, headers: &HeaderMap) -> Result<RuntimeKind, StatusCode> {
        refuse_browser(headers)?;
        bearer(headers, &MCP.authorization_scheme)
            .and_then(|candidate| {
                RuntimeKind::ALL
                    .into_iter()
                    .find(|kind| same_secret(candidate, self.get(*kind)))
            })
            .ok_or(StatusCode::UNAUTHORIZED)
    }
}

#[derive(Clone)]
struct RpcState {
    tools: ToolSettings,
    tokens: Tokens,
    requests: mpsc::Sender<ToolRequest>,
    ingress: IngressSlot,
}

async fn rpc(State(state): State<RpcState>, request: Request) -> Response {
    let runtime = match state.tokens.native_caller(request.headers()) {
        Ok(runtime) => runtime,
        Err(status) => return status.into_response(),
    };
    let active_turn = state.ingress.lock().expect("ingress lock").stamp.turn;
    let limit = state.tools.limits.max_request_bytes;
    let body = match read_body(request, limit, state.tools.body_wait).await {
        Ok(body) => body,
        Err(refused) => return refused.status.into_response(),
    };
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return rpc_error(&Value::Null, RPC.codes.parse_error, "Invalid JSON");
    };
    let id = request.get("id");
    let method = request.get("method").and_then(Value::as_str);
    if request["jsonrpc"] != RPC.jsonrpc || method.is_none() {
        return rpc_error(
            id.unwrap_or(&Value::Null),
            RPC.codes.invalid_request,
            "Invalid request",
        );
    }
    let Some(id) = id.cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    if !(id.is_string() || id.is_i64()) {
        return rpc_error(
            &Value::Null,
            RPC.codes.invalid_request,
            "Invalid request ID",
        );
    }

    let result = match method {
        Some(m) if m == MCP.methods.initialize => {
            let version = request["params"]["protocolVersion"]
                .as_str()
                .and_then(|version| MCP.protocols.iter().find(|p| *p == version))
                .unwrap_or(&MCP.protocols[0]);
            json!({
                "protocolVersion": version,
                "serverInfo": {"name": MCP.server_name, "version": crate::APP_VERSION},
                "capabilities": {"tools": {}},
            })
        }
        Some(m) if m == MCP.methods.ping => json!({}),
        Some(m) if m == MCP.methods.tools_list => json!({"tools": tool_list()}),
        Some(m) if m == MCP.methods.tools_call => {
            let Some(name) = request["params"]["name"].as_str() else {
                return rpc_error(&id, RPC.codes.invalid_params, "Missing tool name");
            };
            let Some(definition) = MCP.tools.iter().find(|tool| tool.name == name) else {
                return rpc_error(&id, RPC.codes.invalid_params, "Unknown tool");
            };
            let arguments = request["params"]
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !arguments.is_object() {
                return rpc_error(
                    &id,
                    RPC.codes.invalid_params,
                    "Tool arguments must be an object",
                );
            }
            match active_turn {
                Some(generation) => {
                    call_tool(state, runtime, generation, handler(definition), arguments).await
                }
                None => tool_result(Err("This tool needs an active EVY turn".into())),
            }
        }
        _ => return rpc_error(&id, RPC.codes.method_not_found, "Method not supported"),
    };
    Json(json!({"jsonrpc": RPC.jsonrpc, "id": id, "result": result})).into_response()
}

/// The whole request body, within `limit` bytes and `wait`.
async fn read_body(request: Request, limit: usize, wait: Duration) -> Result<Bytes, Refused> {
    match tokio::time::timeout(wait, to_bytes(request.into_body(), limit)).await {
        Ok(Ok(body)) => Ok(body),
        Ok(Err(_)) => Err(Refused {
            status: StatusCode::PAYLOAD_TOO_LARGE,
            why: "oversized",
        }),
        Err(_) => Err(Refused {
            status: StatusCode::REQUEST_TIMEOUT,
            why: "slow_body",
        }),
    }
}

fn rpc_error(id: &Value, code: i64, message: &str) -> Response {
    Json(json!({"jsonrpc": RPC.jsonrpc, "id": id, "error": {"code": code, "message": message}}))
        .into_response()
}

async fn call_tool(
    state: RpcState,
    runtime: RuntimeKind,
    generation: u64,
    tool: Tool,
    arguments: Value,
) -> Value {
    let (reply, response) = oneshot::channel();
    let result = match state.requests.try_send(ToolRequest {
        runtime,
        generation,
        tool,
        arguments,
        reply,
    }) {
        Ok(()) => match tokio::time::timeout(state.tools.tool_wait, response).await {
            Ok(Ok(result)) => result,
            _ => Err("EVY did not respond to the tool call".into()),
        },
        Err(_) => Err("EVY is unavailable for this tool call".into()),
    };
    tool_result(result)
}

fn tool_result(result: Result<Value, String>) -> Value {
    match result {
        Ok(value) => json!({"content": [{"type": MCP.content_type, "text": value.to_string()}]}),
        Err(message) => {
            json!({"isError": true, "content": [{"type": MCP.content_type, "text": message}]})
        }
    }
}

/// The handler a declaration in `config/contracts/mcp.json` is bound to. The contract declares
/// each [`ToolAction`] exactly once; which calls may change schedules stays decided here.
fn handler(tool: &McpTool) -> Tool {
    match tool.action {
        ToolAction::Time => Tool::Time,
        ToolAction::List => Tool::List,
        ToolAction::Create => Tool::Change(Change::Create),
        ToolAction::Update => Tool::Change(Change::Update),
        ToolAction::Run => Tool::Change(Change::Run),
        ToolAction::Pause => Tool::Change(Change::Status(ScheduleStatus::Paused)),
        ToolAction::Resume => Tool::Change(Change::Status(ScheduleStatus::Active)),
        ToolAction::Remove => Tool::Change(Change::Status(ScheduleStatus::Removed)),
    }
}

fn tool_list() -> Vec<Value> {
    MCP.tools
        .iter()
        .map(|tool| {
            json!({
                "name": tool.name,
                "description": tool.description,
                "inputSchema": tool.input_schema,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use serde::Deserialize;

    use super::*;

    /// `config/fixtures/host/tools.json` (`url` and `tokens` feed [`McpEndpoint::fixture`]).
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        #[serde(rename = "url")]
        _url: serde::de::IgnoredAny,
        #[serde(rename = "tokens")]
        _tokens: serde::de::IgnoredAny,
        /// The private route's fixtures (`tools/permissions.rs`).
        #[serde(rename = "permissions")]
        _permissions: serde::de::IgnoredAny,
        /// An `Origin` header from a browser page, which the server refuses.
        foreign_origin: String,
        request_id: u64,
        content_type: String,
        schemas: Schemas,
    }

    /// What `tools/list` advertises for the schedule tools.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Schemas {
        create: ToolSchema,
        update: UpdateSchema,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ToolSchema {
        tool: String,
        required: Value,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct UpdateSchema {
        tool: String,
        required: Value,
        id_type: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../config/fixtures/host/tools.json")).unwrap()
    });

    fn list_request() -> Value {
        json!({"jsonrpc": RPC.jsonrpc, "method": MCP.methods.tools_list, "id": FX.request_id})
    }

    // Routing a call to the engine during a turn is covered by the engine tests.
    #[tokio::test]
    async fn lists_tools_only_for_an_authenticated_native_client() {
        let settings = Settings::defaults();
        let (server, _requests, _permissions) =
            ToolServer::start(&settings, LogSink::discard()).unwrap();
        let client = reqwest::Client::new();
        let url = server.endpoint(RuntimeKind::Pi).url().to_owned();
        let list = list_request();
        let post = || client.post(&url).bearer_auth(&server.tokens.pi);
        let unauthorized = client.post(&url).json(&list).send().await.unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        let forbidden = post()
            .header(header::ORIGIN, FX.foreign_origin.as_str())
            .json(&list)
            .send()
            .await
            .unwrap();
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
        let listed: Value = post()
            .json(&list)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let tools = listed["result"]["tools"].as_array().unwrap();
        let schema =
            |name: &str| &tools.iter().find(|tool| tool["name"] == name).unwrap()["inputSchema"];
        let want = &FX.schemas;
        let create = schema(&want.create.tool);
        let update = schema(&want.update.tool);
        assert!(create["properties"].get("id").is_none());
        assert_eq!(create["required"], want.create.required);
        assert_eq!(
            update["properties"]["id"]["type"],
            want.update.id_type.as_str()
        );
        assert_eq!(update["required"], want.update.required);
    }

    /// What the MCP route answers to `body`: the status, and the reply when there is one.
    async fn answer(server: &ToolServer, body: String) -> (StatusCode, Option<Value>) {
        let response = reqwest::Client::new()
            .post(server.endpoint(RuntimeKind::Pi).url())
            .bearer_auth(&server.tokens.pi)
            .header(header::CONTENT_TYPE, FX.content_type.as_str())
            .body(body)
            .send()
            .await
            .unwrap();
        let status = response.status();
        let text = response.text().await.unwrap();
        let reply = (!text.is_empty()).then(|| serde_json::from_str(&text).unwrap());
        (status, reply)
    }

    #[tokio::test]
    async fn initialize_agrees_on_a_supported_protocol_or_offers_the_newest() {
        let (server, _requests, _permissions) =
            ToolServer::start(&Settings::defaults(), LogSink::discard()).unwrap();
        let newest = MCP.protocols.iter().max().unwrap();
        let supported = (MCP.protocols.iter()).map(|p| (json!({"protocolVersion": p}), p));
        let others = [json!({"protocolVersion": "1999-01-01"}), json!({})];
        for (params, agreed) in supported.chain(others.map(|params| (params, newest))) {
            let body = json!({
                "jsonrpc": RPC.jsonrpc,
                "id": FX.request_id,
                "method": MCP.methods.initialize,
                "params": params,
            });
            let (status, reply) = answer(&server, body.to_string()).await;
            assert_eq!(status, StatusCode::OK);
            let result = &reply.unwrap()["result"];
            assert_eq!(result["protocolVersion"], *agreed, "{params}");
            assert_eq!(result["serverInfo"]["name"], MCP.server_name);
            assert_eq!(result["serverInfo"]["version"], crate::APP_VERSION);
            assert!(result["capabilities"]["tools"].is_object());
        }
    }

    #[tokio::test]
    async fn a_reply_carries_the_id_of_its_request() {
        let (server, _requests, _permissions) =
            ToolServer::start(&Settings::defaults(), LogSink::discard()).unwrap();
        for id in [json!(FX.request_id), json!("a")] {
            let ping = json!({"jsonrpc": RPC.jsonrpc, "id": id, "method": MCP.methods.ping});
            let (status, reply) = answer(&server, ping.to_string()).await;
            assert_eq!(status, StatusCode::OK);
            let want = json!({"jsonrpc": RPC.jsonrpc, "id": id, "result": {}});
            assert_eq!(reply, Some(want));
        }
    }

    #[tokio::test]
    async fn a_malformed_request_is_refused_under_its_id_when_that_is_usable() {
        let (server, _requests, _permissions) =
            ToolServer::start(&Settings::defaults(), LogSink::discard()).unwrap();
        let (ping, call, id) = (&MCP.methods.ping, &MCP.methods.tools_call, FX.request_id);
        let codes = &RPC.codes;
        let tool = &MCP.tools[0].name;
        for (body, answered, code) in [
            ("not json".to_owned(), Value::Null, codes.parse_error),
            (
                json!({"id": id, "method": ping}).to_string(),
                json!(id),
                codes.invalid_request,
            ),
            (
                json!({"jsonrpc": RPC.jsonrpc, "id": id}).to_string(),
                json!(id),
                codes.invalid_request,
            ),
            (
                json!({"jsonrpc": RPC.jsonrpc, "id": 1.5, "method": ping}).to_string(),
                Value::Null,
                codes.invalid_request,
            ),
            (
                json!({"jsonrpc": RPC.jsonrpc, "id": id, "method": "nope"}).to_string(),
                json!(id),
                codes.method_not_found,
            ),
            (
                json!({"jsonrpc": RPC.jsonrpc, "id": id, "method": call, "params": {}}).to_string(),
                json!(id),
                codes.invalid_params,
            ),
            (
                json!({
                    "jsonrpc": RPC.jsonrpc,
                    "id": id,
                    "method": call,
                    "params": {"name": tool, "arguments": []},
                })
                .to_string(),
                json!(id),
                codes.invalid_params,
            ),
        ] {
            let (status, reply) = answer(&server, body.clone()).await;
            let reply = reply.unwrap();
            assert_eq!(status, StatusCode::OK, "{body}");
            assert_eq!(reply["id"], answered, "{body}");
            assert_eq!(reply["error"]["code"], code, "{body}");
            assert!(reply.get("result").is_none(), "{body}");
        }
    }

    #[tokio::test]
    async fn a_notification_is_accepted_without_a_reply() {
        let (server, _requests, _permissions) =
            ToolServer::start(&Settings::defaults(), LogSink::discard()).unwrap();
        let body = json!({"jsonrpc": RPC.jsonrpc, "method": "notifications/initialized"});
        let answered = answer(&server, body.to_string()).await;
        assert_eq!(answered, (StatusCode::ACCEPTED, None));
    }
}
