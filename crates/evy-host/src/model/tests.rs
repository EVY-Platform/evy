use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use serde_json::{Value, json};

use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::Duration;

use super::*;
use crate::config::Environment;
use crate::config::endpoints::parse_ollama_origin;
use crate::config::timing::millis;
use crate::contracts::fill;
use evy_test_support::timing::TIMING;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    data_dir: PathBuf,
    log_path: PathBuf,
    binary_lookup: BinaryLookup,
    real: Real,
    names: Names,
    fake_ollama: FakeOllama,
    timing: Timing,
    pulls: Pulls,
    slow_start: SlowStart,
    serve: Serve,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BinaryLookup {
    environment: BTreeMap<String, String>,
    expected: Vec<PathBuf>,
}

/// Expectations about the recorded `real_ps.json` and `real_tags.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Real {
    model: String,
    runner: String,
    context_length: u64,
    other_model: String,
    absent_model: String,
    empty_ps: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Names {
    same: Vec<(String, String)>,
    different: Vec<(String, String)>,
    host_ports: Vec<HostPort>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostPort {
    url: String,
    host_port: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FakeOllama {
    bind: String,
    /// `{addr}` is the listener's assigned address.
    endpoint: String,
    external_endpoint: String,
    version: String,
    runner: String,
    format: String,
    quantization_level: String,
    size: u64,
    #[serde(rename = "pull_line_interval_ms", deserialize_with = "millis")]
    pull_line_interval: Duration,
    pull_content_type: String,
    pull_request_stream: bool,
    loaded_context: u64,
    reloaded_context: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Timing {
    #[serde(rename = "poll_interval_ms", deserialize_with = "millis")]
    poll_interval: Duration,
    #[serde(rename = "start_timeout_ms", deserialize_with = "millis")]
    start_timeout: Duration,
    #[serde(rename = "pull_idle_timeout_ms", deserialize_with = "millis")]
    pull_idle_timeout: Duration,
    #[serde(rename = "short_start_timeout_ms", deserialize_with = "millis")]
    short_start_timeout: Duration,
    #[serde(rename = "stall_bound_ms", deserialize_with = "millis")]
    stall_bound: Duration,
    /// How long the other host's serve keeps not answering after ours died.
    #[serde(rename = "winner_delay_ms", deserialize_with = "millis")]
    winner_delay: Duration,
    /// Time the manager is left polling before it is shut down.
    #[serde(rename = "polling_ms", deserialize_with = "millis")]
    polling: Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pulls {
    progress: ProgressPull,
    failed: FailedPull,
    stalled: StalledPull,
    error: RetriedPull,
    other_model: OtherModelPull,
    external: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SlowStart {
    #[serde(rename = "start_poll_ms", deserialize_with = "millis")]
    start_poll: Duration,
    #[serde(rename = "start_timeout_ms", deserialize_with = "millis")]
    start_timeout: Duration,
    #[serde(rename = "answer_after_ms", deserialize_with = "millis")]
    answer_after: Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ProgressPull {
    /// Arriving more often than the idle timeout, for longer than it in total.
    lines: Vec<Value>,
    #[serde(rename = "line_interval_ms", deserialize_with = "millis")]
    line_interval: Duration,
    #[serde(rename = "idle_timeout_ms", deserialize_with = "millis")]
    idle_timeout: Duration,
    progress: Progress,
    first: String,
    logged: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Progress {
    status: String,
    completed: u64,
    total: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FailedPull {
    lines: Vec<Value>,
    attempts: usize,
    shown_at_least: usize,
    first: String,
    logged_once: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StalledPull {
    lines: Vec<Value>,
    stall_after: Vec<usize>,
    attempts: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RetriedPull {
    lines: Vec<Value>,
    attempts: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OtherModelPull {
    model: String,
    context_length: u64,
    runner: String,
    lines: Vec<Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Serve {
    binary: String,
    missing: [String; 3],
    spawned: String,
    spawned_tmp: String,
    /// Octal permission bits.
    mode: String,
    /// Lines of the script; `{tmp}`, `{spawned}`, `{tail}` and the variable names are filled.
    script: Vec<String>,
    log_line: String,
    args: String,
    up: String,
    ran: String,
    tails: Tails,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tails {
    long: String,
    short: String,
    /// `{ran}` and `{up}` are marker files.
    first_only: String,
    bind_failure: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../../config/fixtures/host/model.json")).unwrap()
});

fn defaults() -> Settings {
    Settings::defaults()
}

/// The packaged model (what the fake Ollama serves unless a test says otherwise).
fn model_name() -> String {
    defaults().model().id().to_owned()
}

fn origin(url: &str) -> OllamaOrigin {
    parse_ollama_origin("test origin", url).unwrap()
}

/// `/api/ps` exactly as Ollama 0.40.21 printed it with the model loaded on MLX.
const REAL_PS: &str = include_str!("../../../../config/fixtures/host/real_ps.json");

/// `/api/tags` exactly as Ollama 0.40.21 printed it.
const REAL_TAGS: &str = include_str!("../../../../config/fixtures/host/real_tags.json");

#[test]
fn host_config_follows_the_settings() {
    let settings = defaults();
    let c = OllamaConfig::for_host(&settings, &DataLayout::new(&FX.data_dir));
    assert_eq!(&c.origin, settings.model().ollama());
    assert_eq!(c.context_length, settings.model().ollama_context());
    assert_eq!(c.log_path, FX.log_path);
    assert_eq!(c.binary_candidates, settings.model().binary_candidates());
}

/// `EVY_OLLAMA` comes first, then `PATH`, then the packaged locations.
#[test]
fn binary_candidates_follow_the_environment() {
    let lookup = &FX.binary_lookup;
    let env = Environment::from_pairs(
        lookup
            .environment
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str())),
    );
    let settings = Settings::resolve(&env).unwrap();
    assert_eq!(
        settings.model().binary_candidates(),
        lookup.expected.as_slice()
    );
}

#[test]
fn parses_real_ps_output() {
    let ps: PsResponse = serde_json::from_str(REAL_PS).unwrap();
    assert_eq!(
        ps.status_of(&FX.real.model),
        PsStatus {
            loaded: true,
            runner: Some(FX.real.runner.clone()),
            context_length: Some(FX.real.context_length),
        }
    );
    assert_eq!(ps.status_of(&FX.real.other_model), PsStatus::default());
    let empty: PsResponse = serde_json::from_value(FX.real.empty_ps.clone()).unwrap();
    assert_eq!(empty.status_of(&FX.real.model), PsStatus::default());
}

#[test]
fn parses_real_tags_output() {
    let tags: TagsResponse = serde_json::from_str(REAL_TAGS).unwrap();
    let m = tags.find(&FX.real.model).unwrap();
    assert_eq!(
        m.details.as_ref().unwrap().runner.as_deref(),
        Some(FX.real.runner.as_str())
    );
    assert!(tags.find(&FX.real.absent_model).is_none());
}

#[test]
fn model_names_and_endpoints() {
    for (a, b) in &FX.names.same {
        assert!(same_model(a, b), "{a} = {b}");
    }
    for (a, b) in &FX.names.different {
        assert!(!same_model(a, b), "{a} != {b}");
    }
    for case in &FX.names.host_ports {
        assert_eq!(
            origin(&case.url).host_port(),
            case.host_port,
            "{}",
            case.url
        );
    }
}

#[test]
fn binary_lookup_takes_the_first_existing_file() {
    let tmp = tempfile::tempdir().unwrap();
    let real = tmp.path().join(&FX.serve.binary);
    std::fs::write(&real, "").unwrap();
    let missing = tmp.path().join(&FX.serve.missing[0]);
    // A directory named `ollama` is not a binary.
    let directory = tmp.path().to_path_buf();
    assert_eq!(
        locate_binary(&[directory, missing, real.clone()]),
        Some(real)
    );
}

#[derive(Default)]
struct Fake {
    /// Answer at all (every endpoint returns 503 otherwise).
    up: AtomicBool,
    /// Also answer once this file exists (set by a fake `ollama serve` script).
    up_marker: Option<PathBuf>,
    tags: Mutex<Vec<String>>,
    ps: Mutex<Value>,
    /// NDJSON lines `/api/pull` streams, one per `pull_line_interval`.
    pull_lines: Vec<Value>,
    /// Overrides the fixture's `pull_line_interval`.
    pull_line_interval: Option<Duration>,
    /// `/api/pull` goes silent after this many lines (0: before sending the headers).
    pull_stall_after: Option<usize>,
    pull_bodies: Mutex<Vec<Value>>,
    ps_calls: AtomicUsize,
    /// When each `/api/version` request arrived, answered or not.
    version_calls: Mutex<Vec<Instant>>,
}

impl Fake {
    fn is_up(&self) -> bool {
        self.up.load(Ordering::SeqCst) || self.up_marker.as_ref().is_some_and(|p| p.exists())
    }
}

fn loaded_ps(ctx: u64) -> Value {
    let model = model_name();
    let f = &FX.fake_ollama;
    json!({"models":[{"name":model,"model":model,"size":f.size,"context_length":ctx,"runner":f.runner,
                          "details":{"format":f.format,"quantization_level":f.quantization_level}}]})
}

fn no_models() -> Value {
    FX.real.empty_ps.clone()
}

fn unavailable() -> Response {
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

async fn version(State(f): State<Arc<Fake>>) -> Response {
    f.version_calls.lock().unwrap().push(Instant::now());
    if !f.is_up() {
        return unavailable();
    }
    axum::Json(json!({"version": FX.fake_ollama.version})).into_response()
}

async fn tags(State(f): State<Arc<Fake>>) -> Response {
    if !f.is_up() {
        return unavailable();
    }
    let models: Vec<Value> = f
            .tags
            .lock()
            .unwrap()
            .iter()
            .map(|n| {
                let o = &FX.fake_ollama;
                json!({"name":n,"model":n,"size":o.size,"details":{"format":o.format,"runner":o.runner}})
            })
            .collect();
    axum::Json(json!({ "models": models })).into_response()
}

async fn ps(State(f): State<Arc<Fake>>) -> Response {
    if !f.is_up() {
        return unavailable();
    }
    f.ps_calls.fetch_add(1, Ordering::SeqCst);
    axum::Json(f.ps.lock().unwrap().clone()).into_response()
}

async fn pull(State(f): State<Arc<Fake>>, axum::Json(body): axum::Json<Value>) -> Response {
    if !f.is_up() {
        return unavailable();
    }
    f.pull_bodies.lock().unwrap().push(body.clone());
    let succeeds = f
        .pull_lines
        .iter()
        .any(|l| l["status"] == OLLAMA.pull_success);
    if succeeds {
        f.tags
            .lock()
            .unwrap()
            .push(body["model"].as_str().unwrap().to_string());
    }
    if f.pull_stall_after == Some(0) {
        std::future::pending::<()>().await;
    }
    let lines = f.pull_lines.clone();
    let interval = f
        .pull_line_interval
        .unwrap_or(FX.fake_ollama.pull_line_interval);
    let stream = futures::stream::iter(lines).then(move |line| async move {
        tokio::time::sleep(interval).await;
        Ok::<_, Infallible>(format!("{line}\n"))
    });
    let stream = match f.pull_stall_after {
        Some(n) => stream.take(n).chain(futures::stream::pending()).boxed(),
        None => stream.boxed(),
    };
    Response::builder()
        .header("content-type", FX.fake_ollama.pull_content_type.as_str())
        .body(Body::from_stream(stream))
        .unwrap()
}

async fn serve(fake: Arc<Fake>) -> String {
    let paths = &OLLAMA.paths;
    let app = Router::new()
        .route(paths.version, get(version))
        .route(paths.tags, get(tags))
        .route(paths.ps, get(ps))
        .route(paths.pull, post(pull))
        .with_state(fake);
    let listener = tokio::net::TcpListener::bind(&FX.fake_ollama.bind)
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    endpoint_at(&FX.fake_ollama.endpoint, addr)
}

fn endpoint_at(template: &str, addr: std::net::SocketAddr) -> String {
    fill(template, &[("addr", &addr.to_string())])
}

fn dead_addr() -> std::net::SocketAddr {
    let l = std::net::TcpListener::bind(&FX.fake_ollama.bind).unwrap();
    l.local_addr().unwrap()
}

fn dead_endpoint() -> String {
    endpoint_at(&FX.fake_ollama.endpoint, dead_addr())
}

fn pull_body(model: &str) -> Value {
    json!({"model": model, "stream": FX.fake_ollama.pull_request_stream})
}

fn test_config(endpoint: &str, dir: &Path) -> OllamaConfig {
    let settings = defaults();
    let base = OllamaConfig::for_host(&settings, &DataLayout::new(dir));
    let t = &FX.timing;
    OllamaConfig {
        origin: origin(endpoint),
        binary_candidates: Vec::new(),
        timing: ModelTiming {
            poll_interval: t.poll_interval,
            start_timeout: t.start_timeout,
            pull_idle_timeout: t.pull_idle_timeout,
            ..base.timing
        },
        ..base
    }
}

fn scaled_config(
    endpoint: &str,
    dir: &Path,
    adjust: impl FnOnce(&mut crate::config::operational::Operational),
) -> OllamaConfig {
    let settings = Settings::defaults_with(adjust).unwrap();
    OllamaConfig {
        origin: origin(endpoint),
        binary_candidates: Vec::new(),
        ..OllamaConfig::for_host(&settings, &DataLayout::new(dir))
    }
}

async fn wait_for(
    m: &OllamaManager,
    what: &str,
    pred: impl FnMut(&ModelStatus) -> bool,
) -> ModelStatus {
    let mut rx = m.status();
    match tokio::time::timeout(TIMING.timeout(), rx.wait_for(pred)).await {
        Ok(Ok(s)) => s.clone(),
        _ => panic!(
            "timed out waiting for {what}; last: {:?}",
            m.status().borrow()
        ),
    }
}

fn record_states(m: &OllamaManager) -> Arc<Mutex<Vec<ModelState>>> {
    let seen = Arc::new(Mutex::new(vec![m.status().borrow().state.clone()]));
    let mut rx = m.status();
    let out = seen.clone();
    tokio::spawn(async move {
        while rx.changed().await.is_ok() {
            let state = rx.borrow_and_update().state.clone();
            let mut v = out.lock().unwrap();
            if v.last() != Some(&state) {
                v.push(state);
            }
        }
    });
    seen
}

fn fake_with_model() -> Fake {
    let f = Fake::default();
    f.up.store(true, Ordering::SeqCst);
    *f.tags.lock().unwrap() = vec![model_name()];
    *f.ps.lock().unwrap() = no_models();
    f
}

async fn pull_attempts(fake: &Fake, attempts: usize) {
    tokio::time::timeout(TIMING.timeout(), async {
        while fake.pull_bodies.lock().unwrap().len() < attempts {
            tokio::time::sleep(TIMING.poll()).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{attempts} pull attempts"));
}

#[tokio::test]
async fn detects_a_running_ollama_and_polls_ps() {
    let fake = Arc::new(fake_with_model());
    let endpoint = serve(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let m = OllamaManager::new(test_config(&endpoint, tmp.path()));
    m.start(LogSink::discard());

    let f = &FX.fake_ollama;
    let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    assert_eq!(s.version.as_deref(), Some(f.version.as_str()));
    assert!(!s.managed, "this host did not start Ollama");
    assert_eq!(s.endpoint, endpoint);
    assert_eq!(s.model, model_name());
    assert_eq!(
        s.runner.as_deref(),
        Some(f.runner.as_str()),
        "runner from /api/tags"
    );
    assert!(fake.pull_bodies.lock().unwrap().is_empty(), "no pull");

    *fake.ps.lock().unwrap() = loaded_ps(f.loaded_context);
    let s = wait_for(&m, "loaded", |s| s.loaded).await;
    assert_eq!(s.runner.as_deref(), Some(f.runner.as_str()));
    assert_eq!(s.context_length, Some(f.loaded_context));
    assert_eq!(s.state, ModelState::Ready);

    *fake.ps.lock().unwrap() = no_models();
    let s = wait_for(&m, "unloaded", |s| !s.loaded).await;
    assert_eq!(s.context_length, None);
    m.shutdown().await;
}

#[tokio::test]
async fn missing_model_is_pulled_with_progress_that_outlasts_the_idle_timeout() {
    let scenario = &FX.pulls.progress;
    let lines = u32::try_from(scenario.lines.len()).unwrap();
    assert!(scenario.line_interval < scenario.idle_timeout);
    assert!(scenario.line_interval * lines > scenario.idle_timeout);
    let fake = Fake {
        pull_lines: scenario.lines.clone(),
        pull_line_interval: Some(scenario.line_interval),
        ..fake_with_model()
    };
    fake.tags.lock().unwrap().clear();
    let fake = Arc::new(fake);
    let endpoint = serve(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let m = OllamaManager::new(scaled_config(&endpoint, tmp.path(), |o| {
        o.timing.model.pull_idle_timeout = scenario.idle_timeout;
    }));
    let states = record_states(&m);
    let (log, mut log_rx) = LogSink::channel();
    let started = Instant::now();
    m.start(log);

    let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    assert!(started.elapsed() > scenario.idle_timeout);
    assert_eq!(s.runner.as_deref(), Some(FX.fake_ollama.runner.as_str()));
    let bodies = fake.pull_bodies.lock().unwrap().clone();
    assert_eq!(bodies, vec![pull_body(&model_name())], "one pull, no retry");

    let states = states.lock().unwrap().clone();
    let progress = &scenario.progress;
    assert!(
        states.contains(&ModelState::Pulling {
            status: progress.status.clone(),
            completed: Some(progress.completed),
            total: Some(progress.total),
        }),
        "{states:?}"
    );
    assert!(states.contains(&ModelState::Pulling {
        status: scenario.first.clone(),
        completed: None,
        total: None,
    }));
    assert_eq!(states.last(), Some(&ModelState::Ready));
    assert!(
        !states.iter().any(|s| matches!(s, ModelState::Failed(_))),
        "{states:?}"
    );

    let mut lines = Vec::new();
    while let Ok(l) = log_rx.try_recv() {
        lines.push(l.message);
    }
    assert!(lines.contains(&scenario.logged), "{lines:?}");
    m.shutdown().await;
}

#[tokio::test]
async fn a_failed_pull_is_reported() {
    let scenario = &FX.pulls.failed;
    let fake = Fake {
        pull_lines: scenario.lines.clone(),
        ..fake_with_model()
    };
    fake.tags.lock().unwrap().clear();
    let fake = Arc::new(fake);
    let endpoint = serve(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let m = OllamaManager::new(test_config(&endpoint, tmp.path()));
    let states = record_states(&m);
    let (log, mut log_rx) = LogSink::channel();
    m.start(log);
    let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
    let ModelState::Failed(msg) = s.state else {
        unreachable!()
    };
    assert!(msg.contains("file does not exist"), "{msg}");

    pull_attempts(&fake, scenario.attempts).await;
    m.shutdown().await;
    let pulling = ModelState::Pulling {
        status: scenario.first.clone(),
        completed: None,
        total: None,
    };
    let shown = states
        .lock()
        .unwrap()
        .iter()
        .filter(|s| **s == pulling)
        .count();
    assert!(
        shown >= scenario.shown_at_least,
        "progress shown on every attempt: {shown}"
    );
    let mut lines = Vec::new();
    while let Ok(l) = log_rx.try_recv() {
        lines.push(l.message);
    }
    let count = |needle: &str| lines.iter().filter(|l| l.contains(needle)).count();
    for needle in &scenario.logged_once {
        assert_eq!(count(needle), 1, "{needle}: {lines:#?}");
    }
}

/// Ollama accepts the pull, then sends nothing: before the headers, or after one line.
#[tokio::test]
async fn a_stalled_pull_fails_after_the_idle_timeout_and_is_retried() {
    let scenario = &FX.pulls.stalled;
    for &stall_after in &scenario.stall_after {
        let fake = Fake {
            pull_lines: scenario.lines.clone(),
            pull_stall_after: Some(stall_after),
            ..fake_with_model()
        };
        fake.tags.lock().unwrap().clear();
        let fake = Arc::new(fake);
        let endpoint = serve(fake.clone()).await;
        let tmp = tempfile::tempdir().unwrap();
        let config = test_config(&endpoint, tmp.path());
        let idle = FX.timing.pull_idle_timeout;
        assert_eq!(config.timing.pull_idle_timeout, idle);
        let m = OllamaManager::new(config);
        let started = Instant::now();
        m.start(LogSink::discard());
        let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
        let ModelState::Failed(msg) = s.state else {
            unreachable!()
        };
        assert_eq!(
            msg,
            format!(
                "Could not download {}: no progress for {} s",
                model_name(),
                idle.as_secs()
            ),
            "stall after {stall_after} lines"
        );
        assert!(started.elapsed() < FX.timing.stall_bound);
        pull_attempts(&fake, scenario.attempts).await;
        m.shutdown().await;
    }
}

#[tokio::test]
async fn unreachable_and_no_binary_is_not_installed() {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = test_config(&dead_endpoint(), tmp.path());
    config.binary_candidates = vec![tmp.path().join(&FX.serve.missing[1])];
    let m = OllamaManager::new(config);
    m.start(LogSink::discard());
    let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
    assert_eq!(
        s.state,
        ModelState::Failed(defaults().model().not_installed().into())
    );
    assert!(!s.managed);
    m.shutdown().await;
}

#[tokio::test]
async fn a_configured_model_is_checked_pulled_and_polled_by_name() {
    let tmp = tempfile::tempdir().unwrap();
    let scenario = &FX.pulls.other_model;
    let other = scenario.model.as_str();
    let fake = Fake {
        pull_lines: scenario.lines.clone(),
        ..Fake::default()
    };
    fake.up.store(true, Ordering::SeqCst);
    *fake.ps.lock().unwrap() = json!({"models": [
        {"name": other, "model": other, "context_length": scenario.context_length, "runner": scenario.runner}
    ]});
    let fake = Arc::new(fake);
    let endpoint = serve(fake.clone()).await;
    let mut config = test_config(&endpoint, tmp.path());
    config.model = other.to_owned();
    let m = OllamaManager::new(config);
    assert_eq!(m.status().borrow().model, other);
    assert_eq!(m.status().borrow().endpoint, endpoint);
    m.start(LogSink::discard());
    let s = wait_for(&m, "loaded", |s| s.loaded).await;
    assert_eq!(s.state, ModelState::Ready);
    assert_eq!(s.context_length, Some(scenario.context_length));
    assert_eq!(*fake.pull_bodies.lock().unwrap(), vec![pull_body(other)]);
    assert_eq!(*fake.tags.lock().unwrap(), vec![other.to_owned()]);
    m.shutdown().await;
}

#[tokio::test]
async fn an_unreachable_external_origin_is_never_started() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_binary(tmp.path(), &FX.serve.tails.long);
    let dead = endpoint_at(&FX.fake_ollama.external_endpoint, dead_addr());
    let mut config = test_config(&dead, tmp.path());
    assert_eq!(config.origin.management(), OllamaManagement::External);
    config.binary_candidates = vec![bin];
    let m = OllamaManager::new(config);
    m.start(LogSink::discard());
    let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
    let ModelState::Failed(message) = s.state else {
        unreachable!()
    };
    assert!(message.contains("unavailable"), "{message}");
    assert!(!s.managed);
    tokio::time::sleep(TIMING.settle()).await;
    assert!(
        !tmp.path().join(&FX.serve.spawned).exists(),
        "spawned a serve"
    );
    m.shutdown().await;
}

#[tokio::test]
async fn an_external_origin_without_the_model_is_never_pulled_into() {
    let fake = Fake {
        pull_lines: FX.pulls.external.clone(),
        ..Fake::default()
    };
    fake.up.store(true, Ordering::SeqCst);
    *fake.ps.lock().unwrap() = no_models();
    let fake = Arc::new(fake);
    let endpoint = serve(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut config = test_config(&endpoint, tmp.path());
    config.origin = OllamaOrigin::external_for_tests(config.origin.url().clone());
    let m = OllamaManager::new(config);
    m.start(LogSink::discard());
    let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
    let ModelState::Failed(message) = s.state else {
        unreachable!()
    };
    assert!(message.contains("not available"), "{message}");
    assert!(fake.pull_bodies.lock().unwrap().is_empty());
    m.shutdown().await;
}

/// Write an executable fake `ollama` that records how it was started into `<dir>/spawned`.
fn fake_binary(dir: &Path, tail: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt as _;
    let serve = &FX.serve;
    let path = dir.join(&serve.binary);
    let model = defaults();
    let script = fill(
        &serve.script.join("\n"),
        &[
            ("tmp", &dir.join(&serve.spawned_tmp).display().to_string()),
            ("spawned", &dir.join(&serve.spawned).display().to_string()),
            ("context_variable", model.model().context_variable()),
            ("host_variable", model.model().host_variable()),
            ("tail", tail),
        ],
    );
    std::fs::write(&path, script).unwrap();
    let mode = u32::from_str_radix(&serve.mode, 8).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    path
}

#[tokio::test]
async fn spawns_a_detached_serve_with_the_context_length() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_binary(tmp.path(), &FX.serve.tails.long);
    let fake = Fake {
        up_marker: Some(tmp.path().join(&FX.serve.spawned)),
        ..fake_with_model()
    };
    fake.up.store(false, Ordering::SeqCst);
    let endpoint = serve(Arc::new(fake)).await;
    let mut config = test_config(&endpoint, tmp.path());
    config.binary_candidates = vec![tmp.path().join(&FX.serve.missing[2]), bin];
    let m = OllamaManager::new(config);
    let states = record_states(&m);
    m.start(LogSink::discard());

    let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    assert!(s.managed, "this host started Ollama");
    assert!(states.lock().unwrap().contains(&ModelState::Starting));

    let spawned = std::fs::read_to_string(tmp.path().join(&FX.serve.spawned)).unwrap();
    let field = |k: &str| {
        spawned
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{k}=")))
            .unwrap()
            .to_string()
    };
    assert_eq!(field("args"), FX.serve.args);
    assert_eq!(
        field("ctx"),
        defaults().model().ollama_context().to_string()
    );
    assert_eq!(Some(field("host")), origin(&endpoint).host_port());
    assert_eq!(field("pid"), field("pgid"), "own session and process group");
    let log = std::fs::read_to_string(DataLayout::new(tmp.path()).ollama_log()).unwrap();
    assert!(log.contains(&FX.serve.log_line), "{log}");
    m.shutdown().await;
}

#[tokio::test]
async fn a_started_serve_stays_managed_across_failed_pulls_until_it_exits() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_binary(tmp.path(), &FX.serve.tails.short);
    let fake = Fake {
        up_marker: Some(tmp.path().join(&FX.serve.spawned)),
        pull_lines: FX.pulls.error.lines.clone(),
        ..fake_with_model()
    };
    fake.up.store(false, Ordering::SeqCst);
    fake.tags.lock().unwrap().clear();
    let fake = Arc::new(fake);
    let endpoint = serve(fake.clone()).await;
    let mut config = test_config(&endpoint, tmp.path());
    config.binary_candidates = vec![bin];
    let m = OllamaManager::new(config);
    let (log, mut log_rx) = LogSink::channel();
    m.start(log);

    let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
    assert!(s.managed);
    pull_attempts(&fake, FX.pulls.error.attempts).await;
    assert!(m.status().borrow().managed, "{:?}", m.status().borrow());

    let s = wait_for(&m, "not managed", |s| !s.managed).await;
    assert_eq!(s.version.as_deref(), Some(FX.fake_ollama.version.as_str()));
    m.shutdown().await;
    let mut lines = Vec::new();
    while let Ok(l) = log_rx.try_recv() {
        lines.push(l.message);
    }
    assert!(
        lines
            .iter()
            .any(|l| l.contains("the ollama serve this host started exited")),
        "{lines:#?}"
    );
}

#[tokio::test]
async fn a_started_serve_that_exits_is_unmanaged_while_its_replacement_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let up = tmp.path().join(&FX.serve.up);
    let ran = tmp.path().join(&FX.serve.ran);
    // The first serve answers for a while, then exits; every later serve exits at once.
    let bin = fake_binary(
        tmp.path(),
        &fill(
            &FX.serve.tails.first_only,
            &[
                ("ran", &ran.display().to_string()),
                ("up", &up.display().to_string()),
            ],
        ),
    );
    let fake = Fake {
        up_marker: Some(up),
        pull_lines: FX.pulls.error.lines.clone(),
        ..Fake::default()
    };
    let endpoint = serve(Arc::new(fake)).await;
    let mut config = test_config(&endpoint, tmp.path());
    config.binary_candidates = vec![bin];
    config.timing.start_timeout = FX.timing.short_start_timeout;
    let m = OllamaManager::new(config);
    m.start(LogSink::discard());

    // Only the failed pull: a serve too slow to start is `Failed` too, and not managed.
    let s = wait_for(
        &m,
        "Failed pull",
        |s| matches!(&s.state, ModelState::Failed(msg) if !msg.starts_with("Ollama did not start")),
    )
    .await;
    assert!(s.managed, "{s:?}");
    wait_for(&m, "not managed", |s| !s.managed).await;
    let s = wait_for(
        &m,
        "the replacement failed",
        |s| matches!(&s.state, ModelState::Failed(msg) if msg.starts_with("Ollama did not start")),
    )
    .await;
    assert!(!s.managed, "{s:?}");
    m.shutdown().await;
}

#[tokio::test]
async fn losing_the_start_race_finds_the_winner() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_binary(tmp.path(), &FX.serve.tails.bind_failure);
    let fake = Arc::new(fake_with_model());
    fake.up.store(false, Ordering::SeqCst);
    let endpoint = serve(fake.clone()).await;
    let mut config = test_config(&endpoint, tmp.path());
    config.binary_candidates = vec![bin];
    let m = OllamaManager::new(config);
    m.start(LogSink::discard());

    wait_for(&m, "Starting", |s| s.state == ModelState::Starting).await;
    let marker = tmp.path().join(&FX.serve.spawned);
    tokio::time::timeout(TIMING.short_timeout(), async {
        while !marker.exists() {
            tokio::time::sleep(TIMING.poll()).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(FX.timing.winner_delay).await;
    assert_eq!(m.status().borrow().state, ModelState::Starting);
    fake.up.store(true, Ordering::SeqCst);

    let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    assert!(!s.managed, "the other host's serve is the one running");
    m.shutdown().await;
}

#[tokio::test]
async fn a_serve_that_answers_late_is_found_by_polls_a_start_poll_apart() {
    let slow = &FX.slow_start;
    assert!(slow.start_poll < slow.answer_after && slow.answer_after < slow.start_timeout);
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_binary(tmp.path(), &FX.serve.tails.long);
    let fake = Arc::new(fake_with_model());
    fake.up.store(false, Ordering::SeqCst);
    let endpoint = serve(fake.clone()).await;
    let mut config = scaled_config(&endpoint, tmp.path(), |o| {
        o.timing.model.start_poll = slow.start_poll;
        o.timing.model.start_timeout = slow.start_timeout;
    });
    assert_eq!(config.timing.start_poll, slow.start_poll);
    assert_eq!(config.timing.start_timeout, slow.start_timeout);
    config.binary_candidates = vec![bin];
    let m = OllamaManager::new(config);
    m.start(LogSink::discard());

    let marker = tmp.path().join(&FX.serve.spawned);
    tokio::time::timeout(TIMING.short_timeout(), async {
        while !marker.exists() {
            tokio::time::sleep(TIMING.poll()).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(slow.answer_after).await;
    fake.up.store(true, Ordering::SeqCst);

    let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    assert!(s.managed, "found the serve this host started");
    m.shutdown().await;
    // The first check found nothing and started the serve; the rest are its start polls.
    let calls = fake.version_calls.lock().unwrap().clone();
    let polls = &calls[1..];
    assert!(polls.len() > 1, "unanswered polls were retried: {polls:?}");
    for pair in polls.windows(2) {
        let gap = pair[1] - pair[0];
        assert!(gap >= slow.start_poll, "polls {gap:?} apart");
    }
}

#[tokio::test]
async fn ollama_going_away_leaves_ready_and_recovers() {
    let fake = Arc::new(fake_with_model());
    let context = FX.fake_ollama.reloaded_context;
    *fake.ps.lock().unwrap() = loaded_ps(context);
    let endpoint = serve(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let m = OllamaManager::new(test_config(&endpoint, tmp.path()));
    m.start(LogSink::discard());
    wait_for(&m, "loaded", |s| s.loaded && s.state == ModelState::Ready).await;

    fake.up.store(false, Ordering::SeqCst);
    let s = wait_for(&m, "not ready", |s| s.state != ModelState::Ready).await;
    assert!(!s.loaded);

    fake.up.store(true, Ordering::SeqCst);
    let s = wait_for(&m, "Ready again", |s| {
        s.state == ModelState::Ready && s.loaded
    })
    .await;
    assert_eq!(s.context_length, Some(context));
    m.shutdown().await;
}

#[tokio::test]
async fn shutdown_stops_polling() {
    let fake = Arc::new(fake_with_model());
    let endpoint = serve(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let m = OllamaManager::new(test_config(&endpoint, tmp.path()));
    m.start(LogSink::discard());
    wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    tokio::time::sleep(FX.timing.polling).await;
    m.shutdown().await;
    let calls = fake.ps_calls.load(Ordering::SeqCst);
    assert!(calls >= 1);
    tokio::time::sleep(TIMING.settle()).await;
    assert_eq!(fake.ps_calls.load(Ordering::SeqCst), calls);
    m.shutdown().await; // idempotent
}
