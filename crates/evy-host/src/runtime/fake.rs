//! Fake adapter for tests: spawns `evy-fake-agent` as the ACP child.
//!
//! The names, timings and most scripted replies of the adapter and the agent are test data in
//! `config/fixtures/host/fake.json` ([`FAKE`]); tests read their expectations from it too. What a
//! prompt makes the agent do is on [`FakeKeywords`], and the session files the two share are on
//! [`FakeSessionFiles`].

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard};

use anyhow::{Context, Result, bail, ensure};
use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::installs::Source;
use evy_contracts::runtime_names::{Feature, RuntimeKind};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Notify;

use crate::acp::AcpConnection;
use crate::config::{AcpSettings, Settings};
use crate::deps::progress::ProgressSink;
use crate::deps::provider::Resolved;
use crate::disk::remove_if_present;
use crate::log::LogSink;
use crate::runtime::endpoints::HookEndpoint;
use crate::runtime::features::FoundFeatures;
use crate::runtime::{HistoryTurn, RuntimeAdapter, RuntimeDescription, StartedRuntime};

const FAKE_JSON: &str = include_str!("../../../../config/fixtures/host/fake.json");

pub static FAKE: LazyLock<FakeResource> =
    LazyLock::new(|| evy_contracts::embedded("config/fixtures/host/fake.json", FAKE_JSON));

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeResource {
    pub session_files: FakeSessionFiles,
    pub adapter: FakeAdapterDefaults,
    pub agent: FakeAgentDefaults,
    /// First word of a prompt that selects a scripted behaviour.
    pub keywords: FakeKeywords,
    pub replies: FakeReplies,
    pub unknown: FakeUnknown,
    pub permission: FakePermission,
    pub hook: FakeHook,
    /// What the stand-in agent's stream and session open show, as each runtime it stands in for.
    pub streams: BTreeMap<RuntimeKind, evy_contracts::runtime_names::StreamFacts>,
}

/// What the agent's stand-in hook checks and runs.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeHook {
    /// The call `checked_call` checks, by runtime.
    pub calls: BTreeMap<RuntimeKind, FakeHookCall>,
    /// The command `checked_question_other` checks, by runtime.
    pub commands: BTreeMap<RuntimeKind, FakeHookCall>,
    pub unchecked: FakeUnchecked,
    pub steps: FakeSteps,
}

/// The words of a `hook_steps` prompt, run in order. The call is the runtime's of `calls`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeSteps {
    /// Check the call; an allow's operation waits for `report`.
    pub check: String,
    /// Check a call with an empty id.
    pub check_empty: String,
    /// Show the call starting.
    pub start: String,
    /// Show a call with an empty id starting.
    pub start_empty: String,
    /// Show the call failed.
    pub fail: String,
    /// Report the oldest allowed operation not reported yet as completed.
    pub report: String,
    /// Show a thought (the prompt reached the agent), then wait until it is cancelled.
    pub wait_cancel: String,
    /// Check the command of `commands` under a fresh id (its id with a count appended).
    pub check_command: String,
    /// Ask Hermes' question about the last checked command, showing that command.
    pub ask_command: String,
    /// Show the last checked command completed.
    pub end_command: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeHookCall {
    pub tool_call_id: String,
    pub tool: String,
    pub arguments: serde_json::Value,
}

/// A tool call the agent shows without checking it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeUnchecked {
    pub tool_call_id: String,
    pub title: String,
}

/// Where a session lives: `<state-dir>/<session_id>.json`, in this format:
///
/// ```json
/// {"messages": [{"role": "user", "text": "my code is ZX-4471"},
///               {"role": "assistant", "text": "Noted."}]}
/// ```
///
/// `role` is `"user"` or `"assistant"`; messages alternate in canonical order. The agent saves its
/// own sessions this way, so `session/load` works across restarts, and it loads any id whose file
/// exists. [`RuntimeAdapter::import_history`] therefore writes the file (temp + rename) and nothing
/// else.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeSessionFiles {
    pub extension: String,
    pub import_extension: String,
    pub temp_extension: String,
    pub pid_file: String,
    pub reply_release_extension: String,
    pub turn_hold_file: String,
    pub session_hold_file: String,
    /// How the next session opens end ([`FakeOpen`]), first first.
    pub opens_file: String,
    /// Each session the fake process received a prompt in, one line per prompt.
    pub prompted_file: String,
    /// Each message a running turn took to steer it, one JSON string per line.
    pub steered_file: String,
    pub corrupt: String,
    pub user_role: String,
    pub assistant_role: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeAdapterDefaults {
    /// `agentInfo.name` template; `{kind}` is the runtime kind.
    pub agent_name: String,
    pub chunk_delay_ms: u64,
    /// The agent of each runtime, which EVY installed. Nothing is there.
    pub programs: BTreeMap<RuntimeKind, PathBuf>,
    /// The version of each runtime's agent that an install brings.
    pub releases: BTreeMap<RuntimeKind, String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeAgentDefaults {
    pub name: String,
    pub chunk_delay_ms: u64,
    /// Lower bound of the `slow` tick interval, so a zero chunk delay still yields.
    pub minimum_slow_delay_ms: u64,
    pub idle_after_eof_ms: u64,
    pub env: FakeAgentEnv,
    pub exit_codes: FakeExitCodes,
    /// New session id template; `{uuid}` is a fresh v7 UUID.
    pub session_id: String,
    pub first_request: u64,
    pub context_tokens: u64,
    pub usage: FakeUsage,
}

/// Environment variables mirroring the agent's flags.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeAgentEnv {
    pub state_dir: String,
    pub name: String,
    pub chunk_delay_ms: String,
    pub ignore_eof: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeExitCodes {
    pub state_dir: i32,
    pub crash: i32,
}

/// What the agent answers a `_session/steering` request while a turn runs. With none running it
/// answers `promptRequired`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FakeSteering {
    /// `injected`: the running turn takes the message.
    #[default]
    Takes,
    /// `failed`.
    Refuses,
    /// `promptRequired`, as if the turn had just ended.
    Declines,
    /// Something the client does not know.
    Unrecognised,
}

/// Synthetic token accounting: `len / chars_per_token + per_message` per message.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeUsage {
    pub chars_per_token: usize,
    pub per_message: usize,
    /// `totalTokens` is the input tokens plus this.
    pub total_extra: u64,
}

/// The first word of a prompt selects what the agent does; any other prompt is echoed (`echo:
/// <prompt>`). The names below are the fields', whose spelling is in the fixture.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeKeywords {
    /// Streams `tick N ` chunks until cancelled.
    pub slow: String,
    /// Streams `about to crash`, then exits with code 3 without answering.
    pub crash: String,
    /// Answers the prompt with a JSON-RPC error ("scripted failure").
    pub fail: String,
    /// Writes a line that is not JSON to stdout, then echoes.
    pub noise: String,
    /// Sends `session/request_permission` with a numeric id for a command, waits, closes the card
    /// (a `completed` `tool_call_update` for the request's own tool call) and replies with the
    /// outcome and how many responses arrived for that id ([`FakeReplies::permission`]).
    pub permission: String,
    /// `permission` with a string id.
    pub permission_string_id: String,
    /// Two requests at once (two ids, two tool calls); waits for both and replies both reports.
    pub permission_two: String,
    /// One request, then finishes the prompt without waiting for the answer.
    pub permission_withdraw: String,
    /// A request whose first option has an empty id.
    pub permission_empty_option: String,
    /// A request whose options share one id.
    pub permission_duplicate_option: String,
    /// A question whose options are all answers (none refuses); waits, then closes the card.
    pub permission_clarify: String,
    /// One request, a `tool_call_update` for its own tool call (the card), a `tool_call` start with
    /// that same id and its progress, and a `tool_call` for another tool that runs meanwhile;
    /// waits, then completes both.
    pub permission_card: String,
    /// Checks the runtime's call of `hook.calls`; an allowed call starts, completes and is
    /// reported. Replies `checked: <decision>`.
    pub checked_call: String,
    /// A tool call that starts and completes with no check, then echoes.
    pub unchecked_call: String,
    /// A tool call with an empty id that starts and never ends, with no check, then echoes.
    pub unchecked_open: String,
    /// Checks the runtime's command of `hook.commands`; once allowed, asks its own permission
    /// question showing `permission.command` instead, then reports the call. Replies as
    /// `permission` does.
    pub checked_question_other: String,
    /// Runs the [`FakeSteps`] named by the other words, for the runtime's call, in order. Replies
    /// with the answers to the questions it asked, or echoes when it asked none.
    pub hook_steps: String,
    /// Replies `Your <key> is <value>.` from the latest user message containing `<key> is <value>`,
    /// or the latest reply when no user message does, else `I don't know your <key>.`
    pub recall: String,
    /// Echoes, with a `sessionUpdate` of an unknown kind in the middle ([`FakeUnknown`]).
    pub unknown_update: String,
    /// Echoes, then sends one more `agent_message_chunk` ("late") after the response.
    pub trailing: String,
}

/// Scripted reply texts; `{name}` placeholders are filled by the agent.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeReplies {
    pub echo: String,
    pub tick: String,
    pub crash: String,
    pub failure: String,
    pub noise: String,
    pub thought: String,
    /// The reply after a permission request: `{outcome}` and how many `{responses}` it got.
    pub permission: String,
    /// The `{outcome}` of a request answered with an `{option}`.
    pub permission_selected: String,
    pub permission_unanswered: String,
    /// Between the reports of two requests.
    pub permission_separator: String,
    pub permission_withdrawn: String,
    /// The stderr line for every answered request, which also reaches a cancelled prompt's test.
    pub permission_report: String,
    /// The `checked_call` reply ([`FakeReplies::checked`]).
    pub checked: String,
    /// The result a reported call carries when the allow asked for it.
    pub hook_result: String,
    pub late: String,
    pub recall_found: String,
    pub recall_missing: String,
    pub recall_empty: String,
    /// What precedes a remembered value in a history message.
    pub recall_needle: String,
    pub recall_trim: String,
}

impl FakeReplies {
    /// `decision` is the check's answer.
    pub fn checked(&self, decision: &str) -> String {
        fill(&self.checked, &[("decision", decision)])
    }

    pub fn echo(&self, prompt: &str) -> String {
        fill(&self.echo, &[("prompt", prompt)])
    }

    /// `outcome` is the wire outcome (`cancelled`) or [`FakeReplies::permission_selected`].
    pub fn permission(&self, outcome: &str, responses: u64) -> String {
        fill(
            &self.permission,
            &[("outcome", outcome), ("responses", &responses.to_string())],
        )
    }

    pub fn permission_selected(&self, option: &str) -> String {
        fill(&self.permission_selected, &[("option", option)])
    }

    /// The stderr line for the request with the JSON-RPC `id` (as JSON text).
    pub fn permission_report(&self, id: &str, outcome: &str, responses: u64) -> String {
        fill(
            &self.permission_report,
            &[
                ("id", id),
                ("outcome", outcome),
                ("responses", &responses.to_string()),
            ],
        )
    }

    pub fn recall_found(&self, key: &str, value: &str) -> String {
        fill(&self.recall_found, &[("key", key), ("value", value)])
    }

    pub fn recall_missing(&self, key: &str) -> String {
        fill(&self.recall_missing, &[("key", key)])
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeUnknown {
    pub update: String,
    pub update_detail: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakePermission {
    /// String request id template; `{n}` is the request counter.
    pub string_id: String,
    /// Added to the request counter for a numeric request id.
    pub numeric_offset: u64,
    pub tool_call: String,
    pub second_tool_call: String,
    pub title: String,
    /// The raw input's `command`, which the client shows as the preview.
    pub command: String,
    /// What a question about a command says it does, as Hermes words it: before the command in
    /// the title (`<description>: <command>`) and the text (`<description>\n$ <command>`), and
    /// in the raw input under `description_field`.
    pub description: String,
    pub description_field: String,
    /// How long the agent keeps counting responses after the first one.
    pub count_window_ms: u64,
    pub allow: FakePermissionOption,
    pub reject: FakePermissionOption,
    pub clarify: FakeClarification,
    pub card: FakeCard,
}

/// A question that is not an approval: every choice is an answer, none refuses.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeClarification {
    pub tool_call: String,
    pub title: String,
    pub choices: Vec<FakePermissionOption>,
}

/// The real tool call that runs next to a permission request's card.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakeCard {
    pub tool_call: String,
    pub title: String,
    /// Its status while the permission request waits, then once it is answered.
    pub started: String,
    pub finished: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FakePermissionOption {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FakeImport {
    pub session_id: String,
    pub turns: Vec<HistoryTurn>,
    pub ok: bool,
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

pub fn opens_path(state_dir: &std::path::Path) -> PathBuf {
    state_dir.join(&FAKE.session_files.opens_file)
}

/// How the fake process ends one `session/new` or `session/load`.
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

#[derive(Default)]
struct Knobs {
    refuse_settings: bool,
    /// The program its agent is, when it is not the one of [`FAKE`].
    program: Option<Resolved>,
    /// The version an install brings, when it is not that of [`FAKE`].
    release: Option<String>,
    fail_condemn: usize,
    fail_prepare: usize,
    fail_start: usize,
    program_changed: usize,
    other_protocol: usize,
    fail_import: usize,
    fail_stop: usize,
    corrupt_import: usize,
    prepare_gate: Option<Arc<Notify>>,
    stop_gate: Option<Arc<Notify>>,
    left_running: Vec<u32>,
    end_turn_after_cancel: bool,
    skip_attach: bool,
    steering: FakeSteering,
    held_reply: Option<String>,
    on_stop: Option<StopHook>,
    imports: Vec<FakeImport>,
    discarded: Vec<String>,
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
    /// The next `prepare` installs the agent again.
    condemned: AtomicBool,
    knobs: Mutex<Knobs>,
    features: FoundFeatures,
    acp: AcpSettings,
    context_window: u64,
}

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
            condemned: AtomicBool::new(false),
            knobs: Mutex::new(Knobs::default()),
            features: FoundFeatures::new(kind),
            acp: Settings::defaults().engine().acp.clone(),
            context_window: Settings::defaults().model().ollama_context(),
        }
    }

    fn knobs(&self) -> MutexGuard<'_, Knobs> {
        self.knobs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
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

    /// The agent on this computer.
    fn agent(&self) -> Resolved {
        let defaults = &FAKE.adapter;
        let found = self.knobs().program.clone();
        found.unwrap_or_else(|| Resolved {
            tool: self.kind.features_program().to_owned(),
            program: defaults.programs[&self.kind].clone(),
            version: Some(defaults.releases[&self.kind].clone()),
            source: Source::InstalledByEvy,
        })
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

    /// An install brings `version` from now on.
    pub fn release(&self, version: &str) {
        self.knobs().release = Some(version.to_owned());
    }

    fn reinstall(&self) {
        let release = self.knobs().release.clone();
        self.run_version(&release.unwrap_or_else(|| FAKE.adapter.releases[&self.kind].clone()));
        self.condemned.store(false, Ordering::SeqCst);
    }

    /// The next `condemn_install` fails (after counting it).
    pub fn fail_next_condemn(&self) {
        self.knobs().fail_condemn += 1;
    }

    pub fn fail_next_prepare(&self) {
        self.knobs().fail_prepare += 1;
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

    /// Agents started from now on answer `session/cancel` with a normal `end_turn`.
    pub fn end_turn_after_cancel(&self) {
        self.knobs().end_turn_after_cancel = true;
    }

    /// Agents started from now on open sessions without their hook attaching, as a runtime
    /// whose hook did not load would.
    pub fn skip_attach(&self) {
        self.knobs().skip_attach = true;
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

    pub fn discarded(&self) -> Vec<String> {
        self.knobs().discarded.clone()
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

    fn context_window(&self) -> u64 {
        self.context_window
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
        self.prepares.fetch_add(1, Ordering::SeqCst);
        progress.report(format!("preparing {}…", self.agent_name()));
        let (fail, gate) = {
            let mut k = self.knobs();
            (take(&mut k.fail_prepare), k.prepare_gate.take())
        };
        if let Some(gate) = gate {
            gate.notified().await;
        }
        if fail {
            bail!("scripted prepare failure");
        }
        if self.condemned.load(Ordering::SeqCst) {
            self.reinstall();
        }
        self.features.read(&self.agent())?;
        std::fs::create_dir_all(&self.state_dir)
            .with_context(|| format!("creating {}", self.state_dir.display()))?;
        Ok(())
    }

    fn programs(&self) -> Vec<Resolved> {
        if self.condemned.load(Ordering::SeqCst) {
            return Vec::new();
        }
        vec![self.agent()]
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

    async fn start(&self, log: LogSink, hook: HookEndpoint) -> Result<StartedRuntime> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        ensure!(
            !take(&mut self.knobs().fail_start),
            "scripted start failure"
        );
        let changed = take(&mut self.knobs().program_changed);
        ensure!(!changed, super::ProgramsChanged);
        let features = self.features.read(&self.agent())?;
        super::native_tools::command_marks_in(&self.state_dir).create()?;
        let mut cmd = tokio::process::Command::new(&self.agent_bin);
        cmd.arg("--state-dir")
            .arg(&self.state_dir)
            .arg("--name")
            .arg(self.agent_name())
            .arg("--chunk-delay-ms")
            .arg(self.chunk_delay_ms.load(Ordering::SeqCst).to_string())
            .arg("--runtime")
            .arg(self.kind.as_str());
        cmd.envs(hook.env());
        {
            let mut knobs = self.knobs();
            cmd.arg("--steering")
                .arg(evy_contracts::wire_name(&knobs.steering));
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
            if let Some(reply) = &knobs.held_reply {
                cmd.arg("--held-reply").arg(reply);
            }
        }
        let (conn, info) = AcpConnection::spawn(cmd, log, &self.acp, features).await?;
        Ok(StartedRuntime {
            conn,
            info,
            first_step: super::browser::FirstStep::preferred(),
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

    async fn discard_session(&self, conn: &AcpConnection, session_id: &str) {
        self.knobs().discarded.push(session_id.to_owned());
        if self.features.get().has(Feature::SessionClose) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the agent may have exited; the session file below is what must go"
            )]
            let _ = conn.close_session(session_id).await;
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

    async fn cleanup(&self, _log: LogSink) -> Result<()> {
        self.cleanups.fetch_add(1, Ordering::SeqCst);
        Ok(())
    }
}
