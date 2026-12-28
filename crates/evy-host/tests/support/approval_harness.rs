//! Shared scripted runtimes for the packaged native tool tests (files, commands, browser): the
//! fixture, a scripted model that plays it, and a bench that drives the real engine with the
//! real runtimes and their hooks, answering each question the owner gets.

use super::support;
use evy_contracts::runtime_names::{RuntimeKind, ToolGroup};
use evy_host::api::{ApprovalView, AuditOutcome, OwnerDecision, RuntimeState};
use evy_host::config::HostConfig;
use evy_host::deps::environment::HostEnvironment;
use evy_host::engine::scripts::ScriptedGoogle;
use evy_host::engine::{Engine, EngineHandle, Observed};
use evy_test_support::environment;
use evy_test_support::processes::RuntimeGuard;
use evy_test_support::timing::TIMING;
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};
use support::approval_probe::{Fault, Hooked, PROBE, ProxySlot, RouteProxy};
use support::live::{
    APPROVAL_TEXT, Dir, Ran, assert_audited, host_config, permission_history, run_turn, shut_down,
    wait_until_ready, workspace,
};
use support::scripted_model::{ModelFixture, Reply, Script, ToolCall, Turn as ModelTurn};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fixture {
    /// The probe's own settings, read by [`support::approval_probe`].
    #[serde(rename = "probe")]
    pub(super) _probe: IgnoredAny,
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
    pub(super) draft: File,
    pub(super) marker: File,
    /// A directory a flagged command deletes, with a file in it.
    pub(super) flagged: Flagged,
    pub(super) after_cd: File,
    pub(super) home: File,
    pub(super) owner_home: String,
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
    /// How the local model reads the prompt; without it, it finds nothing in it.
    #[serde(default)]
    pub(super) reading: Option<Value>,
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
    /// The name of a link above the data folder, as `/tmp` is on macOS.
    pub(super) data_link: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WorkspaceWrites {
    pub(super) source: WriteTurn,
    pub(super) destination: WriteTurn,
    pub(super) wrong_file: String,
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
        reading: None,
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
    pub(super) pi_prefixes: Vec<String>,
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
    /// Its own question about a read.
    pub(super) native_read: String,
}

pub(super) static WORDING: LazyLock<Wording> = LazyLock::new(|| {
    let words = |pointer: &str| {
        APPROVAL_TEXT
            .pointer(pointer)
            .unwrap()
            .as_str()
            .unwrap()
            .to_owned()
    };
    Wording {
        native_edit: words("/native/edit/question"),
        native_command: words("/native/execute/question"),
        native_read: words("/native/read/question"),
    }
});

/// What the hook shows the model when EVY denies a call for `reason`.
pub(super) fn denial(reason: &str) -> String {
    evy_contracts::denial(reason)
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
    /// `{name}` placeholders in tool arguments: the bench's own `workspace`, and what a test
    /// sets (the browser fixture site's address).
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
        if !step.iter().all(|call| turn.offers(&call.tool)) {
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

    fn chat(&self, request: &Value) -> Option<String> {
        let asked = request["messages"].to_string();
        let mut read = self.scenarios.iter().filter(|s| asked.contains(&s.prompt));
        read.find_map(|scenario| Some(scenario.reading.as_ref()?.to_string()))
    }
}

/// How a bench's engine launches the runtimes.
#[derive(Clone, Debug)]
pub(super) enum Launch {
    /// Exactly as the app does.
    Production,
    /// As the app does for an owner whose home is an empty folder of the test's own: for every
    /// test that runs commands, which can read the owner's shell startup files.
    OwnHome,
    /// With [`Fault`] applied to every launch.
    Faulted(Fault),
    /// With a server of the test's own in Google's place.
    Google(ScriptedGoogle),
}

pub(super) fn own_home(dir: &Dir) -> PathBuf {
    dir.path.with_file_name(&FX.files.owner_home)
}

pub(super) fn own_owner(dir: &Dir) -> HostEnvironment {
    let home = own_home(dir);
    std::fs::create_dir_all(&home).unwrap();
    HostEnvironment::from_vars(
        environment::without_home().chain([("HOME".into(), home.into_os_string())]),
    )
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
        Box::pin(Self::start_in(
            kind,
            groups,
            launch,
            Dir::new(),
            Scripted::new(scenarios(kind)),
        ))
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
            .with_native_tools(kind, &[groups, &[ToolGroup::Browser]].concat())
            .unwrap();
        let config = host_config(&PROBE.host_name, &dir.path, settings, kind);
        let folder = workspace(&config.layout(), kind);
        script.set("workspace", folder.display().to_string());
        let (host, observed, proxy) = match &launch {
            Launch::Production => {
                let (host, observed) = Engine::start_observed(config.clone()).unwrap();
                (host, observed, ProxySlot::default())
            }
            Launch::OwnHome => {
                let owner = own_owner(&dir);
                let (host, observed) = Engine::start_observed_as(config.clone(), &owner).unwrap();
                (host, observed, ProxySlot::default())
            }
            Launch::Google(google) => {
                let start = Engine::start_observed_with_google(config.clone(), google.clone());
                let (host, observed) = start.unwrap();
                (host, observed, ProxySlot::default())
            }
            Launch::Faulted(fault) => {
                let (wrap, proxy) = Hooked::wrap(*fault, &config);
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
        if matches!(launch, Launch::Faulted(fault) if !fault.attaches()) {
            bench.wait_failed().await;
        } else {
            wait_until_ready(&mut bench.host, kind).await;
        }
        bench.write(&FX.files.public.path, &FX.files.public.content);
        bench
    }

    pub(super) fn scenario(&self, name: &str) -> &'static Scenario {
        scenarios(self.kind)
            .get(name)
            .unwrap_or_else(|| panic!("no {name} scenario for {}", self.kind))
    }

    /// The home of a command with [`Launch::OwnHome`]. Hermes runs in the folder that stands for
    /// this computer, where its program is.
    pub(super) fn home(&self) -> PathBuf {
        match self.kind {
            RuntimeKind::Pi => own_home(&self.dir),
            RuntimeKind::Hermes => self.config.install_home.clone().expect("an install home"),
        }
    }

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

    pub(super) fn proxy(&self) -> Arc<RouteProxy> {
        (self.proxy.lock().unwrap().clone()).expect("this launch has no proxy")
    }

    /// The token of the launch that runs now.
    pub(super) fn token(&self) -> String {
        let hook = (self.observed.hook.current()).expect("no launch holds a token");
        hook.token().to_owned()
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
        decide: impl FnMut(&ApprovalView) -> OwnerDecision,
    ) -> Ran {
        run_turn(&mut self.host, prompt, decide).await
    }

    pub(super) async fn count(&self, outcome: AuditOutcome) -> usize {
        (permission_history(&self.host).await.iter())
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

    /// Stops the engine and checks that no runtime process is left and that every call the
    /// engine checked is in the audit. Returns the scripted model, for what it saw until the
    /// runtime ended.
    pub(super) async fn finish(mut self) -> ModelFixture {
        let checked = self.observed.take_projected();
        shut_down(self.host).await;
        self.guard.assert_none_left().await;
        assert_audited(checked, &self.config);
        self.model
    }
}
