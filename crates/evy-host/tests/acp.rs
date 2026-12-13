//! ACP client against `evy-fake-agent` (owner: Task 2).
//!
//! Every test spawns the real fake agent binary (`env!("CARGO_BIN_EXE_evy-fake-agent")`) over
//! stdio, so the client's wire format is checked by the agent's typed schema parsing too.

use std::path::Path;
use std::time::Duration;

use evy_host::acp::{AcpConnection, AgentInfo, TurnEvent, TurnOutcome};
use evy_host::api::{LogLevel, LogLine, LogSink};
use tokio::sync::mpsc;
use tokio::time::timeout;

const AGENT: &str = env!("CARGO_BIN_EXE_evy-fake-agent");
const T: Duration = Duration::from_secs(10);

struct Agent {
    conn: AcpConnection,
    info: AgentInfo,
    logs: mpsc::UnboundedReceiver<LogLine>,
}

fn command(state_dir: &Path, extra: &[&str]) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(AGENT);
    cmd.arg("--state-dir")
        .arg(state_dir)
        .args(["--name", "fake-test", "--chunk-delay-ms", "1"])
        .args(extra);
    cmd
}

fn acp_settings() -> evy_host::config::AcpSettings {
    evy_host::config::Settings::defaults().engine().acp.clone()
}

async fn spawn(state_dir: &Path, extra: &[&str]) -> Agent {
    let (log, logs) = LogSink::channel();
    let (conn, info) = timeout(
        T,
        AcpConnection::spawn(command(state_dir, extra), log, &acp_settings()),
    )
    .await
    .expect("spawn timed out")
    .expect("spawn failed");
    Agent { conn, info, logs }
}

/// Reads the stream to its end and checks the contract: exactly one `Done`, last, then closed.
async fn collect(mut rx: mpsc::UnboundedReceiver<TurnEvent>) -> (Vec<TurnEvent>, TurnOutcome) {
    let mut events = Vec::new();
    loop {
        match timeout(T, rx.recv()).await.expect("stream stalled") {
            Some(TurnEvent::Done(outcome)) => {
                // Nothing follows Done, and the stream then ends.
                let after = timeout(T, rx.recv()).await.expect("stream not closed");
                assert_eq!(after, None, "an event followed Done");
                return (events, outcome);
            }
            Some(ev) => events.push(ev),
            None => panic!("stream ended without Done; got {events:?}"),
        }
    }
}

fn message_text(events: &[TurnEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            TurnEvent::MessageChunk(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}

/// Waits until a log line matching `pred` arrives (lines before it are discarded).
async fn wait_log(
    logs: &mut mpsc::UnboundedReceiver<LogLine>,
    pred: impl Fn(&LogLine) -> bool,
) -> LogLine {
    timeout(T, async {
        loop {
            let line = logs.recv().await.expect("log channel closed");
            if pred(&line) {
                return line;
            }
        }
    })
    .await
    .expect("expected log line never arrived")
}

fn drain(logs: &mut mpsc::UnboundedReceiver<LogLine>) -> Vec<LogLine> {
    let mut out = Vec::new();
    while let Ok(l) = logs.try_recv() {
        out.push(l);
    }
    out
}

/// The count in "dropped <n> replayed updates during session/load".
fn replay_count(line: &LogLine) -> usize {
    line.message
        .strip_prefix("dropped ")
        .and_then(|rest| rest.split(' ').next())
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("not a replay summary: {line:?}"))
}

fn write_session(state_dir: &Path, id: &str, messages: &[(&str, &str)]) {
    let messages: Vec<_> = messages
        .iter()
        .map(|(role, text)| serde_json::json!({"role": role, "text": text}))
        .collect();
    std::fs::write(
        state_dir.join(format!("{id}.json")),
        serde_json::to_vec(&serde_json::json!({ "messages": messages })).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn initialize_returns_agent_info() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    assert_eq!(a.info.name, "fake-test");
    assert!(!a.info.version.is_empty());
    assert_eq!(a.info.protocol_version, 1);
    assert_eq!(a.info.capabilities["loadSession"], true);
    assert!(a.info.capabilities["sessionCapabilities"]["list"].is_object());
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn connection_ids_are_unique() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let b = spawn(dir.path(), &[]).await;
    assert_ne!(a.conn.id(), b.conn.id());
    a.conn.shutdown(T).await;
    b.conn.shutdown(T).await;
}

#[tokio::test]
async fn prompt_streams_chunks_then_done_last() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session("/workspace").await.unwrap();
    let (events, outcome) = collect(a.conn.prompt(&sid, "hello there world")).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), "echo: hello there world");
    let chunks = events
        .iter()
        .filter(|e| matches!(e, TurnEvent::MessageChunk(_)))
        .count();
    assert!(chunks > 1, "reply should stream in several chunks");
    assert!(
        matches!(events.first(), Some(TurnEvent::ThoughtChunk(_))),
        "{events:?}"
    );
    assert!(
        matches!(events.last(), Some(TurnEvent::Usage { size: 65536, .. })),
        "{events:?}"
    );

    // A second prompt in the same session gets its own stream.
    let (events, outcome) = collect(a.conn.prompt(&sid, "again")).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), "echo: again");
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn cancel_yields_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session("/workspace").await.unwrap();
    let mut rx = a.conn.prompt(&sid, "slow");
    // Wait until it is really streaming.
    let first = timeout(T, rx.recv()).await.unwrap().unwrap();
    assert!(matches!(first, TurnEvent::MessageChunk(_)), "{first:?}");
    a.conn.cancel(&sid);
    let (_, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::Cancelled);

    // The connection is still usable.
    let (events, outcome) = collect(a.conn.prompt(&sid, "after cancel")).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), "echo: after cancel");
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn cancel_sent_right_after_prompt_is_not_lost() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session("/workspace").await.unwrap();
    let rx = a.conn.prompt(&sid, "slow");
    a.conn.cancel(&sid);
    let (_, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::Cancelled);
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn list_and_close_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let s1 = a.conn.new_session("/workspace").await.unwrap();
    let s2 = a.conn.new_session("/workspace").await.unwrap();
    assert_ne!(s1, s2);
    let listed = a.conn.list_sessions().await.unwrap();
    assert!(
        listed.contains(&s1) && listed.contains(&s2),
        "{listed:?} lacks {s1} or {s2}"
    );
    a.conn.close_session(&s1).await.unwrap();
    // A closed session must be loaded again before it can be prompted.
    let (_, outcome) = collect(a.conn.prompt(&s1, "hi")).await;
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");
    a.conn.load_session(&s1, "/workspace").await.unwrap();
    let (_, outcome) = collect(a.conn.prompt(&s1, "hi")).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn close_is_a_no_op_without_the_capability() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &["--no-close"]).await;
    assert!(a.info.capabilities["sessionCapabilities"]["close"].is_null());
    let sid = a.conn.new_session("/workspace").await.unwrap();
    // The fake would answer "method not found" if the client sent session/close.
    a.conn.close_session(&sid).await.unwrap();
    let (_, outcome) = collect(a.conn.prompt(&sid, "still open")).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn load_of_unknown_session_fails() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let err = a
        .conn
        .load_session("does-not-exist", "/workspace")
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("not found"), "{err:#}");
    a.conn.shutdown(T).await;
}

/// The core ordering guarantee: history replayed by `session/load` must never leak into the next
/// prompt's stream, even when nobody reads anything until both calls were issued.
#[tokio::test]
async fn replay_isolation_with_paused_consumer() {
    let dir = tempfile::tempdir().unwrap();
    let mut history = Vec::new();
    let texts: Vec<(String, String)> = (0..40)
        .map(|i| {
            (
                format!("old question {i}"),
                format!("OLD-REPLY-{i} with several words in it"),
            )
        })
        .collect();
    for (u, r) in &texts {
        history.push(("user", u.as_str()));
        history.push(("assistant", r.as_str()));
    }
    write_session(dir.path(), "evy-history", &history);

    let mut a = spawn(dir.path(), &[]).await;
    a.conn
        .load_session("evy-history", "/workspace")
        .await
        .unwrap();
    // The dispatcher logs one summary before the load returns, not a line per replayed update.
    let lines = drain(&mut a.logs);
    let summaries: Vec<_> = lines
        .iter()
        .filter(|l| l.message.contains("replayed"))
        .collect();
    assert_eq!(summaries.len(), 1, "{lines:?}");
    assert_eq!(summaries[0].level, LogLevel::Debug);
    // At least one update per replayed message, however the fake splits them into chunks.
    assert!(replay_count(summaries[0]) >= 80, "{lines:?}");
    assert!(
        !lines
            .iter()
            .any(|l| l.message.contains("outside any operation")),
        "{lines:?}"
    );
    let rx = a.conn.prompt("evy-history", "fresh question");
    // Consumer deliberately paused: let everything arrive before reading.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let (events, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), "echo: fresh question");
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, TurnEvent::MessageChunk(t) if t.contains("OLD"))),
        "{events:?}"
    );
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn sessions_persist_across_restarts_and_recall_works() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session("/workspace").await.unwrap();
    let (_, outcome) = collect(a.conn.prompt(&sid, "my code is ZX-4471")).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    a.conn.shutdown(T).await;

    let file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.path().join(format!("{sid}.json"))).unwrap())
            .unwrap();
    assert_eq!(file["messages"][0]["role"], "user");
    assert_eq!(file["messages"][0]["text"], "my code is ZX-4471");
    assert_eq!(file["messages"][1]["role"], "assistant");

    let b = spawn(dir.path(), &[]).await;
    b.conn.load_session(&sid, "/workspace").await.unwrap();
    let (events, outcome) = collect(b.conn.prompt(&sid, "recall code")).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    let text = message_text(&events);
    assert!(text.contains("ZX-4471"), "{text}");
    assert!(!text.contains("echo:"), "replay leaked: {text}");
    b.conn.shutdown(T).await;
}

#[tokio::test]
async fn imported_file_is_loadable() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    // Dropped while the agent is already running.
    write_session(
        dir.path(),
        "evy-import-1",
        &[
            ("user", "my ferry booking code is ZX-4471."),
            ("assistant", "Noted."),
        ],
    );
    a.conn
        .load_session("evy-import-1", "/workspace")
        .await
        .unwrap();
    let (events, outcome) = collect(a.conn.prompt("evy-import-1", "recall code")).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), "Your code is ZX-4471.");
    let (events, _) = collect(a.conn.prompt("evy-import-1", "recall pin")).await;
    assert_eq!(message_text(&events), "I don't know your pin.");
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn unknown_update_variant_is_logged_and_stream_continues() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session("/workspace").await.unwrap();
    let (events, outcome) = collect(a.conn.prompt(&sid, "unknown-update hi")).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), "echo: unknown-update hi");
    let line = wait_log(&mut a.logs, |l| l.message.contains("_evy_mystery")).await;
    assert_eq!(line.level, LogLevel::Warn);
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn unknown_stop_reason_fails_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session("/workspace").await.unwrap();
    let (events, outcome) = collect(a.conn.prompt(&sid, "unknown-stop")).await;
    assert!(!events.is_empty());
    match outcome {
        TurnOutcome::Failed(reason) => assert!(reason.contains("_evy_mystery_stop"), "{reason}"),
        other => panic!("expected Failed, got {other:?}"),
    }
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn prompt_error_fails_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session("/workspace").await.unwrap();
    let (_, outcome) = collect(a.conn.prompt(&sid, "fail")).await;
    match outcome {
        TurnOutcome::Failed(reason) => assert!(reason.contains("scripted failure"), "{reason}"),
        other => panic!("expected Failed, got {other:?}"),
    }
    // Prompting a session that was never created or loaded is a JSON-RPC error too.
    let (_, outcome) = collect(a.conn.prompt("nope", "hi")).await;
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn permission_request_is_answered_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session("/workspace").await.unwrap();
    // Numeric request id from the agent, then a string id.
    for keyword in ["permission", "permission-str"] {
        let (events, outcome) = collect(a.conn.prompt(&sid, keyword)).await;
        assert_eq!(outcome, TurnOutcome::EndTurn);
        assert_eq!(message_text(&events), "permission outcome: cancelled");
        let line = wait_log(&mut a.logs, |l| l.message.contains("request_permission")).await;
        assert_eq!(line.level, LogLevel::Warn);
    }
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn non_json_stdout_lines_are_logged_and_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session("/workspace").await.unwrap();
    let (events, outcome) = collect(a.conn.prompt(&sid, "noise")).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), "echo: noise");
    wait_log(&mut a.logs, |l| l.message.contains("not JSON")).await;
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn updates_after_the_response_go_to_the_log_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session("/workspace").await.unwrap();
    let rx = a.conn.prompt(&sid, "trailing");
    // Paused consumer: the late update has certainly arrived before we read.
    wait_log(&mut a.logs, |l| l.message.contains("outside any operation")).await;
    let (events, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), "echo: trailing");
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn agent_stderr_goes_to_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    wait_log(&mut a.logs, |l| l.message.contains("evy-fake-agent ready")).await;
    a.conn.shutdown(T).await;
}

#[tokio::test]
async fn child_exit_mid_prompt_fails_turn_and_resolves_closed() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session("/workspace").await.unwrap();

    // closed() is cancel-safe: dropping a pending call changes nothing.
    assert!(
        timeout(Duration::from_millis(50), a.conn.closed())
            .await
            .is_err()
    );

    let (events, outcome) = collect(a.conn.prompt(&sid, "crash")).await;
    assert_eq!(message_text(&events), "about to crash");
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");

    let reason = timeout(T, a.conn.closed()).await.unwrap();
    assert!(reason.contains("exit"), "{reason}");
    // Repeatable, and resolves immediately once closed.
    let again = timeout(Duration::from_millis(100), a.conn.closed())
        .await
        .unwrap();
    assert_eq!(reason, again);

    // Everything after the close fails fast.
    let (_, outcome) = collect(a.conn.prompt(&sid, "hi")).await;
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");
    assert!(a.conn.new_session("/workspace").await.is_err());
    a.conn.cancel(&sid); // must not panic
    a.conn.shutdown(T).await;
}

fn process_exists(pid: i32) -> bool {
    // SAFETY: signal 0 only checks for existence; a zombie still exists, so this also proves
    // the child was reaped.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn read_pid(state_dir: &Path) -> i32 {
    std::fs::read_to_string(state_dir.join("agent.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

#[tokio::test]
async fn shutdown_closes_stdin_and_reaps_the_child() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let pid = read_pid(dir.path());
    assert!(process_exists(pid));
    let started = std::time::Instant::now();
    a.conn.shutdown(T).await;
    // The fake exits on stdin EOF, so this is well under the grace period.
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!process_exists(pid), "child {pid} still exists");
}

#[tokio::test]
async fn shutdown_kills_a_child_that_ignores_stdin_eof() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &["--ignore-eof"]).await;
    let pid = read_pid(dir.path());
    let sid = a.conn.new_session("/workspace").await.unwrap();
    let rx = a.conn.prompt(&sid, "slow");
    let started = std::time::Instant::now();
    a.conn.shutdown(Duration::from_millis(300)).await;
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!process_exists(pid), "child {pid} still exists");
    let (_, outcome) = collect(rx).await;
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");
}

#[tokio::test]
async fn spawn_fails_cleanly() {
    let (log, _logs) = LogSink::channel();
    let missing = tokio::process::Command::new("/nonexistent/evy-agent");
    assert!(
        AcpConnection::spawn(missing, log.clone(), &acp_settings())
            .await
            .is_err()
    );

    // A child that exits before answering initialize fails fast (not after the 30 s timeout).
    let started = std::time::Instant::now();
    let exits = tokio::process::Command::new("/usr/bin/true");
    let err = AcpConnection::spawn(exits, log, &acp_settings())
        .await
        .unwrap_err();
    assert!(started.elapsed() < Duration::from_secs(10), "{err:#}");
}

/// A configured initialize timeout bounds how long a silent agent can stall a spawn.
#[tokio::test]
async fn configured_initialize_timeout_bounds_a_silent_agent() {
    let (log, _logs) = LogSink::channel();
    let settings = evy_host::config::Settings::defaults()
        .with_operational(|o| o.engine.acp.initialize_timeout = Duration::from_millis(200))
        .unwrap();
    let mut silent = tokio::process::Command::new("/bin/sleep");
    silent.arg("10");
    let started = std::time::Instant::now();
    let err = AcpConnection::spawn(silent, log, &settings.engine().acp)
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("did not answer initialize"),
        "{err:#}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "{:?}",
        started.elapsed()
    );
}
