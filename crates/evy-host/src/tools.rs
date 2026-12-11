//! EVY's local streamable HTTP MCP server, used by both runtime profiles.

use std::net::{Ipv4Addr, TcpListener};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result};
use axum::body::to_bytes;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

use crate::runtime::RuntimeKind;
use crate::schedule::ScheduleStatus;

pub(crate) const SERVER_NAME: &str = "evy-schedule";
const MAX_REQUEST_BYTES: usize = 64 * 1024;
const BODY_WAIT: Duration = Duration::from_secs(10);
const TOOL_WAIT: Duration = Duration::from_secs(30);
const PROTOCOLS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];

/// One authenticated invocation. The engine binds it to the active turn and owns its effects.
pub(crate) struct ToolRequest {
    pub runtime: RuntimeKind,
    /// Generation of the turn that was active when the call arrived.
    pub turn: u64,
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
        format!("Bearer {}", self.token)
    }

    #[cfg(test)]
    pub(crate) fn fixture() -> Self {
        Self {
            url: "http://host.docker.internal:4321/mcp".into(),
            token: "secret".into(),
        }
    }
}

pub(crate) struct ToolServer {
    port: u16,
    tokens: Tokens,
    active_turn: ActiveTurn,
    _shutdown: oneshot::Sender<()>,
}

/// Generation of the turn whose prompt is streaming, if any.
type ActiveTurn = Arc<Mutex<Option<u64>>>;

impl ToolServer {
    /// Bind before the runtime profiles start. Docker Desktop forwards host.docker.internal to
    /// the host's loopback. The endpoint requires separate credentials for Pi and Hermes.
    pub(crate) fn start() -> Result<(Self, mpsc::Receiver<ToolRequest>)> {
        let runtime = tokio::runtime::Handle::try_current().context("starting the tool server")?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .context("binding the EVY tool server on loopback")?;
        let port = listener.local_addr()?.port();
        listener.set_nonblocking(true)?;
        let listener = tokio::net::TcpListener::from_std(listener)?;
        let tokens = Tokens {
            pi: Uuid::new_v4().simple().to_string(),
            hermes: Uuid::new_v4().simple().to_string(),
        };
        let (requests, receiver) = mpsc::channel(16);
        let active_turn = ActiveTurn::default();
        let router = Router::new().route("/mcp", post(rpc)).with_state(RpcState {
            tokens: tokens.clone(),
            requests,
            active_turn: active_turn.clone(),
        });
        let (shutdown, closed) = oneshot::channel();
        runtime.spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async {
                    let _ = closed.await;
                })
                .await;
        });
        Ok((
            Self {
                port,
                tokens,
                active_turn,
                _shutdown: shutdown,
            },
            receiver,
        ))
    }

    /// The endpoint as a runtime container reaches it.
    pub(crate) fn endpoint(&self, runtime: RuntimeKind) -> ToolEndpoint {
        self.endpoint_at("host.docker.internal", runtime)
    }

    /// The endpoint as a process on this machine reaches it.
    pub(crate) fn local_endpoint(&self, runtime: RuntimeKind) -> ToolEndpoint {
        self.endpoint_at("127.0.0.1", runtime)
    }

    fn endpoint_at(&self, host: &str, runtime: RuntimeKind) -> ToolEndpoint {
        ToolEndpoint {
            url: format!("http://{host}:{}/mcp", self.port),
            token: self.tokens.get(runtime).to_owned(),
        }
    }

    /// Each request captures the generation that is active when it arrives. The actor compares
    /// it with the turn it then holds, so a call queued by an ended turn cannot reach the next.
    pub(crate) fn set_turn(&self, turn: Option<u64>) {
        *self.active_turn.lock().expect("tool turn lock") = turn;
    }
}

impl Drop for ToolServer {
    fn drop(&mut self) {
        self.set_turn(None);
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
            .strip_prefix("Bearer ")?;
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
    tokens: Tokens,
    requests: mpsc::Sender<ToolRequest>,
    active_turn: ActiveTurn,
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
    let body =
        match tokio::time::timeout(BODY_WAIT, to_bytes(request.into_body(), MAX_REQUEST_BYTES))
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
                "serverInfo": {"name": SERVER_NAME, "version": crate::APP_VERSION},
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
                Some(turn) => call_tool(state, runtime, turn, definition.tool, arguments).await,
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
    turn: u64,
    tool: Tool,
    arguments: Value,
) -> Value {
    let (reply, response) = oneshot::channel();
    let result = match state.requests.try_send(ToolRequest {
        runtime,
        turn,
        tool,
        arguments,
        reply,
    }) {
        Ok(()) => match tokio::time::timeout(TOOL_WAIT, response).await {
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

const TOOL_DEFINITIONS: [ToolDefinition; 7] = [
    ToolDefinition {
        name: "evy_time",
        description: "Get the current date, local time, IANA time zone and UTC time from EVY.",
        tool: Tool::Time,
    },
    ToolDefinition {
        name: "schedule_create",
        description: "When the user asks to schedule a task, save a prompt in this chat. When the user asks to edit a schedule, supply its ID to update it.",
        tool: Tool::Change(Change::Create),
    },
    ToolDefinition {
        name: "schedule_list",
        description: "List EVY schedules and their IDs.",
        tool: Tool::List,
    },
    ToolDefinition {
        name: "schedule_pause",
        description: "Pause a schedule when the user asks to stop its upcoming runs temporarily.",
        tool: Tool::Change(Change::Status(ScheduleStatus::Paused)),
    },
    ToolDefinition {
        name: "schedule_resume",
        description: "Resume future occurrences of a paused schedule when the user asks.",
        tool: Tool::Change(Change::Status(ScheduleStatus::Active)),
    },
    ToolDefinition {
        name: "schedule_remove",
        description: "Remove a schedule when the user asks to delete it.",
        tool: Tool::Change(Change::Status(ScheduleStatus::Removed)),
    },
    ToolDefinition {
        name: "schedule_run",
        description: "Queue one immediate run of a schedule when the user asks to run it now.",
        tool: Tool::Change(Change::Run),
    },
];

fn tool_list() -> Vec<Value> {
    TOOL_DEFINITIONS
        .iter()
        .map(|definition| {
            let schema = match definition.tool {
                Tool::Time | Tool::List => json!({"type": "object", "additionalProperties": false}),
                Tool::Change(Change::Create) => json!({
                    "type": "object",
                    "properties": {
                        "id": {"type": "string", "description": "Existing schedule ID when editing. Omit for a new schedule."},
                        "prompt": {"type": "string", "description": "Task for EVY to perform at each occurrence."},
                        "starts_at": {"type": "string", "description": "First due date and time in the given zone, in YYYY-MM-DDTHH:MM[:SS] form, without an offset."},
                        "time_zone": {"type": "string", "description": "IANA time zone, e.g. Australia/Sydney. Omit to use the host's time zone."},
                        "recurrence": {"type": "string", "enum": ["once", "hourly", "daily", "weekly"]},
                    },
                    "required": ["prompt", "starts_at", "recurrence"],
                    "additionalProperties": false,
                }),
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

    #[tokio::test]
    async fn discovers_tools_and_routes_authenticated_calls_during_a_turn() {
        let (server, mut requests) = ToolServer::start().unwrap();
        let from_container = server.endpoint(RuntimeKind::Pi);
        let expected = format!("http://host.docker.internal:{}/mcp", server.port);
        assert_eq!(from_container.url(), expected);
        let client = reqwest::Client::new();
        let url = format!("http://127.0.0.1:{}/mcp", server.port);
        let list = json!({"jsonrpc": "2.0", "method": "tools/list", "id": 1});
        let post = |runtime: RuntimeKind| client.post(&url).bearer_auth(server.tokens.get(runtime));
        let unauthorized = client.post(&url).json(&list).send().await.unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        let forbidden = post(RuntimeKind::Pi)
            .header(header::ORIGIN, "https://example.test")
            .json(&list)
            .send()
            .await
            .unwrap();
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
        let listed: Value = post(RuntimeKind::Pi)
            .json(&list)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(listed["result"]["tools"].as_array().unwrap().len(), 7);
        assert!(
            listed["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .any(|tool| {
                    tool["name"] == "schedule_create" && tool["inputSchema"]["type"] == "object"
                })
        );

        let call = json!({"jsonrpc": "2.0", "method": "tools/call", "params": {"name": "schedule_list"}, "id": 2});
        let no_turn: Value = post(RuntimeKind::Pi)
            .json(&call)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(no_turn["result"]["isError"], true);
        assert!(requests.try_recv().is_err());

        server.set_turn(Some(7));
        let response = post(RuntimeKind::Pi).json(&call).send();
        let actor = async {
            let request = tokio::time::timeout(Duration::from_secs(2), requests.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(request.runtime, RuntimeKind::Pi);
            assert_eq!(request.turn, 7);
            assert_eq!(request.tool, Tool::List);
            assert_eq!(request.arguments, json!({}));
            request.reply.send(Ok(json!({"schedules": []}))).unwrap();
        };
        let (response, ()) = tokio::join!(response, actor);
        let result: Value = response.unwrap().json().await.unwrap();
        assert_eq!(result["result"]["content"][0]["text"], "{\"schedules\":[]}");
    }
}
