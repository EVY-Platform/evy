use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use axum::Router;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use evy_contracts::OLLAMA;
use reqwest::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use super::*;
use crate::config::Environment;
use crate::config::defaults::EnvTarget;
use crate::config::environment::name;
use crate::config::timing::millis;
use crate::deps::environment::HostEnvironment;
use crate::disk::write_atomic_executable;
use crate::engine::intent::steer::SteerAbout;
use crate::engine::scripts::{SteerScript, Unanswered};
use crate::runtime::profiles;

/// `config/fixtures/host/intent.json`.
#[derive(Deserialize)]
struct Fixture {
    fake: FakeSettings,
    input: Input,
    replies: Replies,
    page: PageFixture,
}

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
    version: String,
    requires: String,
    /// A least version no Ollama has yet.
    newer_requires: String,
    digest: String,
    agent_model: String,
    /// An address that is not this computer's.
    elsewhere: String,
    /// A `/api/chat` reply whose `message.content` each test fills.
    envelope: Value,
    #[serde(rename = "timeout_ms", deserialize_with = "millis")]
    timeout: Duration,
    /// Longer than the timeout: a request that ends before it ended by the timeout.
    #[serde(rename = "delay_ms", deserialize_with = "millis")]
    delay: Duration,
    filler: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Input {
    text: String,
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
        "../../../../../../config/fixtures/host/intent.json"
    ))
    .unwrap()
});

/// What the fixture Ollama answers on `/api/chat`.
#[derive(Clone)]
enum Reply {
    /// The envelope with this `message.content`.
    Content(String),
    Body(Value),
    Status(StatusCode),
    /// No answer, ever.
    Never,
}

struct Fake {
    reply: Mutex<Reply>,
    installed: bool,
    requires: String,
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
        Reply::Never => std::future::pending().await,
    }
}

async fn version(State(f): State<Arc<Fake>>) -> Response {
    f.hits.fetch_add(1, Ordering::SeqCst);
    axum::Json(json!({ "version": FX.fake.version })).into_response()
}

async fn tags(State(f): State<Arc<Fake>>) -> Response {
    f.hits.fetch_add(1, Ordering::SeqCst);
    let model = called();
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
        .route(paths.chat, post(chat))
        .route(paths.version, get(version))
        .route(paths.tags, get(tags))
        .route(paths.show, post(show))
        .fallback(other)
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind(&FX.fake.bind).await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    fill(&FX.fake.endpoint, &[("addr", &addr.to_string())])
}

/// EVY's copy of the model of the settings.
fn called() -> String {
    format!("evy-{}", FX.fake.agent_model)
}

fn settings(endpoint: &str, timeout: Option<Duration>) -> Settings {
    let env = Environment::empty()
        .with(name(EnvTarget::OllamaUrl), endpoint)
        .with(name(EnvTarget::Model), &FX.fake.agent_model);
    Settings::resolve_with(evy_contracts::os::Os::current().unwrap(), &env, |o| {
        if let Some(timeout) = timeout {
            o.timing.intent.timeout = timeout;
            o.timing.page_subject.timeout = timeout;
            o.timing.steer.timeout = timeout;
        }
    })
    .unwrap()
}

/// For settings that choose it for no layer.
fn no_claude(settings: &Settings) -> Claude {
    Claude::new(settings, "/".into(), HostEnvironment::from_vars([]))
}

fn reader(settings: &Settings) -> ModelReader {
    ModelReader::new(settings, no_claude(settings))
}

async fn extract_with(reply: Reply) -> (Result<Candidates, Failure>, Arc<Fake>) {
    let fake = Fake::new(reply);
    let endpoint = serve(fake.clone()).await;
    let result = reader(&settings(&endpoint, None)).run(&FX.input.text).await;
    (result, fake)
}

fn page() -> PageQuestion {
    PageQuestion {
        address: FX.page.address.clone(),
        title: Some(FX.page.title.clone()),
    }
}

async fn name_with(
    reply: Reply,
    page: &PageQuestion,
    timeout: Option<Duration>,
) -> (Result<String, Failure>, Arc<Fake>) {
    let fake = Fake::new(reply);
    let endpoint = serve(fake.clone()).await;
    let result = reader(&settings(&endpoint, timeout)).name_page(page).await;
    (result, fake)
}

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
    assert_eq!(body["model"], called());
    assert_eq!(body["format"], contract.schema);
    assert_eq!(body["stream"], json!(false));
    assert!(body.get("tools").is_none());
    assert_eq!(
        body["options"]["num_predict"],
        json!(contract.options.num_predict)
    );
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

    let (result, _) = name_with(Reply::Never, &page(), Some(FX.fake.timeout)).await;
    assert_eq!(result, Err(Failure::Timeout));
}

#[tokio::test]
async fn intent_request_is_one_fresh_tool_free_deterministic_chat() {
    let reply = FX.replies.valid.to_string();
    let fake = Fake::new(Reply::Content(reply.clone()));
    let settings = settings(&serve(fake.clone()).await, None);
    let result = reader(&settings).run(&FX.input.text).await;
    assert_eq!(result.unwrap(), Candidates::parse(&reply).unwrap());
    let chats = fake.chats.lock().unwrap();
    let [body] = chats.as_slice() else {
        panic!("one call: {chats:?}");
    };
    assert_eq!(settings.model().id(), called());
    assert_eq!(body["model"], json!(settings.model().id()));
    assert_eq!(body["stream"], json!(false));
    assert_eq!(body["think"], json!(INTENT.think));
    assert_eq!(body["format"], INTENT.schema);
    assert_eq!(body["options"]["temperature"].as_f64(), Some(0.0));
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
    assert_eq!(sections.len(), 3, "message, quoted text, no selections");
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
    assert_eq!(sections[2], INTENT.user.no_selections);
}

/// Whatever loads the model first loads it at the size the agents plan for.
#[tokio::test]
async fn every_call_asks_for_the_configured_context() {
    let fake = Fake::new(says_now());
    let settings = settings(&serve(fake.clone()).await, None);
    let extractor = reader(&settings);
    // The scripted word answers only the last of them. Each was sent all the same.
    assert!(extractor.run(&FX.input.text).await.is_err());
    assert!(extractor.name_page(&page()).await.is_err());
    let read = extractor.read(steer_question()).await;
    assert_eq!(read, Ok(SteerAbout::Now).into());
    let asked: Vec<Value> = (fake.chats.lock().unwrap().iter())
        .map(|body| body["options"]["num_ctx"].clone())
        .collect();
    assert_eq!(asked, vec![json!(settings.model().ollama_context()); 3]);
}

#[tokio::test]
async fn evys_calls_and_a_new_profile_name_the_copy() {
    let fake = Fake::new(says_now());
    let settings = settings(&serve(fake.clone()).await, None);
    let read = reader(&settings).read(steer_question()).await;
    assert_eq!(read, Ok(SteerAbout::Now).into());
    assert_eq!(fake.chats.lock().unwrap()[0]["model"], called());
    let pi = profiles::pi_settings(settings.model());
    assert_eq!(pi["defaultModel"], called());
    let hermes = profiles::hermes_config(settings.model());
    assert_eq!(hermes["model"]["default"], called());

    // Nothing is made on another computer: the name there is called as it is.
    let env = Environment::empty()
        .with(name(EnvTarget::OllamaUrl), &FX.fake.elsewhere)
        .with(name(EnvTarget::Model), &FX.fake.agent_model);
    let elsewhere = Settings::resolve(&env).unwrap();
    assert_eq!(elsewhere.model().id(), FX.fake.agent_model);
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
        assert_eq!(result, Err(Failure::InvalidEvidence));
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
async fn intent_a_reply_that_never_comes_times_out() {
    let fake = Fake::new(Reply::Never);
    let endpoint = serve(fake).await;
    let extractor = reader(&settings(&endpoint, Some(FX.fake.timeout)));
    let started = tokio::time::Instant::now();
    assert_eq!(extractor.run(&FX.input.text).await, Err(Failure::Timeout));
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
    body["prompt_eval_count"] = json!(Settings::defaults().model().ollama_context());
    let (result, _) = extract_with(Reply::Body(body)).await;
    assert_eq!(result, Err(Failure::Truncated));
}

/// What the model on another computer is asked is what the one here would be.
#[tokio::test]
async fn a_remote_pair_reads_my_requests_and_names_pages() {
    let ask = async |remote: bool, reply: Reply| {
        let fake = Fake::new(reply);
        let endpoint = serve(fake.clone()).await;
        let settings = settings(&endpoint, None);
        let origin = if remote {
            crate::config::endpoints::OllamaOrigin::external_for_tests(
                url::Url::parse(&endpoint).unwrap(),
            )
        } else {
            settings.model().ollama().clone()
        };
        let model = settings.model();
        let local = OllamaAnswers::with(
            origin.base(),
            (model.id(), model.ollama_context()),
            model.timing(),
        );
        let extractor = ModelReader::with(local, &settings, no_claude(&settings));
        (extractor, fake)
    };
    let mut asked = Vec::new();
    for remote in [false, true] {
        let (reader, request) = ask(remote, Reply::Content(FX.replies.valid.to_string())).await;
        reader.run(&FX.input.text).await.unwrap();
        let (namer, name) = ask(remote, Reply::Content(FX.page.replies.valid.clone())).await;
        namer.name_page(&page()).await.unwrap();
        let (steerer, steer) = ask(remote, says_now()).await;
        let read = steerer.read(steer_question()).await;
        assert_eq!(read, Ok(SteerAbout::Now).into());
        asked.push([request, name, steer].map(|fake| fake.chats.lock().unwrap().clone()));
    }
    assert_eq!(asked[0], asked[1]);
}

/// My text is counted as I wrote it, and the request with its prompt, schema and escapes. The same
/// length is sent whole when it is plain and fails when each character takes six.
#[tokio::test]
async fn intent_the_encoded_budget_is_counted_apart_from_my_text() {
    let limit = Settings::defaults().engine().limits.max_message_bytes;
    let short = limit / 8;
    for (character, bytes, sent) in [
        ("a", limit, false),
        ("\"", limit, false),
        ("\u{1}", limit, false),
        ("a", short, true),
        ("\u{1}", short, false),
    ] {
        let fake = Fake::new(Reply::Content(FX.replies.malformed.clone()));
        let endpoint = serve(fake.clone()).await;
        let message = character.repeat(bytes);
        let result = reader(&settings(&endpoint, None)).run(&message).await;
        let what = format!("{bytes} of {character:?}");
        let chats = fake.chats.lock().unwrap();
        if sent {
            assert_eq!(result, Err(Failure::InvalidReply), "{what}");
            let turn = chats[0]["messages"][1]["content"].as_str().unwrap();
            assert!(turn.contains(&message), "{what}");
        } else {
            assert_eq!(result, Err(Failure::OversizedRequest), "{what}");
            assert!(chats.is_empty(), "{what}");
        }
    }
}

#[tokio::test]
async fn intent_probe_tells_missing_weights_from_an_unsupported_build() {
    let ready = Fake::new(Reply::Status(StatusCode::NOT_FOUND));
    let endpoint = serve(ready.clone()).await;
    let probe = OllamaAnswers::new(&settings(&endpoint, None)).probe().await;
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
    let probe = OllamaAnswers::new(&settings(&endpoint, None)).probe().await;
    assert_eq!(probe.failure, Some(Failure::MissingWeights));

    let old = Arc::new(Fake {
        requires: FX.fake.newer_requires.clone(),
        ..Arc::into_inner(Fake::new(Reply::Status(StatusCode::NOT_FOUND))).unwrap()
    });
    let endpoint = serve(old).await;
    let probe = OllamaAnswers::new(&settings(&endpoint, None)).probe().await;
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
    let settings = settings(&endpoint, None);
    let extractor = reader(&settings);
    assert_eq!(
        extractor.run(&FX.input.text).await,
        Err(Failure::Unreachable)
    );
    assert_eq!(
        OllamaAnswers::new(&settings).probe().await.failure,
        Some(Failure::Unreachable)
    );
}

/// `config/fixtures/host/steer.json` (the sections these tests read).
#[derive(Deserialize)]
struct SteerFixture {
    warm_up: SteerPair,
    replies: SteerReplies,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SteerPair {
    task: String,
    message: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SteerReplies {
    /// The reply that says each word.
    valid: std::collections::BTreeMap<SteerAbout, String>,
    /// Not exactly one word the schema offers.
    outside: Vec<String>,
}

static STEER_FX: LazyLock<SteerFixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../../config/fixtures/host/steer.json"
    ))
    .unwrap()
});

fn steer_question() -> SteerQuestion {
    SteerQuestion {
        task: STEER_FX.warm_up.task.clone(),
        message: STEER_FX.warm_up.message.clone(),
    }
}

/// A reply that says `now`: a reading that is unsure all the same was refused by the host.
fn says_now() -> Reply {
    Reply::Content(STEER_FX.replies.valid[&SteerAbout::Now].clone())
}

fn unsure(failure: Failure) -> SteerReading {
    SteerReading {
        about: SteerAbout::Unsure,
        failure: Some(failure),
    }
}

async fn steer_with(
    reply: Reply,
    question: &SteerQuestion,
    timeout: Option<Duration>,
) -> (SteerReading, Arc<Fake>) {
    let fake = Fake::new(reply);
    let endpoint = serve(fake.clone()).await;
    let reading = reader(&settings(&endpoint, timeout))
        .read(question.clone())
        .await;
    (reading, fake)
}

#[tokio::test]
async fn steer_reading_is_one_fresh_tool_free_call_with_both_messages() {
    let question = steer_question();
    assert_eq!(STEER_FX.replies.valid.len(), SteerAbout::ALL.len());
    for (&about, reply) in &STEER_FX.replies.valid {
        let (reading, fake) = steer_with(Reply::Content(reply.clone()), &question, None).await;
        assert_eq!(reading, Ok(about).into());
        let chats = fake.chats.lock().unwrap();
        let [body] = chats.as_slice() else {
            panic!("one call: {chats:?}");
        };
        assert_eq!(body["model"], called());
        assert_eq!(body["format"], STEER.schema);
        assert_eq!(body["stream"], json!(false));
        assert_eq!(body["think"], json!(STEER.think));
        assert_eq!(body["options"]["temperature"].as_f64(), Some(0.0));
        for absent in ["tools", "keep_alive", "context"] {
            assert!(body.get(absent).is_none(), "{absent}");
        }
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0]["role"], STEER.roles.system.as_str());
        assert_eq!(messages[0]["content"], STEER.system.join("\n"));
        assert_eq!(messages[1]["role"], STEER.roles.user.as_str());
        let user = messages[1]["content"].as_str().unwrap();
        let (task, message) = user.split_once(&STEER.user.separator).unwrap();
        assert!(task.contains(&question.task) && !task.contains(&question.message));
        assert!(message.contains(&question.message) && !message.contains(&question.task));
    }
}

#[tokio::test]
async fn steer_an_invalid_reply_or_a_failed_call_is_unsure() {
    let question = steer_question();
    for reply in &STEER_FX.replies.outside {
        let (reading, _) = steer_with(Reply::Content(reply.clone()), &question, None).await;
        assert_eq!(reading, unsure(Failure::InvalidReply), "{reply}");
    }
    let (reading, _) = steer_with(Reply::Status(StatusCode::NOT_FOUND), &question, None).await;
    assert_eq!(reading, unsure(Failure::MissingWeights));
    let mut body = envelope(&STEER_FX.replies.valid[&SteerAbout::Now]);
    body["prompt_eval_count"] = json!(Settings::defaults().model().ollama_context());
    let (reading, _) = steer_with(Reply::Body(body), &question, None).await;
    assert_eq!(reading, unsure(Failure::Truncated));
}

#[tokio::test]
async fn steer_a_late_or_oversized_reply_is_unsure() {
    let question = steer_question();
    let started = tokio::time::Instant::now();
    let (reading, _) = steer_with(Reply::Never, &question, Some(FX.fake.timeout)).await;
    assert_eq!(reading, unsure(Failure::Timeout));
    assert!(started.elapsed() < FX.fake.delay);

    let limit = Settings::defaults()
        .engine()
        .steer
        .limits
        .max_response_bytes;
    let mut body = envelope(&STEER_FX.replies.valid[&SteerAbout::Now]);
    body["padding"] = FX
        .fake
        .filler
        .repeat(limit / FX.fake.filler.len() + 1)
        .into();
    let (reading, _) = steer_with(Reply::Body(body), &question, None).await;
    assert_eq!(reading, unsure(Failure::OversizedReply));
}

#[tokio::test]
async fn steer_an_oversized_message_is_unsure_and_never_sent() {
    let limit = Settings::defaults().engine().steer.limits.max_request_bytes;
    let long = FX.fake.filler.repeat(limit / FX.fake.filler.len() + 1);
    let long_task = SteerQuestion {
        task: long.clone(),
        ..steer_question()
    };
    let long_message = SteerQuestion {
        message: long,
        ..steer_question()
    };
    for question in [long_task, long_message] {
        let (reading, fake) = steer_with(says_now(), &question, None).await;
        assert_eq!(reading, unsure(Failure::OversizedRequest));
        assert_eq!(fake.hits(), 0);
    }
}

#[tokio::test]
async fn steer_readers_without_a_model_answer_as_the_real_one_does() {
    let question = steer_question();
    assert_eq!(
        Unanswered.read(question.clone()).await,
        unsure(Failure::Unreachable)
    );
    // The new message is the scripted answer, and an empty one is no answer.
    let script: SteerScript = Arc::new(|_task, message| {
        let answer = (!message.is_empty()).then(|| message.to_owned());
        Box::pin(std::future::ready(answer))
    });
    let read = |message: &str| {
        script.read(SteerQuestion {
            message: message.to_owned(),
            ..question.clone()
        })
    };
    for about in SteerAbout::ALL {
        assert_eq!(read(about.as_str()).await, Ok(about).into());
    }
    assert_eq!(read("soon").await, unsure(Failure::InvalidReply));
    assert_eq!(read("").await, unsure(Failure::Unreachable));
}

/// A layer whose owner chose Claude asks Claude Code and never Ollama; the others are as before.
#[tokio::test]
async fn each_layer_asks_the_model_chosen_for_it() {
    let fake = Fake::new(Reply::Content(FX.page.replies.valid.clone()));
    let endpoint = serve(fake.clone()).await;
    let folder = tempfile::tempdir().unwrap();
    let program = folder.path().join("claude");
    let printed = json!({ "is_error": false, "structured_output": { "subject": "banking" } });
    let script = format!("#!/bin/sh\ncat > \"$0.input\"\necho '{printed}'\n");
    write_atomic_executable(&program, script.as_bytes()).unwrap();
    let env = Environment::empty()
        .with(name(EnvTarget::OllamaUrl), &endpoint)
        .with(name(EnvTarget::Model), &FX.fake.agent_model)
        .with(name(EnvTarget::PermissionsModel), "claude")
        .with(name(EnvTarget::ClaudeBinary), &program);
    let settings = Settings::resolve(&env).unwrap();
    let path = evy_test_support::environment::search_path();
    let owner = HostEnvironment::from_vars([("PATH".into(), path)]);
    let claude = Claude::new(&settings, folder.path().to_owned(), owner);

    let reader = ModelReader::new(&settings, claude);
    assert_eq!(reader.name_page(&page()).await.as_deref(), Ok("banking"));
    assert_eq!(fake.hits(), 0);
    let asked = std::fs::read_to_string(folder.path().join("claude.input")).unwrap();
    assert!(asked.contains(&FX.page.address), "{asked}");
    let long = "a".repeat(settings.engine().intent.limits.max_request_bytes);
    assert_eq!(reader.run(&long).await, Err(Failure::OversizedRequest));

    *fake.reply.lock().unwrap() = says_now();
    let steered = reader.read(steer_question()).await;
    assert_eq!(steered.failure, None);
    assert_eq!(fake.hits(), 1);

    std::fs::remove_file(&program).unwrap();
    let gone = reader.name_page(&page()).await;
    assert_eq!(
        gone,
        Err(Failure::MissingWeights),
        "Ollama does not stand in"
    );
    assert_eq!(fake.hits(), 1);
}
