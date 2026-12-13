//! EVY's local streamable HTTP MCP server, used by both runtime profiles.

use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::config::defaults::MCP;
use crate::config::endpoints::{Gateway, mcp_local_url, mcp_url};
use crate::config::{Settings, ToolSettings};
use crate::runtime::RuntimeKind;
use crate::schedule::ScheduleStatus;

const PROTOCOLS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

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
    tokens: Tokens,
    active_turn: ActiveGeneration,
    _shutdown: oneshot::Sender<()>,
}

/// Generation of the turn whose prompt is streaming, if any.
type ActiveGeneration = Arc<Mutex<Option<u64>>>;

impl ToolServer {
    /// Bind `bind` (loopback only) before the runtime profiles start. The gateway forwards to
    /// the host's loopback (Docker Desktop's host.docker.internal by default). The endpoint
    /// requires separate credentials for Pi and Hermes.
    pub(crate) fn start(settings: &Settings) -> Result<(Self, mpsc::Receiver<ToolRequest>)> {
        let bind = settings.host().tool_bind();
        let gateway = settings.docker().gateway().clone();
        let limits = settings.tools();
        anyhow::ensure!(
            bind.ip().is_loopback(),
            "the EVY tool server must bind a loopback address"
        );
        let listener =
            TcpListener::bind(bind).context("binding the EVY tool server on loopback")?;
        let local = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let tokens = Tokens {
            pi: Uuid::new_v4().simple().to_string(),
            hermes: Uuid::new_v4().simple().to_string(),
        };
        let (requests, receiver) = mpsc::channel(limits.pending_requests);
        let active_turn = ActiveGeneration::default();
        let router = Router::new()
            .route(&MCP.route, post(rpc))
            .with_state(RpcState {
                limits,
                tokens: tokens.clone(),
                requests,
                active_turn: active_turn.clone(),
            });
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
                active_turn,
                _shutdown: shutdown,
            },
            receiver,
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
    fn get(&self, runtime: RuntimeKind) -> &str {
        match runtime {
            RuntimeKind::Pi => &self.pi,
            RuntimeKind::Hermes => &self.hermes,
        }
    }

    fn authenticate(&self, headers: &HeaderMap) -> Option<RuntimeKind> {
        let candidate = headers
            .get(header::AUTHORIZATION)?
            .to_str()
            .ok()?
            .strip_prefix(MCP.authorization_scheme.as_str())?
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
}

#[derive(Clone)]
struct RpcState {
    limits: ToolSettings,
    tokens: Tokens,
    requests: mpsc::Sender<ToolRequest>,
    active_turn: ActiveGeneration,
}

async fn rpc(State(state): State<RpcState>, request: Request) -> Response {
    // These native clients never need an Origin or CORS. Reject cross-origin browser requests.
    if request.headers().contains_key(header::ORIGIN) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Some(runtime) = state.tokens.authenticate(request.headers()) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let active_turn = *state.active_turn.lock().expect("tool turn lock");
    let body = match tokio::time::timeout(
        state.limits.body_wait,
        to_bytes(request.into_body(), state.limits.max_request_bytes),
    )
    .await
    {
        Ok(Ok(body)) => body,
        Ok(Err(_)) => return StatusCode::PAYLOAD_TOO_LARGE.into_response(),
        Err(_) => return StatusCode::REQUEST_TIMEOUT.into_response(),
    };
    let Ok(request) = serde_json::from_slice::<Value>(&body) else {
        return rpc_error(Value::Null, -32700, "Invalid JSON");
    };
    let id = request.get("id");
    let method = request.get("method").and_then(Value::as_str);
    if request["jsonrpc"] != "2.0" || method.is_none() {
        return rpc_error(
            id.cloned().unwrap_or(Value::Null),
            -32600,
            "Invalid request",
        );
    }
    let Some(id) = id.cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    if !(id.is_string() || id.is_i64()) {
        return rpc_error(Value::Null, -32600, "Invalid request ID");
    }

    let result = match method {
        Some("initialize") => {
            let version = request["params"]["protocolVersion"]
                .as_str()
                .filter(|version| PROTOCOLS.contains(version))
                .unwrap_or(PROTOCOLS[0]);
            json!({
                "protocolVersion": version,
                "serverInfo": {"name": MCP.server_name, "version": crate::APP_VERSION},
                "capabilities": {"tools": {}},
            })
        }
        Some("ping") => json!({}),
        Some("tools/list") => json!({"tools": tool_list()}),
        Some("tools/call") => {
            let Some(name) = request["params"]["name"].as_str() else {
                return rpc_error(id, -32602, "Missing tool name");
            };
            let Some(definition) = TOOL_DEFINITIONS.iter().find(|tool| tool.name == name) else {
                return rpc_error(id, -32602, "Unknown tool");
            };
            let arguments = request["params"]
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            if !arguments.is_object() {
                return rpc_error(id, -32602, "Tool arguments must be an object");
            }
            match active_turn {
                Some(generation) => {
                    call_tool(state, runtime, generation, definition.tool, arguments).await
                }
                None => tool_result(Err("This tool needs an active EVY turn".into())),
            }
        }
        _ => return rpc_error(id, -32601, "Method not supported"),
    };
    Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response()
}

fn rpc_error(id: Value, code: i32, message: &str) -> Response {
    Json(json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}))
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
        Ok(()) => match tokio::time::timeout(state.limits.tool_wait, response).await {
            Ok(Ok(result)) => result,
            _ => Err("EVY did not respond to the tool call".into()),
        },
        Err(_) => Err("EVY is unavailable for this tool call".into()),
    };
    tool_result(result)
}

fn tool_result(result: Result<Value, String>) -> Value {
    match result {
        Ok(value) => json!({"content": [{"type": "text", "text": value.to_string()}]}),
        Err(message) => json!({"isError": true, "content": [{"type": "text", "text": message}]}),
    }
}

struct ToolDefinition {
    name: &'static str,
    description: &'static str,
    tool: Tool,
}

const TOOL_DEFINITIONS: [ToolDefinition; 8] = [
    ToolDefinition {
        name: "evy_time",
        description: "Get the current date, local time, IANA time zone and UTC time from EVY.",
        tool: Tool::Time,
    },
    ToolDefinition {
        name: "schedule_create",
        description: "Create a new schedule",
        tool: Tool::Change(Change::Create),
    },
    ToolDefinition {
        name: "schedule_update",
        description: "Edit an existing schedule by ID.",
        tool: Tool::Change(Change::Update),
    },
    ToolDefinition {
        name: "schedule_list",
        description: "List schedules.",
        tool: Tool::List,
    },
    ToolDefinition {
        name: "schedule_pause",
        description: "Pause a schedule.",
        tool: Tool::Change(Change::Status(ScheduleStatus::Paused)),
    },
    ToolDefinition {
        name: "schedule_resume",
        description: "Resume future occurrences of a schedule.",
        tool: Tool::Change(Change::Status(ScheduleStatus::Active)),
    },
    ToolDefinition {
        name: "schedule_remove",
        description: "Remove a schedule.",
        tool: Tool::Change(Change::Status(ScheduleStatus::Removed)),
    },
    ToolDefinition {
        name: "schedule_run",
        description: "Queue one immediate run of a schedule.",
        tool: Tool::Change(Change::Run),
    },
];

fn tool_list() -> Vec<Value> {
    TOOL_DEFINITIONS
        .iter()
        .map(|definition| {
            let schema = match definition.tool {
                Tool::Time | Tool::List => json!({"type": "object", "additionalProperties": false}),
                Tool::Change(change @ (Change::Create | Change::Update)) => {
                    let mut properties = json!({
                        "prompt": {"type": "string", "description": "Task for EVY to perform at each occurrence."},
                        "starts_at": {"type": "string", "description": "First due date and time in the given zone, in YYYY-MM-DDTHH:MM[:SS] form, without an offset."},
                        "time_zone": {"type": "string", "description": "IANA time zone, e.g. Australia/Sydney. Omit to use the host's time zone."},
                        "recurrence": {"type": "string", "enum": ["once", "hourly", "daily", "weekly"]},
                    });
                    let mut required = vec!["prompt", "starts_at", "recurrence"];
                    if change == Change::Update {
                        properties["id"] = json!({
                            "type": "string",
                            "description": "Existing schedule ID from schedule_list or schedule_create."
                        });
                        required.push("id");
                    }
                    json!({
                        "type": "object",
                        "properties": properties,
                        "required": required,
                        "additionalProperties": false,
                    })
                }
                Tool::Change(Change::Run | Change::Status(_)) => json!({
                    "type": "object",
                    "properties": {"id": {"type": "string", "description": "Schedule ID from schedule_create or schedule_list."}},
                    "required": ["id"],
                    "additionalProperties": false,
                }),
            };
            json!({"name": definition.name, "description": definition.description, "inputSchema": schema})
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Routing a call to the engine during a turn is covered by the engine tests.
    #[tokio::test]
    async fn lists_tools_only_for_an_authenticated_native_client() {
        let settings = crate::config::Settings::defaults();
        let (server, _requests) = ToolServer::start(&settings).unwrap();
        let client = reqwest::Client::new();
        let url = server.local_endpoint(RuntimeKind::Pi).url().to_owned();
        let list = json!({"jsonrpc": "2.0", "method": "tools/list", "id": 1});
        let post = || client.post(&url).bearer_auth(&server.tokens.pi);
        let unauthorized = client.post(&url).json(&list).send().await.unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        let forbidden = post()
            .header(header::ORIGIN, "https://example.test")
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
        let schema = |name| &tools.iter().find(|tool| tool["name"] == name).unwrap()["inputSchema"];
        let create = schema("schedule_create");
        let update = schema("schedule_update");
        assert!(create["properties"].get("id").is_none());
        assert_eq!(
            create["required"],
            json!(["prompt", "starts_at", "recurrence"])
        );
        assert_eq!(update["properties"]["id"]["type"], "string");
        assert_eq!(
            update["required"],
            json!(["prompt", "starts_at", "recurrence", "id"])
        );
    }
}
