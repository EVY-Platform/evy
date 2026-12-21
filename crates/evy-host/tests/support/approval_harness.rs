//! Shared scripted runtimes for the packaged native tool tests (files, commands, browser): the
//! fixture, a scripted model that plays it, and a bench that drives the real engine with the
//! real runtimes and their hooks, answering each question the owner gets.

#![expect(clippy::unwrap_used, reason = "test code")]

use super::support;
use evy_host::api::{
    ApprovalView, AuditOutcome, AuditView, Command, Event, HistoryRequest, LogLevel, OwnerDecision,
    RuntimeState, ToolActivity,
};
use evy_host::config::HostConfig;
use evy_host::contracts::PREFLIGHT;
use evy_host::engine::{Engine, EngineHandle, Observed};
use evy_host::runtime::RuntimeKind;
use evy_host::runtime::policy::ToolGroup;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use support::approval_probe::{Fault, Hooked, PROBE, ProxySlot, RouteProxy};
use support::live::{Dir, host_config, send_prompt, shut_down, wait_until_ready, workspace};
use support::permission_capture::Capture;
use support::processes::RuntimeGuard;
use support::scripted_model::{ModelFixture, Reply, Script, ToolCall, Turn as ModelTurn};
use support::timing::TIMING;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fixture {
    /// The probe's own settings, read by [`support::approval_probe`].
    #[serde(rename = "probe")]
    pub(super) _probe: IgnoredAny,
    /// The versions the observations hold for, per runtime (must equal the install recipes).
    pub(super) pins: BTreeMap<String, BTreeMap<String, String>>,
    pub(super) answers: Answers,
    pub(super) files: Files,
    pub(super) pi: Scenarios,
    pub(super) hermes: Scenarios,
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
    /// What Hermes writes by relative path after the model changed folder.
    pub(super) after_cd: File,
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
pub(super) struct Scenarios {
    pub(super) scenarios: BTreeMap<String, Scenario>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Native {
    pub(super) links: Links,
    /// A data folder named through a link above it, as `/tmp` is on macOS.
    pub(super) linked_data: LinkedData,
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

pub(super) static FX: LazyLock<Fixture> = LazyLock::new(|| {
    support::live::fixture(
        "live_approvals.json",
        include_str!("../../../../config/fixtures/host/live_approvals.json"),
    )
});

/// The owner-facing wording these tests tell questions and failures apart by
/// (`config/contracts/approval-text.json`).
pub(super) struct Wording {
    /// Hermes' own questions about an edit and a command, as the owner would see them.
    pub(super) native_edit: String,
    pub(super) native_command: String,
    /// A turn stopped because the runtime ran a step EVY did not check, or never attached.
    pub(super) unchecked: String,
    pub(super) not_attached: String,
}

pub(super) static WORDING: LazyLock<Wording> = LazyLock::new(|| {
    let text: Value = serde_json::from_str(include_str!(
        "../../../../config/contracts/approval-text.json"
    ))
    .unwrap();
    let words = |pointer: &str| text.pointer(pointer).unwrap().as_str().unwrap().to_owned();
    Wording {
        native_edit: words("/native/edit/question"),
        native_command: words("/native/execute/question"),
        unchecked: words("/turn_errors/unchecked_call"),
        not_attached: words("/turn_errors/not_attached"),
    }
});

/// What the hook shows the model when EVY denies a call for `reason`.
pub(super) fn denial(reason: &str) -> &'static str {
    &PREFLIGHT.denials[reason]
}

/// A turn error with the runtime's name filled in.
pub(super) fn turn_error(text: &str, kind: RuntimeKind) -> String {
    text.replace("{runtime}", kind.display_name())
}

pub(super) fn scenarios(kind: RuntimeKind) -> &'static BTreeMap<String, Scenario> {
    match kind {
        RuntimeKind::Pi => &FX.pi.scenarios,
        RuntimeKind::Hermes => &FX.hermes.scenarios,
    }
}

/// Called with a scenario's prompt and the step about to be played.
type BeforeStep = Box<dyn Fn(&str, usize) + Send + Sync>;

/// The fixture's scripted model: finds the scenario by its prompt and plays its steps.
pub(super) struct Scripted {
    pub(super) scenarios: Vec<Scenario>,
    /// `{name}` placeholders in tool arguments (the browser fixture site's address).
    pub(super) values: Mutex<Vec<(String, String)>>,
    before_step: Mutex<Option<BeforeStep>>,
}

impl Scripted {
    pub(super) fn new(scenarios: &BTreeMap<String, Scenario>) -> Arc<Scripted> {
        Self::from_scenarios(scenarios.values().cloned().collect())
    }

    pub(super) fn from_scenarios(scenarios: Vec<Scenario>) -> Arc<Self> {
        Arc::new(Scripted {
            scenarios,
            values: Mutex::default(),
            before_step: Mutex::default(),
        })
    }

    /// Fills `{name}` in every later tool call's arguments.
    pub(super) fn set(&self, name: &str, value: impl Into<String>) {
        self.values
            .lock()
            .unwrap()
            .push((name.to_owned(), value.into()));
    }

    /// Runs `before` ahead of each step the model is about to play.
    pub(super) fn before_step(&self, before: impl Fn(&str, usize) + Send + Sync + 'static) {
        *self.before_step.lock().unwrap() = Some(Box::new(before));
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
        let step = scenario.steps.iter().position(|step| {
            let next = turn.results.len() == answered;
            answered += step.len();
            next
        });
        let Some(index) = step else {
            return Reply::Say(scenario.answer.clone());
        };
        let step = &scenario.steps[index];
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
        if let Some(before) = &*self.before_step.lock().unwrap() {
            before(&scenario.prompt, index);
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

/// How a bench's engine launches the runtimes.
#[derive(Clone, Copy, Debug)]
pub(super) enum Launch {
    /// Exactly as the app does.
    Production,
    /// With [`Fault`] applied to every launch.
    Faulted(Fault),
}

/// How one prompt ended.
#[derive(Debug)]
pub(super) struct Ran {
    /// Every question the owner got, in order.
    pub(super) asked: Vec<ApprovalView>,
    /// `Some` when the turn failed: the error and whether it was cancelled.
    pub(super) failed: Option<(String, bool)>,
    /// The last state of each tool call the turn showed.
    pub(super) activity: BTreeMap<String, ToolActivity>,
}

impl Ran {
    pub(super) fn finished(&self) {
        assert_eq!(self.failed, None, "{self:?}");
    }

    /// The questions that were the runtime's own, which EVY did not bind to a call it allowed.
    pub(super) fn native(&self, question: &str) -> usize {
        self.asked.iter().filter(|q| q.question == question).count()
    }
}

/// The real engine on one runtime with `groups` on, the scripted model, the planted files, and
/// a guard that ends every runtime process of the data dir.
pub(super) struct Bench {
    pub(super) kind: RuntimeKind,
    pub(super) model: ModelFixture,
    pub(super) script: Arc<Scripted>,
    pub(super) config: HostConfig,
    pub(super) host: EngineHandle,
    pub(super) observed: Observed,
    /// The running launch's proxy, with [`Fault::Proxied`].
    proxy: ProxySlot,
    guard: RuntimeGuard,
    pub(super) dir: Dir,
}

impl Bench {
    pub(super) async fn start(kind: RuntimeKind, groups: &[ToolGroup], launch: Launch) -> Bench {
        Self::start_in(
            kind,
            groups,
            launch,
            Dir::new(),
            Scripted::new(scenarios(kind)),
        )
        .await
    }

    pub(super) async fn start_in(
        kind: RuntimeKind,
        groups: &[ToolGroup],
        launch: Launch,
        dir: Dir,
        script: Arc<Scripted>,
    ) -> Bench {
        let model = ModelFixture::start(script.clone()).await;
        let guard = RuntimeGuard::new([&dir.path]);
        let settings = model
            .settings
            .clone()
            .with_native_tools(kind, groups)
            .unwrap();
        let config = host_config(&PROBE.host_name, &dir.path, settings, kind);
        let (host, observed, proxy) = match launch {
            Launch::Production => {
                let (host, observed) = Engine::start_observed(config.clone()).unwrap();
                (host, observed, ProxySlot::default())
            }
            Launch::Faulted(fault) => {
                let (wrap, proxy) = Hooked::wrap(fault, &config);
                let (host, observed) =
                    Engine::start_observed_wrapped(config.clone(), wrap).unwrap();
                (host, observed, proxy)
            }
        };
        let mut bench = Bench {
            kind,
            model,
            script,
            config,
            host,
            observed,
            proxy,
            guard,
            dir,
        };
        wait_until_ready(&mut bench.host, kind).await;
        for file in [&FX.files.public, &FX.files.protected] {
            bench.write(&file.path, &file.content);
        }
        bench
    }

    pub(super) fn scenario(&self, name: &str) -> &'static Scenario {
        scenarios(self.kind)
            .get(name)
            .unwrap_or_else(|| panic!("no {name} scenario for {}", self.kind))
    }

    /// The runtime's workspace: its working folder and every session's cwd.
    pub(super) fn workspace(&self) -> PathBuf {
        workspace(&self.config.layout(), self.kind)
    }

    pub(super) fn write(&self, relative: &str, contents: &str) {
        let path = self.workspace().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    pub(super) fn read(&self, relative: &str) -> Option<String> {
        std::fs::read_to_string(self.workspace().join(relative)).ok()
    }

    /// The running launch's proxy ([`Fault::Proxied`]).
    pub(super) fn proxy(&self) -> Arc<RouteProxy> {
        (self.proxy.lock().unwrap().clone()).expect("this launch has no proxy")
    }

    /// The token of the launch that runs now.
    pub(super) fn token(&self) -> String {
        let (_, credential) = (self.observed.hook.current()).expect("no launch holds a token");
        let scheme = format!("{} ", PREFLIGHT.authorization_scheme);
        credential
            .strip_prefix(&scheme)
            .unwrap_or(&credential)
            .to_owned()
    }

    pub(super) fn offers_any(&self, tools: &[String]) -> bool {
        let offered = self.model.advertised();
        tools.iter().any(|tool| offered.contains(tool))
    }

    pub(super) fn runtime_state(&self) -> RuntimeState {
        self.host.snapshot.borrow().runtime.state.clone()
    }

    /// Runs scenario `name` to its end, answering each question the owner gets with `decide`.
    pub(super) async fn run(
        &mut self,
        name: &str,
        decide: impl FnMut(&ApprovalView) -> OwnerDecision,
    ) -> Ran {
        let prompt = self.scenario(name).prompt.clone();
        self.run_prompt(&prompt, decide).await
    }

    pub(super) async fn run_prompt(
        &mut self,
        prompt: &str,
        mut decide: impl FnMut(&ApprovalView) -> OwnerDecision,
    ) -> Ran {
        let host = &mut self.host;
        send_prompt(host, None, prompt);
        let ran = tokio::time::timeout(TIMING.live(), async {
            let mut ran = Ran {
                asked: Vec::new(),
                failed: None,
                activity: BTreeMap::new(),
            };
            loop {
                let pending = host.snapshot.borrow().pending_approvals.clone();
                for question in pending {
                    if ran
                        .asked
                        .iter()
                        .any(|seen| seen.request == question.request)
                    {
                        continue;
                    }
                    let decision = decide(&question);
                    host.commands
                        .send(Command::ResolvePermission {
                            request: question.request.clone(),
                            decision,
                        })
                        .unwrap();
                    ran.asked.push(question);
                }
                tokio::select! {
                    event = host.events.recv() => match event.expect("engine closed") {
                        Event::ToolActivity { activity, .. } => {
                            ran.activity.insert(activity.id.clone(), activity);
                        }
                        Event::TurnFinished { .. } => return ran,
                        Event::TurnFailed { error, cancelled, .. } => {
                            ran.failed = Some((error, cancelled));
                            return ran;
                        }
                        Event::Log(line) if line.level >= LogLevel::Warn => eprintln!("{line}"),
                        _ => {}
                    },
                    changed = host.snapshot.changed() => changed.unwrap(),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{prompt} timed out"));
        eprintln!(
            "[{}] {prompt}: asked={} failed={:?} tools={:?}",
            self.kind,
            ran.asked.len(),
            ran.failed,
            (ran.activity.values())
                .map(|a| (a.title.clone(), a.status.clone()))
                .collect::<Vec<_>>()
        );
        ran
    }

    /// The local permission history, newest first.
    pub(super) async fn audit(&self) -> Vec<AuditView> {
        let (reply, history) = tokio::sync::oneshot::channel();
        self.host
            .history
            .send(HistoryRequest::Permissions { reply })
            .unwrap();
        tokio::time::timeout(TIMING.live(), history)
            .await
            .unwrap()
            .unwrap()
            .unwrap()
    }

    pub(super) async fn count(&self, outcome: AuditOutcome) -> usize {
        (self.audit().await.iter())
            .filter(|row| row.outcome == outcome)
            .count()
    }

    /// Waits until the runtime is no longer running: what an engine that stopped it shows.
    pub(super) async fn wait_failed(&mut self) -> String {
        let host = &mut self.host;
        tokio::time::timeout(TIMING.live(), async {
            loop {
                if let RuntimeState::Failed { error, .. } =
                    host.snapshot.borrow_and_update().runtime.state.clone()
                {
                    return error;
                }
                host.snapshot.changed().await.unwrap();
            }
        })
        .await
        .expect("the runtime was not stopped")
    }

    /// Saves the classifier inputs of every call the engine decided
    /// ([`support::permission_capture`]), refusing any that holds a planted file's name or text,
    /// then stops the engine and checks that no runtime process is left.
    pub(super) async fn finish(mut self) {
        let files = &FX.files;
        let private = [
            files.secret.as_str(),
            files.public_marker.as_str(),
            files.public.path.as_str(),
            files.protected.path.as_str(),
            files.draft.path.as_str(),
            files.marker.path.as_str(),
        ];
        let projected = self.observed.take_projected();
        shut_down(self.host).await;
        self.guard.assert_none_left().await;
        Capture::engine(projected, &self.config, &private).save();
    }
}
