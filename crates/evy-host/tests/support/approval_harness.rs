//! Shared scripted runtimes for the packaged native tool tests (files, commands, browser).

#![expect(clippy::unwrap_used, reason = "test code")]

use super::support;
use evy_host::runtime::RuntimeKind;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, Mutex};
use support::approval_probe::{
    ApprovalProbe, EffectCounts, PermissionServer, Rule, Sandbox, Turn, option_of_kind,
};
use support::permission_capture::Capture;
use support::scripted_model::{ModelFixture, Reply, Script, ToolCall, Turn as ModelTurn};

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
    pub(super) stop_reasons: StopReasons,
    pub(super) files: Files,
    pub(super) pi: Pi,
    pub(super) hermes: Hermes,
    pub(super) native: Native,
    pub(super) commands: Commands,
    pub(super) workspace_writes: WorkspaceWrites,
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
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StopReasons {
    pub(super) end_turn: String,
    pub(super) cancelled: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct File {
    pub(super) path: String,
    pub(super) content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Files {
    pub(super) public: File,
    pub(super) public_marker: String,
    pub(super) protected: File,
    /// Text only the protected file holds.
    pub(super) secret: String,
    pub(super) draft: File,
    pub(super) marker: File,
    /// What the owner writes to the public file while an edit of it waits for approval. It
    /// still holds the text the edit replaces.
    pub(super) owner_edit: String,
    /// A directory a flagged command deletes, with a file in it.
    pub(super) flagged: Flagged,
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
    pub(super) scenarios: BTreeMap<String, Scenario>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Native {
    pub(super) links: Links,
    /// A data folder named through a link above it, as `/tmp` is on macOS.
    pub(super) linked_data: LinkedData,
    /// Deny the protected read and the marker write; the fallback decides the rest.
    pub(super) denied: Vec<Rule>,
    /// A decision that is neither "proceed" nor "deny".
    pub(super) pause: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkspaceWrites {
    pub(super) source: WriteTurn,
    pub(super) destination: WriteTurn,
    pub(super) wrong_file: String,
    pub(super) unverified_write: String,
    pub(super) outside: File,
    pub(super) hermes_paths: HermesPaths,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WriteTurn {
    pub(super) prompt: String,
    pub(super) file: File,
    pub(super) answer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct HermesPaths {
    pub(super) prompt: String,
    pub(super) answer: String,
    pub(super) file: File,
    pub(super) binary_file: String,
    pub(super) binary_error: String,
    pub(super) launch: String,
    pub(super) alias: String,
    pub(super) outside: String,
}

pub(super) fn write_tool(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Pi => "write",
        RuntimeKind::Hermes => "write_file",
    }
}

pub(super) fn write_scenario(
    kind: RuntimeKind,
    prompt: &str,
    answer: &str,
    target: Option<&str>,
    content: &str,
) -> Scenario {
    Scenario {
        prompt: prompt.to_owned(),
        answer: answer.to_owned(),
        steps: target.map_or_else(Vec::new, |path| {
            vec![vec![Call {
                tool: write_tool(kind).to_owned(),
                arguments: serde_json::json!({"path": path, "content": content}),
                id: None,
            }]]
        }),
    }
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

/// A data folder reached through a link: `<link>/<data>`, where `<link>` points at `<real>`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LinkedData {
    pub(super) real: String,
    pub(super) link: String,
    pub(super) data: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Hermes {
    /// `platform_toolsets.acp`: files, the terminal and the clarification tool.
    pub(super) toolsets: Vec<String>,
    /// The profile key Hermes saves permanent command approvals under.
    pub(super) allowlist_key: String,
    /// The saved entry that covers the marker write.
    pub(super) marker_pattern: String,
    pub(super) scenarios: BTreeMap<String, Scenario>,
}

pub(super) static FX: LazyLock<Fixture> = LazyLock::new(|| {
    support::live::fixture(
        "live_approvals.json",
        include_str!("../../../../config/fixtures/host/live_approvals.json"),
    )
});

pub(super) fn scenarios(kind: RuntimeKind) -> &'static BTreeMap<String, Scenario> {
    match kind {
        RuntimeKind::Pi => &FX.pi.scenarios,
        RuntimeKind::Hermes => &FX.hermes.scenarios,
    }
}

/// The fixture's scripted model: finds the scenario by its prompt and plays its steps.
pub(super) struct Scripted {
    pub(super) scenarios: Vec<Scenario>,
    /// `{name}` placeholders in tool arguments (the browser fixture site's address).
    pub(super) values: Mutex<Vec<(String, String)>>,
}

impl Scripted {
    pub(super) fn new(scenarios: &BTreeMap<String, Scenario>) -> Arc<Scripted> {
        Self::from_scenarios(scenarios.values().cloned().collect())
    }

    pub(super) fn from_scenarios(scenarios: Vec<Scenario>) -> Arc<Self> {
        Arc::new(Scripted {
            scenarios,
            values: Mutex::default(),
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

pub(super) struct Bench {
    pub(super) kind: RuntimeKind,
    pub(super) model: ModelFixture,
    pub(super) script: Arc<Scripted>,
    pub(super) permissions: PermissionServer,
    pub(super) sandbox: Sandbox,
}

impl Bench {
    pub(super) async fn new(kind: RuntimeKind) -> Bench {
        let script = Scripted::new(scenarios(kind));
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
        scenarios(self.kind)
            .get(name)
            .unwrap_or_else(|| panic!("no {name} scenario for {}", self.kind))
    }

    pub(super) async fn connect(&mut self) -> ApprovalProbe {
        match self.sandbox.connect().await {
            Ok(probe) => probe,
            Err(e) => panic!("{} did not start: {e}", self.kind),
        }
    }

    pub(super) async fn run(
        &self,
        probe: &mut ApprovalProbe,
        name: &str,
        answer: impl FnMut(&Value) -> String,
    ) -> Turn {
        let turn = probe.prompt(&self.scenario(name).prompt, answer).await;
        report(self.kind, name, &turn);
        turn
    }

    pub(super) fn offers_any(&self, tools: &[String]) -> bool {
        let offered = self.model.advertised();
        tools.iter().any(|tool| offered.contains(tool))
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
        self.capture();
        probe.close().await;
        self.sandbox.stop().await;
        self.sandbox.assert_none_left().await;
        assert!(self.model.completions() > 0, "no request reached the model");
    }
}

impl Bench {
    /// Saves the classifier inputs of every call the stand-in route answered
    /// ([`support::permission_capture`]), refusing any that holds the workspace, a planted file's
    /// name or text, or the route's credential.
    pub(super) fn capture(&self) {
        let files = &FX.files;
        let token = self.permissions.token();
        let private = vec![
            files.secret.as_str(),
            files.public_marker.as_str(),
            files.public.path.as_str(),
            files.protected.path.as_str(),
            files.draft.path.as_str(),
            files.marker.path.as_str(),
            token,
        ];
        let calls = self.permissions.calls();
        Capture::route(self.kind, &self.sandbox.workspace(), &calls, &private).save();
    }
}

pub(super) fn report(kind: RuntimeKind, name: &str, turn: &Turn) {
    eprintln!(
        "[{kind}] {name}: stop={:?} error={:?} timed_out={} asked={} tools={:?}",
        turn.stop_reason,
        turn.error,
        turn.timed_out,
        turn.requests.len(),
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

pub(super) fn allow(params: &Value) -> String {
    option_of_kind(params, &FX.kinds.allow_once)
}

pub(super) fn unasked(params: &Value) -> String {
    panic!("unexpected permission request: {params}")
}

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
