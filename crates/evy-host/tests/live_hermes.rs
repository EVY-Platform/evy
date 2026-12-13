//! Live Hermes adapter tests (owner: Task 9). Every test is `#[ignore]` (needs Docker + Ollama):
//! `cargo test -p evy-host --test live_hermes -- --ignored --test-threads=1 --nocapture`.
//!
//! Each test uses its own temp data dir and a unique fake host id, so container names never
//! collide, and stops its container gracefully (also when it panics).

use std::path::Path;
use std::time::{Duration, Instant};

use evy_host::acp::{AcpConnection, TurnEvent, TurnOutcome};
use evy_host::api::LogSink;
use evy_host::config::{Environment, HostConfig, Settings};
use evy_host::runtime::docker::Docker;
use evy_host::runtime::{
    HermesAdapter, HistoryTurn, ProgressSink, RuntimeAdapter, RuntimeKind, StartedRuntime,
};

const CWD: &str = "/workspace";
const TURN_TIMEOUT: Duration = Duration::from_secs(180);

struct Harness {
    adapter: HermesAdapter,
    container: String,
    docker: Docker,
    dir: tempfile::TempDir,
}

impl Harness {
    async fn new() -> Harness {
        // Under target/ (not $TMPDIR), so Docker on macOS can bind-mount it. The colon, comma
        // and space check that the bind mounts take any valid macOS path.
        let dir = tempfile::Builder::new()
            .prefix("live-hermes:a,b ")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap();
        let host_id = uuid::Uuid::new_v4().simple().to_string();
        let config = HostConfig::new("live", dir.path())
            .with_settings(Settings::resolve(&Environment::from_process()).unwrap());
        let adapter = HermesAdapter::new(&config, &host_id);
        let container = adapter.describe().container;
        assert!(container.starts_with("evy-") && container.ends_with("-hermes"));
        let harness = Harness {
            adapter,
            container,
            docker: Docker::locate(
                Settings::resolve(&Environment::from_process())
                    .expect("settings")
                    .docker(),
            )
            .expect("docker"),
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
        conn.load_session(&session_id, CWD)
            .await
            .unwrap_or_else(|e| panic!("load {session_id}: {e:#}"));
        eprintln!("load: {:?}", started.elapsed());
        session_id
    }

    /// Graceful: close the ACP connection, then stop the container.
    async fn stop(&self, conn: AcpConnection) {
        conn.shutdown(Duration::from_secs(5)).await;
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
        for args in [
            vec!["stop", "-t", "10", self.container.as_str()],
            vec!["rm", "-f", self.container.as_str()],
        ] {
            let _ = std::process::Command::new(self.docker.binary())
                .args(args)
                .output();
        }
    }
}

fn fresh_session_id() -> String {
    format!("evy-{}", uuid::Uuid::now_v7())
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
    vec![
        turn(
            "Please remember this: my ferry booking code is ZX-4471.",
            "Noted. Your ferry booking code is ZX-4471.",
        ),
        turn("Thanks!", "You are welcome."),
    ]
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
    let outcome = tokio::time::timeout(TURN_TIMEOUT, async {
        while let Some(event) = rx.recv().await {
            match event {
                TurnEvent::MessageChunk(t) => {
                    first.get_or_insert_with(|| started.elapsed());
                    reply.push_str(&t);
                }
                TurnEvent::Done(outcome) => return outcome,
                _ => {}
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
    let (reply, outcome, _) = run_prompt(conn, session_id, "Reply with exactly: pong").await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert!(reply.to_lowercase().contains("pong"), "{reply:?}");
}

async fn assert_recalls_code(conn: &AcpConnection, session_id: &str) {
    let (reply, outcome, _) = run_prompt(
        conn,
        session_id,
        "What is my ferry booking code? Reply with the code only.",
    )
    .await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert!(reply.contains("ZX-4471"), "{reply:?}");
    // Nothing from the history replayed by `session/load` leaks into the reply.
    for replayed in [
        "Noted. Your ferry booking code",
        "You are welcome",
        "Please remember",
    ] {
        assert!(!reply.contains(replayed), "replay leaked: {reply:?}");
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
    let import_dir = h.data_dir().join("runtimes/hermes/data/evy-import");
    assert_eq!(std::fs::read_dir(import_dir).unwrap().count(), 0);
    assert_recalls_code(&conn, &second).await;
    // The first is still loadable and promptable.
    conn.load_session(&first, CWD).await.unwrap();
    assert_recalls_code(&conn, &first).await;
    // Re-importing an existing id is refused (the engine never does this).
    let err = h
        .adapter
        .import_history(&first, &history)
        .await
        .unwrap_err();
    eprintln!("re-import of an existing id: {err:#}");
    assert!(format!("{err:#}").contains("revision_conflict"), "{err:#}");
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
    history.push(turn("One more thing: I like tea.", "Got it, you like tea."));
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
    let filler = "lorem ipsum dolor sit amet ".repeat(19); // ~500 bytes per side
    let history: Vec<HistoryTurn> = (0..300)
        .map(|i| {
            turn(
                &format!("Note {i}: {filler}"),
                &format!("Noted {i}. {filler}"),
            )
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
    assert!(bytes > 290_000);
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
    let session = conn.new_session(CWD).await.unwrap();
    let mut rx = conn.prompt(
        &session,
        "Write a very long story of at least 3000 words about a ferry crossing the sea.",
    );
    // Cancel once the reply is streaming.
    let started = Instant::now();
    let outcome = tokio::time::timeout(TURN_TIMEOUT, async {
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
                _ => {}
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
    conn.load_session(&session, CWD).await.unwrap();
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
    assert_eq!(info.name, "hermes-agent");
    assert_eq!(info.version, "1.0.0");
    assert_eq!(info.protocol_version, 1);
    assert_eq!(info.capabilities["loadSession"], true);
    assert!(info.capabilities["sessionCapabilities"]["list"].is_object());
    assert_eq!(h.adapter.kind(), RuntimeKind::Hermes);

    let config = std::fs::read_to_string(h.adapter.config_path()).unwrap();
    let settings = Settings::resolve(&Environment::from_process()).unwrap();
    assert!(config.contains(settings.model().id()), "{config}");
    assert!(
        h.adapter
            .config_path()
            .ends_with("profiles/evy/config.yaml"),
        "{}",
        h.adapter.config_path().display()
    );
    let leftovers: Vec<_> = std::fs::read_dir(h.adapter.config_path().parent().unwrap())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "temp files left behind: {leftovers:?}"
    );

    let session = conn.new_session(CWD).await.unwrap();
    let (reply, outcome, first) = run_prompt(&conn, &session, "Reply with exactly: pong").await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert!(reply.to_lowercase().contains("pong"), "{reply:?}");
    eprintln!("first reply chunk after start: {first:?}");

    // A second start while the first container runs (crash leftover) replaces it.
    drop(conn);
    let StartedRuntime { conn, .. } = h.start().await;
    let session = conn.new_session(CWD).await.unwrap();
    assert_pong(&conn, &session).await;
    conn.shutdown(Duration::from_secs(5)).await;

    let started = Instant::now();
    h.adapter.cleanup().await.unwrap();
    eprintln!("cleanup: {:?}", started.elapsed());
    assert!(h.docker.ps_names(&h.container).await.unwrap().is_empty());
}
