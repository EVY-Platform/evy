//! EVY's local streamable HTTP MCP server, used by both runtime profiles, and the private
//! permission route beside it ([`permissions`]). The two share one loopback listener and the
//! active turn, and nothing else: each has its own route and its own credentials.

// The route is complete on its own. The engine refuses every call until the approval state
// decides them, so what only a decision uses is not read yet.
#[allow(dead_code)]
pub(crate) mod permissions;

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
use uuid::Uuid;

use self::permissions::{PermissionEndpoint, PermissionReceiver, PermissionState};
use crate::config::endpoints::{
    Gateway, mcp_local_url, mcp_url, permission_local_url, permission_url,
};
use crate::config::{Settings, ToolSettings};
use crate::contracts::{MCP, McpTool, RPC, ToolAction};
use crate::runtime::RuntimeKind;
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

/// How one runtime reaches the tool server and proves which runtime it is.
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

    /// The server's name in the runtime profiles.
    pub(crate) fn server_name(&self) -> &str {
        &MCP.server_name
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
        let f: serde_json::Value =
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
    /// How a container reaches this machine.
    gateway: Gateway,
    /// What a runtime's MCP client presents. The model can use it, so it opens the MCP route
    /// only.
    tokens: Tokens,
    /// What a runtime's gate presents on the permission route. Never the same as `tokens`.
    adapter_tokens: Tokens,
    active_turn: ActiveGeneration,
    _shutdown: oneshot::Sender<()>,
}

/// Generation of the turn whose prompt is streaming, if any.
type ActiveGeneration = Arc<Mutex<Option<u64>>>;

impl ToolServer {
    /// Bind `bind` (loopback only) before the runtime profiles start. The gateway forwards to
    /// the host's loopback (Docker Desktop's host.docker.internal by default). Each route
    /// requires separate credentials for Pi and Hermes, issued when this server starts. An
    /// adapter restart rewrites the gate file with that existing token.
    pub(crate) fn start(
        settings: &Settings,
    ) -> Result<(Self, mpsc::Receiver<ToolRequest>, PermissionReceiver)> {
        Self::bind(
            settings.host().tool_bind(),
            settings.docker().gateway().clone(),
            settings.tools(),
        )
    }

    fn bind(
        bind: SocketAddr,
        gateway: Gateway,
        tools: ToolSettings,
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
        let adapter_tokens = Tokens::fresh();
        let (requests, receiver) = mpsc::channel(tools.limits.pending_requests);
        let (permission_requests, permission_receiver) =
            mpsc::channel(tools.limits.pending_permissions);
        let active_turn = ActiveGeneration::default();
        let router = Router::new()
            .route(&MCP.route, post(rpc))
            .with_state(RpcState {
                tools,
                tokens: tokens.clone(),
                requests,
                active_turn: active_turn.clone(),
            })
            .merge(permissions::router(PermissionState {
                tools,
                tokens: adapter_tokens.clone(),
                requests: permission_requests,
                active_turn: active_turn.clone(),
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
                gateway,
                tokens,
                adapter_tokens,
                active_turn,
                _shutdown: shutdown,
            },
            receiver,
            permission_receiver,
        ))
    }

    /// The endpoint as a runtime container reaches it: the gateway on the listener's port.
    pub(crate) fn endpoint(&self, runtime: RuntimeKind) -> ToolEndpoint {
        ToolEndpoint {
            url: mcp_url(&self.gateway, self.local.port()).into(),
            token: self.tokens.get(runtime).to_owned(),
        }
    }

    /// The endpoint as a process on this machine reaches it: the listener itself.
    pub(crate) fn local_endpoint(&self, runtime: RuntimeKind) -> ToolEndpoint {
        ToolEndpoint {
            url: mcp_local_url(self.local).into(),
            token: self.tokens.get(runtime).to_owned(),
        }
    }

    /// The permission route as a runtime container's gate reaches it: the gateway on the
    /// listener's port, with the adapter credential of `runtime`.
    // Delivered to the gates by the runtime profiles, which the adapter integration writes.
    #[allow(dead_code)]
    pub(crate) fn permission_endpoint(&self, runtime: RuntimeKind) -> PermissionEndpoint {
        PermissionEndpoint::new(
            permission_url(&self.gateway, self.local.port()).into(),
            self.adapter_tokens.get(runtime).to_owned(),
        )
    }

    /// The permission route as a process on this machine reaches it: the listener itself.
    pub(crate) fn local_permission_endpoint(&self, runtime: RuntimeKind) -> PermissionEndpoint {
        PermissionEndpoint::new(
            permission_local_url(self.local).into(),
            self.adapter_tokens.get(runtime).to_owned(),
        )
    }

    /// Each request captures the generation that is active when it arrives. The actor compares
    /// it with the turn it then holds, so a call queued by an ended turn cannot reach the next.
    pub(crate) fn set_turn(&self, generation: Option<u64>) {
        *self.active_turn.lock().expect("tool turn lock") = generation;
    }
}

#[derive(Clone)]
struct Tokens {
    pi: String,
    hermes: String,
}

impl Tokens {
    /// New random credentials, one per runtime.
    fn fresh() -> Tokens {
        Tokens {
            pi: Uuid::new_v4().simple().to_string(),
            hermes: Uuid::new_v4().simple().to_string(),
        }
    }

    fn get(&self, runtime: RuntimeKind) -> &str {
        match runtime {
            RuntimeKind::Pi => &self.pi,
            RuntimeKind::Hermes => &self.hermes,
        }
    }

    /// The runtime whose credential the `Authorization` header carries under `scheme`, compared
    /// without stopping at the first difference.
    fn authenticate(&self, headers: &HeaderMap, scheme: &str) -> Option<RuntimeKind> {
        let candidate = headers
            .get(header::AUTHORIZATION)?
            .to_str()
            .ok()?
            .strip_prefix(scheme)?
            .strip_prefix(' ')?;
        RuntimeKind::ALL.into_iter().find(|kind| {
            let expected = self.get(*kind);
            candidate.len() == expected.len()
                && candidate
                    .bytes()
                    .zip(expected.bytes())
                    .fold(0, |difference, (a, b)| difference | (a ^ b))
                    == 0
        })
    }

    /// Only native clients can call either route. Reject browser origins before checking
    /// the credential against this route's own token set.
    fn native_caller(&self, headers: &HeaderMap, scheme: &str) -> Result<RuntimeKind, StatusCode> {
        if headers.contains_key(header::ORIGIN) {
            return Err(StatusCode::FORBIDDEN);
        }
        self.authenticate(headers, scheme)
            .ok_or(StatusCode::UNAUTHORIZED)
    }
}

#[derive(Clone)]
struct RpcState {
    tools: ToolSettings,
    tokens: Tokens,
    requests: mpsc::Sender<ToolRequest>,
    active_turn: ActiveGeneration,
}

async fn rpc(State(state): State<RpcState>, request: Request) -> Response {
    let runtime = match state
        .tokens
        .native_caller(request.headers(), &MCP.authorization_scheme)
    {
        Ok(runtime) => runtime,
        Err(status) => return status.into_response(),
    };
    let active_turn = *state.active_turn.lock().expect("tool turn lock");
    let limit = state.tools.limits.max_request_bytes;
    let body = match read_body(request, limit, state.tools.body_wait).await {
        Ok(body) => body,
        Err(status) => return status.into_response(),
    };
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return rpc_error(Value::Null, RPC.codes.parse_error, "Invalid JSON");
    };
    let id = request.get("id");
    let method = request.get("method").and_then(Value::as_str);
    if request["jsonrpc"] != RPC.jsonrpc.as_str() || method.is_none() {
        return rpc_error(
            id.cloned().unwrap_or(Value::Null),
            RPC.codes.invalid_request,
            "Invalid request",
        );
    }
    let Some(id) = id.cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    if !(id.is_string() || id.is_i64()) {
        return rpc_error(Value::Null, RPC.codes.invalid_request, "Invalid request ID");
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
                return rpc_error(id, RPC.codes.invalid_params, "Missing tool name");
            };
            let Some(definition) = MCP.tools.iter().find(|tool| tool.name == name) else {
                return rpc_error(id, RPC.codes.invalid_params, "Unknown tool");
            };
            let arguments = request["params"]
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !arguments.is_object() {
                return rpc_error(
                    id,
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
        _ => return rpc_error(id, RPC.codes.method_not_found, "Method not supported"),
    };
    Json(json!({"jsonrpc": RPC.jsonrpc, "id": id, "result": result})).into_response()
}

/// The whole request body, within `limit` bytes and `wait`. `Err` is the status that refuses it.
async fn read_body(request: Request, limit: usize, wait: Duration) -> Result<Bytes, StatusCode> {
    match tokio::time::timeout(wait, to_bytes(request.into_body(), limit)).await {
        Ok(Ok(body)) => Ok(body),
        Ok(Err(_)) => Err(StatusCode::PAYLOAD_TOO_LARGE),
        Err(_) => Err(StatusCode::REQUEST_TIMEOUT),
    }
}

fn rpc_error(id: Value, code: i64, message: &str) -> Response {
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
        let settings = crate::config::Settings::defaults();
        let (server, _requests, _permissions) = ToolServer::start(&settings).unwrap();
        let client = reqwest::Client::new();
        let url = server.local_endpoint(RuntimeKind::Pi).url().to_owned();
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

    /// Every response the tool server gave at the starting revision, byte for byte as JSON
    /// (`config/fixtures/host/compat/mcp.json`).
    #[tokio::test]
    async fn responses_match_the_recorded_protocol() {
        let golden: Value = serde_json::from_str(include_str!(
            "../../../config/fixtures/host/compat/mcp.json"
        ))
        .unwrap();
        let settings = crate::config::Settings::defaults();
        let (server, _requests, _permissions) = ToolServer::start(&settings).unwrap();
        let client = reqwest::Client::new();
        let url = server.local_endpoint(RuntimeKind::Pi).url().to_owned();
        let requests = golden["inputs"]["requests"].as_object().unwrap();
        assert_eq!(
            requests.len(),
            golden["responses"].as_object().unwrap().len()
        );
        for (name, request) in requests {
            let body = match request {
                Value::String(raw) => raw.clone(),
                other => other.to_string(),
            };
            let response = client
                .post(&url)
                .bearer_auth(&server.tokens.pi)
                .header(header::CONTENT_TYPE, FX.content_type.as_str())
                .body(body)
                .send()
                .await
                .unwrap();
            let want = &golden["responses"][name];
            assert_eq!(response.status().as_u16(), want["http_status"], "{name}");
            let text = response.text().await.unwrap();
            let mut got: Value = if text.is_empty() {
                Value::Null
            } else {
                serde_json::from_str(&text).unwrap()
            };
            if let Some(version) = got.pointer_mut("/result/serverInfo/version") {
                assert_eq!(version, crate::APP_VERSION);
                *version = want["body"]["result"]["serverInfo"]["version"].clone();
            }
            assert_eq!(got, want["body"], "{name}");
        }
        let statuses = &golden["http_statuses"];
        let list = list_request();
        let unauthorized = client.post(&url).json(&list).send().await.unwrap();
        assert_eq!(
            unauthorized.status().as_u16(),
            statuses["missing_or_wrong_bearer"]
        );
        let forbidden = client
            .post(&url)
            .bearer_auth(&server.tokens.pi)
            .header(header::ORIGIN, FX.foreign_origin.as_str())
            .json(&list)
            .send()
            .await
            .unwrap();
        assert_eq!(
            forbidden.status().as_u16(),
            statuses["origin_header_present"]
        );
    }
}
