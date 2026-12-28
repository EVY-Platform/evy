//! What the routes share as a request comes in: the active turn's stamp, the check of a credential,
//! the bounded read of a body, and the error of JSON-RPC.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Json;
use axum::body::{Bytes, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse as _, Response};
use evy_contracts::{MCP, PREFLIGHT, RPC};
use serde_json::{Value, json};
use tokio::time::Instant;

use crate::config::Component;
use crate::fresh::secret;
use crate::log::LogSink;

/// What the engine had published when a request's token was checked, before its body was read.
///
/// The engine compares it with what it holds when it acts: a call authenticated under an older
/// launch reaches nothing, and neither does a check from outside the turn or an attach from before
/// the open. A report needs only its launch, so one that arrives after its turn still counts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Stamp {
    /// The launch the token was issued for.
    pub launch: u64,
    /// The generation of the turn whose prompt was streaming.
    pub turn: Option<u64>,
    /// The latest session open the engine started.
    pub open: u64,
}

/// What every route stamps a request with when it arrives, as the engine published it.
pub(super) type IngressSlot = Arc<Mutex<Ingress>>;

pub(super) struct Ingress {
    /// Reads the engine's clock.
    pub now: Box<dyn Fn() -> Instant + Send>,
    /// The credentials of the launch that runs now. `None`: no route opens.
    pub tokens: Option<Tokens>,
    pub stamp: Stamp,
    /// The address of the Google account that the launch has.
    pub account: Option<String>,
    /// The launch of an agent that is tried beside the one that runs, with its credentials.
    pub trial: Option<(u64, Tokens)>,
    /// What [`warn_once`] logged since that launch started.
    pub logged: HashSet<String>,
}

/// What one launch presents, each on its own routes. The model can use the token of the MCP routes, EVY's
/// own and Google's, so that one opens nothing else.
pub(super) struct Tokens {
    pub hook: String,
    pub tools: String,
}

impl Tokens {
    pub(super) fn fresh() -> Tokens {
        Tokens {
            hook: secret(),
            tools: secret(),
        }
    }
}

impl Default for Ingress {
    fn default() -> Ingress {
        Ingress {
            now: Box::new(Instant::now),
            tokens: None,
            stamp: Stamp::default(),
            account: None,
            trial: None,
            logged: HashSet::new(),
        }
    }
}

/// Logs `line` the first time in each launch: an agent repeats a call that was refused.
pub(super) fn warn_once(ingress: &IngressSlot, log: &LogSink, line: String) {
    let shown = format!("{line} (logged once per launch)");
    if ingress.lock().expect("ingress lock").logged.insert(line) {
        log.warn(Component::Engine, shown);
    }
}

/// A request refused before anything acts on it.
pub(super) struct Refused {
    pub status: StatusCode,
    /// The reason word the permission route logs.
    pub why: &'static str,
}

/// The stamp of a hook whose token the `Authorization` header carries.
pub(super) fn hook_caller(ingress: &IngressSlot, headers: &HeaderMap) -> Result<Stamp, Refused> {
    caller(ingress, headers, &PREFLIGHT.authorization_scheme, |t| {
        &t.hook
    })
}

/// The stamp of a model's MCP client, by the same rules.
pub(super) fn tools_caller(ingress: &IngressSlot, headers: &HeaderMap) -> Result<Stamp, Refused> {
    caller(ingress, headers, &MCP.authorization_scheme, |t| &t.tools)
}

/// Compared without stopping at the first difference.
fn caller(
    ingress: &IngressSlot,
    headers: &HeaderMap,
    scheme: &str,
    token: impl Fn(&Tokens) -> &str,
) -> Result<Stamp, Refused> {
    refuse_browser(headers).map_err(|status| Refused {
        status,
        why: "browser_origin",
    })?;
    let candidate = bearer(headers, scheme);
    let ingress = ingress.lock().expect("ingress lock");
    let presents = |tokens: &Tokens| candidate.is_some_and(|c| same_secret(c, token(tokens)));
    if ingress.tokens.as_ref().is_some_and(presents) {
        return Ok(ingress.stamp);
    }
    // It has no turn, and its number is no running launch's: all it can do is attach.
    let trial = (ingress.trial.as_ref()).filter(|(_, tokens)| presents(tokens));
    trial.map_or(
        Err(Refused {
            status: StatusCode::UNAUTHORIZED,
            why: "wrong_token",
        }),
        |(launch, _)| {
            Ok(Stamp {
                launch: *launch,
                ..Stamp::default()
            })
        },
    )
}

/// Only native clients can call a route: a request from a browser page is refused before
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

pub(super) fn same_secret(candidate: &str, expected: &str) -> bool {
    candidate.len() == expected.len()
        && candidate
            .bytes()
            .zip(expected.bytes())
            .fold(0, |difference, (a, b)| difference | (a ^ b))
            == 0
}

/// The whole request body, within `limit` bytes and `wait`.
pub(super) async fn read_body(
    request: Request,
    limit: usize,
    wait: Duration,
) -> Result<Bytes, Refused> {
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

/// The answer to the request `id` that says why it was not done.
pub(super) fn rpc_error(id: &Value, code: i64, message: &str) -> Response {
    Json(json!({"jsonrpc": RPC.jsonrpc, "id": id, "error": {"code": code, "message": message}}))
        .into_response()
}
