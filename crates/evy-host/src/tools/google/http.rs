//! EVY's own requests to Google, which are about the sign-in: a form or a read, answered in JSON.

use anyhow::{Result, anyhow, bail};
use futures::StreamExt as _;
use reqwest::{Client, Response, StatusCode};
use serde_json::Value;
use url::Url;

use crate::config::google::GoogleSettings;

pub(super) enum Request {
    Form(Url, Vec<(&'static str, String)>),
    /// Under this access token.
    Read(Url, String),
}

/// What Google answered: its status and its JSON, `Null` when it sent none.
pub(super) type Answer = (StatusCode, Value);

/// Sends `request` once and reads the whole answer, all within `timing.request`. The error never holds
/// what was sent.
pub(super) async fn send(
    client: &Client,
    request: Request,
    settings: &GoogleSettings,
) -> Result<Answer> {
    let request = match request {
        Request::Form(url, fields) => client.post(url).form(&fields),
        Request::Read(url, token) => client.get(url).bearer_auth(token),
    };
    let sent = request.timeout(settings.timing.request).send().await;
    let response = sent.map_err(|e| lost(&e))?;
    let status = response.status();
    let bytes = body(response, settings.limits.response_bytes).await?;
    Ok((
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    ))
}

async fn body(response: Response, max: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        bytes.extend_from_slice(&chunk.map_err(|e| lost(&e))?);
        if bytes.len() > max {
            bail!("Google's answer is too large");
        }
    }
    Ok(bytes)
}

fn lost(error: &reqwest::Error) -> anyhow::Error {
    if error.is_timeout() {
        anyhow!("Google did not answer in time")
    } else {
        anyhow!("the connection to Google failed")
    }
}
