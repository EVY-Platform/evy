//! One request to Google: what it answered, and, when it did not, whether a change may have reached it.

use futures::StreamExt as _;
use reqwest::{Client, Method, Response, StatusCode};
use serde_json::Value;
use tokio::time::Instant;
use url::Url;

use super::settings::GOOGLE;
use crate::text::clip;

/// Why an account tool did not do what was asked, for the model.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    pub text: String,
    /// The change may have been made all the same. EVY never repeats it.
    pub unsure: bool,
}

impl Failure {
    pub(super) fn new(text: impl Into<String>) -> Failure {
        Failure {
            text: text.into(),
            unsure: false,
        }
    }

    pub(super) fn unsure(why: &str) -> Failure {
        Failure {
            text: format!(
                "{why} The change may have been made. Do not repeat it: look whether it was, and tell the owner."
            ),
            unsure: true,
        }
    }
}

enum Body {
    None,
    Json(Value),
    Form(Vec<(&'static str, String)>),
}

pub(super) struct Request {
    method: Method,
    url: Url,
    body: Body,
    /// Only while the thing still has this version.
    etag: Option<String>,
}

impl Request {
    pub(super) fn get(url: Url) -> Request {
        Request::new(Method::GET, url)
    }

    pub(super) fn new(method: Method, url: Url) -> Request {
        Request {
            method,
            url,
            body: Body::None,
            etag: None,
        }
    }

    pub(super) fn form(url: Url, fields: Vec<(&'static str, String)>) -> Request {
        let mut request = Request::new(Method::POST, url);
        request.body = Body::Form(fields);
        request
    }

    pub(super) fn with(mut self, name: &str, value: impl AsRef<str>) -> Request {
        (self.url.query_pairs_mut()).append_pair(name, value.as_ref());
        self
    }

    pub(super) fn with_some(self, name: &str, value: Option<&String>) -> Request {
        match value {
            Some(value) => self.with(name, value),
            None => self,
        }
    }

    pub(super) fn json(mut self, body: Value) -> Request {
        self.body = Body::Json(body);
        self
    }

    pub(super) fn only_if(mut self, etag: &str) -> Request {
        self.etag = Some(etag.to_owned());
        self
    }
}

/// `base`, which ends in `/`, with `path` below it. Each part is escaped.
pub(super) fn below(base: &Url, path: &[&str]) -> Url {
    let mut url = base.clone();
    if let Ok(mut segments) = url.path_segments_mut() {
        segments.pop_if_empty().extend(path);
    }
    url
}

/// Google's answer: its status and its JSON, `Null` when it sent none.
type Answer = (StatusCode, Value);

/// Sends `request` once, under `token`, and reads the whole answer before `deadline`.
pub(super) async fn send(
    client: &Client,
    request: &Request,
    token: Option<&str>,
    deadline: Instant,
) -> Result<Answer, Failure> {
    let changes = token.is_some() && request.method != Method::GET;
    let mut builder = client.request(request.method.clone(), request.url.clone());
    if let Some(token) = token {
        builder = builder.bearer_auth(token);
    }
    if let Some(etag) = &request.etag {
        builder = builder.header(reqwest::header::IF_MATCH, etag);
    }
    builder = match &request.body {
        Body::None => builder,
        Body::Json(body) => builder.json(body),
        Body::Form(fields) => builder.form(fields),
    };
    let left = deadline.saturating_duration_since(Instant::now());
    let lost = |e: &reqwest::Error| {
        let why = if e.is_timeout() {
            "Google did not answer in time."
        } else {
            "The connection to Google failed."
        };
        if changes && !e.is_connect() && !e.is_builder() {
            Failure::unsure(why)
        } else {
            Failure::new(why)
        }
    };
    let response = (builder.timeout(left).send().await).map_err(|e| lost(&e))?;
    let status = response.status();
    if changes && status.is_server_error() {
        return Err(Failure::unsure("Google had an error."));
    }
    let bytes = match body(response).await {
        Ok(bytes) => bytes,
        // Google did it: only its description of it is missing.
        Err(_) if changes && status.is_success() => Vec::new(),
        Err(BodyLost::Failed(e)) => return Err(lost(&e)),
        Err(BodyLost::TooLarge) => return Err(Failure::new("Google's answer is too large.")),
    };
    match serde_json::from_slice(&bytes) {
        Ok(body) => Ok((status, body)),
        // What it lists is not known, which is not the same as nothing.
        Err(_) if request.method == Method::GET && status.is_success() => {
            Err(Failure::new("Google gave no answer EVY can read."))
        }
        Err(_) => Ok((status, Value::Null)),
    }
}

enum BodyLost {
    Failed(reqwest::Error),
    TooLarge,
}

async fn body(response: Response) -> Result<Vec<u8>, BodyLost> {
    let max = GOOGLE.limits.response_bytes;
    let mut bytes = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        bytes.extend_from_slice(&chunk.map_err(BodyLost::Failed)?);
        if bytes.len() > max {
            return Err(BodyLost::TooLarge);
        }
    }
    Ok(bytes)
}

/// The text of the field `name` of what Google or the Notes app answered, or nothing.
pub(super) fn text<'a>(value: &'a Value, name: &str) -> &'a str {
    value[name].as_str().unwrap_or_default()
}

/// The JSON of an answer that says yes, or what Google says is wrong.
pub(super) fn accepted((status, body): Answer) -> Result<Value, Failure> {
    if status.is_success() {
        return Ok(body);
    }
    if status == StatusCode::PRECONDITION_FAILED {
        return Err(Failure::new(
            "It changed since it was listed, so nothing was done. List it again.",
        ));
    }
    let said = body["error"]["message"].as_str().unwrap_or("no reason");
    let said = clip(said, GOOGLE.limits.error_bytes);
    Err(Failure::new(format!(
        "Google refused this ({}): {said}",
        status.as_u16()
    )))
}
