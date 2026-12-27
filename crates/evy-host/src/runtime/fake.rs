//! Fake adapter for tests: spawns `evy-fake-agent` as the ACP child.
//!
//! The names, timings and most scripted replies of the adapter and the agent are test data in
//! `config/fixtures/host/fake.json` ([`FAKE`]); tests read their expectations from it too. What a
//! prompt makes the agent do is on [`FakeKeywords`], and the session files the two share are on
//! [`FakeSessionFiles`].

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use evy_contracts::installs::Source;
use evy_contracts::messages::HoldReason;
use evy_contracts::runtime_names::{Feature, ModelBinding, RuntimeKind};
use evy_contracts::{fill, wire_name};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Notify;

use crate::acp::AcpConnection;
use crate::config::{AcpSettings, ModelSettings, Settings};
use crate::deps::InstallHolds;
use crate::deps::fake::FakeTool;
use crate::deps::progress::ProgressSink;
use crate::deps::provider::Resolved;
use crate::disk::remove_if_present;
use crate::log::LogSink;
use crate::runtime::browser::ServerInstall;
use crate::runtime::endpoints::{HookEndpoint, LaunchEndpoints};
use crate::runtime::features::FoundFeatures;
use crate::runtime::profiles;
use crate::runtime::{HistoryTurn, PutBack, RuntimeAdapter, RuntimeDescription, StartedRuntime};

mod browser;
mod resource;
pub use resource::{
    FAKE, FakeAdapterDefaults, FakeAgentDefaults, FakeAgentEnv, FakeCard, FakeClarification,
    FakeExitCodes, FakeHook, FakeHookCall, FakeKeywords, FakePermission, FakePermissionOption,
    FakeReplies, FakeResource, FakeSessionFiles, FakeSteering, FakeSteps, FakeUnchecked,
    FakeUnknown, FakeUsage,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeImport {
    pub session_id: String,
    pub turns: Vec<HistoryTurn>,
    pub ok: bool,
}

/// A command that runs the `evy-fake-agent` binary `program`. Every test starts it with this.
///
/// EVY closes an agent's input and may kill it at any moment after that. A build that measures coverage
/// writes a profile as it exits, and a kill meanwhile cuts the file short, which fails the whole report.
/// The report leaves the agent's binary out, so its profile goes nowhere.
pub fn agent_command(program: impl AsRef<std::ffi::OsStr>) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(program);
    command.env("LLVM_PROFILE_FILE", "/dev/null");
    command
}

/// One call to the permission route at `hook`, as a runtime's hook makes it: the status and the
/// JSON answer (`Null` when there is none).
pub async fn hook_post(
    hook: &HookEndpoint,
    body: &serde_json::Value,
) -> reqwest::Result<(u16, serde_json::Value)> {
    let response = (reqwest::Client::new().post(hook.url()))
        .header(reqwest::header::AUTHORIZATION, hook.authorization())
        .json(body)
        .send()
        .await?;
    let status = response.status().as_u16();
    let text = response.text().await?;
    Ok((status, serde_json::from_str(&text).unwrap_or_default()))
}

pub fn reply_release_path(state_dir: &std::path::Path, session_id: &str) -> PathBuf {
    state_dir.join(format!(
        "{session_id}.{}",
        FAKE.session_files.reply_release_extension
    ))
}

pub fn turn_hold_path(state_dir: &std::path::Path) -> PathBuf {
    state_dir.join(&FAKE.session_files.turn_hold_file)
}

pub fn prompted_path(state_dir: &std::path::Path) -> PathBuf {
    state_dir.join(&FAKE.session_files.prompted_file)
}

pub fn steered_path(state_dir: &std::path::Path) -> PathBuf {
    state_dir.join(&FAKE.session_files.steered_file)
}

pub fn session_hold_path(state_dir: &std::path::Path) -> PathBuf {
    state_dir.join(&FAKE.session_files.session_hold_file)
}

pub fn check_hold_path(state_dir: &std::path::Path) -> PathBuf {
    state_dir.join(&FAKE.session_files.check_hold_file)
}

pub fn steer_hold_path(state_dir: &std::path::Path) -> PathBuf {
    state_dir.join(&FAKE.session_files.steer_hold_file)
}

/// The request a held turn makes next, and what became of the last one ([`FakeAdapter::put_question`]).
pub fn question_paths(state_dir: &std::path::Path) -> [PathBuf; 2] {
    let files = &FAKE.session_files;
    [&files.question_file, &files.answer_file].map(|file| state_dir.join(file))
}

pub fn opens_path(state_dir: &std::path::Path) -> PathBuf {
    state_dir.join(&FAKE.session_files.opens_file)
}

/// How the fake process ends one `session/new` or `session/load`.
///
/// The first `session/new` of each process is EVY's check of it, so it has knobs of its own:
/// [`FakeAdapter::end_check_as`], [`FakeAdapter::skip_check_attach`] and
/// [`FakeAdapter::hold_check`]. The others leave it alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FakeOpen {
    /// The hook attaches, then the agent fails inside.
    Fail,
    /// The agent fails inside before the hook attaches, as Pi does when the `pi` it starts for
    /// the session exits because its hook did not load.
    Die,
    /// The agent refuses the open before the hook attaches, as for an unknown session.
    Refuse,
    /// The agent itself exits.
    Exit,
}

/// The messages the agent wrote to `path`, one JSON string per line.
fn recorded(path: &std::path::Path) -> Result<Vec<String>> {
    match std::fs::read_to_string(path) {
        Ok(text) => (text.lines())
            .map(|line| serde_json::from_str(line).context("reading a recorded message"))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

type StopHook = Arc<dyn Fn() + Send + Sync>;

/// For the session of EVY's check.
#[derive(Default)]
struct CheckKnobs {
    skip_attach: bool,
    opens: Vec<FakeOpen>,
}

#[derive(Default)]
struct Knobs {
    refuse_settings: bool,
    /// The program its agent is, when it is not the one of [`FAKE`].
    program: Option<Resolved>,
    /// What it runs from, its agent's own program included, when a test has them.
    tools: Vec<Arc<FakeTool>>,
    /// The version an install brings, when it is not that of [`FAKE`].
    release: Option<String>,
    fail_condemn: usize,
    fail_write: usize,
    /// Why it cannot chat with the model I choose.
    unreachable: Option<String>,
    fail_prepare: usize,
    close_prompt: usize,
    fail_start: usize,
    program_changed: usize,
    other_protocol: usize,
    fail_import: usize,
    fail_stop: usize,
    fail_cleanup: usize,
    corrupt_import: usize,
    prepare_gate: Option<Arc<Notify>>,
    /// Where the last `prepare` reports its steps.
    progress: Option<ProgressSink>,
    stop_gate: Option<Arc<Notify>>,
    left_running: Vec<u32>,
    end_turn_after_cancel: bool,
    skip_attach: bool,
    check: CheckKnobs,
    steering: FakeSteering,
    held_reply: Option<String>,
    on_stop: Option<StopHook>,
    imports: Vec<FakeImport>,
    lost_turns: Vec<String>,
    fail_lost_turn: usize,
    browser: browser::BrowserKnobs,
    discarded: Vec<String>,
    closed: Vec<String>,
}

#[expect(
    missing_debug_implementations,
    reason = "its knobs hold test hook closures"
)]
pub struct FakeAdapter {
    kind: RuntimeKind,
    state_dir: PathBuf,
    agent_bin: PathBuf,
    chunk_delay_ms: AtomicU64,
    prepares: AtomicUsize,
    starts: AtomicUsize,
    stops: AtomicUsize,
    cleanups: AtomicUsize,
    condemns: AtomicUsize,
    writes: AtomicUsize,
    /// Whether its next start has Google's servers, and how often they were put in its profile or taken out.
    google: Mutex<(bool, usize)>,
    /// What its profile names. `None`: EVY's packaged model.
    model: Arc<Mutex<Option<ModelBinding>>>,
    prompts: AtomicUsize,
    holds: InstallHolds,
    /// The next `prepare` installs the agent again.
    condemned: AtomicBool,
    knobs: Mutex<Knobs>,
    features: FoundFeatures,
    acp: AcpSettings,
}

/// The step the fake tells while it makes sure that it reaches a model.
pub const REACHING: &str = "reaching the model";

impl FakeAdapter {
    /// `agent_bin` is the `evy-fake-agent` binary; integration tests pass
    /// `env!("CARGO_BIN_EXE_evy-fake-agent")` (that variable only exists in integration tests,
    /// so the library cannot find the binary on its own).
    pub fn new(
        kind: RuntimeKind,
        state_dir: impl Into<PathBuf>,
        agent_bin: impl Into<PathBuf>,
    ) -> Self {
        FakeAdapter {
            kind,
            state_dir: state_dir.into(),
            agent_bin: agent_bin.into(),
            chunk_delay_ms: AtomicU64::new(FAKE.adapter.chunk_delay_ms),
            prepares: AtomicUsize::new(0),
            starts: AtomicUsize::new(0),
            stops: AtomicUsize::new(0),
            cleanups: AtomicUsize::new(0),
            condemns: AtomicUsize::new(0),
            writes: AtomicUsize::new(0),
            google: Mutex::default(),
            model: Arc::default(),
            prompts: AtomicUsize::new(0),
            holds: InstallHolds::default(),
            condemned: AtomicBool::new(false),
            knobs: Mutex::new(Knobs::default()),
            features: FoundFeatures::new(kind),
            acp: Settings::defaults().engine().acp.clone(),
        }
    }

    fn knobs(&self) -> MutexGuard<'_, Knobs> {
        self.knobs.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn agent_name(&self) -> String {
        fill(&FAKE.adapter.agent_name, &[("kind", self.kind.as_str())])
    }

    pub fn session_file(&self, session_id: &str) -> PathBuf {
        self.state_dir
            .join(format!("{session_id}.{}", FAKE.session_files.extension))
    }

    /// Delay between streamed chunks for agents started from now on (default in [`FAKE`]).
    pub fn set_chunk_delay_ms(&self, ms: u64) {
        self.chunk_delay_ms.store(ms, Ordering::SeqCst);
    }

    /// The runtime refuses its settings from now on, as the real ones do a context too small.
    pub fn refuse_settings(&self) {
        self.knobs().refuse_settings = true;
    }

    /// The model its profile names.
    pub fn model(&self) -> ModelBinding {
        let model = self.named().clone();
        model.unwrap_or_else(|| profiles::binding(self.kind, Settings::defaults().model()))
    }

    /// The profile names `model` from the next start on, as after an edit of the owner's.
    pub fn name_model(&self, model: ModelBinding) {
        *self.named() = Some(model);
    }

    fn named(&self) -> MutexGuard<'_, Option<ModelBinding>> {
        (self.model.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// The next change of its profile fails.
    pub fn fail_next_write(&self) {
        self.knobs().fail_write += 1;
    }

    /// It cannot chat with the model I choose from now on, for `why`.
    pub fn reaches_no_model(&self, why: Option<&str>) {
        self.knobs().unreachable = why.map(str::to_owned);
    }

    /// Whether its next start has Google's servers, and how often its profile was changed for them.
    pub fn google(&self) -> (bool, usize) {
        *self.googles()
    }

    fn googles(&self) -> MutexGuard<'_, (bool, usize)> {
        (self.google.lock()).unwrap_or_else(PoisonError::into_inner)
    }

    /// How often the model in its profile was changed.
    pub fn writes(&self) -> usize {
        self.writes.load(Ordering::SeqCst)
    }

    /// The agent on this computer.
    fn agent(&self) -> Resolved {
        let defaults = &FAKE.adapter;
        let found = self.agent_tool().and_then(|tool| tool.program());
        let found = found.or_else(|| self.knobs().program.clone());
        found.unwrap_or_else(|| Resolved {
            tool: self.kind.features_program().to_owned(),
            program: defaults.programs[&self.kind].clone(),
            version: Some(defaults.releases[&self.kind].clone()),
            source: Source::Found,
        })
    }

    /// It runs from `tools`, as they are at each moment.
    pub fn run_tools(&self, tools: &[Arc<FakeTool>]) {
        self.knobs().tools = tools.to_vec();
    }

    /// The tool that is its agent, when a test has it.
    fn agent_tool(&self) -> Option<Arc<FakeTool>> {
        let name = self.kind.features_program();
        let tools = &self.knobs().tools;
        tools.iter().find(|tool| tool.name() == name).cloned()
    }

    /// The agent is `program` from the next `prepare` on.
    pub fn run_from(&self, program: Resolved) {
        self.knobs().program = Some(program);
    }

    /// The agent is of `version` from the next `prepare` on, until it is installed again.
    pub fn run_version(&self, version: &str) {
        let version = Some(version.to_owned());
        let agent = Resolved {
            version,
            ..self.agent()
        };
        self.run_from(agent);
    }

    /// EVY installed the agent, from the next `prepare` on.
    pub fn installed_by_evy(&self) {
        let agent = Resolved {
            source: Source::InstalledByEvy,
            ..self.agent()
        };
        self.run_from(agent);
    }

    /// An install brings `version` from now on.
    pub fn release(&self, version: &str) {
        self.knobs().release = Some(version.to_owned());
    }

    /// The agent is not installed any more.
    pub fn take_away(&self) {
        self.condemned.store(true, Ordering::SeqCst);
    }

    fn reinstall(&self) {
        let release = self.knobs().release.clone();
        let release = release.unwrap_or_else(|| FAKE.adapter.releases[&self.kind].clone());
        if let Some(tool) = self.agent_tool() {
            tool.put(&release, Source::InstalledByEvy);
        } else {
            self.run_version(&release);
            self.installed_by_evy();
        }
        self.condemned.store(false, Ordering::SeqCst);
    }

    /// The next `condemn_install` fails (after counting it).
    pub fn fail_next_condemn(&self) {
        self.knobs().fail_condemn += 1;
    }

    pub fn fail_next_prepare(&self) {
        self.knobs().fail_prepare += 1;
    }

    /// The agent is gone, and I close the password prompt of its next install.
    pub fn close_next_prompt(&self) {
        self.take_away();
        self.knobs().close_prompt += 1;
    }

    /// How often a `prepare` asked for my password.
    pub fn prompts(&self) -> usize {
        self.prompts.load(Ordering::SeqCst)
    }

    pub fn fail_next_starts(&self, n: usize) {
        self.knobs().fail_start += n;
    }

    /// The next start finds another program than the last `prepare` did.
    pub fn change_program(&self) {
        self.knobs().program_changed += 1;
    }

    /// The next `n` agents speak a version of the protocol that EVY does not.
    pub fn speak_other_protocol_on_next_starts(&self, n: usize) {
        self.knobs().other_protocol += n;
    }

    pub fn fail_next_import(&self) {
        self.knobs().fail_import += 1;
    }

    /// The next `stop` fails (after counting it and running the `on_stop` hook).
    pub fn fail_next_stop(&self) {
        self.knobs().fail_stop += 1;
    }

    /// The next `cleanup` fails.
    pub fn fail_next_cleanup(&self) {
        self.knobs().fail_cleanup += 1;
    }

    /// The next import writes an unreadable session file, so the `session/load` after it fails.
    pub fn corrupt_next_import(&self) {
        self.knobs().corrupt_import += 1;
    }

    /// The next `prepare` waits until the returned gate is notified (`notify_one`).
    pub fn hold_next_prepare(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        self.knobs().prepare_gate = Some(gate.clone());
        gate
    }

    /// The `prepare` that waits reports `step`, as an installer that is at it does.
    pub fn say(&self, step: &str) {
        let progress = self.knobs().progress.clone();
        progress.unwrap_or_else(ProgressSink::discard).report(step);
    }

    /// Agents started from now on answer `session/cancel` with a normal `end_turn`.
    pub fn end_turn_after_cancel(&self) {
        self.knobs().end_turn_after_cancel = true;
    }

    /// Agents started from now on open sessions without their hook attaching, as a runtime
    /// whose hook did not load would.
    pub fn skip_attach(&self) {
        self.knobs().skip_attach = true;
    }

    /// Agents started from now on open the session of their check without their hook attaching.
    pub fn skip_check_attach(&self) {
        self.knobs().check.skip_attach = true;
    }

    /// The hook attaches from the check's session again, in agents started from now on.
    pub fn attach_check(&self) {
        self.knobs().check.skip_attach = false;
    }

    /// The checks of the next agents that start end as `opens` says, one each.
    pub fn end_check_as(&self, opens: &[FakeOpen]) {
        self.knobs().check.opens = opens.to_vec();
    }

    /// Keep the session of a check waiting for its id until [`FakeAdapter::release_check`].
    pub fn hold_check(&self) -> Result<()> {
        std::fs::create_dir_all(&self.state_dir)?;
        std::fs::write(check_hold_path(&self.state_dir), [])?;
        Ok(())
    }

    pub fn release_check(&self) -> Result<()> {
        remove_if_present(&check_hold_path(&self.state_dir))
    }

    /// Keep every steering message unanswered until [`FakeAdapter::release_steers`].
    pub fn hold_steers(&self) -> Result<()> {
        std::fs::create_dir_all(&self.state_dir)?;
        std::fs::write(steer_hold_path(&self.state_dir), [])?;
        Ok(())
    }

    /// Whether the agent has a steering message that [`FakeAdapter::hold_steers`] keeps unanswered.
    pub fn holds_a_steer(&self) -> bool {
        std::fs::metadata(steer_hold_path(&self.state_dir)).is_ok_and(|file| file.len() > 0)
    }

    pub fn release_steers(&self) -> Result<()> {
        remove_if_present(&steer_hold_path(&self.state_dir))
    }

    /// What agents started from now on do with a steering message.
    pub fn set_steering(&self, steering: FakeSteering) {
        self.knobs().steering = steering;
    }

    /// The next session opens end as `opens` says, one each, in a running agent too. Opens
    /// after them end normally.
    pub fn script_opens(&self, opens: &[FakeOpen]) -> Result<()> {
        std::fs::create_dir_all(&self.state_dir)?;
        std::fs::write(opens_path(&self.state_dir), serde_json::to_vec(opens)?)?;
        Ok(())
    }

    /// From now on every prompt streams its reply, then stays open until
    /// [`Self::release_turns`] or a cancel. Takes effect at once, also in a running agent.
    pub fn hold_turns(&self) -> Result<()> {
        std::fs::create_dir_all(&self.state_dir)?;
        std::fs::write(turn_hold_path(&self.state_dir), [])?;
        Ok(())
    }

    /// The turn held by [`Self::hold_turns`] asks EVY `method` with `params`, to which it adds its
    /// session.
    pub fn put_question(&self, method: &str, params: &serde_json::Value) -> Result<()> {
        let [question, _] = question_paths(&self.state_dir);
        let request = serde_json::json!({"method": method, "params": params});
        crate::disk::write_atomic(&question, request.to_string().as_bytes())
    }

    /// The result of the last question, once.
    pub fn take_answer(&self) -> Option<serde_json::Value> {
        let [_, answer] = question_paths(&self.state_dir);
        let result = serde_json::from_slice(&std::fs::read(&answer).ok()?).ok()?;
        std::fs::remove_file(answer).ok()?;
        Some(result)
    }

    /// Lets every held prompt end normally, and later prompts run to their end.
    pub fn release_turns(&self) -> Result<()> {
        remove_if_present(&turn_hold_path(&self.state_dir))
    }

    /// Keep every new session waiting for its id until [`FakeAdapter::release_sessions`].
    pub fn hold_sessions(&self) -> Result<()> {
        std::fs::create_dir_all(&self.state_dir)?;
        std::fs::write(session_hold_path(&self.state_dir), [])?;
        Ok(())
    }

    pub fn release_sessions(&self) -> Result<()> {
        remove_if_present(&session_hold_path(&self.state_dir))
    }

    /// Script each prompt's reply and hold the normal end until the test releases it.
    pub fn hold_replies(&self, reply: &str) {
        self.knobs().held_reply = Some(reply.to_owned());
    }

    pub fn release_reply(&self, session_id: &str) -> Result<()> {
        std::fs::write(reply_release_path(&self.state_dir, session_id), [])?;
        Ok(())
    }

    /// The sessions of the prompts the fake processes received, in order.
    pub fn prompted(&self) -> Vec<String> {
        std::fs::read_to_string(prompted_path(&self.state_dir)).map_or_else(
            |_| Vec::new(),
            |text| text.lines().map(str::to_owned).collect(),
        )
    }

    /// The messages running turns took to steer them, in order.
    pub fn steered(&self) -> Result<Vec<String>> {
        recorded(&steered_path(&self.state_dir))
    }

    /// The next `stop` says it left the processes `pids` running.
    pub fn leave_running_on_next_stop(&self, pids: Vec<u32>) {
        self.knobs().left_running = pids;
    }

    /// The next `stop` waits until the returned gate is notified (`notify_one`).
    pub fn hold_next_stop(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        self.knobs().stop_gate = Some(gate.clone());
        gate
    }

    /// Runs inside every `stop` call (e.g. to look at the store at that moment).
    pub fn on_stop(&self, f: impl Fn() + Send + Sync + 'static) {
        self.knobs().on_stop = Some(Arc::new(f));
    }

    pub fn prepares(&self) -> usize {
        self.prepares.load(Ordering::SeqCst)
    }

    /// Calls to `start` (including failed ones).
    pub fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }

    pub fn stops(&self) -> usize {
        self.stops.load(Ordering::SeqCst)
    }

    pub fn cleanups(&self) -> usize {
        self.cleanups.load(Ordering::SeqCst)
    }

    /// Calls to `condemn_install`: how often the engine asked for a rebuild.
    pub fn condemns(&self) -> usize {
        self.condemns.load(Ordering::SeqCst)
    }

    pub fn imports(&self) -> Vec<FakeImport> {
        self.knobs().imports.clone()
    }

    /// The next lost turn cannot be given up.
    pub fn fail_next_lost_turn(&self) {
        self.knobs().fail_lost_turn += 1;
    }

    /// The sessions whose lost turn the engine gave up.
    pub fn lost_turns(&self) -> Vec<String> {
        self.knobs().lost_turns.clone()
    }

    /// The sessions the engine discarded, those of its checks included.
    pub fn discarded(&self) -> Vec<String> {
        self.knobs().discarded.clone()
    }

    /// The discarded sessions the agent closed.
    pub fn closed(&self) -> Vec<String> {
        self.knobs().closed.clone()
    }

    /// Pid of the most recently started agent (from `<state-dir>/agent.pid`).
    pub fn agent_pid(&self) -> Option<u32> {
        std::fs::read_to_string(self.state_dir.join(&FAKE.session_files.pid_file))
            .ok()?
            .trim()
            .parse()
            .ok()
    }
}

fn take(n: &mut usize) -> bool {
    if *n > 0 {
        *n -= 1;
        true
    } else {
        false
    }
}

#[async_trait]
impl RuntimeAdapter for FakeAdapter {
    fn kind(&self) -> RuntimeKind {
        self.kind
    }

    fn file_home(&self) -> Option<PathBuf> {
        None
    }

    fn stream(&self) -> &'static evy_contracts::runtime_names::StreamFacts {
        &FAKE.streams[&self.kind]
    }

    fn check_settings(&self) -> Result<()> {
        ensure!(!self.knobs().refuse_settings, "scripted settings refusal");
        Ok(())
    }

    fn describe(&self) -> RuntimeDescription {
        let agent = self.agent();
        RuntimeDescription {
            kind: self.kind,
            install: agent.program.display().to_string(),
            command: String::new(),
            session_cwd: self.state_dir.display().to_string(),
            versions: (agent.version.into_iter())
                .map(|version| (agent.tool.clone(), version))
                .collect(),
            features: self.features.get(),
        }
    }

    async fn prepare(&self, progress: &ProgressSink) -> Result<()> {
        progress.report(format!("preparing {}…", self.agent_name()));
        let (fail, gate) = {
            let mut k = self.knobs();
            k.progress = Some(progress.clone());
            (take(&mut k.fail_prepare), k.prepare_gate.take())
        };
        // It is counted once it took its gate: a test then sets the gate of the next.
        self.prepares.fetch_add(1, Ordering::SeqCst);
        if let Some(gate) = gate {
            gate.notified().await;
        }
        if fail {
            bail!("scripted prepare failure");
        }
        let missing = self
            .agent_tool()
            .is_some_and(|tool| tool.program().is_none());
        if missing || self.condemned.load(Ordering::SeqCst) {
            let program = self.kind.features_program();
            if self.holds.reason(program).is_some() {
                bail!("the install of {program} is held");
            }
            if take(&mut self.knobs().close_prompt) {
                self.prompts.fetch_add(1, Ordering::SeqCst);
                self.holds.hold(program, HoldReason::ClosedPrompt);
                bail!("I closed the password prompt");
            }
            self.reinstall();
        }
        self.features.read(&self.agent())?;
        self.install_browser_server(progress).await;
        std::fs::create_dir_all(&self.state_dir)
            .with_context(|| format!("creating {}", self.state_dir.display()))?;
        Ok(())
    }

    fn use_model(&self, _model: &ModelSettings) {}

    fn named_model(&self) -> Result<Option<ModelBinding>> {
        Ok(Some(self.model()))
    }

    fn write_model(&self, model: &ModelSettings) -> Result<PutBack> {
        ensure!(
            !take(&mut self.knobs().fail_write),
            "scripted profile write failure"
        );
        self.writes.fetch_add(1, Ordering::SeqCst);
        let was = self.named().replace(profiles::binding(self.kind, model));
        let named = self.model.clone();
        Ok(Box::new(move || {
            *(named.lock()).unwrap_or_else(PoisonError::into_inner) = was;
            Ok(())
        }))
    }

    fn use_google(&self, connected: bool) {
        self.googles().0 = connected;
    }

    fn write_google(&self, connected: bool) -> Result<()> {
        self.use_google(connected);
        ensure!(
            !take(&mut self.knobs().fail_write),
            "scripted profile write failure"
        );
        self.googles().1 += 1;
        Ok(())
    }

    async fn ensure_reach(&self, _model: &ModelSettings, progress: &ProgressSink) -> Result<()> {
        progress.report(REACHING);
        let unreachable = self.knobs().unreachable.clone();
        unreachable.map_or(Ok(()), |why| Err(anyhow::anyhow!(why)))
    }

    fn install_holds(&self) -> InstallHolds {
        self.holds.clone()
    }

    fn browser_install(&self) -> Option<ServerInstall> {
        self.browser_server_install()
    }

    fn programs(&self) -> Vec<Resolved> {
        if self.condemned.load(Ordering::SeqCst) {
            return Vec::new();
        }
        let tools = self.knobs().tools.clone();
        let its = tools.iter().filter_map(|tool| tool.program());
        let others = its.filter(|program| program.tool != self.kind.features_program());
        others.chain([self.agent()]).collect()
    }

    async fn condemn_install(&self) -> Result<()> {
        self.condemns.fetch_add(1, Ordering::SeqCst);
        ensure!(
            !take(&mut self.knobs().fail_condemn),
            "scripted condemn failure"
        );
        self.condemned.store(true, Ordering::SeqCst);
        Ok(())
    }

    async fn start(&self, log: LogSink, endpoints: LaunchEndpoints) -> Result<StartedRuntime> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        ensure!(
            !take(&mut self.knobs().fail_start),
            "scripted start failure"
        );
        let changed = take(&mut self.knobs().program_changed);
        ensure!(!changed, super::ProgramsChanged);
        let features = self.features.read(&self.agent())?;
        super::native_tools::command_marks_in(&self.state_dir).create()?;
        let mut cmd = agent_command(&self.agent_bin);
        cmd.arg("--state-dir")
            .arg(&self.state_dir)
            .arg("--name")
            .arg(self.agent_name())
            .arg("--chunk-delay-ms")
            .arg(self.chunk_delay_ms.load(Ordering::SeqCst).to_string())
            .arg("--runtime")
            .arg(self.kind.as_str());
        cmd.envs(endpoints.hook.env());
        {
            let mut knobs = self.knobs();
            cmd.arg("--steering").arg(wire_name(&knobs.steering));
            for feature in Feature::ALL {
                if !features.has(feature) {
                    cmd.arg("--without").arg(feature.as_str());
                }
            }
            if take(&mut knobs.other_protocol) {
                cmd.arg("--other-protocol");
            }
            if knobs.end_turn_after_cancel {
                cmd.arg("--end-turn-after-cancel");
            }
            if knobs.skip_attach {
                cmd.arg("--no-attach");
            }
            if knobs.check.skip_attach {
                cmd.arg("--no-check-attach");
            }
            if !knobs.check.opens.is_empty() {
                let open = knobs.check.opens.remove(0);
                cmd.arg("--check-open").arg(wire_name(&open));
            }
            if let Some(reply) = &knobs.held_reply {
                cmd.arg("--held-reply").arg(reply);
            }
        }
        let (conn, info) = AcpConnection::spawn(cmd, log, &self.acp, features).await?;
        Ok(StartedRuntime {
            conn,
            info,
            model: self.model(),
            browser: self.browser_tools(),
        })
    }

    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        let (fail, corrupt) = {
            let mut k = self.knobs();
            let fail = take(&mut k.fail_import);
            k.imports.push(FakeImport {
                session_id: session_id.to_owned(),
                turns: turns.to_vec(),
                ok: !fail,
            });
            (fail, take(&mut k.corrupt_import))
        };
        if fail {
            bail!("scripted import failure");
        }
        let files = &FAKE.session_files;
        let body = if corrupt {
            files.corrupt.as_bytes().to_vec()
        } else {
            let messages: Vec<_> = turns
                .iter()
                .flat_map(|t| {
                    [
                        json!({"role": files.user_role, "text": t.user_text}),
                        json!({"role": files.assistant_role, "text": t.assistant_text}),
                    ]
                })
                .collect();
            serde_json::to_vec(&json!({ "messages": messages }))?
        };
        std::fs::create_dir_all(&self.state_dir)?;
        let path = self.session_file(session_id);
        let tmp = path.with_extension(&files.import_extension);
        std::fs::write(&tmp, body).with_context(|| format!("writing {}", tmp.display()))?;
        std::fs::rename(&tmp, &path).with_context(|| format!("renaming to {}", path.display()))?;
        Ok(())
    }

    async fn give_up_lost_turn(&self, session_id: &str) -> Result<()> {
        let mut knobs = self.knobs();
        knobs.lost_turns.push(session_id.to_owned());
        ensure!(!take(&mut knobs.fail_lost_turn), "scripted lost turn");
        Ok(())
    }

    async fn discard_session(&self, conn: &AcpConnection, session_id: &str) {
        self.knobs().discarded.push(session_id.to_owned());
        if self.features.get().has(Feature::SessionClose) {
            // The agent may have exited; the session file below is what must go.
            if conn.close_session(session_id).await.is_ok() {
                self.knobs().closed.push(session_id.to_owned());
            }
        }
        remove_if_present(&self.session_file(session_id)).expect("the session file can be removed");
    }

    async fn stop(&self) -> Result<crate::runtime::process::LeftRunning> {
        self.stops.fetch_add(1, Ordering::SeqCst);
        let (hook, fail, gate, left) = {
            let mut k = self.knobs();
            (
                k.on_stop.clone(),
                take(&mut k.fail_stop),
                k.stop_gate.take(),
                std::mem::take(&mut k.left_running),
            )
        };
        if let Some(gate) = gate {
            gate.notified().await;
        }
        if let Some(hook) = hook {
            hook();
        }
        if fail {
            bail!("scripted stop failure");
        }
        Ok(crate::runtime::process::LeftRunning(left))
    }

    async fn cleanup(&self, _log: LogSink) -> Result<crate::runtime::process::LeftRunning> {
        self.cleanups.fetch_add(1, Ordering::SeqCst);
        if take(&mut self.knobs().fail_cleanup) {
            bail!("scripted cleanup failure");
        }
        Ok(crate::runtime::process::LeftRunning::default())
    }
}
