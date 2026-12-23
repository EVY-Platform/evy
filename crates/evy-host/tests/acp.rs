//! ACP client against `evy-fake-agent`.
//!
//! Every test spawns the real fake agent binary (`env!("CARGO_BIN_EXE_evy-fake-agent")`) over
//! stdio, so the client's wire format is checked by the agent's typed schema parsing too.
//!
//! Timings under test, prompts and expected replies live in `config/fixtures/host/acp.json`; the
//! fake agent's keywords and scripted texts come from `config/fixtures/host/fake.json` ([`FAKE`]),
//! and the generic waits from the shared test defaults ([`TIMING`]).

#![expect(clippy::unwrap_used, reason = "test code")]

use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use evy_host::acp::{
    AcpConnection, AgentInfo, PermissionOptionKind, PermissionReply, PermissionRequest, RequestKey,
    ResolveError, Stopped, TurnEvent, TurnOutcome, WireId,
};
use evy_host::api::{LogLevel, LogLine, LogSink};
use evy_host::config::operational::millis;
use evy_host::contracts::fill;
use evy_host::runtime::fake::FAKE;
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::time::timeout;

use evy_test_support::timing::TIMING;

const AGENT: &str = env!("CARGO_BIN_EXE_evy-fake-agent");

/// `connection` in `config/fixtures/host/acp.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    timeouts: Timeouts,
    agent: AgentFlags,
    protocol_version: u32,
    cwd: String,
    prompts: Prompts,
    unknown_session: String,
    unprepared_session: String,
    permission: Permission,
    history: History,
    recall: Recall,
    commands: Commands,
    late_reply: LateReply,
    deaf: Deaf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Timeouts {
    #[serde(rename = "pending_probe_ms", deserialize_with = "millis")]
    pending_probe: Duration,
    #[serde(rename = "closed_again_ms", deserialize_with = "millis")]
    closed_again: Duration,
    #[serde(rename = "kill_grace_ms", deserialize_with = "millis")]
    kill_grace: Duration,
    #[serde(rename = "exit_bound_ms", deserialize_with = "millis")]
    exit_bound: Duration,
    #[serde(rename = "spawn_failure_bound_ms", deserialize_with = "millis")]
    spawn_failure_bound: Duration,
    #[serde(rename = "initialize_timeout_ms", deserialize_with = "millis")]
    initialize_timeout: Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentFlags {
    name: String,
    chunk_delay_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prompts {
    hello: String,
    again: String,
    after_cancel: String,
    hi: String,
    still_open: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Permission {
    /// The outcome the fake agent reports for a request nobody chose an option for.
    cancelled: String,
    /// The tool kind of the fake agent's request, as logged.
    kind: String,
    not_offered: String,
    /// A pending limit that lets two requests wait together.
    raised_cap: usize,
    race_rounds: u32,
    /// Each round the decision waits this much longer than in the one before, so that the
    /// rounds sweep from deciding first to deciding after the prompt ended.
    #[serde(rename = "race_step_ms", deserialize_with = "millis")]
    race_step: Duration,
}

/// A long replayed history; `{i}` is the turn index.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct History {
    session: String,
    turns: usize,
    user: String,
    assistant: String,
    /// Text found only in the replayed history.
    marker: String,
    fresh: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recall {
    plant: String,
    ask: String,
    code: String,
    import: RecallImport,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecallImport {
    session: String,
    user: String,
    assistant: String,
    reply: String,
    ask_unknown: String,
    reply_unknown: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Commands {
    missing: String,
    exits: String,
    /// The shell and its flag taking a script.
    shell: Vec<String>,
    /// A program that never speaks ACP, with its arguments.
    silent: Vec<String>,
    /// A shell that writes its pid to the file named next, runs the agent given after that,
    /// then closes its output and keeps running.
    lingers: Vec<String>,
}

/// A shell agent that answers `initialize`, then exits and answers `session/new` from a
/// background job `{delay}` (seconds) later with the session id `{session}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LateReply {
    script: String,
    session: String,
    #[serde(rename = "drain_ms", deserialize_with = "millis")]
    drain: Duration,
    #[serde(rename = "within_ms", deserialize_with = "millis")]
    within: Duration,
    #[serde(rename = "after_ms", deserialize_with = "millis")]
    after: Duration,
}

/// A shell agent that answers `initialize`, reads one prompt of
/// `{session}`, closes its input, streams `{reply}` and goes on with `{then}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Deaf {
    script: String,
    session: String,
    reply: String,
    /// `{then}` for an agent that keeps running with its output open.
    stays: String,
    /// `{then}` for an agent that exits shortly after, and the reason that gives.
    exits: String,
    exit_reason: String,
    #[serde(rename = "drain_ms", deserialize_with = "millis")]
    drain: Duration,
}

/// The file also holds the `src/acp.rs` unit-test data under `unit`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[allow(
        dead_code,
        reason = "deserialized only to accept the other test's data"
    )]
    unit: serde::de::IgnoredAny,
    connection: Fixture,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str::<File>(include_str!("../../../config/fixtures/host/acp.json"))
        .unwrap()
        .connection
});

/// Bound on every single step (spawn, next event, shutdown).
fn t() -> Duration {
    TIMING.timeout()
}

struct Agent {
    conn: AcpConnection,
    info: AgentInfo,
    logs: mpsc::UnboundedReceiver<LogLine>,
}

fn command(state_dir: &Path, extra: &[&str]) -> tokio::process::Command {
    let mut cmd = tokio::process::Command::new(AGENT);
    cmd.arg("--state-dir")
        .arg(state_dir)
        .arg("--name")
        .arg(&FX.agent.name)
        .arg("--chunk-delay-ms")
        .arg(FX.agent.chunk_delay_ms.to_string())
        .args(extra);
    cmd
}

fn acp_settings() -> evy_host::config::AcpSettings {
    evy_host::config::Settings::defaults().engine().acp.clone()
}

async fn spawn(state_dir: &Path, extra: &[&str]) -> Agent {
    spawn_with(state_dir, extra, &acp_settings()).await
}

async fn spawn_with(
    state_dir: &Path,
    extra: &[&str],
    settings: &evy_host::config::AcpSettings,
) -> Agent {
    spawn_command(command(state_dir, extra), settings).await
}

async fn spawn_command(
    cmd: tokio::process::Command,
    settings: &evy_host::config::AcpSettings,
) -> Agent {
    let (log, logs) = LogSink::channel();
    let (conn, info) = timeout(t(), AcpConnection::spawn(cmd, log, settings))
        .await
        .expect("spawn timed out")
        .expect("spawn failed");
    Agent { conn, info, logs }
}

/// An agent that is a shell script.
async fn spawn_script(script: &str, settings: &evy_host::config::AcpSettings) -> AcpConnection {
    let (program, args) = FX.commands.shell.split_first().unwrap();
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args).arg(script);
    spawn_command(cmd, settings).await.conn
}

/// Reads the stream to its end and checks the contract: exactly one `Done`, last, then closed.
async fn collect(mut rx: mpsc::UnboundedReceiver<TurnEvent>) -> (Vec<TurnEvent>, TurnOutcome) {
    let mut events = Vec::new();
    loop {
        match timeout(t(), rx.recv()).await.expect("stream stalled") {
            Some(TurnEvent::Done(outcome)) => {
                let after = timeout(t(), rx.recv()).await.expect("stream not closed");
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
    timeout(t(), async {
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

fn session_path(state_dir: &Path, id: &str) -> std::path::PathBuf {
    state_dir.join(format!("{id}.{}", FAKE.session_files.extension))
}

fn write_session(state_dir: &Path, id: &str, messages: &[(&str, &str)]) {
    let messages: Vec<_> = messages
        .iter()
        .map(|(role, text)| serde_json::json!({"role": role, "text": text}))
        .collect();
    std::fs::write(
        session_path(state_dir, id),
        serde_json::to_vec(&serde_json::json!({ "messages": messages })).unwrap(),
    )
    .unwrap();
}

#[tokio::test]
async fn initialize_returns_agent_info() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    assert_eq!(a.info.name, FX.agent.name);
    assert!(!a.info.version.is_empty());
    assert_eq!(a.info.protocol_version, FX.protocol_version);
    assert_eq!(a.info.capabilities["loadSession"], true);
    assert!(a.info.capabilities["sessionCapabilities"]["list"].is_object());
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn connection_ids_are_unique() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let b = spawn(dir.path(), &[]).await;
    assert_ne!(a.conn.id(), b.conn.id());
    a.conn.shutdown(t()).await;
    b.conn.shutdown(t()).await;
}

#[tokio::test]
async fn prompt_streams_chunks_then_done_last() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let (events, outcome) = collect(a.conn.prompt(&sid, &FX.prompts.hello)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), FAKE.replies.echo(&FX.prompts.hello));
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
        matches!(events.last(), Some(TurnEvent::Usage { size, .. }) if *size == FAKE.agent.context_tokens),
        "{events:?}"
    );

    let (events, outcome) = collect(a.conn.prompt(&sid, &FX.prompts.again)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), FAKE.replies.echo(&FX.prompts.again));
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn cancel_yields_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let mut rx = a.conn.prompt(&sid, &FAKE.keywords.slow);
    // Wait until it is really streaming.
    let first = timeout(t(), rx.recv()).await.unwrap().unwrap();
    assert!(matches!(first, TurnEvent::MessageChunk(_)), "{first:?}");
    a.conn.cancel(&sid);
    let (_, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::Cancelled);

    let (events, outcome) = collect(a.conn.prompt(&sid, &FX.prompts.after_cancel)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(
        message_text(&events),
        FAKE.replies.echo(&FX.prompts.after_cancel)
    );
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn cancel_sent_right_after_prompt_is_not_lost() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let rx = a.conn.prompt(&sid, &FAKE.keywords.slow);
    a.conn.cancel(&sid);
    let (_, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::Cancelled);
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn list_and_close_sessions() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let s1 = a.conn.new_session(&FX.cwd).await.unwrap();
    let s2 = a.conn.new_session(&FX.cwd).await.unwrap();
    assert_ne!(s1, s2);
    let listed = a.conn.list_sessions().await.unwrap();
    assert!(
        listed.contains(&s1) && listed.contains(&s2),
        "{listed:?} lacks {s1} or {s2}"
    );
    a.conn.close_session(&s1).await.unwrap();
    // A closed session must be loaded again before it can be prompted.
    let (_, outcome) = collect(a.conn.prompt(&s1, &FX.prompts.hi)).await;
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");
    a.conn.load_session(&s1, &FX.cwd).await.unwrap();
    let (_, outcome) = collect(a.conn.prompt(&s1, &FX.prompts.hi)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn close_is_a_no_op_without_the_capability() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &["--no-close"]).await;
    assert!(a.info.capabilities["sessionCapabilities"]["close"].is_null());
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    // The fake would answer "method not found" if the client sent session/close.
    a.conn.close_session(&sid).await.unwrap();
    let (_, outcome) = collect(a.conn.prompt(&sid, &FX.prompts.still_open)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn load_of_unknown_session_fails() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let err = a
        .conn
        .load_session(&FX.unknown_session, &FX.cwd)
        .await
        .unwrap_err();
    assert!(format!("{err:#}").contains("not found"), "{err:#}");
    a.conn.shutdown(t()).await;
}

/// The core ordering guarantee: history replayed by `session/load` must never leak into the next
/// prompt's stream, even when nobody reads anything until both calls were issued.
#[tokio::test]
async fn replay_isolation_with_paused_consumer() {
    let dir = tempfile::tempdir().unwrap();
    let h = &FX.history;
    let roles = &FAKE.session_files;
    let mut history = Vec::new();
    let texts: Vec<(String, String)> = (0..h.turns)
        .map(|i| {
            let i = i.to_string();
            (h.user.replace("{i}", &i), h.assistant.replace("{i}", &i))
        })
        .collect();
    for (u, r) in &texts {
        history.push((roles.user_role.as_str(), u.as_str()));
        history.push((roles.assistant_role.as_str(), r.as_str()));
    }
    write_session(dir.path(), &h.session, &history);

    let mut a = spawn(dir.path(), &[]).await;
    let dropped = a.conn.load_session(&h.session, &FX.cwd).await.unwrap();
    // At least one update per replayed message, however the fake splits them into chunks.
    assert!(dropped >= history.len() as u64, "{dropped}");
    // The dispatcher logs one summary before the load returns, not a line per replayed update.
    let lines = drain(&mut a.logs);
    let summaries: Vec<_> = lines
        .iter()
        .filter(|l| l.message.contains("replayed"))
        .collect();
    assert_eq!(summaries.len(), 1, "{lines:?}");
    assert_eq!(summaries[0].level, LogLevel::Debug);
    assert!(
        !lines
            .iter()
            .any(|l| l.message.contains("outside any operation")),
        "{lines:?}"
    );
    let rx = a.conn.prompt(&h.session, &h.fresh);
    // Consumer deliberately paused: let everything arrive before reading.
    tokio::time::sleep(TIMING.settle()).await;
    let (events, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), FAKE.replies.echo(&h.fresh));
    assert!(
        !events
            .iter()
            .any(|e| matches!(e, TurnEvent::MessageChunk(t) if t.contains(&h.marker))),
        "{events:?}"
    );
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn sessions_persist_across_restarts_and_recall_works() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let recall = &FX.recall;
    let (_, outcome) = collect(a.conn.prompt(&sid, &recall.plant)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    a.conn.shutdown(t()).await;

    let file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(session_path(dir.path(), &sid)).unwrap()).unwrap();
    assert_eq!(file["messages"][0]["role"], *FAKE.session_files.user_role);
    assert_eq!(file["messages"][0]["text"], *recall.plant);
    assert_eq!(
        file["messages"][1]["role"],
        *FAKE.session_files.assistant_role
    );

    let b = spawn(dir.path(), &[]).await;
    b.conn.load_session(&sid, &FX.cwd).await.unwrap();
    let (events, outcome) = collect(b.conn.prompt(&sid, &recall.ask)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    let text = message_text(&events);
    assert!(text.contains(&recall.code), "{text}");
    let echo = FAKE.replies.echo("");
    assert!(!text.contains(echo.trim()), "replay leaked: {text}");
    b.conn.shutdown(t()).await;
}

#[tokio::test]
async fn imported_file_is_loadable() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    // Dropped while the agent is already running.
    let import = &FX.recall.import;
    let roles = &FAKE.session_files;
    write_session(
        dir.path(),
        &import.session,
        &[
            (&roles.user_role, &import.user),
            (&roles.assistant_role, &import.assistant),
        ],
    );
    a.conn.load_session(&import.session, &FX.cwd).await.unwrap();
    let (events, outcome) = collect(a.conn.prompt(&import.session, &FX.recall.ask)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), import.reply);
    let (events, _) = collect(a.conn.prompt(&import.session, &import.ask_unknown)).await;
    assert_eq!(message_text(&events), import.reply_unknown);
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn unknown_update_variant_is_logged_and_stream_continues() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let prompt = format!("{} {}", FAKE.keywords.unknown_update, FX.prompts.hi);
    let (events, outcome) = collect(a.conn.prompt(&sid, &prompt)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), FAKE.replies.echo(&prompt));
    let line = wait_log(&mut a.logs, |l| l.message.contains(&FAKE.unknown.update)).await;
    assert_eq!(line.level, LogLevel::Warn);
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn unknown_stop_reason_fails_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let (events, outcome) = collect(a.conn.prompt(&sid, &FAKE.keywords.unknown_stop)).await;
    assert!(!events.is_empty());
    match outcome {
        TurnOutcome::Failed(reason) => assert!(reason.contains(&FAKE.unknown.stop), "{reason}"),
        other => panic!("expected Failed, got {other:?}"),
    }
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn prompt_error_fails_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let (_, outcome) = collect(a.conn.prompt(&sid, &FAKE.keywords.fail)).await;
    match outcome {
        TurnOutcome::Failed(reason) => assert!(reason.contains(&FAKE.replies.failure), "{reason}"),
        other => panic!("expected Failed, got {other:?}"),
    }
    // Prompting a session that was never created or loaded is a JSON-RPC error too.
    let (_, outcome) = collect(a.conn.prompt(&FX.unprepared_session, &FX.prompts.hi)).await;
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");
    a.conn.shutdown(t()).await;
}

async fn next_request(
    rx: &mut mpsc::UnboundedReceiver<TurnEvent>,
) -> (Vec<TurnEvent>, PermissionRequest) {
    let mut before = Vec::new();
    loop {
        match timeout(t(), rx.recv()).await.expect("stream stalled") {
            Some(TurnEvent::PermissionRequested(request)) => return (before, request),
            Some(TurnEvent::Done(outcome)) => {
                panic!("the prompt ended ({outcome:?}) without asking; got {before:?}")
            }
            Some(event) => before.push(event),
            None => panic!("stream ended without asking; got {before:?}"),
        }
    }
}

fn requests(events: &[TurnEvent]) -> Vec<&PermissionRequest> {
    events
        .iter()
        .filter_map(|e| match e {
            TurnEvent::PermissionRequested(request) => Some(request),
            _ => None,
        })
        .collect()
}

fn tool_updates(events: &[TurnEvent]) -> Vec<(&str, Option<&str>)> {
    events
        .iter()
        .filter_map(|e| match e {
            TurnEvent::ToolActivity(activity) => {
                Some((activity.id.as_str(), activity.status.as_deref()))
            }
            _ => None,
        })
        .collect()
}

fn withdrawn(events: &[TurnEvent]) -> Vec<&RequestKey> {
    events
        .iter()
        .filter_map(|e| match e {
            TurnEvent::PermissionWithdrawn(key) => Some(key),
            _ => None,
        })
        .collect()
}

fn answered_once(outcome: &str) -> String {
    FAKE.replies.permission(outcome, 1)
}

/// Waits for the fake agent's stderr report of an answered request: `outcome`, one response.
async fn wait_report(logs: &mut mpsc::UnboundedReceiver<LogLine>, key: &RequestKey, outcome: &str) {
    let report = FAKE
        .replies
        .permission_report(&key.wire_id().to_string(), outcome, 1);
    wait_log(logs, |l| l.message.contains(&report)).await;
}

/// The request the fake agent sends for the `permission` keywords, as the stream shows it.
fn assert_usual_request(request: &PermissionRequest, conn: &AcpConnection, session_id: &str) {
    let p = &FAKE.permission;
    assert_eq!(request.key.connection_id(), conn.id());
    assert_eq!(request.session_id, session_id);
    assert_eq!(request.tool_call_id, p.tool_call);
    assert_eq!(request.title.as_deref(), Some(p.title.as_str()));
    assert_eq!(request.kind_label(), FX.permission.kind);
    assert_eq!(request.preview, p.command);
    assert!(!request.preview_clipped);
    let options: Vec<_> = request
        .options
        .iter()
        .map(|o| (o.id.as_str(), o.name.as_str(), o.kind))
        .collect();
    assert_eq!(
        options,
        [
            (
                p.allow.id.as_str(),
                p.allow.name.as_str(),
                PermissionOptionKind::AllowOnce
            ),
            (
                p.reject.id.as_str(),
                p.reject.name.as_str(),
                PermissionOptionKind::RejectOnce
            ),
        ]
    );
}

/// Nothing the owner would be shown may reach the log: not the title, the command or an option.
fn assert_logs_are_sanitized(lines: &[LogLine]) {
    let p = &FAKE.permission;
    for line in lines {
        for secret in [&p.title, &p.command, &p.allow.name, &p.reject.name] {
            assert!(!line.message.contains(secret.as_str()), "{line:?}");
        }
    }
}

#[tokio::test]
async fn permission_replies_reach_the_agent_exactly_once() {
    let dir = tempfile::tempdir().unwrap();
    let mut agent = spawn(dir.path(), &[]).await;
    let sid = agent.conn.new_session(&FX.cwd).await.unwrap();
    let p = &FAKE.permission;
    let usual = &FAKE.keywords.permission;
    let text = &FAKE.keywords.permission_string_id;
    for (keyword, option) in [
        (usual, Some(&p.allow.id)),
        (text, Some(&p.allow.id)),
        (usual, Some(&p.reject.id)),
        (usual, None),
    ] {
        let mut rx = agent.conn.prompt(&sid, keyword);
        let (_, request) = next_request(&mut rx).await;
        assert_usual_request(&request, &agent.conn, &sid);
        assert_eq!(
            matches!(request.key.wire_id(), WireId::Text(_)),
            keyword == text
        );
        let (reply, expected) = match option {
            Some(id) => (
                PermissionReply::Selected(id.clone()),
                FAKE.replies.permission_selected(id),
            ),
            None => (PermissionReply::Cancelled, FX.permission.cancelled.clone()),
        };
        agent.conn.resolve_permission(&request.key, reply).unwrap();
        let (events, outcome) = collect(rx).await;
        assert_eq!(outcome, TurnOutcome::EndTurn);
        assert_eq!(message_text(&events), answered_once(&expected));
        // The agent closed the question's card after the answer.
        assert!(tool_updates(&events).is_empty(), "{events:?}");
        assert!(withdrawn(&events).is_empty(), "{events:?}");
    }
    assert_logs_are_sanitized(&drain(&mut agent.logs));
    agent.conn.shutdown(t()).await;
}

/// An option the request does not offer is refused and the request keeps waiting; once it is
/// answered, a second answer is refused and the agent still got exactly one response.
#[tokio::test]
async fn permission_double_resolve_sends_one_answer() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let b = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let allow = PermissionReply::Selected(FAKE.permission.allow.id.clone());
    let mut rx = a.conn.prompt(&sid, &FAKE.keywords.permission);
    let (_, request) = next_request(&mut rx).await;
    let key = &request.key;

    let stray = PermissionReply::Selected(FX.permission.not_offered.clone());
    assert_eq!(
        a.conn.resolve_permission(key, stray),
        Err(ResolveError::NotOffered)
    );
    // Another connection never saw this request.
    assert_eq!(
        b.conn.resolve_permission(key, allow.clone()),
        Err(ResolveError::Unknown)
    );
    assert_eq!(a.conn.resolve_permission(key, allow.clone()), Ok(()));
    assert_eq!(
        a.conn.resolve_permission(key, allow.clone()),
        Err(ResolveError::AlreadyAnswered)
    );
    assert_eq!(
        a.conn.resolve_permission(key, PermissionReply::Cancelled),
        Err(ResolveError::AlreadyAnswered)
    );
    let (events, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(
        message_text(&events),
        answered_once(&FAKE.replies.permission_selected(&FAKE.permission.allow.id))
    );
    assert_eq!(
        a.conn.resolve_permission(key, allow),
        Err(ResolveError::PromptEnded)
    );
    a.conn.shutdown(t()).await;
    b.conn.shutdown(t()).await;
}

/// An ask that cannot be shown truthfully (an option without an id, two options sharing one)
/// and a question that is not an approval never reach the stream and grant nothing.
#[tokio::test]
async fn permission_unsupported_requests_are_answered_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let k = &FAKE.keywords;
    for (keyword, level) in [
        (&k.permission_empty_option, LogLevel::Warn),
        (&k.permission_duplicate_option, LogLevel::Warn),
        (&k.permission_clarify, LogLevel::Info),
    ] {
        let (events, outcome) = collect(a.conn.prompt(&sid, keyword)).await;
        assert_eq!(outcome, TurnOutcome::EndTurn, "{keyword}");
        assert!(requests(&events).is_empty(), "{keyword}: {events:?}");
        assert!(tool_updates(&events).is_empty(), "{keyword}: {events:?}");
        assert!(withdrawn(&events).is_empty(), "{keyword}: {events:?}");
        assert_eq!(
            message_text(&events),
            answered_once(&FX.permission.cancelled),
            "{keyword}"
        );
        let lines = drain(&mut a.logs);
        let refusal = lines
            .iter()
            .find(|l| l.message.contains("answered cancelled"))
            .unwrap_or_else(|| panic!("{keyword}: no refusal in {lines:?}"));
        assert_eq!(refusal.level, level, "{refusal:?}");
        assert_logs_are_sanitized(&lines);
        let clarify = &FAKE.permission.clarify;
        for line in &lines {
            assert!(!line.message.contains(&clarify.title), "{line:?}");
        }
    }
    a.conn.shutdown(t()).await;
}

/// One request may wait by default. A second one cancels the prompt, and both are answered
/// `cancelled` exactly once.
#[tokio::test]
async fn permission_requests_over_the_cap_cancel_the_prompt() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let (events, outcome) = collect(a.conn.prompt(&sid, &FAKE.keywords.permission_two)).await;
    assert_eq!(outcome, TurnOutcome::Cancelled);
    let asked = requests(&events);
    assert_eq!(asked.len(), 1, "{events:?}");
    assert_eq!(withdrawn(&events), [&asked[0].key], "{events:?}");
    assert_eq!(
        a.conn
            .resolve_permission(&asked[0].key, PermissionReply::Cancelled),
        Err(ResolveError::PromptEnded)
    );
    // Both requests, the one that waited and the one over the cap, got one `cancelled`.
    wait_report(&mut a.logs, &asked[0].key, &FX.permission.cancelled).await;
    let first = FAKE.replies.permission_report(
        &asked[0].key.wire_id().to_string(),
        &FX.permission.cancelled,
        1,
    );
    let any = FAKE
        .replies
        .permission_report("\n", &FX.permission.cancelled, 1);
    let (head, tail) = any.split_once('\n').unwrap();
    wait_log(&mut a.logs, |l| {
        l.message.contains(head) && l.message.ends_with(tail) && !l.message.contains(&first)
    })
    .await;

    let (events, outcome) = collect(a.conn.prompt(&sid, &FX.prompts.after_cancel)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(
        message_text(&events),
        FAKE.replies.echo(&FX.prompts.after_cancel)
    );
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn permission_two_requests_within_a_raised_cap() {
    let settings = evy_host::config::Settings::defaults_with(|o| {
        o.limits.acp.pending_permissions = FX.permission.raised_cap;
    })
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let a = spawn_with(dir.path(), &[], &settings.engine().acp).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let p = &FAKE.permission;
    let mut rx = a.conn.prompt(&sid, &FAKE.keywords.permission_two);
    let (_, first) = next_request(&mut rx).await;
    let (_, second) = next_request(&mut rx).await;
    assert_ne!(first.key, second.key);
    assert_eq!(first.tool_call_id, p.tool_call);
    assert_eq!(second.tool_call_id, p.second_tool_call);
    a.conn
        .resolve_permission(&second.key, PermissionReply::Selected(p.reject.id.clone()))
        .unwrap();
    a.conn
        .resolve_permission(&first.key, PermissionReply::Selected(p.allow.id.clone()))
        .unwrap();
    let (events, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(
        message_text(&events),
        format!(
            "{}{}{}",
            answered_once(&FAKE.replies.permission_selected(&p.allow.id)),
            FAKE.replies.permission_separator,
            answered_once(&FAKE.replies.permission_selected(&p.reject.id)),
        )
    );
    a.conn.shutdown(t()).await;
}

/// The agent finishes the prompt without waiting: the request is withdrawn before `Done`, and a
/// decision that comes after the prompt ended is refused.
#[tokio::test]
async fn permission_withdrawn_when_the_prompt_ends() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let (events, outcome) = collect(a.conn.prompt(&sid, &FAKE.keywords.permission_withdraw)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(message_text(&events), FAKE.replies.permission_withdrawn);
    let asked = requests(&events);
    assert_eq!(asked.len(), 1, "{events:?}");
    let key = &asked[0].key;
    assert_eq!(withdrawn(&events), [key], "{events:?}");
    // The withdrawal is the last thing before `Done`: the reply was streamed while it waited.
    assert!(
        matches!(events.last(), Some(TurnEvent::PermissionWithdrawn(_))),
        "{events:?}"
    );
    let allow = PermissionReply::Selected(FAKE.permission.allow.id.clone());
    assert_eq!(
        a.conn.resolve_permission(key, allow),
        Err(ResolveError::PromptEnded)
    );
    a.conn.shutdown(t()).await;
}

/// A decision racing the prompt's final response either answers the request or learns that the
/// prompt ended; the stream says which, and always ends with one `Done`.
#[tokio::test]
async fn permission_decision_races_the_final_response() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let allow = PermissionReply::Selected(FAKE.permission.allow.id.clone());
    let mut seen = std::collections::HashSet::new();
    for round in 0..FX.permission.race_rounds {
        let mut rx = a.conn.prompt(&sid, &FAKE.keywords.permission_withdraw);
        let (_, request) = next_request(&mut rx).await;
        assert!(seen.insert(request.key.clone()), "key reused: {seen:?}");
        tokio::time::sleep(FX.permission.race_step * round).await;
        let decided = a.conn.resolve_permission(&request.key, allow.clone());
        // `collect` checks the one `Done`, last.
        let (events, outcome) = collect(rx).await;
        assert_eq!(outcome, TurnOutcome::EndTurn);
        match decided {
            Ok(()) => assert!(withdrawn(&events).is_empty(), "round {round}: {events:?}"),
            Err(ResolveError::PromptEnded) => {
                assert_eq!(withdrawn(&events), [&request.key], "round {round}");
            }
            Err(other) => panic!("round {round}: {other:?}"),
        }
        assert_eq!(
            a.conn.resolve_permission(&request.key, allow.clone()),
            Err(match decided {
                Ok(()) => ResolveError::PromptEnded,
                Err(e) => e,
            }),
            "round {round}"
        );
    }
    a.conn.shutdown(t()).await;
}

/// The same wire id twice cannot be told apart by one answer: the request is answered
/// `cancelled` once, never twice, and the prompt is cancelled.
#[tokio::test]
async fn permission_replayed_wire_id_gets_one_answer() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let (events, outcome) = collect(a.conn.prompt(&sid, &FAKE.keywords.permission_replay)).await;
    assert_eq!(outcome, TurnOutcome::Cancelled);
    let asked = requests(&events);
    assert_eq!(asked.len(), 1, "{events:?}");
    assert_eq!(withdrawn(&events), [&asked[0].key], "{events:?}");
    wait_report(&mut a.logs, &asked[0].key, &FX.permission.cancelled).await;
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn permission_withdrawn_when_the_agent_disconnects() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let (events, outcome) =
        collect(a.conn.prompt(&sid, &FAKE.keywords.permission_disconnect)).await;
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");
    let asked = requests(&events);
    assert_eq!(asked.len(), 1, "{events:?}");
    assert_eq!(withdrawn(&events), [&asked[0].key], "{events:?}");
    let allow = PermissionReply::Selected(FAKE.permission.allow.id.clone());
    assert_eq!(
        a.conn.resolve_permission(&asked[0].key, allow),
        Err(ResolveError::PromptEnded)
    );
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn permission_cancel_retires_the_waiting_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let allow = PermissionReply::Selected(FAKE.permission.allow.id.clone());
    let mut rx = a.conn.prompt(&sid, &FAKE.keywords.permission);
    let (_, request) = next_request(&mut rx).await;
    a.conn.cancel(&sid);
    assert_eq!(
        a.conn.resolve_permission(&request.key, allow.clone()),
        Err(ResolveError::PromptEnded)
    );
    let (events, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::Cancelled);
    assert_eq!(withdrawn(&events), [&request.key], "{events:?}");
    wait_report(&mut a.logs, &request.key, &FX.permission.cancelled).await;

    let mut rx = a.conn.prompt(&sid, &FAKE.keywords.permission);
    let (_, again) = next_request(&mut rx).await;
    assert_ne!(again.key, request.key);
    a.conn.resolve_permission(&again.key, allow).unwrap();
    let (events, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(
        message_text(&events),
        answered_once(&FAKE.replies.permission_selected(&FAKE.permission.allow.id))
    );
    a.conn.shutdown(t()).await;
}

/// Nobody can answer once the stream's reader is gone: the request is answered `cancelled` and
/// the prompt is cancelled instead of waiting forever.
#[tokio::test]
async fn permission_dropped_stream_cancels_the_waiting_request() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let mut rx = a.conn.prompt(&sid, &FAKE.keywords.permission);
    let (_, request) = next_request(&mut rx).await;
    drop(rx);
    wait_report(&mut a.logs, &request.key, &FX.permission.cancelled).await;
    assert_eq!(
        a.conn
            .resolve_permission(&request.key, PermissionReply::Cancelled),
        Err(ResolveError::PromptEnded)
    );
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn permission_withdrawn_on_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let mut rx = a.conn.prompt(&sid, &FAKE.keywords.permission);
    let (_, request) = next_request(&mut rx).await;
    a.conn.shutdown(t()).await;
    let (events, outcome) = collect(rx).await;
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");
    assert_eq!(withdrawn(&events), [&request.key], "{events:?}");
}

/// An update for a request's own tool call is only the agent's card for the question and is
/// dropped; a start with that id, and another tool's progress, still arrive. Once started, that
/// id is a real tool call: its updates arrive while the question waits and after the answer.
#[tokio::test]
async fn permission_card_updates_are_dropped_but_other_tools_arrive() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let (p, card) = (&FAKE.permission, &FAKE.permission.card);
    let mut rx = a.conn.prompt(&sid, &FAKE.keywords.permission_card);
    let (_, request) = next_request(&mut rx).await;
    assert_eq!(request.tool_call_id, p.tool_call);
    // The card's update is dropped, but a start with the question's id is a tool call.
    let started = timeout(t(), rx.recv()).await.unwrap().unwrap();
    match &started {
        TurnEvent::ToolStarted(activity) => assert_eq!(activity.id, p.tool_call),
        other => panic!("expected the start with the question's id, got {other:?}"),
    }
    // From then on its updates arrive too, though the question still waits.
    let running = timeout(t(), rx.recv()).await.unwrap().unwrap();
    match &running {
        TurnEvent::ToolActivity(activity) => {
            assert_eq!(activity.id, p.tool_call);
            assert_eq!(activity.status.as_deref(), Some(card.started.as_str()));
        }
        other => panic!("expected the started call's progress, got {other:?}"),
    }
    // The other tool's start arrives while the request still waits.
    let started = timeout(t(), rx.recv()).await.unwrap().unwrap();
    match &started {
        TurnEvent::ToolStarted(activity) => {
            assert_eq!(activity.id, card.tool_call);
            assert_eq!(activity.title.as_deref(), Some(card.title.as_str()));
            assert_eq!(activity.status.as_deref(), Some(card.started.as_str()));
        }
        other => panic!("expected the other tool's start, got {other:?}"),
    }
    a.conn
        .resolve_permission(&request.key, PermissionReply::Selected(p.allow.id.clone()))
        .unwrap();
    let (events, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    let finished = Some(card.finished.as_str());
    assert_eq!(
        tool_updates(&events),
        [
            (p.tool_call.as_str(), finished),
            (card.tool_call.as_str(), finished)
        ],
        "{events:?}"
    );
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn non_json_stdout_lines_are_logged_and_skipped() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let (events, outcome) = collect(a.conn.prompt(&sid, &FAKE.keywords.noise)).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(
        message_text(&events),
        FAKE.replies.echo(&FAKE.keywords.noise)
    );
    wait_log(&mut a.logs, |l| l.message.contains("not JSON")).await;
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn updates_after_the_response_go_to_the_log_only() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let rx = a.conn.prompt(&sid, &FAKE.keywords.trailing);
    // Paused consumer: the late update has certainly arrived before we read.
    wait_log(&mut a.logs, |l| l.message.contains("outside any operation")).await;
    let (events, outcome) = collect(rx).await;
    assert_eq!(outcome, TurnOutcome::EndTurn);
    assert_eq!(
        message_text(&events),
        FAKE.replies.echo(&FAKE.keywords.trailing)
    );
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn agent_stderr_goes_to_the_log() {
    let dir = tempfile::tempdir().unwrap();
    let mut a = spawn(dir.path(), &[]).await;
    wait_log(&mut a.logs, |l| l.message.contains("evy-fake-agent ready")).await;
    a.conn.shutdown(t()).await;
}

#[tokio::test]
async fn child_exit_mid_prompt_fails_turn_and_resolves_closed() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &[]).await;
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();

    // closed() is cancel-safe: dropping a pending call changes nothing.
    assert!(
        timeout(FX.timeouts.pending_probe, a.conn.closed())
            .await
            .is_err()
    );

    let (events, outcome) = collect(a.conn.prompt(&sid, &FAKE.keywords.crash)).await;
    assert_eq!(message_text(&events), FAKE.replies.crash);
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");

    let reason = timeout(t(), a.conn.closed()).await.unwrap();
    assert!(reason.contains("exit"), "{reason}");
    // Repeatable, and resolves immediately once closed.
    let again = timeout(FX.timeouts.closed_again, a.conn.closed())
        .await
        .unwrap();
    assert_eq!(reason, again);

    let (_, outcome) = collect(a.conn.prompt(&sid, &FX.prompts.hi)).await;
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");
    assert!(a.conn.new_session(&FX.cwd).await.is_err());
    a.conn.cancel(&sid); // must not panic
    a.conn.shutdown(t()).await;
}

#[expect(unsafe_code, reason = "libc::kill FFI call")]
fn process_exists(pid: i32) -> bool {
    // SAFETY: signal 0 only checks for existence; a zombie still exists, so this also proves
    // the child was reaped.
    unsafe { libc::kill(pid, 0) == 0 }
}

/// Waits for the child to be gone; `what` names the end it must not outlive.
async fn assert_exits(pid: i32, what: &str) {
    timeout(FX.timeouts.exit_bound, async {
        while process_exists(pid) {
            tokio::time::sleep(TIMING.poll()).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("child {pid} outlived {what}"));
}

fn read_pid(state_dir: &Path) -> i32 {
    read_pid_file(&state_dir.join(&FAKE.session_files.pid_file))
}

fn read_pid_file(file: &Path) -> i32 {
    std::fs::read_to_string(file)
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
    assert_eq!(a.conn.shutdown(t()).await, Stopped::Exited);
    assert!(!process_exists(pid), "child {pid} still exists");
}

#[tokio::test]
async fn shutdown_kills_a_child_that_ignores_stdin_eof() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &["--ignore-eof"]).await;
    let pid = read_pid(dir.path());
    let sid = a.conn.new_session(&FX.cwd).await.unwrap();
    let rx = a.conn.prompt(&sid, &FAKE.keywords.slow);
    assert_eq!(
        a.conn.shutdown(FX.timeouts.kill_grace).await,
        Stopped::Killed
    );
    assert!(!process_exists(pid), "child {pid} still exists");
    let (_, outcome) = collect(rx).await;
    assert!(matches!(outcome, TurnOutcome::Failed(_)), "{outcome:?}");
}

/// The engine stops a connection that a session task may still hold: the stop does not wait
/// for the other holder and refuses its later requests.
#[tokio::test]
async fn shutdown_stops_a_connection_that_is_still_shared() {
    let dir = tempfile::tempdir().unwrap();
    let conn = Arc::new(spawn(dir.path(), &[]).await.conn);
    let held = conn.clone();
    let pid = read_pid(dir.path());
    assert_eq!(conn.shutdown(t()).await, Stopped::Exited);
    assert!(!process_exists(pid), "child {pid} still exists");
    assert!(held.new_session(&FX.cwd).await.is_err());
}

/// A request that arrives once the stop began is refused at once: it does not wait behind the
/// closed input until the agent is killed.
#[tokio::test]
async fn shutdown_refuses_requests_from_its_first_moment() {
    let dir = tempfile::tempdir().unwrap();
    let a = spawn(dir.path(), &["--ignore-eof"]).await;
    let (stopped, refused) = tokio::join!(
        a.conn.shutdown(FX.timeouts.kill_grace),
        timeout(FX.timeouts.pending_probe, a.conn.new_session(&FX.cwd))
    );
    assert_eq!(stopped, Stopped::Killed);
    assert!(refused.expect("refused before the kill").is_err());
}

/// An agent can close its output and keep running. The connection then reports closed, and the
/// stop still ends the process while something else holds the connection.
#[tokio::test]
async fn shutdown_kills_a_child_that_closed_its_output_but_runs_on() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir
        .path()
        .join(&FAKE.session_files.pid_file)
        .with_extension("sh");
    let (program, args) = FX.commands.lingers.split_first().unwrap();
    let agent = command(dir.path(), &[]);
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .arg(&pid_file)
        .arg(agent.as_std().get_program())
        .args(agent.as_std().get_args());
    let conn = Arc::new(spawn_command(cmd, &acp_settings()).await.conn);
    let pid = read_pid_file(&pid_file);
    let _held = conn.clone();
    assert_eq!(conn.shutdown(t()).await, Stopped::Exited);
    assert_exits(pid, "the stop").await;
}

#[tokio::test]
async fn spawn_fails_cleanly() {
    let (log, _logs) = LogSink::channel();
    let missing = tokio::process::Command::new(&FX.commands.missing);
    assert!(
        AcpConnection::spawn(missing, log.clone(), &acp_settings())
            .await
            .is_err()
    );

    // A child that exits before answering initialize fails fast (not after the configured
    // initialize timeout).
    let started = std::time::Instant::now();
    let exits = tokio::process::Command::new(&FX.commands.exits);
    let err = AcpConnection::spawn(exits, log, &acp_settings())
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < FX.timeouts.spawn_failure_bound,
        "{err:#}"
    );
}

#[tokio::test]
async fn configured_initialize_timeout_bounds_a_silent_agent() {
    let (log, _logs) = LogSink::channel();
    let settings = evy_host::config::Settings::defaults_with(|o| {
        o.timing.acp.initialize_timeout = FX.timeouts.initialize_timeout;
    })
    .unwrap();
    let (program, args) = FX.commands.silent.split_first().unwrap();
    let mut silent = tokio::process::Command::new(program);
    silent.args(args);
    let started = std::time::Instant::now();
    let err = AcpConnection::spawn(silent, log, &settings.engine().acp)
        .await
        .unwrap_err();
    assert!(
        format!("{err:#}").contains("did not answer initialize"),
        "{err:#}"
    );
    assert!(
        started.elapsed() < FX.timeouts.exit_bound,
        "{:?}",
        started.elapsed()
    );
}

/// `session/new` against the late-reply agent, whose answer comes `delay` after it exited.
async fn late_session(
    delay: Duration,
    settings: &evy_host::config::AcpSettings,
) -> anyhow::Result<String> {
    let late = &FX.late_reply;
    let script = fill(
        &late.script,
        &[
            ("delay", &format!("{:.3}", delay.as_secs_f64())),
            ("session", &late.session),
        ],
    );
    let conn = spawn_script(&script, settings).await;
    let result = timeout(t(), conn.new_session(&FX.cwd))
        .await
        .expect("session/new stalled");
    conn.shutdown(t()).await;
    result
}

/// After the agent exits, output it already started is still read for the drain window: a
/// reply arriving within it reaches the caller, one arriving after it does not.
#[tokio::test]
async fn output_after_exit_is_read_only_within_the_drain_window() {
    let late = &FX.late_reply;
    assert!(late.within < late.drain && late.drain < late.after);
    let settings =
        evy_host::config::Settings::defaults_with(|o| o.timing.acp.drain_after_exit = late.drain)
            .unwrap();
    let acp = &settings.engine().acp;
    assert_eq!(acp.drain_after_exit, late.drain);

    assert_eq!(late_session(late.within, acp).await.unwrap(), late.session);
    let err = late_session(late.after, acp).await.unwrap_err();
    assert!(format!("{err:#}").contains("exited"), "{err:#}");
}

/// A prompt the agent read is waiting when a later write to the agent fails. Both requests fail
/// with one reason, which this returns with the connection.
async fn write_to_a_deaf_agent(then: &str) -> (AcpConnection, String) {
    let deaf = &FX.deaf;
    let settings =
        evy_host::config::Settings::defaults_with(|o| o.timing.acp.drain_after_exit = deaf.drain)
            .unwrap();
    let script = fill(
        &deaf.script,
        &[
            ("session", &deaf.session),
            ("reply", &deaf.reply),
            ("then", then),
        ],
    );
    let conn = spawn_script(&script, &settings.engine().acp).await;

    let mut rx = conn.prompt(&deaf.session, &FX.prompts.hi);
    // Sent once the input is closed, so the next write cannot succeed.
    let first = timeout(t(), rx.recv()).await.unwrap().unwrap();
    assert_eq!(first, TurnEvent::MessageChunk(deaf.reply.clone()));
    let err = timeout(t(), conn.new_session(&FX.cwd))
        .await
        .expect("the request that could not be written stalled")
        .unwrap_err();
    let (_, outcome) = collect(rx).await;
    let reason = timeout(t(), conn.closed()).await.unwrap();
    assert!(format!("{err:#}").contains(&reason), "{err:#}");
    assert!(
        matches!(&outcome, TurnOutcome::Failed(why) if why.contains(&reason)),
        "{outcome:?}"
    );
    (conn, reason)
}

#[tokio::test]
async fn failed_write_closes_the_connection_of_an_agent_that_runs_on() {
    let (conn, reason) = write_to_a_deaf_agent(&FX.deaf.stays).await;
    let pid = i32::try_from(conn.pid().unwrap()).unwrap();
    assert!(process_exists(pid), "the agent was meant to stay alive");
    assert!(reason.contains("writing to the agent failed"), "{reason}");
    assert!(conn.new_session(&FX.cwd).await.is_err());
    drop(conn);
    assert_exits(pid, "its connection").await;
}

#[tokio::test]
async fn failed_write_does_not_hide_the_exit_code() {
    let (_conn, reason) = write_to_a_deaf_agent(&FX.deaf.exits).await;
    assert_eq!(reason, FX.deaf.exit_reason);
}
