//! Agent runtimes (Pi, Hermes, and a fake for tests) behind one [`RuntimeAdapter`] trait.
//!
//! An adapter owns everything runtime-specific: installs, processes, config files, history import.
//! The engine owns the ACP connection it gets back from [`RuntimeAdapter::start`] and decides when
//! to create, load or import native sessions.

pub mod browser;
pub(crate) mod commands;
pub mod endpoints;
#[cfg(feature = "test-support")]
pub mod fake;
#[cfg(test)]
mod fake_home;
mod features;
pub mod hermes;
pub mod marks;
pub mod native_tools;
pub mod pi;
pub mod pi_session;
pub mod process;
mod profile_files;
pub mod profiles;
mod programs;

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::record::{ToolActivity, TurnBody, said};
use evy_contracts::runtime_names::{
    Feature, Features, ModelBinding, RUNTIMES, RuntimeKind, StreamFacts,
};
use serde::{Deserialize, Serialize};

use crate::acp::{AcpConnection, AgentInfo};
use crate::config::ModelSettings;
use crate::deps::InstallHolds;
use crate::deps::progress::ProgressSink;
use crate::deps::provider::Resolved;
use crate::log::LogSink;
use crate::runtime::browser::ServerInstall;
use crate::runtime::process::LeftRunning;
pub use profile_files::PutBack;
pub(crate) use programs::ProgramsChanged;

/// Session ids become file names, so they must fit the runtime's limit and use a safe alphabet.
fn valid_session_id(session_id: &str, max_bytes: usize) -> bool {
    !session_id.is_empty()
        && session_id.len() <= max_bytes
        && !session_id.starts_with('.')
        && session_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryTurn {
    pub turn_id: String,
    pub user_text: String,
    pub assistant_text: String,
    pub completed_at_ms: i64,
}

impl From<TurnBody> for HistoryTurn {
    fn from(t: TurnBody) -> Self {
        let asked = said(&t.user_text, &t.steering);
        let mut user_text = match t.scheduled {
            Some(occurrence) => occurrence.prompt_text(&asked),
            None => asked,
        };
        // The reply stays what the runtime said. The tool record follows the request instead.
        if let Some(note) = tool_note(t.runtime, &t.tool_activity) {
            user_text.push_str(&note);
        }
        HistoryTurn {
            turn_id: t.id,
            user_text,
            assistant_text: t.assistant_text,
            completed_at_ms: t.completed_at_ms,
        }
    }
}

/// The note that tells the importing runtime which tools `runtime` used in a turn
/// (`tool_history` in `config/contracts/runtimes.json`). `None` when nothing was recorded.
///
/// The canonical record holds what ACP showed, not the model's own call: a shell call has its
/// command as the title and no input, and tool names differ between runtimes. So the calls are
/// not rebuilt as native tool calls of the importing runtime.
fn tool_note(runtime: RuntimeKind, calls: &[ToolActivity]) -> Option<String> {
    let text = &RUNTIMES.tool_history;
    let json = |value: &serde_json::Value| value.to_string();
    let lines: Vec<String> = calls
        .iter()
        // A permission question leaves an entry with only an id.
        .filter(|call| call.title.is_some() || call.input.is_some() || call.output.is_some())
        .map(|call| {
            // Recorded text goes in last, so braces in it are never read as placeholders.
            let status = call.status.as_deref().unwrap_or(&text.no_status);
            let title = call.title.as_deref().unwrap_or(&text.untitled);
            let mut line = fill(&text.call, &[("status", status), ("title", title)]);
            if let Some(input) = &call.input {
                line.push_str(&fill(&text.input, &[("input", &json(input))]));
            }
            if let Some(output) = &call.output {
                line.push_str(&fill(&text.output, &[("output", &json(output))]));
            }
            line
        })
        .collect();
    if lines.is_empty() {
        return None;
    }
    let calls = lines.join(&text.separator);
    Some(fill(
        &text.note,
        &[("runtime", runtime.display_name()), ("calls", &calls)],
    ))
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuntimeDescription {
    pub kind: RuntimeKind,
    /// The program EVY speaks ACP with, wherever it is on this computer (empty until it was looked
    /// for).
    pub install: String,
    /// The command a start runs (empty for the fake adapter, and while `install` is).
    pub command: String,
    /// The `cwd` the engine passes to `session/new` and `session/load`: the runtime's workspace.
    pub session_cwd: String,
    /// The version of each part found, e.g. `{"pi": "1.11.0", "pi-acp": "0.0.36"}`.
    pub versions: BTreeMap<String, String>,
    /// What EVY uses of the runtime: what the version found has (empty until one was found).
    pub features: Features,
}

/// Closes a session the engine has dropped, when the agent can: it holds resources for it until
/// then. A failure is logged.
async fn close_session(
    kind: RuntimeKind,
    features: Features,
    conn: &AcpConnection,
    session_id: &str,
    log: &LogSink,
) {
    if features.has(Feature::SessionClose)
        && let Err(e) = conn.close_session(session_id).await
    {
        let line = format!("closing session {session_id} failed: {e:#}");
        log.warn(kind.as_str(), line);
    }
}

#[derive(Debug)]
pub struct StartedRuntime {
    pub conn: AcpConnection,
    pub info: AgentInfo,
    /// Read from the profile this start left on disk, before the agent did.
    pub model: ModelBinding,
    pub(crate) browser: browser::BrowserTools,
}

#[async_trait]
pub trait RuntimeAdapter: Send + Sync {
    fn kind(&self) -> RuntimeKind;

    fn describe(&self) -> RuntimeDescription;

    /// What its ACP stream and session open show.
    fn stream(&self) -> &'static StreamFacts {
        &RUNTIMES.streams[&self.kind()]
    }

    /// Where the runtime's file tools expand `~` on its next start, when EVY can be sure of it.
    /// `None` leaves every `~` path unresolved.
    fn file_home(&self) -> Option<PathBuf>;

    /// Whether the runtime can run with its settings. The engine asks before every start, before
    /// it prepares a switch, and before it starts the model, which is given the same settings.
    fn check_settings(&self) -> Result<()>;

    /// Install the runtime if missing, work out which features its version has and write config
    /// files. Safe while another runtime is serving. The runtime does without the browser tools when
    /// what they need cannot be installed.
    async fn prepare(&self, progress: &ProgressSink) -> Result<()>;

    /// `model` is EVY's from now on: the next profile that is not there yet names it.
    fn use_model(&self, model: &ModelSettings);

    /// The model the runtime's profile names as it is on disk now. `None`: there is no profile yet.
    fn named_model(&self) -> Result<Option<ModelBinding>>;

    /// Puts EVY's model `model` in the runtime's profile, once: its name, its address and its
    /// context, and nothing else. The next start reads it. A profile that is not there yet is left
    /// for the runtime's next `prepare`. When it fails, the profile is as it was.
    fn write_model(&self, model: &ModelSettings) -> Result<PutBack>;

    /// Whether a Google account is connected: only then has the next start Google's MCP servers.
    fn use_google(&self, connected: bool);

    /// [`RuntimeAdapter::use_google`], and puts Google's servers in the runtime's profile, or takes them
    /// out, and changes nothing else in it. A profile that is not there yet is left for the runtime's
    /// next `prepare`. When it fails, the profile is as it was.
    fn write_google(&self, connected: bool) -> Result<()>;

    /// Makes sure the runtime, as it is installed now, can reach `model`, and installs what only that model
    /// needs. The error says what I have to do. The profile stays as it is.
    async fn ensure_reach(&self, model: &ModelSettings, progress: &ProgressSink) -> Result<()>;

    /// The programs outside EVY's own folder that the runtime runs from, as they were last looked for,
    /// also when that failed. The engine remembers which of them EVY installed.
    fn programs(&self) -> Vec<Resolved>;

    /// The tools its `prepare` does not install, whatever is missing.
    fn install_holds(&self) -> InstallHolds;

    /// The install of what the browser tools need, while a [`RuntimeAdapter::prepare`] is at it. One that
    /// is ended leaves the rest of it to go on.
    fn browser_install(&self) -> Option<ServerInstall>;

    /// Marks the install for a rebuild, which the next [`RuntimeAdapter::prepare`] does. For an
    /// agent that `prepare` or `start` found to be none EVY can use
    /// ([`UnfitInstall`](crate::acp::UnfitInstall)), and only for one that EVY installed.
    async fn condemn_install(&self) -> Result<()>;

    /// Runs the programs the last `prepare` found, once. Every later start looks for them again, and
    /// fails when they are others, so that the engine prepares the runtime again.
    ///
    /// `endpoints` is where this launch's hook and its tools call, with tokens for this launch alone.
    async fn start(
        &self,
        log: LogSink,
        endpoints: endpoints::LaunchEndpoints,
    ) -> Result<StartedRuntime>;

    /// Create a brand-new native session holding `turns` under `session_id` (a fresh `evy-<uuid>`
    /// chosen by the engine for every attempt). The engine then calls `session/load` and saves the
    /// mapping only if that succeeds.
    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()>;

    /// Makes the agent take a prompt again in its chat `session_id`, in which a turn was cut when its
    /// processes ended. The engine calls it before the `session/load` a paused task goes on with.
    async fn give_up_lost_turn(&self, session_id: &str) -> Result<()>;

    /// Best-effort removal of a native session the engine no longer maps (old import). Never fails
    /// the turn.
    async fn discard_session(&self, conn: &AcpConnection, session_id: &str);

    /// Graceful stop. The caller has already cancelled any active turn and dropped the connection.
    /// What the runtime's commands left running that EVY could not end is returned (and logged).
    async fn stop(&self) -> Result<LeftRunning>;

    /// End what a previous crash left running (recorded runtime processes, and what their
    /// commands left running). Called at startup; what it did goes to `log`.
    async fn cleanup(&self, log: LogSink) -> Result<LeftRunning>;
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::LazyLock;
    use std::time::Duration;

    use super::*;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        kind_spellings: KindSpellings,
        tool_history: ToolHistoryFixture,
        /// What precedes the process group in the line a start announces it with.
        group_announced: String,
        /// How long a stopped process group or marked process gets, and how often it is looked at.
        grace_ms: u64,
        poll_ms: u64,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ToolHistoryFixture {
        turn: TurnBody,
        /// The request followed by the note about the turn's tool calls.
        user_text: String,
        only_a_question: Vec<ToolActivity>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct KindSpellings {
        capitalised: String,
        unknown: String,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/runtime.json"
        ))
        .unwrap()
    });

    /// Kills the process group it holds when dropped, so a failed test leaves nothing running.
    pub(crate) struct KillsGroup(pub u32);

    impl Drop for KillsGroup {
        fn drop(&mut self) {
            let ended = crate::process_group::signal_group(self.0, rustix::process::Signal::KILL);
            assert_ne!(ended, crate::process_group::Signalled::Refused);
        }
    }

    /// `launch` is refused when the profile's `folder` is a link, and what it leads to stays as it
    /// was.
    pub(crate) fn assert_refuses_a_linked_folder(
        folder: &Path,
        launch: impl FnOnce() -> Result<ModelBinding>,
    ) {
        let theirs = tempfile::tempdir().unwrap();
        let file = theirs.path().join("theirs");
        std::fs::write(&file, "theirs").unwrap();
        std::fs::create_dir_all(folder.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(theirs.path(), folder).unwrap();
        let error = format!("{:#}", launch().unwrap_err());
        assert!(error.contains("behind a symbolic link"), "{error}");
        let left = std::fs::read_dir(theirs.path()).unwrap();
        let left: Vec<_> = left.map(|entry| entry.unwrap().path()).collect();
        assert_eq!(left, std::slice::from_ref(&file));
        assert_eq!(std::fs::read(&file).unwrap(), b"theirs");
    }

    pub(crate) fn grace() -> Duration {
        Duration::from_millis(FX.grace_ms)
    }

    pub(crate) fn poll() -> Duration {
        Duration::from_millis(FX.poll_ms)
    }

    /// Starts `command` and collects it once it ends. Returns its pid.
    pub(crate) fn start_child(mut command: tokio::process::Command) -> u32 {
        let mut child = command.spawn().unwrap();
        let pid = child.id().unwrap();
        tokio::spawn(async move {
            child.wait().await.unwrap();
        });
        pid
    }

    /// Starts `adapter`: how that went, the process group the start announced, and what was
    /// logged.
    pub(crate) async fn started(
        adapter: &dyn RuntimeAdapter,
    ) -> (Result<StartedRuntime>, KillsGroup, String) {
        let (log, mut lines) = LogSink::channel();
        let hook = endpoints::HookEndpoint::fixture();
        let result = adapter.start(log, hook.into()).await;
        let logged: Vec<String> = std::iter::from_fn(|| lines.try_recv().ok())
            .map(|line| line.message)
            .collect();
        let group = (logged.iter())
            .find_map(|line| {
                let (_, rest) = line.split_once(&FX.group_announced)?;
                rest.strip_suffix(')')?.parse().ok()
            })
            .expect("the start announced its process group");
        (result, KillsGroup(group), logged.join("\n"))
    }

    #[test]
    fn kind_strings() {
        for k in RuntimeKind::ALL {
            assert_eq!(k.as_str().parse::<RuntimeKind>().unwrap(), k);
            assert_eq!(
                serde_json::to_value(k).unwrap(),
                serde_json::json!(k.as_str())
            );
            assert_eq!(k.other().other(), k);
        }
        let spellings = &FX.kind_spellings;
        assert_eq!(
            spellings.capitalised.parse::<RuntimeKind>().unwrap(),
            RuntimeKind::Hermes
        );
        assert!(spellings.unknown.parse::<RuntimeKind>().is_err());
    }

    /// A reply is imported as the runtime wrote it. The turn's tool calls follow the request,
    /// where a model reads them and does not take them for its own way of answering.
    #[test]
    fn tool_calls_are_imported_after_the_request_and_never_in_the_reply() {
        let f = &FX.tool_history;
        let imported = HistoryTurn::from(f.turn.clone());
        assert_eq!(imported.assistant_text, f.turn.assistant_text);
        assert_eq!(imported.user_text, f.user_text);
        assert!(imported.user_text.starts_with(&f.turn.user_text));

        for tool_activity in [Vec::new(), f.only_a_question.clone()] {
            let turn = TurnBody {
                tool_activity,
                ..f.turn.clone()
            };
            let imported = HistoryTurn::from(turn);
            assert_eq!(imported.user_text, f.turn.user_text);
            assert_eq!(imported.assistant_text, f.turn.assistant_text);
        }
    }
}
