//! The test data the fake adapter and its agent share: `config/fixtures/host/fake.json`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::LazyLock;

use evy_contracts::fill;
use evy_contracts::runtime_names::RuntimeKind;
use serde::{Deserialize, Serialize};

const FAKE_JSON: &str = include_str!("../../../../../config/fixtures/host/fake.json");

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
/// exists. The adapter's `import_history` therefore writes the file (temp + rename) and nothing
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
    pub check_hold_file: String,
    pub steer_hold_file: String,
    pub question_file: String,
    pub answer_file: String,
    /// How the next session opens end ([`FakeOpen`](super::FakeOpen)), first first.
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
