use std::collections::BTreeMap;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use evy_contracts::fill;
use evy_contracts::parts::REPAIR_TEXT;
use serde::Deserialize;
use serde_json::{Value, json};

use super::*;
use crate::config::Environment;
use crate::config::endpoints::parse_ollama_origin;
use crate::config::timing::millis;
use crate::deps::progress::ProgressSink;
use evy_test_support::timing::TIMING;
use evy_test_support::waits;

mod answers;
mod check;
mod copy;
mod fake;
mod installs;
mod pair;
mod shutdown;
mod updates;

use fake::{Fake, loaded_ps, no_models, serve};
use installs::manager;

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
    named: PathBuf,
    search_path: Vec<PathBuf>,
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
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Pulls {
    progress: ProgressPull,
    failed: FailedPull,
    stalled: StalledPull,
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
    logged_once: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StalledPull {
    lines: Vec<Value>,
    stall_after: Vec<usize>,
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

/// The packaged model (what the fake Ollama has unless a test says otherwise).
fn model_name() -> String {
    defaults().model().base().to_owned()
}

/// EVY's copy of it.
fn copy_name() -> String {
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
}

#[test]
fn where_ollama_is_looked_for_follows_the_environment() {
    let lookup = &FX.binary_lookup;
    let env = Environment::from_pairs(
        lookup
            .environment
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str())),
    );
    let settings = Settings::resolve(&env).unwrap();
    let programs = settings.programs();
    assert_eq!(programs.named("EVY_OLLAMA"), Some(&*lookup.named));
    assert_eq!(programs.search_path, lookup.search_path);
}

fn endpoint_at(template: &str, addr: std::net::SocketAddr) -> String {
    fill(template, &[("addr", &addr.to_string())])
}

fn dead_addr() -> std::net::SocketAddr {
    let l = std::net::TcpListener::bind(&FX.fake_ollama.bind).unwrap();
    l.local_addr().unwrap()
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

/// A manager with the config `config` that found the server without the model.
async fn without_the_model(config: OllamaConfig, dir: &Path, log: LogSink) -> OllamaManager {
    let missing = ModelState::Failed(ModelFailure::ModelMissing {
        address: config.endpoint(),
        model: config.model.clone(),
    });
    let m = manager(config, dir, None);
    m.start(log);
    wait_for(&m, "the missing model", |s| s.state == missing).await;
    m
}

/// The steps a repair reports.
fn steps() -> (ProgressSink, Arc<Mutex<Vec<String>>>) {
    let seen = Arc::<Mutex<Vec<String>>>::default();
    let told = seen.clone();
    let sink = ProgressSink::new(move |step| told.lock().unwrap().push(step));
    (sink, seen)
}

#[tokio::test]
async fn detects_a_running_ollama_and_polls_ps() {
    let fake = Arc::new(fake_with_model());
    let endpoint = serve(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let m = manager(test_config(&endpoint, tmp.path()), tmp.path(), None);
    m.start(LogSink::discard());

    let f = &FX.fake_ollama;
    let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    assert_eq!(s.version.as_deref(), Some(f.version.as_str()));
    assert!(!s.managed, "this host did not start Ollama");
    assert_eq!(s.endpoint, endpoint);
    assert_eq!(s.model, copy_name());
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

    // Ollama loads two models of one digest once, under the name it was first called by.
    let digest = fake.digests.lock().unwrap()[&copy_name()].clone();
    let twin = json!({ "name": "twin", "digest": digest, "context_length": f.loaded_context });
    *fake.ps.lock().unwrap() = json!({ "models": [twin] });
    wait_for(&m, "loaded as its twin", |s| s.loaded).await;
    m.shutdown().await;
}

#[tokio::test]
async fn a_missing_model_is_downloaded_with_progress_that_outlasts_the_idle_timeout() {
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
    let config = scaled_config(&endpoint, tmp.path(), |o| {
        o.timing.model.pull_idle_timeout = scenario.idle_timeout;
    });
    let (log, mut log_rx) = LogSink::channel();
    let m = without_the_model(config, tmp.path(), log).await;
    assert!(fake.pull_bodies.lock().unwrap().is_empty(), "it only looks");
    let states = record_states(&m);
    let (sink, told) = steps();
    let started = Instant::now();
    m.download(&sink).await.unwrap();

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
    let told = told.lock().unwrap().clone();
    let known = REPAIR_TEXT
        .steps
        .download(Some(progress.completed), Some(progress.total));
    assert!(told.contains(&known), "{told:?}");
    let repeats = told.windows(2).any(|pair| pair[0] == pair[1]);
    assert!(!repeats, "each step is told once: {told:?}");

    let mut lines = Vec::new();
    while let Ok(l) = log_rx.try_recv() {
        lines.push(l.message);
    }
    assert!(lines.contains(&scenario.logged), "{lines:?}");
    m.shutdown().await;
}

#[tokio::test]
async fn a_failed_download_is_reported_and_not_begun_again() {
    let scenario = &FX.pulls.failed;
    let fake = Fake {
        pull_lines: scenario.lines.clone(),
        ..fake_with_model()
    };
    fake.tags.lock().unwrap().clear();
    let fake = Arc::new(fake);
    let endpoint = serve(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let (log, mut log_rx) = LogSink::channel();
    let m = without_the_model(test_config(&endpoint, tmp.path()), tmp.path(), log).await;
    let failed = m.download(&ProgressSink::discard()).await.unwrap_err();
    assert!(failed.message.contains("file does not exist"), "{failed:?}");
    let missing = |s: &ModelStatus| {
        matches!(
            s.state,
            ModelState::Failed(ModelFailure::ModelMissing { .. })
        )
    };
    wait_for(&m, "the missing model", missing).await;
    let pulls = || fake.pull_bodies.lock().unwrap().len();
    waits::never("another download", || pulls() > 1).await;
    // A download that I start elsewhere is found.
    fake.tags.lock().unwrap().push(model_name());
    wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    m.shutdown().await;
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
async fn a_stalled_download_fails_after_the_idle_timeout() {
    let scenario = &FX.pulls.stalled;
    for &stall_after in &scenario.stall_after {
        let fake = Fake {
            pull_lines: scenario.lines.clone(),
            pull_stall_after: Some(stall_after),
            ..fake_with_model()
        };
        fake.tags.lock().unwrap().clear();
        let endpoint = serve(Arc::new(fake)).await;
        let tmp = tempfile::tempdir().unwrap();
        let config = test_config(&endpoint, tmp.path());
        let idle = FX.timing.pull_idle_timeout;
        assert_eq!(config.timing.pull_idle_timeout, idle);
        let m = without_the_model(config, tmp.path(), LogSink::discard()).await;
        let started = Instant::now();
        let failed = m.download(&ProgressSink::discard()).await.unwrap_err();
        let why = format!("no progress for {} s", idle.as_secs());
        assert!(
            failed.message.ends_with(&why),
            "stall after {stall_after} lines: {failed:?}"
        );
        assert!(started.elapsed() < FX.timing.stall_bound);
        m.shutdown().await;
    }
}

/// What a Stop of mine does to a download.
#[tokio::test]
async fn a_download_that_is_dropped_ends_and_the_server_stays_managed() {
    let fake = Fake {
        pull_lines: FX.pulls.stalled.lines.clone(),
        pull_stall_after: Some(1),
        ..fake_with_model()
    };
    fake.tags.lock().unwrap().clear();
    let fake = Arc::new(fake);
    let endpoint = serve(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    // Nothing but the drop ends it.
    let config = scaled_config(&endpoint, tmp.path(), |_| {});
    let m = without_the_model(config, tmp.path(), LogSink::discard()).await;
    let (sink, told) = steps();
    tokio::select! {
        ended = m.download(&sink) => panic!("{ended:?}"),
        () = waits::until("a step", TIMING.timeout(), || !told.lock().unwrap().is_empty()) => {}
    }
    let missing = |s: &ModelStatus| {
        matches!(
            s.state,
            ModelState::Failed(ModelFailure::ModelMissing { .. })
        )
    };
    wait_for(&m, "the missing model", missing).await;
    fake.tags.lock().unwrap().push(model_name());
    wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    assert_eq!(fake.pull_bodies.lock().unwrap().len(), 1);
    m.shutdown().await;
}

#[tokio::test]
async fn a_configured_model_is_checked_downloaded_and_polled_by_name() {
    let tmp = tempfile::tempdir().unwrap();
    let scenario = &FX.pulls.other_model;
    let other = scenario.model.as_str();
    let fake = Fake {
        pull_lines: scenario.lines.clone(),
        ..Fake::default()
    };
    fake.up.store(true, Ordering::SeqCst);
    let copy = format!("evy-{other}");
    *fake.ps.lock().unwrap() = json!({"models": [
        {"name": copy, "model": copy, "context_length": scenario.context_length, "runner": scenario.runner}
    ]});
    let fake = Arc::new(fake);
    let endpoint = serve(fake.clone()).await;
    let mut config = test_config(&endpoint, tmp.path());
    config.model = other.to_owned();
    config.called.clone_from(&copy);
    let m = without_the_model(config, tmp.path(), LogSink::discard()).await;
    assert_eq!(m.status().borrow().model, copy);
    assert_eq!(m.status().borrow().endpoint, endpoint);
    m.download(&ProgressSink::discard()).await.unwrap();
    let s = wait_for(&m, "loaded", |s| s.loaded).await;
    assert_eq!(s.state, ModelState::Ready);
    assert_eq!(s.context_length, Some(scenario.context_length));
    assert_eq!(*fake.pull_bodies.lock().unwrap(), vec![pull_body(other)]);
    assert_eq!(*fake.tags.lock().unwrap(), [other, &*copy]);
    m.shutdown().await;
}

#[tokio::test]
async fn an_unreachable_external_origin_is_never_started() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_binary(tmp.path(), &FX.serve.tails.long);
    let dead = endpoint_at(&FX.fake_ollama.external_endpoint, dead_addr());
    let config = test_config(&dead, tmp.path());
    assert_eq!(config.origin.management(), OllamaManagement::External);
    let m = manager(config, tmp.path(), Some(bin));
    m.start(LogSink::discard());
    let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
    let ModelState::Failed(ModelFailure::ServerUnreachable { why }) = s.state else {
        panic!("{:?}", s.state)
    };
    assert!(why.contains("unavailable"), "{why}");
    assert!(!s.managed);
    let spawned = tmp.path().join(&FX.serve.spawned);
    waits::never("a serve is spawned", || spawned.exists()).await;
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
    let m = manager(config, tmp.path(), None);
    m.start(LogSink::discard());
    let s = wait_for(&m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
    let missing = ModelFailure::ModelMissing {
        address: endpoint,
        model: model_name(),
    };
    assert_eq!(s.state, ModelState::Failed(missing));
    assert!(fake.pull_bodies.lock().unwrap().is_empty());
    let m = Arc::new(m);
    assert!(m.clone().repairs().is_none(), "nothing there is EVY's");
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
async fn spawns_a_detached_serve_at_its_address() {
    let tmp = tempfile::tempdir().unwrap();
    fake_binary(tmp.path(), &FX.serve.tails.long);
    let fake = Fake {
        up_marker: Some(tmp.path().join(&FX.serve.spawned)),
        ..fake_with_model()
    };
    fake.up.store(false, Ordering::SeqCst);
    let endpoint = serve(Arc::new(fake)).await;
    let config = test_config(&endpoint, tmp.path());
    let m = manager(config, tmp.path(), None);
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
    assert_eq!(Some(field("host")), origin(&endpoint).host_port());
    assert_eq!(field("pid"), field("pgid"), "own session and process group");
    let log = std::fs::read_to_string(DataLayout::new(tmp.path()).ollama_log()).unwrap();
    assert!(log.contains(&FX.serve.log_line), "{log}");
    m.shutdown().await;
}

#[tokio::test]
async fn a_started_serve_stays_managed_across_a_failed_download_until_it_exits() {
    let tmp = tempfile::tempdir().unwrap();
    let up = tmp.path().join(&FX.serve.up);
    let ran = tmp.path().join(&FX.serve.ran);
    let fill_in = [
        ("ran", &*ran.display().to_string()),
        ("up", &*up.display().to_string()),
    ];
    // The first serve answers for a while, then exits; every later serve exits at once.
    fake_binary(tmp.path(), &fill(&FX.serve.tails.first_only, &fill_in));
    let fake = Fake {
        up_marker: Some(up),
        pull_lines: FX.pulls.failed.lines.clone(),
        ..Fake::default()
    };
    let endpoint = serve(Arc::new(fake)).await;
    let mut config = test_config(&endpoint, tmp.path());
    config.timing.start_timeout = FX.timing.short_start_timeout;
    let (log, mut log_rx) = LogSink::channel();
    let m = without_the_model(config, tmp.path(), log).await;
    assert!(m.status().borrow().managed);
    assert_eq!(m.program(), Program::Found);
    m.download(&ProgressSink::discard()).await.unwrap_err();
    assert!(m.status().borrow().managed, "{:?}", m.status().borrow());

    let s = wait_for(&m, "not managed", |s| !s.managed).await;
    assert_eq!(s.version.as_deref(), Some(FX.fake_ollama.version.as_str()));
    let silent = |s: &ModelStatus| {
        matches!(
            s.state,
            ModelState::Failed(ModelFailure::ServerUnreachable { .. })
        )
    };
    wait_for(&m, "the silence", silent).await;
    // Another one is started only when that is asked for, and this one fails.
    let failed = m.start_server(&ProgressSink::discard()).await.unwrap_err();
    assert!(failed.message.contains("did not start"), "{failed:?}");
    let s = wait_for(&m, "the silence", silent).await;
    assert!(!s.managed, "{s:?}");
    m.shutdown().await;
    let mut lines = Vec::new();
    while let Ok(l) = log_rx.try_recv() {
        lines.push(l.message);
    }
    let exited = |l: &String| l.contains("the ollama serve this host started exited");
    assert!(lines.iter().any(exited), "{lines:#?}");
}

async fn serve_spawned(dir: &Path) {
    let marker = dir.join(&FX.serve.spawned);
    let limit = TIMING.short_timeout();
    waits::until("a spawned serve", limit, || marker.exists()).await;
}

async fn stays_starting(m: &OllamaManager, window: Duration) {
    let status = m.status();
    let left = || status.borrow().state != ModelState::Starting;
    waits::never_within("the start ends unanswered", window, left).await;
}

#[tokio::test]
async fn losing_the_start_race_finds_the_winner() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = fake_binary(tmp.path(), &FX.serve.tails.bind_failure);
    let fake = Arc::new(fake_with_model());
    fake.up.store(false, Ordering::SeqCst);
    let endpoint = serve(fake.clone()).await;
    let config = test_config(&endpoint, tmp.path());
    let m = manager(config, tmp.path(), Some(bin));
    m.start(LogSink::discard());

    wait_for(&m, "Starting", |s| s.state == ModelState::Starting).await;
    serve_spawned(tmp.path()).await;
    stays_starting(&m, FX.timing.winner_delay).await;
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
    let config = scaled_config(&endpoint, tmp.path(), |o| {
        o.timing.model.start_poll = slow.start_poll;
        o.timing.model.start_timeout = slow.start_timeout;
    });
    assert_eq!(config.timing.start_poll, slow.start_poll);
    assert_eq!(config.timing.start_timeout, slow.start_timeout);
    let m = manager(config, tmp.path(), Some(bin));
    m.start(LogSink::discard());

    serve_spawned(tmp.path()).await;
    stays_starting(&m, slow.answer_after).await;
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
    let m = manager(test_config(&endpoint, tmp.path()), tmp.path(), None);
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

/// Ollama says what is loaded only once a load has ended. Taken for gone, it would lose the load, which
/// then begins again and again.
#[tokio::test]
async fn an_ollama_that_loads_a_model_is_not_gone() {
    let fake = Arc::new(fake_with_model());
    let endpoint = serve(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let mut config = test_config(&endpoint, tmp.path());
    config.timing.request_timeout = FX.timing.poll_interval;
    let m = manager(config, tmp.path(), None);
    m.start(LogSink::discard());
    wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;

    let states = record_states(&m);
    fake.loading.store(true, Ordering::SeqCst);
    let asked = fake.ps_calls.load(Ordering::SeqCst);
    let asked_on = || fake.ps_calls.load(Ordering::SeqCst) >= asked + 3;
    waits::until("another question", TIMING.timeout(), asked_on).await;
    *fake.ps.lock().unwrap() = loaded_ps(FX.fake_ollama.loaded_context);
    fake.loading.store(false, Ordering::SeqCst);
    wait_for(&m, "loaded", |s| s.loaded).await;
    assert_eq!(*states.lock().unwrap(), [ModelState::Ready]);
    m.shutdown().await;
}
