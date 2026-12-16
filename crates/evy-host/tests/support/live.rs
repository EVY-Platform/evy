//! Data dirs, engine helpers and the shared fixtures of the tests that start the real
//! runtimes (`config/fixtures/host/{live,recall,live-adapters}.json`).

#![expect(clippy::unwrap_used, reason = "test code")]

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use evy_host::acp::{AcpConnection, TurnEvent, TurnOutcome};
use evy_host::api::{Command, LogLevel, LogLine, RuntimeState};
use evy_host::config::{DataLayout, Environment, HostConfig, Settings, host_id};
use evy_host::contracts::{ACP, RUNTIMES};
use evy_host::engine::EngineHandle;
use evy_host::runtime::RuntimeKind;
use evy_host::store::Store;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::timing::TIMING;

/// Parses an embedded test fixture; only a broken fixture can fail.
pub fn fixture<T: DeserializeOwned>(name: &str, text: &str) -> T {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("fixture {name} is invalid: {e}"))
}

/// Fails a live test at once when a runtime asks for an approval the test does not expect,
/// instead of letting it run on against a refused tool. Says which request, in which session
/// and for what kind of tool; never what the request holds.
pub fn refuse_approval(event: &TurnEvent) {
    if let TurnEvent::PermissionRequested(request) = event {
        panic!(
            "a runtime asked for permission: request {} in {} ({})",
            request.key,
            request.session_id,
            request.kind_label()
        );
    }
}

/// The same for a test that drives the engine and sees only its log: the engine and the ACP
/// client warn, naming the method, about every permission request they refuse.
pub fn refuse_approval_log(line: &LogLine) {
    assert!(
        line.level < LogLevel::Warn || !line.message.contains(&ACP.methods.request_permission),
        "a runtime asked for permission: {line}"
    );
}

/// `config/fixtures/host/live.json`: what every live test binary shares.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Live {
    /// Name of the host data dir inside a test's temp dir.
    pub data_dir: String,
    /// Below `target/tmp`: the runtime installs every live test shares, so each runtime is
    /// downloaded and built once, not once per test.
    pub installs_dir: String,
    /// Below `target/tmp`: where the live suites write the classifier inputs they captured
    /// (`support::permission_capture`).
    pub permission_capture: String,
    pub pong: Pong,
    /// How the benchmarks unload the model before timing a cold call.
    pub unload: Unload,
}

/// A liveness prompt and the word its reply must contain (case-insensitive).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pong {
    pub prompt: String,
    pub reply: String,
}

/// An Ollama request that unloads a model at once.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Unload {
    pub path: String,
    pub keep_alive: u64,
}

impl Pong {
    pub fn answered(&self, reply: &str) -> bool {
        reply.to_lowercase().contains(&self.reply)
    }
}

pub static LIVE: LazyLock<Live> = LazyLock::new(|| {
    fixture(
        "live.json",
        include_str!("../../../../config/fixtures/host/live.json"),
    )
});

/// `config/fixtures/host/recall.json`: a code planted in one turn and asked for in a later one.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recall {
    pub code: String,
    pub plant: String,
    pub ask: String,
}

pub static RECALL: LazyLock<Recall> = LazyLock::new(|| {
    fixture(
        "recall.json",
        include_str!("../../../../config/fixtures/host/recall.json"),
    )
});

/// `config/fixtures/host/live-adapters.json`: shared by the live Pi and Hermes adapter tests.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adapters {
    /// Host name of the adapter tests' config.
    pub host_name: String,
    /// Suffix of temp files a profile write must not leave behind.
    pub temp_suffix: String,
    /// Expected `agentInfo.name` per runtime.
    pub agents: AgentNames,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentNames {
    pub pi: String,
    pub hermes: String,
}

pub static ADAPTERS: LazyLock<Adapters> = LazyLock::new(|| {
    fixture(
        "live-adapters.json",
        include_str!("../../../../config/fixtures/host/live-adapters.json"),
    )
});

/// Live tests run on the real environment, like the app: `EVY_*` overrides apply.
pub fn live_settings() -> Settings {
    Settings::resolve(&Environment::from_process()).expect("the EVY_* environment is invalid")
}

/// A host config on [`live_settings`], with the shared runtime installs.
pub fn live_config(name: &str, path: &Path) -> HostConfig {
    shared_installs(HostConfig::new(name, path).with_settings(live_settings()))
}

/// `config` with the runtime installs every live test shares (never the owner's data folder),
/// and the classifier library `scripts/fetch-classifier.sh` put in the repository's `target`.
pub fn shared_installs(mut config: HostConfig) -> HostConfig {
    config.runtime_installs = Some(Path::new(env!("CARGO_TARGET_TMPDIR")).join(&LIVE.installs_dir));
    config.classifier_library = Some(evy_host::engine::fetched_library_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
    ));
    config
}

/// A second connection to the engine's database, for assertions only.
pub fn inspect_store(config: &HostConfig) -> Store {
    Store::open(&config.layout().db(), &config.settings.engine().store)
        .expect("open the store for inspection")
}

/// A fresh data dir under `target/tmp` with its host key already created (so the test knows the
/// host ID before the engine starts).
pub struct Dir {
    _tmp: Option<tempfile::TempDir>,
    pub path: PathBuf,
    pub host_id: String,
}

impl Dir {
    pub fn new() -> Dir {
        let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let path = tmp.path().join(&LIVE.data_dir);
        let host_id = host_id(&DataLayout::new(&path).load_or_create_secret_key().unwrap());
        Dir {
            _tmp: Some(tmp),
            path,
            host_id,
        }
    }
}

/// A host config for `kind` on `settings`, with the shared runtime installs and relays off, so
/// the test stays on this machine.
pub fn host_config(name: &str, dir: &Path, settings: Settings, kind: RuntimeKind) -> HostConfig {
    let mut config = shared_installs(HostConfig::new(name, dir).with_settings(settings));
    config.runtime = Some(kind);
    config.no_relay = true;
    config
}

/// `kind`'s workspace: its working folder and every session's cwd.
pub fn workspace(layout: &DataLayout, kind: RuntimeKind) -> PathBuf {
    match kind {
        RuntimeKind::Pi => layout.pi_workspace(),
        RuntimeKind::Hermes => layout.hermes_workspace(),
    }
}

/// Waits until `host` runs `kind`, ready, with no switch under way; fails at once when the
/// runtime fails instead.
pub async fn wait_until_ready(host: &mut EngineHandle, kind: RuntimeKind) {
    let state = tokio::time::timeout(
        TIMING.live(),
        host.snapshot.wait_for(|snapshot| {
            snapshot.runtime.kind == kind
                && snapshot.switch.is_none()
                && matches!(
                    snapshot.runtime.state,
                    RuntimeState::Ready | RuntimeState::Failed { .. }
                )
        }),
    )
    .await
    .map(|result| result.map(|snapshot| snapshot.runtime.state.clone()));
    assert!(
        matches!(state, Ok(Ok(RuntimeState::Ready))),
        "{kind} did not become ready ({state:?}): {:?}",
        host.snapshot.borrow()
    );
}

/// Sends `text` as the owner's prompt, in `conversation_id` or in a new chat.
pub fn send_prompt(host: &EngineHandle, conversation_id: Option<String>, text: &str) {
    host.commands
        .send(Command::SendPrompt {
            conversation_id,
            text: text.to_owned(),
        })
        .unwrap();
}

/// Shuts `host`'s engine down gracefully, within the shutdown wait.
pub async fn shut_down(host: EngineHandle) {
    host.commands.send(Command::Shutdown).unwrap();
    tokio::time::timeout(TIMING.shutdown(), host.done)
        .await
        .expect("engine shutdown timed out")
        .expect("engine dropped shutdown notification");
}

/// A fresh session id, as the engine chooses one for an import.
pub fn imported_session_id() -> String {
    format!(
        "{}{}",
        RUNTIMES.imported_session_prefix,
        uuid::Uuid::now_v7()
    )
}

/// What a runtime sent back for one prompt.
#[derive(Debug)]
pub struct Reply {
    pub text: String,
    pub outcome: TurnOutcome,
    /// From sending the prompt to the first message chunk.
    pub first_chunk: Option<Duration>,
    /// The last context usage reported: `(used, size)` tokens.
    pub usage: Option<(u64, u64)>,
}

/// Sends `text` in `session_id` straight to a runtime and collects its reply until the turn
/// ends. Fails on any permission request.
pub async fn collect_reply(conn: &AcpConnection, session_id: &str, text: &str) -> Reply {
    let started = Instant::now();
    let mut rx = conn.prompt(session_id, text);
    let mut reply = Reply {
        text: String::new(),
        outcome: TurnOutcome::Failed("stream ended without Done".into()),
        first_chunk: None,
        usage: None,
    };
    tokio::time::timeout(TIMING.live(), async {
        while let Some(event) = rx.recv().await {
            match event {
                TurnEvent::MessageChunk(chunk) => {
                    reply.first_chunk.get_or_insert_with(|| started.elapsed());
                    reply.text.push_str(&chunk);
                }
                TurnEvent::Usage { used, size } => reply.usage = Some((used, size)),
                TurnEvent::Done(outcome) => {
                    reply.outcome = outcome;
                    return;
                }
                other => refuse_approval(&other),
            }
        }
    })
    .await
    .expect("the prompt timed out");
    eprintln!("  reply in {:.2?}: {reply:?}", started.elapsed());
    reply
}

/// Unloads the agent's model from Ollama, so the next call measures a cold start.
pub async fn unload_model(settings: &Settings) {
    let unload = &LIVE.unload;
    let model = settings.model();
    let body = serde_json::json!({ "model": model.id(), "keep_alive": unload.keep_alive });
    let _ = reqwest::Client::builder()
        .no_proxy()
        .build()
        .unwrap()
        .post(format!("{}{}", model.ollama().base(), unload.path))
        .json(&body)
        .send()
        .await;
}

/// The `p`th percentile of `sorted`; `None` when it is empty.
pub fn percentile(sorted: &[Duration], p: usize) -> Option<Duration> {
    let last = sorted.len().checked_sub(1)?;
    Some(sorted[(sorted.len() * p / 100).min(last)])
}
