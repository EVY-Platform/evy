//! Live Hermes adapter tests (owner: Task 9). Every test is `#[ignore]` (needs Docker + Ollama):
//! `cargo test -p evy-host --test live_hermes -- --ignored --test-threads=1 --nocapture`.
//!
//! Each test uses its own temp data dir and a unique fake host id, so container names never
//! collide, and stops its container gracefully (also when it panics).

use std::path::Path;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use evy_host::acp::{AcpConnection, TurnEvent, TurnOutcome};
use evy_host::api::LogSink;
use evy_host::config::{Environment, HostConfig, Settings};
use evy_host::contracts::{ACP, RUNTIMES, fill};
use evy_host::runtime::docker::Docker;
use evy_host::runtime::{
    HermesAdapter, HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeKind, StartedRuntime,
    container_name,
};
use serde::Deserialize;

#[allow(dead_code)] // each test binary uses a different part
mod support;
use support::live::{ADAPTERS, LIVE, RECALL, fixture, refuse_approval};
use support::timing::TIMING;

/// `config/fixtures/host/live_hermes.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    /// Temp dir prefix; the colon, comma and space check that the bind mounts take any valid
    /// macOS path.
    dir_prefix: String,
    /// Expected `agentInfo.version` of the pinned Hermes.
    agent_version: String,
    /// Where the rendered profile config lives, relative to the Hermes data dir's parent.
    config_path_suffix: String,
    /// Import files, relative to the data dir.
    import_dir: String,
    /// In the error of an import over an existing session id.
    reimport_error: String,
    /// Imported history; `{code}` is the recall code.
    history: Vec<Exchange>,
    extra_turn: Exchange,
    /// Replayed history text that must not appear in a reply.
    leak_markers: Vec<String>,
    long_history: LongHistory,
    cancel_prompt: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Exchange {
    user: String,
    assistant: String,
}

/// `turns` turns of `filler` repeated `filler_repeat` times on each side; `{i}` is the index.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct LongHistory {
    turns: usize,
    filler: String,
    filler_repeat: usize,
    user: String,
    assistant: String,
    min_bytes: usize,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    fixture(
        "live_hermes.json",
        include_str!("../../../config/fixtures/host/live_hermes.json"),
    )
});

struct Harness {
    adapter: HermesAdapter,
    container: String,
    docker: Docker,
    /// `docker stop -t` of the cleanup, as the adapter stops Hermes.
    stop_timeout_secs: u32,
    dir: tempfile::TempDir,
}

impl Harness {
    async fn new() -> Harness {
        // Under target/ (not $TMPDIR), so Docker on macOS can bind-mount it. The colon, comma
        // and space check that the bind mounts take any valid macOS path.
        let dir = tempfile::Builder::new()
            .prefix(&FX.dir_prefix)
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap();
        let host_id = uuid::Uuid::new_v4().simple().to_string();
        let settings = Settings::resolve(&Environment::from_process()).expect("settings");
        let stop_timeout_secs = settings.hermes().stop_timeout_secs;
        let docker = Docker::locate(settings.docker()).expect("docker");
        let config = HostConfig::new(&ADAPTERS.host_name, dir.path()).with_settings(settings);
        let adapter = HermesAdapter::new(&config, &host_id);
        let container = adapter.describe().container;
        assert_eq!(container, container_name(&host_id, RuntimeKind::Hermes));
        let harness = Harness {
            adapter,
            container,
            docker,
            stop_timeout_secs,
            dir,
        };
        let started = Instant::now();
        harness
            .adapter
            .prepare(&ProgressSink::discard())
            .await
            .unwrap_or_else(|e| panic!("prepare: {e:#}"));
        eprintln!("prepare: {:?}", started.elapsed());
        harness
    }

    fn data_dir(&self) -> &Path {
        self.dir.path()
    }

    /// The session cwd the engine would use.
    fn cwd(&self) -> String {
        self.adapter.describe().session_cwd
    }

    async fn start(&self) -> StartedRuntime {
        let started = Instant::now();
        let rt = self
            .adapter
            .start(LogSink::stderr())
            .await
            .unwrap_or_else(|e| panic!("start: {e:#}"));
        eprintln!("start → ACP ready: {:?}", started.elapsed());
        rt
    }

    async fn import(&self, session_id: &str, turns: &[HistoryTurn]) {
        let started = Instant::now();
        self.adapter
            .import_history(session_id, turns)
            .await
            .unwrap_or_else(|e| panic!("import {session_id}: {e:#}"));
        eprintln!("import of {} turns: {:?}", turns.len(), started.elapsed());
    }

    async fn import_and_load(&self, conn: &AcpConnection, turns: &[HistoryTurn]) -> String {
        let session_id = fresh_session_id();
        self.import(&session_id, turns).await;
        let started = Instant::now();
        conn.load_session(&session_id, &self.cwd())
            .await
            .unwrap_or_else(|e| panic!("load {session_id}: {e:#}"));
        eprintln!("load: {:?}", started.elapsed());
        session_id
    }

    /// Graceful: close the ACP connection, then stop the container.
    async fn stop(&self, conn: AcpConnection) {
        conn.shutdown(TIMING.short_timeout()).await;
        let started = Instant::now();
        self.adapter
            .stop()
            .await
            .unwrap_or_else(|e| panic!("stop: {e:#}"));
        eprintln!("stop: {:?}", started.elapsed());
        assert!(
            !self
                .docker
                .ps_names(&self.container)
                .await
                .unwrap()
                .contains(&self.container),
            "{} still exists after stop",
            self.container
        );
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        // Graceful even on panic: `docker stop` lets the gateway release its session locks.
        let stop_timeout = self.stop_timeout_secs.to_string();
        for args in [
            vec!["stop", "-t", stop_timeout.as_str(), self.container.as_str()],
            vec!["rm", "-f", self.container.as_str()],
        ] {
            let _ = std::process::Command::new(self.docker.binary())
                .args(args)
                .output();
        }
    }
}

/// A fresh id as the engine chooses one for an import.
fn fresh_session_id() -> String {
    format!(
        "{}{}",
        RUNTIMES.imported_session_prefix,
        uuid::Uuid::now_v7()
    )
}

fn turn(user: &str, assistant: &str) -> HistoryTurn {
    HistoryTurn {
        turn_id: uuid::Uuid::now_v7().to_string(),
        user_text: user.into(),
        assistant_text: assistant.into(),
        completed_at_ms: evy_host::record::now_ms(),
    }
}

fn ferry_history() -> Vec<HistoryTurn> {
    let code = [("code", RECALL.code.as_str())];
    FX.history
        .iter()
        .map(|t| turn(&fill(&t.user, &code), &fill(&t.assistant, &code)))
        .collect()
}

/// Collect a prompt's stream: (message text, outcome, first-chunk latency).
async fn run_prompt(
    conn: &AcpConnection,
    session_id: &str,
    text: &str,
) -> (String, TurnOutcome, Duration) {
    let started = Instant::now();
    let mut rx = conn.prompt(session_id, text);
    let mut reply = String::new();
    let mut first = None;
    let outcome = tokio::time::timeout(TIMING.live(), async {
        while let Some(event) = rx.recv().await {
            match event {
                TurnEvent::MessageChunk(t) => {
                    first.get_or_insert_with(|| started.elapsed());
                    reply.push_str(&t);
                }
                TurnEvent::Done(outcome) => return outcome,
                other => refuse_approval(&other),
            }
        }
        TurnOutcome::Failed("stream ended without Done".into())
    })
    .await
    .expect("prompt timed out");
    eprintln!(
        "prompt {text:?} → {outcome:?} in {:?} (first chunk {:?}): {reply:?}",
        started.elapsed(),
        first
    );
    (reply, outcome, first.unwrap_or_default())
}

async fn assert_pong(conn: &AcpConnection, session_id: &str) {
    let (reply, outcome, _) = run_prompt(conn, session_id, &LIVE.pong.prompt).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert!(LIVE.pong.answered(&reply), "{reply:?}");
}

async fn assert_recalls_code(conn: &AcpConnection, session_id: &str) {
    let (reply, outcome, _) = run_prompt(conn, session_id, &RECALL.ask).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert!(reply.contains(&RECALL.code), "{reply:?}");
    // Nothing from the history replayed by `session/load` leaks into the reply.
    for replayed in &FX.leak_markers {
        assert!(
            !reply.contains(replayed.as_str()),
            "replay leaked: {reply:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------

/// (c) the same conversation imported twice in a row under fresh ids: both are listed, the import
/// files are removed, and both load and recall the planted code (nothing from the replay leaks).
#[tokio::test]
#[ignore = "needs Docker and Ollama"]
async fn two_imports_of_the_same_conversation() {
    let h = Harness::new().await;
    let StartedRuntime { conn, .. } = h.start().await;
    let history = ferry_history();
    let first = h.import_and_load(&conn, &history).await;
    let second = h.import_and_load(&conn, &history).await;
    assert_ne!(first, second);
    let listed = conn.list_sessions().await.unwrap();
    assert!(listed.contains(&first) && listed.contains(&second));
    // The import files are gone once each import finished.
    let import_dir = h.data_dir().join(&FX.import_dir);
    assert_eq!(std::fs::read_dir(import_dir).unwrap().count(), 0);
    assert_recalls_code(&conn, &second).await;
    // The first is still loadable and promptable.
    conn.load_session(&first, &h.cwd()).await.unwrap();
    assert_recalls_code(&conn, &first).await;
    // Re-importing an existing id is refused (the engine never does this).
    let err = h
        .adapter
        .import_history(&first, &history)
        .await
        .unwrap_err();
    eprintln!("re-import of an existing id: {err:#}");
    assert!(format!("{err:#}").contains(&FX.reimport_error), "{err:#}");
    h.stop(conn).await;
}

/// (d) an import that is never loaded, followed by another import that is.
#[tokio::test]
#[ignore = "needs Docker and Ollama"]
async fn unloaded_import_then_another_import() {
    let h = Harness::new().await;
    let StartedRuntime { conn, .. } = h.start().await;
    let orphan = fresh_session_id();
    h.import(&orphan, &ferry_history()).await;
    let mut history = ferry_history();
    history.push(turn(&FX.extra_turn.user, &FX.extra_turn.assistant));
    let session = h.import_and_load(&conn, &history).await;
    assert_recalls_code(&conn, &session).await;
    let listed = conn.list_sessions().await.unwrap();
    assert!(listed.contains(&orphan) && listed.contains(&session));
    h.stop(conn).await;
}

/// (e) a long history (300 turns of ~1 KB each) imports and loads.
#[tokio::test]
#[ignore = "needs Docker and Ollama"]
async fn long_history_import() {
    let h = Harness::new().await;
    let StartedRuntime { conn, .. } = h.start().await;
    let long = &FX.long_history;
    let filler = long.filler.repeat(long.filler_repeat); // ~500 bytes per side
    let history: Vec<HistoryTurn> = (0..long.turns)
        .map(|i| {
            let values = [("i", i.to_string()), ("filler", filler.clone())];
            let values: Vec<(&str, &str)> = values.iter().map(|(k, v)| (*k, v.as_str())).collect();
            turn(&fill(&long.user, &values), &fill(&long.assistant, &values))
        })
        .collect();
    let bytes: usize = history
        .iter()
        .map(|t| t.user_text.len() + t.assistant_text.len())
        .sum();
    eprintln!(
        "long history: {} turns, {bytes} bytes of text",
        history.len()
    );
    assert!(bytes > long.min_bytes);
    let session = h.import_and_load(&conn, &history).await;
    assert!(conn.list_sessions().await.unwrap().contains(&session));
    h.stop(conn).await;
}

/// (f) cancel a long answer → `Done(Cancelled)`; then a freshly imported session answers.
#[tokio::test]
#[ignore = "needs Docker and Ollama"]
async fn cancel_then_prompt_a_fresh_import() {
    let h = Harness::new().await;
    let StartedRuntime { conn, .. } = h.start().await;
    let session = conn.new_session(&h.cwd()).await.unwrap();
    let mut rx = conn.prompt(&session, &FX.cancel_prompt);
    // Cancel once the reply is streaming.
    let started = Instant::now();
    let outcome = tokio::time::timeout(TIMING.live(), async {
        let mut cancelled_at = None;
        while let Some(event) = rx.recv().await {
            match event {
                TurnEvent::MessageChunk(_) if cancelled_at.is_none() => {
                    eprintln!("first chunk after {:?}; cancelling", started.elapsed());
                    conn.cancel(&session);
                    cancelled_at = Some(Instant::now());
                }
                TurnEvent::Done(outcome) => {
                    if let Some(at) = cancelled_at {
                        eprintln!("cancel → Done in {:?}", at.elapsed());
                    }
                    return outcome;
                }
                other => refuse_approval(&other),
            }
        }
        TurnOutcome::Failed("stream ended without Done".into())
    })
    .await
    .expect("cancel timed out");
    assert_eq!(outcome, TurnOutcome::Cancelled);

    let fresh = h.import_and_load(&conn, &ferry_history()).await;
    assert_recalls_code(&conn, &fresh).await;
    h.stop(conn).await;
}

/// (g) graceful stop while idle leaves no container; a new start on the same data dir lists and
/// loads the earlier import without a blocked-session error.
#[tokio::test]
#[ignore = "needs Docker and Ollama"]
async fn stop_and_restart_keeps_sessions_unblocked() {
    let h = Harness::new().await;
    let StartedRuntime { conn, .. } = h.start().await;
    let session = h.import_and_load(&conn, &ferry_history()).await;
    assert_pong(&conn, &session).await;
    h.stop(conn).await;

    // `prepare` again (as the engine does on every start), then start.
    h.adapter.prepare(&ProgressSink::discard()).await.unwrap();
    let StartedRuntime { conn, .. } = h.start().await;
    assert!(conn.list_sessions().await.unwrap().contains(&session));
    conn.load_session(&session, &h.cwd()).await.unwrap();
    assert_recalls_code(&conn, &session).await;
    h.stop(conn).await;

    // cleanup() on an already removed container is fine.
    h.adapter.cleanup().await.unwrap();
}

/// (h) `start` returns only once ACP works: `AgentInfo` is populated and a prompt right after it
/// succeeds. Also: `start` replaces a leftover container of the same name, and `cleanup` removes
/// a running one.
#[tokio::test]
#[ignore = "needs Docker and Ollama"]
async fn ready_when_start_returns() {
    let h = Harness::new().await;
    let StartedRuntime { conn, info } = h.start().await;
    eprintln!("agent info: {info:?}");
    assert_eq!(info.name, ADAPTERS.agents.hermes);
    assert_eq!(info.version, FX.agent_version);
    assert_eq!(info.protocol_version, u32::from(ACP.protocol_version));
    assert_eq!(info.capabilities["loadSession"], true);
    assert!(info.capabilities["sessionCapabilities"]["list"].is_object());
    assert_eq!(h.adapter.kind(), RuntimeKind::Hermes);

    let config = std::fs::read_to_string(h.adapter.config_path()).unwrap();
    let settings = Settings::resolve(&Environment::from_process()).unwrap();
    assert!(config.contains(settings.model().id()), "{config}");
    assert!(
        h.adapter.config_path().ends_with(&FX.config_path_suffix),
        "{}",
        h.adapter.config_path().display()
    );
    let leftovers: Vec<_> = std::fs::read_dir(h.adapter.config_path().parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(&ADAPTERS.temp_suffix))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );

    let session = conn.new_session(&h.cwd()).await.unwrap();
    let (reply, outcome, first) = run_prompt(&conn, &session, &LIVE.pong.prompt).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert!(LIVE.pong.answered(&reply), "{reply:?}");
    eprintln!("first reply chunk after start: {first:?}");

    // A second start while the first container runs (crash leftover) replaces it.
    drop(conn);
    let StartedRuntime { conn, .. } = h.start().await;
    let session = conn.new_session(&h.cwd()).await.unwrap();
    assert_pong(&conn, &session).await;
    conn.shutdown(TIMING.short_timeout()).await;

    let started = Instant::now();
    h.adapter.cleanup().await.unwrap();
    eprintln!("cleanup: {:?}", started.elapsed());
    assert!(h.docker.ps_names(&h.container).await.unwrap().is_empty());
}
