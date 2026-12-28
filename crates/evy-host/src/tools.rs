//! EVY's local streamable HTTP MCP server, used by both runtime profiles, and the private
//! permission route beside it ([`permissions`]). The two share one loopback listener and the
//! active turn, and nothing else: each has its own route and its own credentials. Below the first
//! are the routes to Google's MCP servers ([`google::forward`]).

pub(crate) mod google;
pub(crate) mod ingress;
pub(crate) mod permissions;

use std::net::{SocketAddr, TcpListener};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Json, Router, routing::post};
use evy_contracts::schedule::ScheduleStatus;
use evy_contracts::{APP_VERSION, MCP, McpTool, RPC, ToolAction};
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};

use self::google::Google;
use self::google::forward::{self, ForwardState};
use self::ingress::{IngressSlot, Stamp, Tokens, read_body, rpc_error, tools_caller};
#[cfg(feature = "test-support")]
use self::permissions::HookRequest;
use self::permissions::{PermissionReceiver, PermissionState};
use crate::config::endpoints::{mcp_url, permission_url};
use crate::config::{Component, Settings, ToolSettings};
use crate::log::LogSink;
use crate::runtime::endpoints::{HookEndpoint, LaunchEndpoints, ToolEndpoint};

/// One authenticated invocation. The engine binds it to the active turn and owns its effects.
pub(crate) struct ToolRequest {
    /// What the engine had published when the call arrived.
    pub stamp: Stamp,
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

impl Change {
    /// The name its tool is declared with.
    pub(crate) fn name(self) -> &'static str {
        (MCP.tools.iter())
            .find(|tool| handler(tool) == Tool::Change(self))
            .map(|tool| tool.name.as_str())
            .expect("the contract declares every action")
    }
}

pub(crate) struct ToolServer {
    /// The bound listener (loopback, port assigned by the OS unless configured).
    local: SocketAddr,
    ingress: IngressSlot,
    google: Arc<OnceLock<Arc<Google>>>,
    /// The queue of the permission route, without keeping it open.
    #[cfg(feature = "test-support")]
    permission_queue: mpsc::WeakSender<HookRequest>,
    /// Dropping the server closes both routes.
    _stop: DropGuard,
}

impl ToolServer {
    /// Bind the loopback listener before the runtime profiles start. The runtimes run on this
    /// machine and reach it directly.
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
        let ingress = IngressSlot::default();
        let google = Arc::default();
        let (requests, receiver) = mpsc::channel(tools.limits.pending_requests);
        let (permission_requests, permission_receiver) =
            mpsc::channel(tools.limits.pending_permissions);
        #[cfg(feature = "test-support")]
        let permission_queue = permission_requests.downgrade();
        let router = Router::new()
            .route(&MCP.route, post(rpc))
            .with_state(RpcState {
                tools,
                requests,
                ingress: ingress.clone(),
            })
            .merge(permissions::router(PermissionState {
                tools,
                ingress: ingress.clone(),
                requests: permission_requests,
                log: log.clone(),
            }))
            .merge(forward::router(ForwardState {
                tools,
                ingress: ingress.clone(),
                google: Arc::clone(&google),
                log: log.clone(),
            }));
        let stop = CancellationToken::new();
        let stopped = stop.clone().cancelled_owned();
        tokio::spawn(async move {
            let served = axum::serve(listener, router)
                .with_graceful_shutdown(stopped)
                .await;
            // However this task ends, both request queues close with it, which ends the engine.
            if let Err(e) = served {
                log.error(
                    Component::Engine,
                    format!("the EVY tool server failed: {e}"),
                );
            }
        });
        Ok((
            Self {
                local,
                ingress,
                google,
                #[cfg(feature = "test-support")]
                permission_queue,
                _stop: stop.drop_guard(),
            },
            receiver,
            permission_receiver,
        ))
    }

    /// Fresh tokens for the launch `launch`: one for its hook and one for its model's tools. Those of
    /// any earlier launch stop opening either route at once.
    pub(crate) fn issue_launch(&self, launch: u64) -> LaunchEndpoints {
        let mut ingress = self.ingress.lock().expect("ingress lock");
        let endpoints = endpoints(self.local, ingress.tokens.insert(Tokens::fresh()));
        ingress.stamp = Stamp {
            launch,
            ..Stamp::default()
        };
        ingress.account = None;
        ingress.refused.clear();
        endpoints
    }

    /// The launch that just got its tokens has the Google account `address`. Its requests to Google are
    /// for that one only.
    pub(crate) fn lend_account(&self, address: Option<String>) {
        self.ingress.lock().expect("ingress lock").account = address;
    }

    /// Fresh tokens for the launch `launch` of an agent that is tried beside the one that runs, whose own
    /// stay.
    pub(crate) fn issue_trial(&self, launch: u64) -> LaunchEndpoints {
        let mut ingress = self.ingress.lock().expect("ingress lock");
        let (_, tokens) = ingress.trial.insert((launch, Tokens::fresh()));
        endpoints(self.local, tokens)
    }

    pub(crate) fn revoke_trial(&self) {
        self.ingress.lock().expect("ingress lock").trial = None;
    }

    /// Where the current launch reaches EVY, when one holds tokens.
    #[cfg(feature = "test-support")]
    pub(crate) fn launch_watch(&self) -> Box<dyn Fn() -> Option<LaunchEndpoints> + Send + Sync> {
        let (ingress, local) = (self.ingress.clone(), self.local);
        Box::new(move || {
            let ingress = ingress.lock().expect("ingress lock");
            Some(endpoints(local, ingress.tokens.as_ref()?))
        })
    }

    /// How many calls on the permission route wait for the engine to take them.
    #[cfg(feature = "test-support")]
    pub(crate) fn queued_watch(&self) -> Box<dyn Fn() -> usize + Send + Sync> {
        let queue = self.permission_queue.clone();
        Box::new(move || {
            (queue.upgrade()).map_or(0, |queue| queue.max_capacity() - queue.capacity())
        })
    }

    /// Moves the launch and the turn that calls are stamped with, until the engine publishes them again.
    #[cfg(feature = "test-support")]
    pub(crate) fn stamp_shift(&self) -> Box<dyn Fn(i64, i64) + Send + Sync> {
        let ingress = self.ingress.clone();
        Box::new(move |launch, turn| {
            let stamp = &mut ingress.lock().expect("ingress lock").stamp;
            stamp.launch = stamp.launch.wrapping_add_signed(launch);
            stamp.turn = stamp.turn.map(|now| now.wrapping_add_signed(turn));
        })
    }

    /// `launch`'s tokens stop opening the routes. A later launch's stay.
    pub(crate) fn revoke_launch(&self, launch: u64) {
        let mut ingress = self.ingress.lock().expect("ingress lock");
        if ingress.stamp.launch == launch {
            ingress.tokens = None;
        }
    }

    /// The account that the routes to Google's servers use.
    pub(crate) fn use_google(&self, google: Arc<Google>) {
        self.google.get_or_init(|| google);
    }

    /// The clock the deadline of a check is set by: the engine's, which holds it to that.
    pub(crate) fn keep_time(&self, now: impl Fn() -> Instant + Send + 'static) {
        self.ingress.lock().expect("ingress lock").now = Box::new(now);
    }

    /// Each request is stamped with what the engine publishes here when it arrives. The engine
    /// compares the stamp with what it holds when it acts, so a call queued by an ended turn or
    /// before an open started reaches neither.
    pub(crate) fn publish(&self, change: impl FnOnce(&mut Stamp)) {
        change(&mut self.ingress.lock().expect("ingress lock").stamp);
    }
}

fn endpoints(local: SocketAddr, tokens: &Tokens) -> LaunchEndpoints {
    LaunchEndpoints {
        hook: HookEndpoint::new(permission_url(local), &tokens.hook),
        tools: Some(ToolEndpoint::new(mcp_url(local), &tokens.tools)),
    }
}

#[derive(Clone)]
struct RpcState {
    tools: ToolSettings,
    requests: mpsc::Sender<ToolRequest>,
    ingress: IngressSlot,
}

async fn rpc(State(state): State<RpcState>, request: Request) -> Response {
    let stamp = match tools_caller(&state.ingress, request.headers()) {
        Ok(stamp) => stamp,
        Err(refused) => return refused.status.into_response(),
    };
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
                "serverInfo": {"name": MCP.server_name, "version": APP_VERSION},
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
            if stamp.turn.is_some() {
                call_tool(state, stamp, handler(definition), arguments).await
            } else {
                tool_result(Err("This tool needs an active EVY turn".into()))
            }
        }
        _ => return rpc_error(&id, RPC.codes.method_not_found, "Method not supported"),
    };
    Json(json!({"jsonrpc": RPC.jsonrpc, "id": id, "result": result})).into_response()
}

async fn call_tool(state: RpcState, stamp: Stamp, tool: Tool, arguments: Value) -> Value {
    let (reply, response) = oneshot::channel();
    let result = match state.requests.try_send(ToolRequest {
        stamp,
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

    use axum::http::header;
    use serde::Deserialize;

    use super::*;

    /// `config/fixtures/host/tools.json` (`url` and `tokens` feed [`ToolEndpoint::fixture`]).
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
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../config/fixtures/host/tools.json")).unwrap()
    });

    // Routing a call to the engine during a turn is covered by the engine tests.
    #[tokio::test]
    async fn only_an_authenticated_native_client_may_list_the_tools() {
        let settings = Settings::defaults();
        let (server, _requests, _permissions) =
            ToolServer::start(&settings, LogSink::discard()).unwrap();
        let client = reqwest::Client::new();
        let endpoint = server.issue_launch(FX.request_id).tools.unwrap();
        let url = endpoint.url();
        let list =
            json!({"jsonrpc": RPC.jsonrpc, "method": MCP.methods.tools_list, "id": FX.request_id});
        let post = || (client.post(url)).header(header::AUTHORIZATION, endpoint.authorization());
        let unauthorized = client.post(url).json(&list).send().await.unwrap();
        assert_eq!(unauthorized.status(), StatusCode::UNAUTHORIZED);
        let forbidden = post()
            .header(header::ORIGIN, FX.foreign_origin.as_str())
            .json(&list)
            .send()
            .await
            .unwrap();
        assert_eq!(forbidden.status(), StatusCode::FORBIDDEN);
        let (status, listed) = answer(&server, list.to_string()).await;
        assert_eq!(status, StatusCode::OK);
        let tools = &listed.unwrap()["result"]["tools"];
        assert_eq!(tools.as_array().unwrap().len(), MCP.tools.len());
    }

    /// The engine stops when its queues close, so a server that is gone must close them.
    #[tokio::test]
    async fn a_server_that_stops_closes_both_request_queues() {
        let settings = Settings::defaults();
        let (server, mut requests, mut permissions) =
            ToolServer::start(&settings, LogSink::discard()).unwrap();
        drop(server);
        assert!(requests.recv().await.is_none());
        assert!(permissions.recv().await.is_none());
    }

    /// What the MCP route answers to `body`: the status, and the reply when there is one.
    async fn answer(server: &ToolServer, body: String) -> (StatusCode, Option<Value>) {
        let endpoint = server.issue_launch(FX.request_id).tools.unwrap();
        let response = reqwest::Client::new()
            .post(endpoint.url())
            .header(header::AUTHORIZATION, endpoint.authorization())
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
            assert_eq!(result["serverInfo"]["version"], APP_VERSION);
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
