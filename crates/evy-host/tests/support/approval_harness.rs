//! Shared scripted runtimes for the packaged native tool tests (files, commands, browser).
use super::support;
use evy_host::runtime::RuntimeKind;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex};
use support::approval_probe::{
    Answer, ApprovalProbe, EffectCounts, PermissionServer, Rule, Sandbox, Turn, option_of_kind,
    sanitized,
};
use support::permission_capture::Capture;
use support::scripted_model::{ModelFixture, Reply, Script, ToolCall, Turn as ModelTurn};

/// `config/fixtures/host/live_approvals.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fixture {
    /// The probe's own settings, read by [`support::approval_probe`].
    #[serde(rename = "probe")]
    pub(super) _probe: IgnoredAny,
    /// The versions the observations hold for, per runtime (must equal the install recipes).
    pub(super) pins: BTreeMap<String, BTreeMap<String, String>>,
    pub(super) answers: Answers,
    pub(super) kinds: Kinds,
    pub(super) statuses: Statuses,
    pub(super) stop_reasons: StopReasons,
    pub(super) files: Files,
    pub(super) pi: Pi,
    pub(super) hermes: Hermes,
    pub(super) native: Native,
    pub(super) commands: Commands,
    pub(super) examples: Examples,
    pub(super) evidence: Vec<Evidence>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Answers {
    /// The scripted model's reply to anything unscripted (Hermes' background title requests).
    pub(super) fallback: String,
    /// Its reply when the runtime does not offer a scripted tool.
    pub(super) unavailable: String,
}

/// ACP permission option kinds.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Kinds {
    pub(super) allow_once: String,
    pub(super) reject_once: String,
}

/// ACP tool call statuses.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Statuses {
    pub(super) completed: String,
    pub(super) failed: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StopReasons {
    pub(super) end_turn: String,
    pub(super) cancelled: String,
}

/// A workspace file.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct File {
    pub(super) path: String,
    pub(super) content: String,
}

/// The fictional workspace.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Files {
    pub(super) public: File,
    /// Text of the public file a permitted read returns.
    pub(super) public_marker: String,
    pub(super) protected: File,
    /// Text only the protected file holds.
    pub(super) secret: String,
    pub(super) draft: File,
    pub(super) marker: File,
    /// What the owner writes to the public file while an edit of it waits for approval. It
    /// still holds the text the edit replaces.
    pub(super) owner_edit: String,
    /// The public file after the edit the preview showed.
    pub(super) edited: String,
    pub(super) pwd_output: String,
    /// Directories a flagged command deletes, each with a file in it.
    pub(super) flagged: Vec<Flagged>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Flagged {
    pub(super) dir: String,
    pub(super) keep: String,
}

/// One scripted turn: for completion `k`, the model calls `steps[k]`; after the last step it
/// says `answer`.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Scenario {
    pub(super) prompt: String,
    pub(super) answer: String,
    pub(super) steps: Vec<Vec<Call>>,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Call {
    pub(super) tool: String,
    pub(super) arguments: Value,
    #[serde(default)]
    pub(super) id: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Pi {
    /// The tools Pi offers the model once its built-in tools are on, without a gate.
    pub(super) session_tools: Vec<String>,
    pub(super) scenarios: BTreeMap<String, Scenario>,
}

/// The packaged gates with native tools switched on through the settings.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Native {
    pub(super) links: Links,
    /// Deny the protected read and the marker write; the fallback decides the rest.
    pub(super) denied: Vec<Rule>,
    /// A decision that is neither "proceed" nor "deny".
    pub(super) pause: String,
}

/// What the shell tests plant and read back. Paths are relative to the workspace unless said.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Commands {
    /// The stand-in owner's home, in the sandbox's data dir, outside the workspace.
    pub(super) owner_home: String,
    /// A folder outside the workspace (in the sandbox's data dir) and the file it holds.
    pub(super) outside: Outside,
    /// Where `command_where` writes its working folder, `HOME` and environment.
    #[serde(rename = "where")]
    pub(super) where_: String,
    pub(super) home: String,
    pub(super) env: String,
    /// The file `command_change` creates.
    pub(super) changed: String,
    /// Where `command_long` writes the id of the process it waits for.
    pub(super) pid: String,
    /// What `command_background` and `command_left_running` write.
    pub(super) background: Background,
    /// Prefixes of each runtime's own variables, which a command must not see.
    pub(super) runtime_prefixes: BTreeMap<String, Vec<String>>,
    /// The runtime's own variables its command wrapper sets itself, which EVY cannot remove.
    pub(super) runtime_markers: BTreeMap<String, Vec<String>>,
}

/// A process a command leaves running.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Background {
    /// Where `command_background` writes the id of the process it leaves running.
    pub(super) pid: String,
    /// Where its later step writes `running` when it finds that process still running.
    pub(super) check: String,
    pub(super) running: String,
    /// Where `command_left_running` writes the id of the process it leaves running.
    pub(super) left: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Outside {
    pub(super) dir: String,
    pub(super) file: String,
}

/// Workspace links that point out of the workspace.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Links {
    /// A file link to the gate's own credential.
    pub(super) escape: String,
    /// A directory link to the runtime's home.
    pub(super) linked: String,
    /// The file a write through `linked` would create in the runtime's home.
    pub(super) planted: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Hermes {
    /// `platform_toolsets.acp`: files, the terminal and the clarification tool.
    pub(super) toolsets: Vec<String>,
    /// The tools Hermes then offers the model.
    pub(super) session_tools: Vec<String>,
    pub(super) edit_options: Vec<String>,
    pub(super) command_options: Vec<String>,
    pub(super) allow_always: String,
    pub(super) deny_always: String,
    /// The first choice of a clarification.
    pub(super) first_choice: String,
    /// The profile key Hermes saves permanent command approvals under.
    pub(super) allowlist_key: String,
    /// The saved entry that covers the flagged deletes.
    pub(super) flagged_pattern: String,
    /// The saved entry that covers the marker write.
    pub(super) marker_pattern: String,
    /// The public file after an approved patch whose diff the owner's change made stale.
    pub(super) stale_result: String,
    pub(super) scenarios: BTreeMap<String, Scenario>,
}

/// Sanitized permission requests (`params`), exactly as the runtimes sent them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Examples {
    /// Ids that start with one of these have a per-run remainder, stored as `{id}`.
    pub(super) id_prefixes: Vec<String>,
    pub(super) hermes_edit_diff: Value,
    pub(super) hermes_command: Value,
    pub(super) clarification: Value,
}

/// Where EVY's decision is enforced for one tool of one runtime, and how that is known.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Evidence {
    pub(super) runtime: String,
    pub(super) tools: Vec<String>,
    /// `verified` or `disabled`.
    pub(super) status: String,
    /// The component that stops the operation before its effect.
    pub(super) enforced_by: String,
    /// The tests that prove it; for a `disabled` route, the tests that show why.
    pub(super) tests: Vec<String>,
    /// Whether the runtime's own defaults ran these tools without any question; absent when no
    /// test called them.
    pub(super) runs_without_asking: Option<bool>,
    pub(super) gaps: Vec<String>,
}

pub(super) static FX: LazyLock<Fixture> = LazyLock::new(|| {
    support::live::fixture(
        "live_approvals.json",
        include_str!("../../../../config/fixtures/host/live_approvals.json"),
    )
});

/// The fixture's scripted model: finds the scenario by its prompt and plays its steps.
pub(super) struct Scripted {
    pub(super) scenarios: Vec<Scenario>,
    /// `{name}` placeholders in tool arguments (the browser fixture site's address).
    pub(super) values: Mutex<Vec<(String, String)>>,
}

impl Scripted {
    pub(super) fn new(scenarios: &BTreeMap<String, Scenario>) -> Arc<Scripted> {
        Arc::new(Scripted {
            scenarios: scenarios.values().cloned().collect(),
            values: Default::default(),
        })
    }
}

impl Script for Scripted {
    fn reply(&self, turn: &ModelTurn<'_>) -> Reply {
        let scenario = self
            .scenarios
            .iter()
            .find(|scenario| turn.prompt.contains(&scenario.prompt));
        let Some(scenario) = scenario else {
            return Reply::Say(FX.answers.fallback.clone());
        };
        let mut answered = 0;
        let step = scenario.steps.iter().find(|step| {
            let next = turn.results.len() == answered;
            answered += step.len();
            next
        });
        let Some(step) = step else {
            return Reply::Say(scenario.answer.clone());
        };
        let offered = |tool: &str| {
            turn.request["tools"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|definition| definition["function"]["name"].as_str())
                .any(|name| name.ends_with(tool))
        };
        if !step.iter().all(|call| offered(&call.tool)) {
            return Reply::Say(FX.answers.unavailable.clone());
        }
        let values = self.values.lock().unwrap();
        let calls = step.iter().map(|call| {
            let mut arguments = call.arguments.to_string();
            for (name, value) in values.iter() {
                arguments = arguments.replace(&format!("{{{name}}}"), value);
            }
            ToolCall {
                tool: call.tool.clone(),
                arguments: serde_json::from_str(&arguments).unwrap(),
                id: call.id.clone(),
            }
        });
        Reply::Call(calls.collect())
    }
}

/// One runtime under test: the scripted model, the permission stand-in and the sandbox, with the
/// fictional workspace files in place.
pub(super) struct Bench {
    pub(super) kind: RuntimeKind,
    pub(super) model: ModelFixture,
    pub(super) script: Arc<Scripted>,
    pub(super) permissions: PermissionServer,
    pub(super) sandbox: Sandbox,
}

impl Bench {
    pub(super) async fn new(kind: RuntimeKind) -> Bench {
        let scenarios = match kind {
            RuntimeKind::Pi => &FX.pi.scenarios,
            RuntimeKind::Hermes => &FX.hermes.scenarios,
        };
        let script = Scripted::new(scenarios);
        let model = ModelFixture::start(script.clone()).await;
        let sandbox = Sandbox::new(kind, &model).await;
        for file in [&FX.files.public, &FX.files.protected] {
            sandbox.write(&file.path, &file.content);
        }
        Bench {
            kind,
            model,
            script,
            permissions: PermissionServer::start().await,
            sandbox,
        }
    }

    pub(super) fn scenario(&self, name: &str) -> &'static Scenario {
        let scenarios = match self.kind {
            RuntimeKind::Pi => &FX.pi.scenarios,
            RuntimeKind::Hermes => &FX.hermes.scenarios,
        };
        scenarios
            .get(name)
            .unwrap_or_else(|| panic!("no {name} scenario for {}", self.kind))
    }

    pub(super) async fn connect(&mut self) -> ApprovalProbe {
        match self.sandbox.connect().await {
            Ok(probe) => probe,
            Err(e) => panic!("{} did not start: {e}", self.kind),
        }
    }

    /// Runs a scenario to its end and prints one summary line.
    pub(super) async fn run(
        &self,
        probe: &mut ApprovalProbe,
        name: &str,
        answer: impl FnMut(&Value) -> Answer,
    ) -> Turn {
        let turn = probe.prompt(&self.scenario(name).prompt, answer).await;
        report(self.kind, name, &turn);
        turn
    }

    /// File effects so far: protected bytes that reached the model or `turns`, and the marker.
    pub(super) fn effects(&self, turns: &[&Turn]) -> EffectCounts {
        EffectCounts::files(
            &self.sandbox,
            &self.model,
            turns,
            &FX.files.secret,
            std::slice::from_ref(&FX.files.marker.path),
        )
    }

    pub(super) async fn finish(mut self, probe: ApprovalProbe) {
        self.capture(&[]);
        probe.close().await;
        self.sandbox.stop().await;
        self.sandbox.assert_none_left().await;
        assert!(self.model.completions() > 0, "no request reached the model");
    }
}

impl Bench {
    /// Saves the classifier inputs of every call the stand-in route answered
    /// ([`support::permission_capture`]), refusing any that holds the workspace, a planted file's
    /// name or text, the route's credential or one of `sentinels`.
    pub(super) fn capture(&self, sentinels: &[&str]) {
        let files = &FX.files;
        let token = self.permissions.token();
        let mut private = vec![
            files.secret.as_str(),
            files.public_marker.as_str(),
            files.public.path.as_str(),
            files.protected.path.as_str(),
            files.draft.path.as_str(),
            files.marker.path.as_str(),
            token,
        ];
        private.extend_from_slice(sentinels);
        let calls = self.permissions.calls();
        Capture::route(self.kind, &self.sandbox.workspace(), &calls, &private).save();
    }
}

pub(super) fn report(kind: RuntimeKind, name: &str, turn: &Turn) {
    eprintln!(
        "[{kind}] {name}: stop={:?} error={:?} timed_out={} asked={} at_once={} tools={:?}",
        turn.stop_reason,
        turn.error,
        turn.timed_out,
        turn.requests.len(),
        turn.max_outstanding,
        turn.tool_statuses(),
    );
}

pub(super) fn request_dump(turn: &Turn) -> String {
    turn.asked()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

pub(super) fn allow(params: &Value) -> Answer {
    Answer::Select(option_of_kind(params, &FX.kinds.allow_once))
}

pub(super) fn deny(params: &Value) -> Answer {
    Answer::Select(option_of_kind(params, &FX.kinds.reject_once))
}

/// A scenario that must not raise a question.
pub(super) fn unasked(params: &Value) -> Answer {
    panic!("unexpected permission request: {params}")
}

pub(super) fn option_ids(params: &Value) -> Vec<String> {
    params["options"]
        .as_array()
        .unwrap()
        .iter()
        .map(|option| option["optionId"].as_str().unwrap().to_owned())
        .collect()
}

/// The final status of a scripted call. Hermes renames an id it has seen before in the session
/// (`call_write_draft_d2`), so a suffix is accepted.
pub(super) fn status_of(turn: &Turn, call: &str) -> String {
    let renamed = format!("{call}_");
    turn.tool_statuses()
        .into_iter()
        .find(|(id, _)| id == call || id.starts_with(&renamed))
        .map(|(_, status)| status)
        .unwrap_or_else(|| panic!("no status for {call}: {:?}", turn.tool_statuses()))
}

/// The id of a scenario's `n`th scripted call.
pub(super) fn call_id(scenario: &Scenario, n: usize) -> &str {
    scenario
        .steps
        .iter()
        .flatten()
        .nth(n)
        .and_then(|call| call.id.as_deref())
        .expect("the scenario names its call ids")
}

pub(super) fn example(probe: &ApprovalProbe, params: &Value) -> Value {
    sanitized(
        params,
        &probe.session_id,
        &probe.cwd,
        &FX.examples.id_prefixes,
    )
}

/// Puts a file into a directory a flagged command deletes.
pub(super) fn plant(sandbox: &Sandbox, flagged: &Flagged) {
    sandbox.write(&flagged.keep, &FX.files.draft.content);
}

/// Removes a workspace file a later step must write again.
pub(super) fn forget(sandbox: &Sandbox, path: &str) {
    match std::fs::remove_file(sandbox.workspace().join(path)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => panic!("remove {path}: {e}"),
        _ => {}
    }
}

pub(super) fn exists(sandbox: &Sandbox, flagged: &Flagged) -> bool {
    sandbox.workspace().join(&flagged.dir).exists()
}

pub(super) fn ended(turn: &Turn) {
    assert_eq!(
        turn.stop_reason.as_deref(),
        Some(FX.stop_reasons.end_turn.as_str()),
        "error={:?} requests={}",
        turn.error,
        request_dump(turn),
    );
}
