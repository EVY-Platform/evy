//! What both routes share as a request comes in: the active turn's stamp, the check of a
//! credential, and the bounded read of a body.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Bytes, to_bytes};
use axum::extract::Request;
use axum::http::{HeaderMap, StatusCode, header};
use evy_contracts::PREFLIGHT;
use tokio::time::Instant;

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

/// What both routes stamp a request with when it arrives, as the engine published it.
pub(super) type IngressSlot = Arc<Mutex<Ingress>>;

pub(super) struct Ingress {
    /// Reads the engine's clock.
    pub now: Box<dyn Fn() -> Instant + Send>,
    /// The token of the launch whose hook may call the permission route. Never one of the
    /// MCP credentials.
    pub token: Option<String>,
    pub stamp: Stamp,
    /// The reasons the permission route logged a refusal for since that launch started.
    pub refused: HashSet<&'static str>,
}

impl Default for Ingress {
    fn default() -> Ingress {
        Ingress {
            now: Box::new(Instant::now),
            token: None,
            stamp: Stamp::default(),
            refused: HashSet::new(),
        }
    }
}

/// A request refused before anything acts on it.
pub(super) struct Refused {
    pub status: StatusCode,
    /// The reason word the permission route logs.
    pub why: &'static str,
}

/// The stamp of a hook whose token the `Authorization` header carries, compared without
/// stopping at the first difference.
pub(super) fn hook_caller(ingress: &IngressSlot, headers: &HeaderMap) -> Result<Stamp, Refused> {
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
pub(super) fn refuse_browser(headers: &HeaderMap) -> Result<(), StatusCode> {
    if headers.contains_key(header::ORIGIN) {
        Err(StatusCode::FORBIDDEN)
    } else {
        Ok(())
    }
}

pub(super) fn bearer<'a>(headers: &'a HeaderMap, scheme: &str) -> Option<&'a str> {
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
