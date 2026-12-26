//! The native sessions of the real Pi and Hermes, driven through their adapters without the
//! engine: a chat imported and loaded, asked in, discarded, reloaded after a restart, and a reply
//! stopped halfway. The model is [`Remembers`], so a right answer shows that the runtime sent it
//! the earlier turns.
//!
//! What only the engine does with these sessions is tested in `live_engine`.

use std::sync::LazyLock;

use evy_contracts::{ACP, fill};
use evy_host::acp::{AcpConnection, TurnEvent, TurnOutcome};
use evy_host::config::HostConfig;
use evy_host::deps::progress::ProgressSink;
use evy_host::log::LogSink;
use evy_host::runtime::hermes::HermesAdapter;
use evy_host::runtime::pi::PiAdapter;
use evy_host::runtime::{HistoryTurn, RuntimeAdapter, StartedRuntime};
use evy_test_support::processes::RuntimeGuard;
use evy_test_support::timing::TIMING;
use serde::Deserialize;

use super::support::live::{
    ADAPTERS, HookRoute, LIVE, RECALL, collect_reply, fixture, host_config, imported_session_id,
    refuse_approval,
};
use super::support::scripted_model::{Hold, ModelFixture, Remembers};
use super::text_of;

/// `config/fixtures/host/live_sessions.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    /// Temp dir prefix; the colon, comma and space check that the data folder may be any valid
    /// macOS path.
    dir_prefix: String,
    /// Imported history; `{code}` is the recall code.
    history: Vec<Exchange>,
    /// Lines of the session file EVY writes for `history`, before any new turn.
    pi_imported_lines: usize,
    /// Hermes' import files, relative to the data dir.
    hermes_import_dir: String,
    long_history: LongHistory,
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
        "live_sessions.json",
        include_str!("../../../../config/fixtures/host/live_sessions.json"),
    )
});

pub(super) struct Harness<A> {
    pub(super) adapter: A,
    /// What each launch's hook attaches to.
    pub(super) route: HookRoute,
    pub(super) model: ModelFixture,
    /// The model's long reply.
    pub(super) hold: Hold,
    /// Dropped before `dir` is removed: ends the runtime even on a failed test.
    guard: RuntimeGuard,
    dir: tempfile::TempDir,
}

impl<A: RuntimeAdapter> Harness<A> {
    pub(super) async fn new(adapter: fn(&HostConfig) -> A) -> Harness<A> {
        let (script, hold) = Remembers::new();
        let model = ModelFixture::start(script).await;
        let dir = tempfile::Builder::new()
            .prefix(&FX.dir_prefix)
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .unwrap();
        let config = host_config(
            &ADAPTERS.host_name,
            dir.path(),
            model.settings.clone(),
            None,
        );
        Harness {
            adapter: adapter(&config),
            route: HookRoute::start().await,
            model,
            hold,
            guard: RuntimeGuard::new([dir.path()]),
            dir,
        }
    }

    /// Prepares and starts the runtime, as the engine does on every start.
    pub(super) async fn start(&self) -> AcpConnection {
        self.launch().await.conn
    }

    /// [`Self::start`], with what the agent said of itself.
    pub(super) async fn launch(&self) -> StartedRuntime {
        let kind = self.adapter.kind();
        (self.adapter.prepare(&ProgressSink::discard()).await)
            .unwrap_or_else(|e| panic!("preparing {kind}: {e:#}"));
        let started = (self.adapter)
            .start(LogSink::stderr(), self.route.endpoint().into())
            .await
            .unwrap_or_else(|e| panic!("starting {kind}: {e:#}"));
        assert_eq!(started.info.name, ADAPTERS.agents.of(kind));
        assert!(!started.info.version.is_empty());
        assert_eq!(
            started.info.protocol_version,
            u32::from(ACP.protocol_version)
        );
        assert_eq!(started.info.capabilities["loadSession"], true);
        started
    }

    pub(super) async fn stop(&self, conn: AcpConnection) {
        conn.shutdown(TIMING.short_timeout()).await;
        self.adapter
            .stop()
            .await
            .unwrap_or_else(|e| panic!("stop: {e:#}"));
        assert_eq!(self.guard.left(), vec![], "still running after stop");
    }

    pub(super) fn cwd(&self) -> String {
        self.adapter.describe().session_cwd
    }

    /// Imports `turns` under a new id and loads it. The connection drops what the load replays.
    async fn import(&self, conn: &AcpConnection, turns: &[HistoryTurn]) -> String {
        let session = imported_session_id();
        (self.adapter.import_history(&session, turns).await)
            .unwrap_or_else(|e| panic!("import: {e:#}"));
        let dropped = self.load(conn, &session).await;
        // The load replays a user and an assistant message per turn.
        assert!(
            dropped >= turns.len() as u64 * 2,
            "only {dropped} replayed updates of {} turns dropped",
            turns.len()
        );
        assert!(self.lists(conn, &session).await);
        session
    }

    async fn load(&self, conn: &AcpConnection, session: &str) -> u64 {
        let dropped = (conn.load_session(session, &self.cwd()).await)
            .unwrap_or_else(|e| panic!("load: {e:#}"));
        self.route.assert_attached(session);
        dropped
    }

    async fn lists(&self, conn: &AcpConnection, session: &str) -> bool {
        let listed = conn.list_sessions().await.unwrap();
        listed.iter().any(|listed| listed == session)
    }

    /// The reply to `prompt` is exactly `answer`: nothing a load replayed leaks into it.
    async fn answers(&self, conn: &AcpConnection, session: &str, prompt: &str, answer: &str) {
        let reply = collect_reply(conn, session, prompt).await;
        assert_eq!(reply.outcome, TurnOutcome::EndTurn);
        assert_eq!(reply.text.trim(), answer, "{reply:?}");
    }

    /// Asks for the code in a session that holds [`history`]: the runtime sent the model every
    /// earlier message, in order.
    async fn recalls_history(&self, conn: &AcpConnection, session: &str) {
        self.answers(conn, session, &RECALL.ask, &RECALL.code).await;
        let requests = self.model.messages_for(&RECALL.ask);
        let sent = requests.last().expect("the question reached the model");
        let mut sent = sent.iter();
        for turn in history() {
            for (role, text) in [("user", turn.user_text), ("assistant", turn.assistant_text)] {
                assert!(
                    sent.any(|message| message["role"] == role
                        && text_of(&message["content"]).contains(&text)),
                    "the model did not get the {role}'s {text:?} in its place: {requests:#?}"
                );
            }
        }
    }

    /// A new session keeps its own turns: the second prompt sees the first.
    async fn new_session_remembers(&self, conn: &AcpConnection) -> String {
        let session = self.route.open(conn, &self.cwd()).await;
        self.answers(conn, &session, &RECALL.plant, &LIVE.other_answer)
            .await;
        self.answers(conn, &session, &RECALL.ask, &RECALL.code)
            .await;
        session
    }
}

fn turn(user: &str, assistant: &str) -> HistoryTurn {
    HistoryTurn {
        turn_id: evy_host::fresh::new_id(),
        user_text: user.into(),
        assistant_text: assistant.into(),
        completed_at_ms: evy_host::fresh::now_ms(),
    }
}

fn history() -> Vec<HistoryTurn> {
    let code = [("code", RECALL.code.as_str())];
    (FX.history.iter())
        .map(|t| turn(&fill(&t.user, &code), &fill(&t.assistant, &code)))
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Pi; run by scripts/pre-push.sh --live"]
async fn pi_answers_from_imported_and_new_sessions_until_they_are_discarded() {
    let h = Harness::new(PiAdapter::new).await;
    let conn = h.start().await;
    let first = h.import(&conn, &history()).await;
    h.recalls_history(&conn, &first).await;
    // Pi appended the new turn to the imported file.
    let text = std::fs::read_to_string(h.adapter.import_path(&first)).unwrap();
    assert!(text.lines().count() > FX.pi_imported_lines, "{text}");

    // `first` is still open: import the same chat again under a new id.
    let second = h.import(&conn, &history()).await;
    h.recalls_history(&conn, &second).await;

    h.adapter.discard_session(&conn, &first).await;
    assert!(!h.adapter.import_path(&first).exists());
    assert!(h.adapter.import_path(&second).exists());
    assert!(!h.lists(&conn, &first).await);
    assert!(h.lists(&conn, &second).await);
    h.answers(&conn, &second, &LIVE.pong.prompt, &LIVE.pong.reply)
        .await;
    assert!(!h.adapter.import_path(&first).exists());

    // A session Pi made itself is discarded by the id in its header.
    let own = h.new_session_remembers(&conn).await;
    assert!(h.lists(&conn, &own).await);
    h.adapter.discard_session(&conn, &own).await;
    assert!(!h.lists(&conn, &own).await);
    h.stop(conn).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes; run by scripts/pre-push.sh --live"]
async fn hermes_answers_from_imported_and_new_sessions_and_after_a_restart() {
    let h = Harness::new(HermesAdapter::new).await;
    let conn = h.start().await;
    let first = h.import(&conn, &history()).await;
    let second = h.import(&conn, &history()).await;
    assert!(h.lists(&conn, &first).await);
    let staged = std::fs::read_dir(h.dir.path().join(&FX.hermes_import_dir)).unwrap();
    assert_eq!(staged.count(), 0, "an import file was left behind");
    h.recalls_history(&conn, &second).await;
    h.load(&conn, &first).await;
    h.recalls_history(&conn, &first).await;
    h.new_session_remembers(&conn).await;
    // What `discard_session` sends, whose failure it only logs. The chat itself stays.
    conn.close_session(&first).await.unwrap();
    h.stop(conn).await;

    let conn = h.start().await;
    assert!(h.lists(&conn, &first).await);
    h.load(&conn, &first).await;
    h.recalls_history(&conn, &first).await;
    h.stop(conn).await;
}

/// A long history (300 turns of ~1 KB each) imports and loads: more than a command line holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes; run by scripts/pre-push.sh --live"]
async fn hermes_imports_a_long_history() {
    let long = &FX.long_history;
    let filler = long.filler.repeat(long.filler_repeat); // ~500 bytes per side
    let history: Vec<HistoryTurn> = (0..long.turns)
        .map(|i| {
            let i = i.to_string();
            let values = [("i", i.as_str()), ("filler", filler.as_str())];
            turn(&fill(&long.user, &values), &fill(&long.assistant, &values))
        })
        .collect();
    let bytes: usize = (history.iter())
        .map(|t| t.user_text.len() + t.assistant_text.len())
        .sum();
    assert!(bytes > long.min_bytes, "only {bytes} bytes of text");

    let h = Harness::new(HermesAdapter::new).await;
    let conn = h.start().await;
    h.import(&conn, &history).await;
    h.stop(conn).await;
}

/// Stop in the middle of a reply ends the turn and the model's work. The chat then goes on in a
/// new import, as the engine does after a stopped turn.
async fn a_stopped_reply_then_a_new_import<A: RuntimeAdapter>(adapter: fn(&HostConfig) -> A) {
    let h = Harness::new(adapter).await;
    let conn = h.start().await;
    let session = h.route.open(&conn, &h.cwd()).await;
    let mut events = conn.prompt(&session, &LIVE.held.prompt);
    let mut next = async |limit| {
        let event = tokio::time::timeout(limit, events.recv())
            .await
            .expect("the turn went silent")
            .expect("the turn ended without Done");
        refuse_approval(&event);
        event
    };
    loop {
        match next(TIMING.live()).await {
            TurnEvent::MessageChunk(text) if !text.trim().is_empty() => break,
            TurnEvent::Done(outcome) => panic!("finished before the stop: {outcome:?}"),
            _ => {}
        }
    }
    assert_eq!(h.hold.open(), 1, "the model is still replying");
    conn.cancel(&session);
    let outcome = loop {
        if let TurnEvent::Done(outcome) = next(TIMING.shutdown()).await {
            break outcome;
        }
    };
    assert_eq!(outcome, TurnOutcome::Cancelled);
    h.hold.wait_closed().await;

    let fresh = h.import(&conn, &history()).await;
    h.recalls_history(&conn, &fresh).await;
    h.adapter.discard_session(&conn, &session).await;
    h.stop(conn).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Pi; run by scripts/pre-push.sh --live"]
async fn pi_a_stopped_reply_then_a_new_import() {
    Box::pin(a_stopped_reply_then_a_new_import(PiAdapter::new)).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes; run by scripts/pre-push.sh --live"]
async fn hermes_a_stopped_reply_then_a_new_import() {
    Box::pin(a_stopped_reply_then_a_new_import(HermesAdapter::new)).await;
}
