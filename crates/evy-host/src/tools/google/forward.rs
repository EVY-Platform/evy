//! The routes that pass an agent's MCP requests on to Google's servers, each below the route of EVY's
//! own tools and behind the same token of the launch. EVY puts the account's access token in the place
//! of that one, and passes the request and the reply on as they are: a reply that streams keeps
//! streaming, and a question of Google's is for the agent.

use std::sync::{Arc, OnceLock};

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderName, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use axum::routing::post;
use evy_contracts::{MCP, RPC};
use serde::Deserialize;
use serde_json::Value;

use super::Google;
use crate::config::ToolSettings;
use crate::config::google::GOOGLE;
use crate::log::LogSink;
use crate::runtime::endpoints::below;
use crate::tools::ingress::{IngressSlot, Stamp, read_body, rpc_error, tools_caller, warn_once};

#[derive(Clone)]
pub(crate) struct ForwardState {
    pub tools: ToolSettings,
    pub ingress: IngressSlot,
    /// Set once the engine has its parts, before any agent runs.
    pub google: Arc<OnceLock<Arc<Google>>>,
    pub log: LogSink,
}

/// What EVY reads of a request: whether it calls a tool, and what a refusal answers to.
#[derive(Deserialize)]
struct Envelope {
    method: String,
    #[serde(default)]
    id: Value,
}

impl Envelope {
    /// `None`: it is no single request. A field that is there twice could mean another thing to Google.
    fn of(body: &[u8]) -> Option<Envelope> {
        // A list would fill the fields too.
        let object = body.trim_ascii_start().starts_with(b"{");
        object.then(|| serde_json::from_slice(body).ok()).flatten()
    }
}

pub(crate) fn router(state: ForwardState) -> Router {
    let mut router = Router::new();
    for name in GOOGLE.servers.keys() {
        let pass = move |State(state): State<ForwardState>, request: Request| async move {
            (pass_on(&state, name, request).await).unwrap_or_else(|refused| refused)
        };
        router = router.route(&below(&MCP.route, name), post(pass));
    }
    router.with_state(state)
}

/// `Err` is EVY's own answer.
async fn pass_on(state: &ForwardState, name: &str, request: Request) -> Result<Response, Response> {
    let caller = request.headers().clone();
    let came = allowed(state, &caller)?;
    let limit = state.tools.limits.max_request_bytes;
    let body = read_body(request, limit, state.tools.body_wait).await;
    let body = body.map_err(|refused| refused.status.into_response())?;
    let Some(Envelope { method, id }) = Envelope::of(&body) else {
        let (code, why) = (RPC.codes.invalid_request, "Invalid request");
        return Err(rpc_error(&Value::Null, code, why));
    };
    // Of the protocol before the one in `config/google.json`, in which Google cannot ask the owner and so
    // refuses each change. Hermes turns to it when its first request is not answered in time
    // (docs/upstream/hermes-mcp-questions.md); refused, it connects again.
    if method == MCP.methods.initialize {
        let why = format!("{name}: refused an agent that asked for the old protocol");
        warn_once(&state.ingress, &state.log, why);
        let why = format!("This server speaks protocol {} only", GOOGLE.protocol);
        return Err(rpc_error(&id, RPC.codes.method_not_found, &why));
    }
    let calls = method == MCP.methods.tools_call;
    let google = state.google.get();
    let google = google.ok_or_else(|| StatusCode::SERVICE_UNAVAILABLE.into_response())?;
    // The one the engine judges this launch's steps by, which another may have replaced.
    let account = state.ingress.lock().expect("ingress lock").account.clone();
    let failed = |why: &str| rpc_error(&id, RPC.codes.internal_error, why);
    let mut refused = None;
    loop {
        let token = google.token(account.as_deref(), came.turn, refused.as_deref());
        let token = token.await;
        let token = token.map_err(|e| {
            let line = format!("{name}: no access token: {}", e.cause());
            warn_once(&state.ingress, &state.log, line);
            failed(&e.to_string())
        })?;
        // The launch or the turn may have ended meanwhile.
        let now = allowed(state, &caller)?;
        if calls && (now.turn.is_none() || (now.launch, now.turn) != (came.launch, came.turn)) {
            return Err(failed("This tool needs an active EVY turn"));
        }
        let reply = google.ask(name, &caller, body.clone(), &token).await;
        let reply = reply.map_err(|lost| {
            let line = format!("{name}: {}", lost.cause);
            warn_once(&state.ingress, &state.log, line);
            failed(&lost.told(calls))
        })?;
        if reply.status() != StatusCode::UNAUTHORIZED {
            return Ok(streamed(reply));
        }
        // Google did nothing with it. The agent would take a 401 for one of its own token.
        if refused.replace(token).is_some() {
            let why = format!("{name}: Google refused a new access token");
            warn_once(&state.ingress, &state.log, why);
            return Err(failed(
                "Google refused EVY's access to the account. The owner can connect it again in EVY's Tools panel.",
            ));
        }
    }
}

fn allowed(state: &ForwardState, caller: &HeaderMap) -> Result<Stamp, Response> {
    tools_caller(&state.ingress, caller).map_err(|refused| refused.status.into_response())
}

/// A request that has no reply.
struct Lost {
    why: &'static str,
    /// For the log. It never holds what was sent.
    cause: String,
    /// It may have reached Google.
    sent: bool,
}

impl Lost {
    /// For the model.
    fn told(&self, calls: bool) -> String {
        if calls && self.sent {
            format!(
                "{}. The change may have been made. Do not repeat it: look whether it was, and tell the owner.",
                self.why
            )
        } else {
            format!("{}.", self.why)
        }
    }
}

impl Google {
    /// Sends the server `name` the request, once, and waits until its reply begins.
    async fn ask(
        &self,
        name: &str,
        caller: &HeaderMap,
        body: Bytes,
        token: &str,
    ) -> Result<reqwest::Response, Lost> {
        let url = self.settings.servers[name].url.clone();
        let request = (self.http.post(url).headers(passed(caller))).bearer_auth(token);
        let reply = tokio::time::timeout(self.settings.timing.reply, request.body(body).send());
        match reply.await {
            Ok(Ok(reply)) => Ok(reply),
            Ok(Err(e)) => Err(Lost {
                why: "The connection to Google failed",
                sent: !e.is_connect() && !e.is_builder(),
                cause: format!("{:#}", anyhow::Error::from(e.without_url())),
            }),
            Err(_) => Err(Lost {
                why: "Google did not answer in time",
                cause: "no answer in time".to_owned(),
                sent: true,
            }),
        }
    }
}

fn streamed(reply: reqwest::Response) -> Response {
    let (status, headers) = (reply.status(), passed(reply.headers()));
    (status, headers, Body::from_stream(reply.bytes_stream())).into_response()
}

/// The headers that go on, in both directions. The caller's own token is not among them.
fn passed(headers: &HeaderMap) -> HeaderMap {
    let goes_on = |name: &HeaderName| {
        [
            header::CONTENT_TYPE,
            header::ACCEPT,
            header::ACCEPT_LANGUAGE,
        ]
        .contains(name)
            || name.as_str().starts_with("mcp-")
    };
    (headers.iter())
        .filter(|(name, _)| goes_on(name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}
