//! Live Pi adapter tests. Every test is `#[ignore]` (needs Docker, the Pi image and Ollama serving
//! `qwen3.5:2b-mlx`):
//! `cargo test -p evy-host --test live_pi -- --ignored --test-threads=1 --nocapture`.
//!
//! Each test uses its own data dir and a unique fake host id, so container names never collide,
//! and removes its container even when it fails. Prompts are literal: the model is a 2B one.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use evy_host::acp::{AcpConnection, AgentInfo, TurnEvent, TurnOutcome};
use evy_host::api::{LogLevel, LogSink};
use evy_host::config::operational::millis;
use evy_host::config::{Environment, HostConfig, Settings};
use evy_host::contracts::{ACP, RUNTIMES, fill};
use evy_host::runtime::docker::Docker;
use evy_host::runtime::{HistoryTurn, PiAdapter, ProgressSink, RuntimeAdapter};
use serde::Deserialize;
use tokio::sync::mpsc;

#[allow(dead_code)] // each test binary uses a different part
mod support;
use support::live::{ADAPTERS, LIVE, RECALL, fixture};

/// `config/fixtures/host/live_pi.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    /// How long `import_and_load` waits for the connection's replay summary after the load
    /// returned.
    #[serde(rename = "summary_timeout_ms", deserialize_with = "millis")]
    summary_timeout: Duration,
    /// From `session/cancel` to the turn's `Done`.
    #[serde(rename = "cancel_timeout_ms", deserialize_with = "millis")]
    cancel_timeout: Duration,
    /// Pause after killing the client, before cleaning up.
    #[serde(rename = "crash_settle_ms", deserialize_with = "millis")]
    crash_settle: Duration,
    /// Temp dir prefix; the colon, comma and space check that the bind mounts take any valid
    /// macOS path.
    dir_prefix: String,
    host_id: HostIdShape,
    /// Imported history; `{code}` is the recall code.
    history: Vec<PastTurn>,
    /// Replayed history text that must not appear in a reply.
    leak_markers: Vec<String>,
    /// Lines of an imported session file before any new turn.
    imported_lines: usize,
    profile: Profile,
    long_prompt: String,
    /// Characters streamed before the test cancels.
    cancel_after_chars: usize,
    beyond_window: BeyondWindow,
    native: Native,
}

/// One prompt longer than Pi's former 32,768-token window: a code, filler, then the question.
/// It stays below the packaged window minus Pi's compaction reserve and retained tokens, where
/// Pi would compact instead of sending it whole.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct BeyondWindow {
    plant: String,
    filler: String,
    repeats: usize,
    ask: String,
    code: String,
    former_window_tokens: u64,
}

/// A unique fake host id: random hex characters, then a fixed suffix.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HostIdShape {
    random_chars: usize,
    suffix: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct PastTurn {
    turn_id: String,
    user: String,
    assistant: String,
    /// How long ago the turn completed.
    age_ms: i64,
}

/// The EVY-managed Pi config files, relative to the data dir.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    dir: String,
    models: String,
    settings: String,
    system: String,
}

/// A code planted in a native session and asked for in the next turn.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Native {
    plant: String,
    ask: String,
    code: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    fixture(
        "live_pi.json",
        include_str!("../../../config/fixtures/host/live_pi.json"),
    )
});

struct Harness {
    adapter: PiAdapter,
    docker: Docker,
    container: String,
    dir: tempfile::TempDir,
    /// Replay summaries (dropped update counts) of the current connection (see [`test_log`]).
    replays: tokio::sync::Mutex<mpsc::UnboundedReceiver<usize>>,
}

impl Harness {
    async fn new() -> Harness {
        // Under target/ (inside the home directory), which the Docker VM shares. The colon, comma
        // and space check that the bind mounts take any valid macOS path.
        let dir = tempfile::Builder::new()
            .prefix(&FX.dir_prefix)
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap();
        let host_id = format!(
            "{}{}",
            &uuid::Uuid::new_v4().simple().to_string()[..FX.host_id.random_chars],
            FX.host_id.suffix
        );
        let config = HostConfig::new(&ADAPTERS.host_name, dir.path())
            .with_settings(Settings::resolve(&Environment::from_process()).unwrap());
        let adapter = PiAdapter::new(&config, &host_id);
        let container = adapter.describe().container;
        let docker = Docker::locate(
            Settings::resolve(&Environment::from_process())
                .expect("settings")
                .docker(),
        )
        .expect("docker");
        adapter.cleanup().await.unwrap();
        Harness {
            adapter,
            docker,
            container,
            dir,
            replays: tokio::sync::Mutex::new(mpsc::unbounded_channel().1),
        }
    }

    async fn prepare_and_start(&self) -> (AcpConnection, AgentInfo) {
        let (progress, mut steps) = ProgressSink::channel();
        let t = Instant::now();
        self.adapter.prepare(&progress).await.unwrap();
        drop(progress);
        let mut all = Vec::new();
        while let Ok(s) = steps.try_recv() {
            all.push(s);
        }
        assert!(
            all.iter().any(|s| s.contains("writing Pi settings")),
            "{all:?}"
        );
        eprintln!("prepare: {:.2?}", t.elapsed());
        let t = Instant::now();
        let (log, replays) = test_log();
        *self.replays.lock().await = replays;
        let started = self.adapter.start(log).await.unwrap();
        eprintln!("start (docker run + initialize): {:.2?}", t.elapsed());
        (started.conn, started.info)
    }

    async fn container_names(&self) -> Vec<String> {
        self.docker.ps_names(&self.container).await.unwrap()
    }

    /// Graceful shutdown as the engine does it, then `stop`; asserts nothing is left.
    async fn finish(&self, conn: AcpConnection) {
        let t = Instant::now();
        conn.shutdown(ADAPTERS.shutdown_grace).await;
        self.adapter.stop().await.unwrap();
        eprintln!("shutdown + stop: {:.2?}", t.elapsed());
        assert!(self.container_names().await.is_empty());
    }

    fn turns(&self) -> Vec<HistoryTurn> {
        ferry_history()
    }

    /// The session cwd the engine would use.
    fn cwd(&self) -> String {
        self.adapter.describe().session_cwd
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::process::Command::new(self.docker.binary())
            .args(["rm", "-f", &self.container])
            .output();
    }
}

/// Logs info and above to stderr (`--nocapture` to see them) and forwards the count of every
/// "dropped <n> replayed updates during session/load" summary.
fn test_log() -> (LogSink, mpsc::UnboundedReceiver<usize>) {
    let (sink, mut rx) = LogSink::channel();
    let (replays, replays_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some(line) = rx.recv().await {
            let count = line
                .message
                .strip_prefix("dropped ")
                .filter(|rest| rest.contains(" replayed updates during session/load"))
                .and_then(|rest| rest.split(' ').next()?.parse::<usize>().ok());
            if let Some(count) = count {
                let _ = replays.send(count);
            }
            if line.level >= LogLevel::Info {
                eprintln!("{line}");
            }
        }
    });
    (sink, replays_rx)
}

fn ferry_history() -> Vec<HistoryTurn> {
    let now = evy_host::record::now_ms();
    let code = [("code", RECALL.code.as_str())];
    FX.history
        .iter()
        .map(|t| HistoryTurn {
            turn_id: t.turn_id.clone(),
            user_text: fill(&t.user, &code),
            assistant_text: fill(&t.assistant, &code),
            completed_at_ms: now - t.age_ms,
        })
        .collect()
}

/// A fresh id as the engine chooses one for an import.
fn new_session_id() -> String {
    format!(
        "{}{}",
        RUNTIMES.imported_session_prefix,
        uuid::Uuid::now_v7()
    )
}

/// Sends a prompt and collects the reply text and the outcome.
async fn ask(conn: &AcpConnection, session_id: &str, text: &str) -> (String, TurnOutcome) {
    let t = Instant::now();
    let mut rx = conn.prompt(session_id, text);
    let mut reply = String::new();
    let outcome = tokio::time::timeout(ADAPTERS.turn_timeout, async {
        while let Some(event) = rx.recv().await {
            match event {
                TurnEvent::MessageChunk(s) => reply.push_str(&s),
                TurnEvent::Done(outcome) => return outcome,
                TurnEvent::ThoughtChunk(_)
                | TurnEvent::ToolActivity(_)
                | TurnEvent::Usage { .. } => {}
            }
        }
        panic!("stream ended without Done");
    })
    .await
    .expect("turn timed out");
    eprintln!(
        "  Q: {text:?}\n  A ({:.2?}, {outcome:?}): {reply:?}",
        t.elapsed()
    );
    (reply, outcome)
}

async fn import_and_load(h: &Harness, conn: &AcpConnection, session_id: &str) {
    let t = Instant::now();
    h.adapter
        .import_history(session_id, &h.turns())
        .await
        .unwrap();
    let mut replays = h.replays.lock().await;
    while replays.try_recv().is_ok() {} // earlier loads
    conn.load_session(session_id, &h.cwd()).await.unwrap();
    eprintln!("import + load {session_id}: {:.2?}", t.elapsed());
    // The load replayed the history (a user and an assistant message per turn) and the
    // connection dropped it.
    let dropped = tokio::time::timeout(FX.summary_timeout, replays.recv())
        .await
        .expect("no replay summary after session/load")
        .expect("log task ended");
    let messages = h.turns().len() * 2;
    assert!(
        dropped >= messages,
        "only {dropped} replayed updates dropped"
    );
}

fn assert_recalls_code(reply: &str) {
    assert!(reply.contains(&RECALL.code), "{reply:?}");
    // Nothing from the replay leaked into the reply stream.
    for replayed in &FX.leak_markers {
        assert!(
            !reply.contains(replayed.as_str()),
            "replay leaked: {reply:?}"
        );
    }
}

#[tokio::test]
#[ignore = "needs Docker, the Pi image and Ollama"]
async fn a_start_and_pong() {
    let h = Harness::new().await;
    let t = Instant::now();
    let (conn, info) = h.prepare_and_start().await;
    assert_eq!(info.name, ADAPTERS.agents.pi);
    assert!(!info.version.is_empty());
    assert_eq!(info.protocol_version, u32::from(ACP.protocol_version));
    assert_eq!(info.capabilities["loadSession"], true);
    assert!(info.capabilities["sessionCapabilities"]["close"].is_object());
    assert_eq!(h.container_names().await, vec![h.container.clone()]);

    let sid = conn.new_session(&h.cwd()).await.unwrap();
    let (reply, outcome) = ask(&conn, &sid, &LIVE.pong.prompt).await;
    eprintln!("prepare → first reply: {:.2?}", t.elapsed());
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert!(LIVE.pong.answered(&reply), "{reply:?}");
    assert!(conn.list_sessions().await.unwrap().contains(&sid));

    // Config files are EVY-managed and in place, and they name the served model.
    let profile = &FX.profile;
    let agent = h.dir.path().join(&profile.dir);
    for f in [&profile.models, &profile.settings, &profile.system] {
        assert!(agent.join(f).is_file(), "{f}");
    }
    let models = std::fs::read_to_string(agent.join(&profile.models)).unwrap();
    let settings = std::fs::read_to_string(agent.join(&profile.settings)).unwrap();
    let model = Settings::resolve(&Environment::from_process()).unwrap();
    let model = serde_json::Value::from(model.model().id());
    assert!(models.contains(&model.to_string()), "{models}");
    assert!(settings.contains(&model.to_string()), "{settings}");
    assert!(
        !std::fs::read_to_string(agent.join(&profile.system))
            .unwrap()
            .is_empty()
    );
    let leftovers: Vec<_> = std::fs::read_dir(&agent)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(&ADAPTERS.temp_suffix))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );
    h.finish(conn).await;
}

#[tokio::test]
#[ignore = "needs Docker, the Pi image and Ollama"]
async fn c_reimport_while_open_then_discard() {
    let h = Harness::new().await;
    let (conn, _) = h.prepare_and_start().await;
    let first = new_session_id();
    import_and_load(&h, &conn, &first).await;
    assert!(conn.list_sessions().await.unwrap().contains(&first));
    let (reply, outcome) = ask(&conn, &first, &RECALL.ask).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_recalls_code(&reply);
    // Pi appended the new turn to the imported file.
    let text = std::fs::read_to_string(h.adapter.import_path(&first)).unwrap();
    assert!(text.lines().count() > FX.imported_lines, "{text}");

    // `first` is still open: import the same conversation again under a new id.
    let second = new_session_id();
    import_and_load(&h, &conn, &second).await;
    let (reply, outcome) = ask(&conn, &second, &RECALL.ask).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_recalls_code(&reply);

    let t = Instant::now();
    h.adapter.discard_session(&conn, &first).await;
    eprintln!("discard: {:.2?}", t.elapsed());
    assert!(!h.adapter.import_path(&first).exists());
    assert!(h.adapter.import_path(&second).exists());
    let listed = conn.list_sessions().await.unwrap();
    assert!(!listed.contains(&first), "{listed:?}");
    assert!(listed.contains(&second), "{listed:?}");

    // The surviving session still answers.
    let (reply, outcome) = ask(&conn, &second, &LIVE.pong.prompt).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert!(LIVE.pong.answered(&reply), "{reply:?}");
    // The discarded file did not come back.
    assert!(!h.adapter.import_path(&first).exists());
    h.finish(conn).await;
}

#[tokio::test]
#[ignore = "needs Docker, the Pi image and Ollama"]
async fn d_cancel_then_fresh_import() {
    let h = Harness::new().await;
    let (conn, _) = h.prepare_and_start().await;
    let sid = conn.new_session(&h.cwd()).await.unwrap();
    let mut rx = conn.prompt(&sid, &FX.long_prompt);
    // Wait until the answer is streaming, then cancel it.
    let mut partial = String::new();
    tokio::time::timeout(ADAPTERS.turn_timeout, async {
        while partial.len() < FX.cancel_after_chars {
            match rx.recv().await.expect("stream ended") {
                TurnEvent::MessageChunk(s) => partial.push_str(&s),
                TurnEvent::Done(outcome) => panic!("finished before the cancel: {outcome:?}"),
                _ => {}
            }
        }
    })
    .await
    .expect("no chunk");
    let t = Instant::now();
    conn.cancel(&sid);
    let outcome = tokio::time::timeout(FX.cancel_timeout, async {
        while let Some(event) = rx.recv().await {
            if let TurnEvent::Done(outcome) = event {
                return outcome;
            }
        }
        panic!("stream ended without Done");
    })
    .await
    .expect("cancel timed out");
    eprintln!("cancel → Done: {:.2?} (after {partial:?})", t.elapsed());
    assert_eq!(outcome, TurnOutcome::Cancelled);

    // The engine re-imports after a cancelled turn; the fresh session works.
    let fresh = new_session_id();
    import_and_load(&h, &conn, &fresh).await;
    let (reply, outcome) = ask(&conn, &fresh, &RECALL.ask).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_recalls_code(&reply);
    h.adapter.discard_session(&conn, &sid).await;
    h.finish(conn).await;
}

#[tokio::test]
#[ignore = "needs Docker, the Pi image and Ollama"]
async fn e_native_session_keeps_context() {
    let h = Harness::new().await;
    let (conn, _) = h.prepare_and_start().await;
    let sid = conn.new_session(&h.cwd()).await.unwrap();
    let (_, outcome) = ask(&conn, &sid, &FX.native.plant).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    let (reply, outcome) = ask(&conn, &sid, &FX.native.ask).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert!(reply.contains(&FX.native.code), "{reply:?}");

    // A native session is discarded by its header id too.
    h.adapter.discard_session(&conn, &sid).await;
    assert!(!conn.list_sessions().await.unwrap().contains(&sid));
    h.finish(conn).await;
}

/// A prompt beyond Pi's former window is sent whole and answered: Pi plans for the window Ollama
/// serves, and the model reads all of it. Fails under an explicit smaller `EVY_PI_CONTEXT_LENGTH`.
#[tokio::test]
#[ignore = "needs Docker, the Pi image and Ollama"]
async fn g_prompt_beyond_the_former_window() {
    let b = &FX.beyond_window;
    let h = Harness::new().await;
    let (conn, _) = h.prepare_and_start().await;
    let sid = conn.new_session(&h.cwd()).await.unwrap();
    let prompt = format!("{}\n\n{}\n\n{}", b.plant, b.filler.repeat(b.repeats), b.ask);
    let t = Instant::now();
    let mut rx = conn.prompt(&sid, &prompt);
    let (mut reply, mut usage) = (String::new(), None);
    let outcome = tokio::time::timeout(ADAPTERS.turn_timeout, async {
        while let Some(event) = rx.recv().await {
            match event {
                TurnEvent::MessageChunk(s) => reply.push_str(&s),
                TurnEvent::Usage { used, size } => usage = Some((used, size)),
                TurnEvent::Done(outcome) => return outcome,
                TurnEvent::ThoughtChunk(_) | TurnEvent::ToolActivity(_) => {}
            }
        }
        panic!("stream ended without Done");
    })
    .await
    .expect("turn timed out");
    eprintln!(
        "  A ({:.2?}, {outcome:?}, usage {usage:?}): {reply:?}",
        t.elapsed()
    );
    assert_eq!(outcome, TurnOutcome::EndTurn);
    let (used, size) = usage.expect("Pi reports context usage");
    assert!(used > b.former_window_tokens, "only {used} tokens used");
    let settings = Settings::resolve(&Environment::from_process()).unwrap();
    assert_eq!(size, settings.model().pi_context());
    assert!(reply.contains(&b.code), "{reply:?}");
    h.finish(conn).await;
}

#[tokio::test]
#[ignore = "needs Docker, the Pi image and Ollama"]
async fn f_stop_and_cleanup_leave_no_container() {
    let h = Harness::new().await;
    let (conn, _) = h.prepare_and_start().await;
    assert_eq!(h.container_names().await, vec![h.container.clone()]);
    // A crash: the client is killed without a graceful shutdown.
    drop(conn);
    tokio::time::sleep(FX.crash_settle).await;
    eprintln!(
        "after killing the client, containers: {:?}",
        h.container_names().await
    );
    let t = Instant::now();
    h.adapter.cleanup().await.unwrap();
    eprintln!("cleanup: {:.2?}", t.elapsed());
    assert!(h.container_names().await.is_empty());

    // Start again over a possibly leftover container, then stop gracefully.
    let started = h.adapter.start(test_log().0).await.unwrap();
    let sid = started.conn.new_session(&h.cwd()).await.unwrap();
    assert!(!sid.is_empty());
    h.finish(started.conn).await;
    // Both are idempotent.
    h.adapter.stop().await.unwrap();
    h.adapter.cleanup().await.unwrap();
    assert!(h.container_names().await.is_empty());
}
