//! Local intent extraction: one tool-free call to Ollama's native chat endpoint per owner turn.
//!
//! - **Local only.** A request is sent only when the configured Ollama origin is this machine's
//!   loopback over plain http (the origin EVY itself manages). Any other origin, a remote agent
//!   configuration included, receives nothing: the owner's text never leaves the machine for
//!   extraction. The client uses no proxy and follows no redirect.
//! - **The agent's model.** Extraction uses the agent's model for this platform
//!   (`settings.model().id()`), so nothing is downloaded or loaded twice. The model manager pulls
//!   it; extraction never does: a missing model is reported by [`probe`] and gives no
//!   candidates.
//! - **Fresh and fixed.** Every call is a new conversation: the versioned system prompt of
//!   `config/contracts/intent.json`, then one user turn holding the owner's message verbatim,
//!   the text the owner quoted (listed apart, as data) and the labels of the trusted selections.
//!   An offer's exact terms stay with the host, which checks them; the model is told only that
//!   the selection settles them. `format` is the contract's JSON schema; streaming and thinking are off,
//!   temperature is zero and no tools are offered.
//! - **Bounded.** The request must fit `limits.intent.max_request_bytes` and, with room for the
//!   reply, the context the model is loaded with (a token is never shorter than a byte, so a
//!   body that fits in bytes cannot be cut by Ollama). A message that does not fit is never
//!   shortened: the result is an unresolved choice ([`IntentContract::over_budget`]) and nothing
//!   is sent. The reply is read up to `max_response_bytes`, and the whole call is bounded by the
//!   intent timeout.
//! - **Checked.** The reply is parsed strictly ([`Candidates::parse`]) and every piece of
//!   evidence must be the owner's own words ([`Candidates::validate`]). Any failure gives no
//!   candidates and so no inferred coverage. A failure carries only its reason code
//!   ([`Failure`]): never the owner's text, a snippet or the model's output.
//!
//!
//! The same client names what a web page is about ([`OllamaExtractor::name_page`]), on the same
//! terms: local only, the agent's model, a fresh tool-free call with the versioned prompt and
//! schema of `config/contracts/page-subject.json`, the page's address and title each cut to
//! `limits.page_subject.max_field_bytes`, the request and reply bounded by the page subject limits
//! and the call by the page subject timeout. The reply must be exactly one word the schema
//! offers. The address, the title and the reply are never logged: a failure is its reason code.
//!
//! [`probe`]: OllamaExtractor::probe
//! [`IntentContract::over_budget`]: crate::contracts::IntentContract

use std::net::IpAddr;
use std::time::Duration;

use anyhow::Result;
use async_trait::async_trait;
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use url::Host;

use super::{
    Candidates, IntentExtractor, OwnerInput, PageNamer, PageQuestion, Selection, quoted_spans,
};
use crate::config::endpoints::{OllamaManagement, OllamaOrigin};
use crate::config::limits::IntentLimits;
use crate::config::{IntentSettings, ModelTiming, PageSubjectSettings, Settings};
use crate::contracts::{
    Chat, INTENT, IntentOptions, OLLAMA, PAGE_SUBJECT, PageSubjectReply, fill, wire_name,
};
use crate::model::TagsResponse;

/// Why an extraction or a probe gave nothing. These codes are all that is ever logged or
/// recorded about a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Failure {
    /// The configured origin is not this machine's loopback over http: nothing was sent.
    NotLoopback,
    /// Ollama did not answer, or answered with a redirect (never followed).
    Unreachable,
    /// The model's weights are not installed.
    MissingWeights,
    /// Ollama answers but this build cannot run the model or the request.
    Unsupported,
    /// No complete reply within the intent timeout.
    Timeout,
    /// The reply exceeded the response budget.
    OversizedReply,
    /// The reply is not in the agreed shape.
    InvalidReply,
    /// A piece of evidence is not the owner's own words.
    InvalidEvidence,
    /// The prompt and reply may not have fitted the model's context.
    Truncated,
    /// The request is over its budget: nothing was sent.
    OversizedRequest,
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&wire_name(self))
    }
}

/// Whether the model can run here, without loading or pulling it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Probe {
    /// `None` when the model is installed on a build that can run it.
    pub failure: Option<Failure>,
    /// The Ollama version, when it answered.
    pub version: Option<String>,
    /// The installed weights' digest, when they are installed.
    pub digest: Option<String>,
}

/// The local Ollama intent extractor.
pub(crate) struct OllamaExtractor {
    origin: OllamaOrigin,
    model: String,
    timeout: Duration,
    /// Bound on each availability call.
    probe_timeout: Duration,
    limits: IntentLimits,
    page: PageSubjectSettings,
    http: reqwest::Client,
}

#[derive(Serialize)]
struct ChatRequest<'a> {
    model: &'a str,
    messages: [ChatMessage<'a>; 2],
    stream: bool,
    think: bool,
    format: &'a serde_json::Value,
    options: &'a IntentOptions,
}

#[derive(Serialize)]
struct ChatMessage<'a> {
    role: &'a str,
    content: String,
}

/// The parts of a `/api/chat` reply extraction reads.
#[derive(Deserialize)]
struct ChatReply {
    message: ReplyMessage,
    #[serde(default)]
    prompt_eval_count: Option<u64>,
    #[serde(default)]
    eval_count: Option<u64>,
}

impl ChatReply {
    /// Tokens of the prompt and the reply: the context's size or more means it was cut short.
    fn used(&self) -> u64 {
        self.prompt_eval_count.unwrap_or_default() + self.eval_count.unwrap_or_default()
    }
}

#[derive(Deserialize)]
struct ReplyMessage {
    content: String,
}

#[derive(Deserialize)]
struct VersionReply {
    version: String,
}

#[derive(Serialize)]
struct ShowRequest<'a> {
    model: &'a str,
}

#[derive(Deserialize)]
struct ShowReply {
    /// The least Ollama version the model runs on.
    #[serde(default)]
    requires: Option<String>,
}

impl OllamaExtractor {
    /// The extractor the host's settings describe.
    pub(crate) fn new(settings: &Settings) -> OllamaExtractor {
        let model = settings.model();
        OllamaExtractor::with(
            model.ollama().clone(),
            model.id(),
            &settings.engine().intent,
            &settings.engine().page_subject,
            model.timing(),
        )
    }

    fn with(
        origin: OllamaOrigin,
        model: &str,
        intent: &IntentSettings,
        page: &PageSubjectSettings,
        timing: ModelTiming,
    ) -> OllamaExtractor {
        let http = reqwest::Client::builder()
            .connect_timeout(timing.connect_timeout)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .expect("reqwest client");
        OllamaExtractor {
            origin,
            model: model.to_owned(),
            timeout: intent.timeout,
            probe_timeout: timing.request_timeout,
            limits: intent.limits,
            page: page.clone(),
            http,
        }
    }

    /// Only an origin EVY manages, whose host is a loopback address, is ever contacted.
    fn verified_loopback(&self) -> bool {
        let loopback = match self.origin.url().host() {
            Some(Host::Ipv4(ip)) => IpAddr::V4(ip).is_loopback(),
            Some(Host::Ipv6(ip)) => IpAddr::V6(ip).is_loopback(),
            _ => false,
        };
        loopback && self.origin.management() == OllamaManagement::Local
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.origin.base())
    }

    /// Whether the model is installed and runnable, from `/api/version`, `/api/tags` and
    /// `/api/show`. Never loads or pulls anything.
    pub(crate) async fn probe(&self) -> Probe {
        let mut probe = Probe {
            failure: None,
            version: None,
            digest: None,
        };
        if !self.verified_loopback() {
            probe.failure = Some(Failure::NotLoopback);
            return probe;
        }
        let paths = &OLLAMA.paths;
        let Ok(version) = self.get::<VersionReply>(&paths.version).await else {
            probe.failure = Some(Failure::Unreachable);
            return probe;
        };
        probe.version = Some(version.version.clone());
        let Ok(tags) = self.get::<TagsResponse>(&paths.tags).await else {
            probe.failure = Some(Failure::Unreachable);
            return probe;
        };
        let Some(found) = tags.find(&self.model) else {
            probe.failure = Some(Failure::MissingWeights);
            return probe;
        };
        probe.digest = found.digest.clone();
        let shown = self
            .http
            .post(self.url(&paths.show))
            .timeout(self.probe_timeout)
            .json(&ShowRequest { model: &self.model })
            .send()
            .await;
        probe.failure = match shown {
            Err(_) => Some(Failure::Unreachable),
            Ok(reply) if reply.status() == StatusCode::NOT_FOUND => Some(Failure::MissingWeights),
            Ok(reply) if !reply.status().is_success() => Some(Failure::Unsupported),
            Ok(reply) => match reply.json::<ShowReply>().await {
                Err(_) => Some(Failure::Unsupported),
                Ok(show) => (show.requires)
                    .is_some_and(|required| older(&version.version, &required))
                    .then_some(Failure::Unsupported),
            },
        };
        probe
    }

    async fn get<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        Ok(self
            .http
            .get(self.url(path))
            .timeout(self.probe_timeout)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?)
    }

    /// Extract the owner's request. A message that cannot be sent whole gives an unresolved
    /// choice; every other failure is its reason code.
    pub(crate) async fn run(&self, input: &OwnerInput) -> Result<Candidates, Failure> {
        self.run_keeping_reply(input).await.0
    }

    /// [`run`](Self::run), also returning the model's reply text whenever one arrived. Only the
    /// intent benchmark's opt-in capture of rejected replies keeps it: the engine drops it with
    /// the turn.
    pub(crate) async fn run_keeping_reply(
        &self,
        input: &OwnerInput,
    ) -> (Result<Candidates, Failure>, Option<String>) {
        let mut kept = None;
        let result = self.extract_into(input, &mut kept).await;
        (result, kept)
    }

    async fn extract_into(
        &self,
        input: &OwnerInput,
        kept: &mut Option<String>,
    ) -> Result<Candidates, Failure> {
        let chat = INTENT.chat();
        let Some(request) = self.request(&chat, user_turn(input), self.limits.max_request_bytes)?
        else {
            return Ok(Candidates {
                unresolved: vec![INTENT.over_budget.clone()],
                ..Candidates::default()
            });
        };
        let reply = self
            .chat(&request, self.timeout, self.limits.max_response_bytes)
            .await?;
        let used = reply.used();
        let content = &*kept.insert(reply.message.content);
        if used >= chat.options.num_ctx {
            return Err(Failure::Truncated);
        }
        let candidates = Candidates::parse(content).map_err(|_invalid| Failure::InvalidReply)?;
        candidates
            .validate(input)
            .map_err(|_invalid| Failure::InvalidEvidence)?;
        Ok(candidates)
    }

    /// Name what the page is about: one word of `config/contracts/page-subject.json`'s schema
    /// (a permission category, or the unknown word).
    pub(crate) async fn name_page(&self, page: &PageQuestion) -> Result<String, Failure> {
        let chat = PAGE_SUBJECT.chat();
        let limits = &self.page.limits;
        let user = page_turn(page, limits.max_field_bytes);
        let request = (self.request(&chat, user, limits.max_request_bytes)?)
            .ok_or(Failure::OversizedRequest)?;
        let reply = (self.chat(&request, self.page.timeout, limits.max_response_bytes)).await?;
        if reply.used() >= chat.options.num_ctx {
            return Err(Failure::Truncated);
        }
        let named: PageSubjectReply = serde_json::from_str(&reply.message.content)
            .map_err(|_invalid| Failure::InvalidReply)?;
        if !PAGE_SUBJECT.subjects().contains(&named.subject) {
            return Err(Failure::InvalidReply);
        }
        Ok(named.subject)
    }

    /// A fresh, tool-free chat: `chat`'s system prompt, then `user`. `None` when the request is
    /// over `max_bytes` or, with room for the reply, the model's context (a token is never
    /// shorter than a byte): nothing is sent. Nothing is built for an origin that is not EVY's
    /// own loopback.
    fn request<'a>(
        &'a self,
        chat: &Chat<'a>,
        user: String,
        max_bytes: usize,
    ) -> Result<Option<ChatRequest<'a>>, Failure> {
        if !self.verified_loopback() {
            return Err(Failure::NotLoopback);
        }
        let request = ChatRequest {
            model: &self.model,
            messages: [
                ChatMessage {
                    role: &chat.roles.system,
                    content: chat.system.join("\n"),
                },
                ChatMessage {
                    role: &chat.roles.user,
                    content: user,
                },
            ],
            stream: chat.stream,
            think: chat.think,
            format: chat.schema,
            options: chat.options,
        };
        // The exact bytes `json` sends.
        let bytes = serde_json::to_vec(&request).map_or(usize::MAX, |body| body.len());
        let context = (chat.options.num_ctx).saturating_sub(chat.options.num_predict);
        let fits = bytes <= max_bytes && u64::try_from(bytes).is_ok_and(|bytes| bytes <= context);
        Ok(fits.then_some(request))
    }

    /// POST the chat request and decode its reply, waiting at most `timeout` and reading at most
    /// `limit` bytes.
    async fn chat(
        &self,
        request: &ChatRequest<'_>,
        timeout: Duration,
        limit: usize,
    ) -> Result<ChatReply, Failure> {
        let reply = tokio::time::timeout(timeout, self.send(request, limit))
            .await
            .map_err(|_elapsed| Failure::Timeout)??;
        serde_json::from_slice(&reply).map_err(|_invalid| Failure::InvalidReply)
    }

    /// POST the chat request and read at most `limit` bytes of the reply.
    async fn send(&self, request: &ChatRequest<'_>, limit: usize) -> Result<Vec<u8>, Failure> {
        let unreachable = |e: reqwest::Error| {
            if e.is_timeout() {
                Failure::Timeout
            } else {
                Failure::Unreachable
            }
        };
        let mut response = self
            .http
            .post(self.url(&OLLAMA.paths.chat))
            .json(request)
            .send()
            .await
            .map_err(unreachable)?;
        let status = response.status();
        if status == StatusCode::NOT_FOUND {
            return Err(Failure::MissingWeights);
        }
        if status.is_redirection() {
            return Err(Failure::Unreachable);
        }
        if !status.is_success() {
            return Err(Failure::Unsupported);
        }
        let declared = response
            .content_length()
            .and_then(|n| usize::try_from(n).ok());
        if declared.is_some_and(|n| n > limit) {
            return Err(Failure::OversizedReply);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(unreachable)? {
            if bytes.len() + chunk.len() > limit {
                return Err(Failure::OversizedReply);
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    }
}

#[async_trait]
impl IntentExtractor for OllamaExtractor {
    async fn extract(&self, input: OwnerInput) -> Result<Candidates, Failure> {
        self.run(&input).await
    }
}

#[async_trait]
impl PageNamer for OllamaExtractor {
    async fn name(&self, page: PageQuestion) -> Result<String, Failure> {
        self.name_page(&page).await
    }
}

/// The user turn of a naming: the address line, then the title line, each value cut to
/// `max_bytes` at a character boundary.
#[expect(
    clippy::string_slice,
    reason = "the loop above stops on a char boundary"
)]
fn page_turn(page: &PageQuestion, max_bytes: usize) -> String {
    let u = &PAGE_SUBJECT.user;
    let cut = |text: &str| -> String {
        let mut end = text.len().min(max_bytes);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text[..end].to_owned()
    };
    let title = page
        .title
        .as_deref()
        .map_or_else(|| u.no_title.clone(), cut);
    [
        fill(&u.address, &[("address", &cut(&page.address))]),
        fill(&u.title, &[("title", &title)]),
    ]
    .join(&u.separator)
}

/// The user turn: the owner's message verbatim, then what the owner quoted, then the trusted
/// selections, each as its own section.
#[expect(
    clippy::string_slice,
    reason = "quoted_spans returns char_indices positions"
)]
fn user_turn(input: &OwnerInput) -> String {
    let u = &INTENT.user;
    let list = |items: Vec<String>| {
        if items.is_empty() {
            u.none.clone()
        } else {
            items.join("\n")
        }
    };
    let text = &input.text;
    let quoted = quoted_spans(text)
        .into_iter()
        .map(|(start, end)| fill(&u.quoted_item, &[("text", &text[start..end])]))
        .collect();
    let selections = input.selections.iter().map(selection_line).collect();
    [
        fill(&u.message, &[("text", text)]),
        fill(&u.quoted, &[("items", &list(quoted))]),
        fill(&u.selections, &[("items", &list(selections))]),
    ]
    .join(&u.separator)
}

/// One selection: its label and, for an offer, that its terms are settled. The terms stay with
/// the host, which checks them against the operation; the model never sees an amount it could
/// mistake for a limit the owner set.
fn selection_line(selection: &Selection) -> String {
    let u = &INTENT.user;
    let template = match &selection.terms {
        Some(_) => &u.selection_terms,
        None => &u.selection,
    };
    fill(template, &[("label", &selection.label)])
}

/// Whether dotted version `running` is older than `required`. Unparseable versions are not
/// compared.
fn older(running: &str, required: &str) -> bool {
    let parts = |v: &str| {
        let core = v.split(['-', '+']).next().unwrap_or_default();
        core.split('.')
            .map(|p| p.parse::<u64>().ok())
            .collect::<Option<Vec<_>>>()
    };
    match (parts(running), parts(required)) {
        (Some(running), Some(required)) => running < required,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, LazyLock, Mutex};

    use axum::Router;
    use axum::extract::State;
    use axum::response::{IntoResponse, Response};
    use axum::routing::{get, post};
    use serde_json::{Value, json};

    use super::*;
    use crate::config::Environment;
    use crate::config::defaults::EnvTarget;
    use crate::config::environment::name;
    use crate::config::operational::millis;

    /// `config/fixtures/host/intent.json`.
    #[derive(Deserialize)]
    struct Fixture {
        fake: FakeSettings,
        input: Input,
        replies: Replies,
        page: PageFixture,
    }

    /// A page to name, and replies to a naming.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PageFixture {
        address: String,
        title: String,
        subject: String,
        replies: PageReplies,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct PageReplies {
        valid: String,
        /// Not exactly one word the schema offers.
        outside: Vec<String>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct FakeSettings {
        bind: String,
        /// `{addr}` is the bound address.
        endpoint: String,
        /// The same address as an agent origin EVY does not manage (`EVY_OLLAMA_URL` over
        /// https), as a remote one is.
        remote_endpoint: String,
        version: String,
        requires: String,
        /// A least version no Ollama has yet.
        newer_requires: String,
        digest: String,
        /// The agent's model in these tests, which extraction shares.
        agent_model: String,
        /// A `/api/chat` reply whose `message.content` each test fills.
        envelope: Value,
        #[serde(rename = "timeout_ms", deserialize_with = "millis")]
        timeout: Duration,
        /// Longer than the timeout.
        #[serde(rename = "delay_ms", deserialize_with = "millis")]
        delay: Duration,
        filler: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Input {
        text: String,
        selections: Vec<Selection>,
        /// The part of `text` inside quotation marks.
        quoted: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Replies {
        valid: Value,
        malformed: String,
        schema_violating: Value,
        foreign_evidence: Value,
        quoted_evidence: Value,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../../config/fixtures/host/intent.json"
        ))
        .unwrap()
    });

    /// What the fixture Ollama answers on `/api/chat`.
    #[derive(Clone)]
    enum Reply {
        /// The envelope with this `message.content`.
        Content(String),
        /// A whole reply body.
        Body(Value),
        Status(StatusCode),
        /// `Content` after a delay.
        Late(Duration, String),
    }

    struct Fake {
        reply: Mutex<Reply>,
        installed: bool,
        requires: String,
        /// Every `/api/chat` body received.
        chats: Mutex<Vec<Value>>,
        /// Every request on any path.
        hits: AtomicUsize,
    }

    impl Fake {
        fn new(reply: Reply) -> Arc<Fake> {
            Arc::new(Fake {
                reply: Mutex::new(reply),
                installed: true,
                requires: FX.fake.requires.clone(),
                chats: Mutex::default(),
                hits: AtomicUsize::default(),
            })
        }

        fn hits(&self) -> usize {
            self.hits.load(Ordering::SeqCst)
        }
    }

    fn envelope(content: &str) -> Value {
        let mut body = FX.fake.envelope.clone();
        body["message"]["content"] = content.into();
        body
    }

    async fn chat(State(f): State<Arc<Fake>>, axum::Json(body): axum::Json<Value>) -> Response {
        f.hits.fetch_add(1, Ordering::SeqCst);
        f.chats.lock().unwrap().push(body);
        let reply = f.reply.lock().unwrap().clone();
        match reply {
            Reply::Content(content) => axum::Json(envelope(&content)).into_response(),
            Reply::Body(body) => axum::Json(body).into_response(),
            Reply::Status(status) => status.into_response(),
            Reply::Late(delay, content) => {
                tokio::time::sleep(delay).await;
                axum::Json(envelope(&content)).into_response()
            }
        }
    }

    async fn version(State(f): State<Arc<Fake>>) -> Response {
        f.hits.fetch_add(1, Ordering::SeqCst);
        axum::Json(json!({ "version": FX.fake.version })).into_response()
    }

    async fn tags(State(f): State<Arc<Fake>>) -> Response {
        f.hits.fetch_add(1, Ordering::SeqCst);
        let model = FX.fake.agent_model.clone();
        let models: Vec<Value> = (f.installed.then_some(model).into_iter())
            .map(|m| json!({ "name": m, "model": m, "digest": FX.fake.digest }))
            .collect();
        axum::Json(json!({ "models": models })).into_response()
    }

    async fn show(State(f): State<Arc<Fake>>) -> Response {
        f.hits.fetch_add(1, Ordering::SeqCst);
        if !f.installed {
            return StatusCode::NOT_FOUND.into_response();
        }
        axum::Json(json!({ "requires": f.requires })).into_response()
    }

    async fn other(State(f): State<Arc<Fake>>) -> Response {
        f.hits.fetch_add(1, Ordering::SeqCst);
        StatusCode::NOT_FOUND.into_response()
    }

    /// Serve `fake` on a loopback port; returns its origin URL.
    async fn serve(fake: Arc<Fake>) -> String {
        let paths = &OLLAMA.paths;
        let app = Router::new()
            .route(&paths.chat, post(chat))
            .route(&paths.version, get(version))
            .route(&paths.tags, get(tags))
            .route(&paths.show, post(show))
            .fallback(other)
            .with_state(fake);
        let listener = tokio::net::TcpListener::bind(&FX.fake.bind).await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        fill(&FX.fake.endpoint, &[("addr", &addr.to_string())])
    }

    /// Settings pointing at `endpoint`, with the agent on the fixture's model.
    fn settings(endpoint: &str, timeout: Option<Duration>) -> Settings {
        let env = Environment::empty()
            .with(name(EnvTarget::OllamaUrl), endpoint)
            .with(name(EnvTarget::Model), &FX.fake.agent_model);
        Settings::resolve_with(crate::config::Os::current().unwrap(), &env, |o| {
            if let Some(timeout) = timeout {
                o.timing.intent_timeout = timeout;
                o.timing.page_subject_timeout = timeout;
            }
        })
        .unwrap()
    }

    fn input() -> OwnerInput {
        OwnerInput {
            text: FX.input.text.clone(),
            selections: FX.input.selections.clone(),
        }
    }

    /// Run one extraction against a fixture Ollama answering `reply`.
    async fn extract_with(reply: Reply) -> (Result<Candidates, Failure>, Arc<Fake>) {
        let fake = Fake::new(reply);
        let endpoint = serve(fake.clone()).await;
        let result = OllamaExtractor::new(&settings(&endpoint, None))
            .run(&input())
            .await;
        (result, fake)
    }

    fn page() -> PageQuestion {
        PageQuestion {
            address: FX.page.address.clone(),
            title: Some(FX.page.title.clone()),
        }
    }

    /// Name the fixture page against a fixture Ollama answering `reply`.
    async fn name_with(
        reply: Reply,
        page: &PageQuestion,
        timeout: Option<Duration>,
    ) -> (Result<String, Failure>, Arc<Fake>) {
        let fake = Fake::new(reply);
        let endpoint = serve(fake.clone()).await;
        let result = OllamaExtractor::new(&settings(&endpoint, timeout))
            .name_page(page)
            .await;
        (result, fake)
    }

    /// One fresh, tool-free, deterministic call with the page-subject prompt and schema, the
    /// address and the title: the answer is the subject word.
    #[tokio::test]
    async fn page_subject_is_one_tool_free_call_answered_by_one_word() {
        let reply = Reply::Content(FX.page.replies.valid.clone());
        let (result, fake) = name_with(reply, &page(), None).await;
        assert_eq!(result.unwrap(), FX.page.subject);
        let chats = fake.chats.lock().unwrap();
        let [body] = chats.as_slice() else {
            panic!("one call: {chats:?}");
        };
        let contract = &*PAGE_SUBJECT;
        assert_eq!(body["model"], FX.fake.agent_model.as_str());
        assert_eq!(body["format"], contract.schema);
        assert_eq!(body["stream"], json!(false));
        assert!(body.get("tools").is_none());
        assert_eq!(body["options"], json!(contract.options));
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["content"], contract.system.join("\n"));
        let user = messages[1]["content"].as_str().unwrap();
        assert!(user.contains(&FX.page.address) && user.contains(&FX.page.title));
    }

    #[tokio::test]
    async fn page_subject_a_word_outside_the_schema_gives_nothing() {
        for reply in &FX.page.replies.outside {
            let (result, _) = name_with(Reply::Content(reply.clone()), &page(), None).await;
            assert_eq!(result, Err(Failure::InvalidReply), "{reply}");
        }
        let (result, _) = name_with(Reply::Status(StatusCode::NOT_FOUND), &page(), None).await;
        assert_eq!(result, Err(Failure::MissingWeights));
    }

    /// The address and the title are each cut to the field budget; a reply over its budget or
    /// past the timeout gives nothing.
    #[tokio::test]
    async fn page_subject_is_bounded_in_size_and_time() {
        let limits = Settings::defaults().engine().page_subject.limits;
        let long = PageQuestion {
            address: format!(
                "{}{}",
                FX.page.address,
                FX.fake.filler.repeat(limits.max_field_bytes)
            ),
            title: Some(FX.fake.filler.repeat(limits.max_field_bytes)),
        };
        let reply = Reply::Content(FX.page.replies.valid.clone());
        let (result, fake) = name_with(reply, &long, None).await;
        assert!(result.is_ok());
        let sent = fake.chats.lock().unwrap()[0].to_string();
        assert!(sent.len() <= limits.max_request_bytes);
        assert!(!sent.contains(long.title.as_deref().unwrap()));

        let mut body = envelope(&FX.page.replies.valid);
        body["padding"] = FX.fake.filler.repeat(limits.max_response_bytes).into();
        let (result, _) = name_with(Reply::Body(body), &page(), None).await;
        assert_eq!(result, Err(Failure::OversizedReply));

        let late = Reply::Late(FX.fake.delay, FX.page.replies.valid.clone());
        let (result, _) = name_with(late, &page(), Some(FX.fake.timeout)).await;
        assert_eq!(result, Err(Failure::Timeout));
    }

    #[tokio::test]
    async fn page_subject_a_remote_origin_receives_nothing() {
        let fake = Fake::new(Reply::Content(FX.page.replies.valid.clone()));
        let endpoint = serve(fake.clone()).await;
        let remote = OllamaOrigin::external_for_tests(url::Url::parse(&endpoint).unwrap());
        let settings = settings(&endpoint, None);
        let extractor = OllamaExtractor::with(
            remote,
            settings.model().id(),
            &settings.engine().intent,
            &settings.engine().page_subject,
            settings.model().timing(),
        );
        assert_eq!(
            extractor.name_page(&page()).await,
            Err(Failure::NotLoopback)
        );
        assert_eq!(fake.hits(), 0);
    }

    #[tokio::test]
    async fn intent_valid_reply_gives_validated_candidates() {
        let reply = FX.replies.valid.to_string();
        let (result, fake) = extract_with(Reply::Content(reply.clone())).await;
        assert_eq!(result.unwrap(), Candidates::parse(&reply).unwrap());
        assert_eq!(fake.chats.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn intent_request_is_one_fresh_tool_free_deterministic_chat() {
        let fake = Fake::new(Reply::Content(FX.replies.valid.to_string()));
        let settings = settings(&serve(fake.clone()).await, None);
        OllamaExtractor::new(&settings).run(&input()).await.unwrap();
        let body = fake.chats.lock().unwrap()[0].clone();
        // Extraction shares the agent's model, whatever it is.
        assert_eq!(settings.model().id(), FX.fake.agent_model);
        assert_eq!(body["model"], json!(settings.model().id()));
        assert_eq!(body["stream"], json!(false));
        assert_eq!(body["think"], json!(INTENT.think));
        assert_eq!(body["format"], INTENT.schema);
        assert_eq!(body["options"]["temperature"].as_f64(), Some(0.0));
        assert_eq!(body["options"]["num_ctx"], json!(INTENT.options.num_ctx));
        for absent in ["tools", "keep_alive", "context"] {
            assert!(body.get(absent).is_none(), "{absent}");
        }
        let messages = body["messages"].as_array().unwrap();
        let roles: Vec<&str> = messages
            .iter()
            .map(|m| m["role"].as_str().unwrap())
            .collect();
        assert_eq!(roles, [&INTENT.roles.system, &INTENT.roles.user]);
        assert_eq!(messages[0]["content"], json!(INTENT.system.join("\n")));
        let user = messages[1]["content"].as_str().unwrap();
        let sections: Vec<&str> = user.split(&INTENT.user.separator).collect();
        assert_eq!(sections.len(), 3, "message, quoted text, selections");
        assert!(
            sections[0].contains(&FX.input.text),
            "the message, verbatim"
        );
        assert!(
            sections[1].contains(&fill(
                &INTENT.user.quoted_item,
                &[("text", &FX.input.quoted)]
            )),
            "the quoted text, apart"
        );
        assert!(!sections[1].contains(&FX.input.text));
        let selected = &FX.input.selections[0];
        assert!(sections[2].contains(&selected.label));
        let terms = selected
            .terms
            .as_ref()
            .expect("the fixture selects an offer");
        assert!(
            !sections[2].contains(&String::from(terms.amount.clone())),
            "an offer's price is never shown to the model"
        );
    }

    #[tokio::test]
    async fn intent_malformed_and_schema_violating_replies_give_nothing() {
        let (result, _) = extract_with(Reply::Content(FX.replies.malformed.clone())).await;
        assert_eq!(result, Err(Failure::InvalidReply));
        let violating = FX.replies.schema_violating.to_string();
        let (result, _) = extract_with(Reply::Content(violating)).await;
        assert_eq!(result, Err(Failure::InvalidReply));
        let (result, _) = extract_with(Reply::Body(json!({ "done": true }))).await;
        assert_eq!(result, Err(Failure::InvalidReply));
    }

    #[tokio::test]
    async fn intent_evidence_outside_the_owners_words_gives_nothing() {
        for reply in [&FX.replies.foreign_evidence, &FX.replies.quoted_evidence] {
            let (result, _) = extract_with(Reply::Content(reply.to_string())).await;
            let failure = result.unwrap_err();
            assert_eq!(failure, Failure::InvalidEvidence);
            // The reason code is all a failure says.
            assert_eq!(failure.to_string(), wire_name(&failure));
        }
    }

    #[tokio::test]
    async fn intent_oversized_reply_gives_nothing() {
        let limit = Settings::defaults()
            .engine()
            .intent
            .limits
            .max_response_bytes;
        let mut reply: Candidates = serde_json::from_value(FX.replies.valid.clone()).unwrap();
        let filler = &FX.fake.filler;
        reply.unresolved = vec![filler.repeat(limit / filler.len() + 1)];
        let content = serde_json::to_string(&reply).unwrap();
        let (result, _) = extract_with(Reply::Content(content)).await;
        assert_eq!(result, Err(Failure::OversizedReply));
    }

    #[tokio::test]
    async fn intent_late_reply_times_out() {
        let fake = Fake::new(Reply::Late(FX.fake.delay, FX.replies.valid.to_string()));
        let endpoint = serve(fake).await;
        let extractor = OllamaExtractor::new(&settings(&endpoint, Some(FX.fake.timeout)));
        let started = tokio::time::Instant::now();
        assert_eq!(extractor.run(&input()).await, Err(Failure::Timeout));
        assert!(started.elapsed() < FX.fake.delay);
    }

    #[tokio::test]
    async fn intent_http_errors_give_nothing() {
        let (result, _) = extract_with(Reply::Status(StatusCode::NOT_FOUND)).await;
        assert_eq!(result, Err(Failure::MissingWeights));
        let (result, _) = extract_with(Reply::Status(StatusCode::INTERNAL_SERVER_ERROR)).await;
        assert_eq!(result, Err(Failure::Unsupported));
        let (result, _) = extract_with(Reply::Status(StatusCode::TEMPORARY_REDIRECT)).await;
        assert_eq!(result, Err(Failure::Unreachable));
    }

    #[tokio::test]
    async fn intent_a_reply_that_filled_the_context_gives_nothing() {
        let mut body = envelope(&FX.replies.valid.to_string());
        body["prompt_eval_count"] = json!(INTENT.options.num_ctx);
        let (result, _) = extract_with(Reply::Body(body)).await;
        assert_eq!(result, Err(Failure::Truncated));
    }

    #[tokio::test]
    async fn intent_a_remote_origin_receives_nothing() {
        let fake = Fake::new(Reply::Content(FX.replies.valid.to_string()));
        let endpoint = serve(fake.clone()).await;
        // The same fixture, treated as a remote, externally managed origin.
        let remote = OllamaOrigin::external_for_tests(url::Url::parse(&endpoint).unwrap());
        let settings = settings(&endpoint, None);
        let extractor = OllamaExtractor::with(
            remote,
            settings.model().id(),
            &settings.engine().intent,
            &settings.engine().page_subject,
            settings.model().timing(),
        );
        assert_eq!(extractor.run(&input()).await, Err(Failure::NotLoopback));
        let probe = extractor.probe().await;
        assert_eq!(probe.failure, Some(Failure::NotLoopback));
        assert_eq!(fake.hits(), 0);
    }

    /// With the agent pointed at an origin EVY does not manage, extraction sends nothing to it:
    /// not a request, not even a connection.
    #[tokio::test]
    async fn intent_a_remote_agent_url_receives_no_intent_traffic() {
        let listener = tokio::net::TcpListener::bind(&FX.fake.bind).await.unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let remote = fill(&FX.fake.remote_endpoint, &[("addr", &addr)]);
        let settings = settings(&remote, None);
        assert_eq!(
            settings.model().ollama().management(),
            OllamaManagement::External
        );
        let extractor = OllamaExtractor::new(&settings);
        assert_eq!(extractor.run(&input()).await, Err(Failure::NotLoopback));
        assert_eq!(extractor.probe().await.failure, Some(Failure::NotLoopback));
        assert!(
            futures::FutureExt::now_or_never(listener.accept()).is_none(),
            "nothing connected to the agent's origin"
        );
    }

    #[tokio::test]
    async fn intent_a_message_over_budget_is_unresolved_and_never_sent() {
        let fake = Fake::new(Reply::Content(FX.replies.valid.to_string()));
        let endpoint = serve(fake.clone()).await;
        let settings = settings(&endpoint, None);
        let limit = settings.engine().intent.limits.max_request_bytes;
        let filler = &FX.fake.filler;
        // The decisive request comes last, after the budget.
        let mut input = input();
        input.text = format!("{}{}", filler.repeat(limit / filler.len()), input.text);
        let candidates = OllamaExtractor::new(&settings).run(&input).await.unwrap();
        assert!(candidates.requests.is_empty());
        assert_eq!(
            candidates.unresolved,
            std::slice::from_ref(&INTENT.over_budget)
        );
        assert_eq!(fake.hits(), 0);
    }

    #[tokio::test]
    async fn intent_probe_tells_missing_weights_from_an_unsupported_build() {
        let ready = Fake::new(Reply::Status(StatusCode::NOT_FOUND));
        let endpoint = serve(ready.clone()).await;
        let probe = OllamaExtractor::new(&settings(&endpoint, None))
            .probe()
            .await;
        assert_eq!(probe.failure, None);
        assert_eq!(probe.version.as_deref(), Some(FX.fake.version.as_str()));
        assert_eq!(probe.digest.as_deref(), Some(FX.fake.digest.as_str()));
        assert!(
            ready.chats.lock().unwrap().is_empty(),
            "a probe loads nothing"
        );

        let missing = Arc::new(Fake {
            installed: false,
            ..Arc::into_inner(Fake::new(Reply::Status(StatusCode::NOT_FOUND))).unwrap()
        });
        let endpoint = serve(missing).await;
        let probe = OllamaExtractor::new(&settings(&endpoint, None))
            .probe()
            .await;
        assert_eq!(probe.failure, Some(Failure::MissingWeights));

        let old = Arc::new(Fake {
            requires: FX.fake.newer_requires.clone(),
            ..Arc::into_inner(Fake::new(Reply::Status(StatusCode::NOT_FOUND))).unwrap()
        });
        let endpoint = serve(old).await;
        let probe = OllamaExtractor::new(&settings(&endpoint, None))
            .probe()
            .await;
        assert_eq!(probe.failure, Some(Failure::Unsupported));
        assert!(probe.digest.is_some());
    }

    #[tokio::test]
    async fn intent_unreachable_ollama_gives_nothing() {
        let addr = std::net::TcpListener::bind(&FX.fake.bind)
            .unwrap()
            .local_addr()
            .unwrap();
        let endpoint = fill(&FX.fake.endpoint, &[("addr", &addr.to_string())]);
        let extractor = OllamaExtractor::new(&settings(&endpoint, None));
        assert_eq!(extractor.run(&input()).await, Err(Failure::Unreachable));
        assert_eq!(extractor.probe().await.failure, Some(Failure::Unreachable));
    }
}
