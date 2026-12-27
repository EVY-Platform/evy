//! The tools of this computer: what the app is shown of them, and how EVY checks, installs, updates
//! and removes them around what it does otherwise.

use evy_contracts::installs::{Source, ToolAction, ToolActivity, ToolView, UpdateState};
use evy_host::api::ModelState;
use evy_host::config::Settings;
use evy_host::deps::fake::{FakeFailure, FakeTool};
use evy_host::deps::provider::{Servers, UpdateWay};
use evy_host::model::ModelStep;

pub(super) use self::pair::elsewhere;
use super::start::store_file;
use super::waiting::message;
use super::*;

#[path = "tools/model.rs"]
mod model;
#[path = "tools/pair.rs"]
mod pair;

const OLD: &str = "1.0.0";
pub(super) const NEW: &str = "2.0.0";

/// Both runtimes, a model server and every tool, each of the latest version unless a test says so.
pub(super) struct Computer {
    pub(super) host: HostFixture,
    pub(super) model: Arc<NoopModelManager>,
    tools: Vec<Arc<FakeTool>>,
}

impl Computer {
    pub(super) fn new() -> Computer {
        let names = [
            "ollama",
            "node",
            "pi",
            "pi-acp",
            "hermes",
            "chrome-devtools-mcp",
        ];
        let model = Arc::new(NoopModelManager::new());
        model.say_version(OLD);
        let tools = names.map(|name| {
            let tool = FakeTool::new(name);
            tool.put(OLD, Source::Found);
            tool.publish(OLD);
            tool
        });
        tools[0].is_server();
        Computer {
            host: HostFixture::new(),
            model,
            tools: tools.into(),
        }
    }

    pub(super) fn tool(&self, name: &str) -> &FakeTool {
        self.shared(name)
    }

    fn shared(&self, name: &str) -> &Arc<FakeTool> {
        let at = |tool: &&Arc<FakeTool>| tool.program().is_some_and(|p| p.tool == name);
        self.tools.iter().find(at).unwrap()
    }

    /// Hermes, which the computer runs only once I switch to it.
    fn hermes(&self) -> &FakeTool {
        &self.tools[4]
    }

    /// A host that looked at every tool.
    pub(super) async fn start(&self) -> Host {
        Box::pin(self.start_with(Opts::default())).await
    }

    /// [`Self::start`] with the rest of `opts`.
    pub(super) async fn start_with(&self, opts: Opts) -> Host {
        let mut host = self.start_broken(opts).await;
        host.wait_ready(RuntimeKind::Pi).await;
        host
    }

    /// [`Self::start_with`], where a part does not work.
    pub(super) async fn start_broken(&self, opts: Opts) -> Host {
        let dir = self.host.dir.parent().unwrap();
        let opts = Opts {
            model: self.model.clone(),
            tools: Some(Arc::new(FakeTool::manager(dir, &self.tools).unwrap())),
            ..opts
        };
        let mut host = Host::start(&self.host.dir, &self.host.fakes, opts);
        host.wait_tool("node", |node| node.program.is_some()).await;
        host
    }
}

fn view(snap: &HostSnapshot, name: &str) -> ToolView {
    let mut tools = snap.tools.iter();
    tools.find(|tool| tool.tool == name).unwrap().clone()
}

impl Host {
    async fn wait_tool(&mut self, name: &str, pred: impl Fn(&ToolView) -> bool) -> ToolView {
        let waited = |s: &HostSnapshot| s.tools.iter().any(|t| t.tool == name && pred(t));
        view(&self.wait_snap(name, waited).await, name)
    }

    fn change_tool(&self, name: &str, action: ToolAction) {
        let tool = name.to_owned();
        self.send(Command::ChangeTool { tool, action });
    }

    /// EVY's first check of its own is due.
    pub(super) fn first_check(&self) {
        let updates = Settings::defaults().engine().tool_updates;
        self.clock.advance(updates.first_check_after);
    }

    fn next_check(&self) {
        let updates = Settings::defaults().engine().tool_updates;
        self.clock.advance(updates.check_every);
    }

    /// The host as the check that `ask` brings about ends, with what follows from it begun.
    pub(super) async fn checked(&mut self, ask: impl FnOnce(&Host)) -> HostSnapshot {
        let before = view(&self.snap(), "hermes").checked_at_ms;
        ask(self);
        self.wait_snap("the check", |s| {
            let hermes = view(s, "hermes");
            hermes.checked_at_ms != before && hermes.activity == ToolActivity::Idle
        })
        .await
    }

    pub(super) async fn updated(&mut self, name: &str) -> ToolView {
        self.wait_tool(name, |t| {
            t.version.as_deref() == Some(NEW) && t.activity == ToolActivity::Idle
        })
        .await
    }

    pub(super) async fn failed(&mut self, name: &str) -> ToolView {
        self.wait_tool(name, |t| {
            t.failure.is_some() && t.activity == ToolActivity::Idle
        })
        .await
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn each_tool_shows_what_it_is_and_what_can_be_done_with_it() {
    let computer = Computer::new();
    computer.tool("pi").publish(NEW);
    for used in ["ollama", "node", "pi-acp"] {
        computer.tool(used).put(OLD, Source::InstalledByEvy);
    }
    computer.tool("chrome-devtools-mcp").publish(NEW);
    let reason = "it is npm's".to_owned();
    let theirs = UpdateWay::NotByEvy(reason.clone());
    computer.tool("chrome-devtools-mcp").updated_by(theirs);
    computer.hermes().put(OLD, Source::InstalledByEvy);
    computer.host.fakes.pi.hold_turns().unwrap();
    let mut host = computer.start().await;
    let hermes = view(&host.snap(), "hermes");
    assert_eq!((hermes.latest, hermes.update), (None, UpdateState::Unknown));
    assert_eq!(hermes.actions, [ToolAction::Remove]);
    assert_eq!(computer.hermes().checks(), 0, "a look asks nobody");

    let conv = host.begin(None, &FX.prompts.long).await;
    host.first_check();
    let pi = host.wait_tool("pi", |t| t.latest.is_some()).await;
    assert_eq!(pi.update, UpdateState::Available);
    assert_eq!(pi.activity, ToolActivity::Waiting, "a turn runs");
    assert!(pi.checked_at_ms.is_some());
    assert_eq!(pi.purposes, ["agent_runtime"]);
    let snap = host.snap();
    let server = view(&snap, "ollama");
    assert_eq!(server.version.as_deref(), Some(OLD), "its server says it");
    assert_eq!(server.actions, [], "EVY uses it");
    assert_eq!(view(&snap, "pi-acp").actions, [], "Pi runs from it");
    let node = view(&snap, "node");
    assert_eq!(node.update, UpdateState::UpToDate);
    assert_eq!(node.source, Some(Source::InstalledByEvy));
    assert!(node.purposes.is_empty());
    assert_eq!(node.actions, [], "Pi needs it");
    let browser = view(&snap, "chrome-devtools-mcp");
    assert_eq!(browser.update, UpdateState::NotByEvy { reason });
    assert_eq!(browser.actions, []);
    assert_eq!(computer.tool("pi").updates(), 0);

    computer.host.fakes.pi.release_turns().unwrap();
    host.finish(&conv).await.ok();
    host.updated("pi").await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_waits_for_the_turn_and_the_runtime_starts_again_on_the_new_program() {
    let computer = Computer::new();
    let fakes = &computer.host.fakes;
    let adapter = computer.tool("pi-acp");
    adapter.publish(NEW);
    fakes.pi.hold_turns().unwrap();
    let mut host = computer.start().await;
    let stops = Arc::new(Mutex::new(None));
    {
        let (stops, pi) = (stops.clone(), fakes.pi.clone());
        adapter.on_update(move || {
            *stops.lock().unwrap() = Some((pi.stops(), pi.starts()));
            pi.run_version(NEW);
        });
    }
    let gate = adapter.hold_updates();

    let conv = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&conv).await;
    host.first_check();
    host.wait_tool("pi-acp", |t| t.activity == ToolActivity::Waiting)
        .await;
    assert_eq!(host.snap().runtime.state, RuntimeState::Busy);
    fakes.pi.release_turns().unwrap();
    host.finish(&conv).await.ok();

    let step = "replacing it".to_owned();
    host.wait_tool("pi-acp", |t| {
        t.activity == ToolActivity::Updating { step: step.clone() }
    })
    .await;
    assert_eq!(*stops.lock().unwrap(), Some((1, 1)), "Pi was stopped first");
    let snap = host.snap();
    let shown = "updating Pi's ACP adapter: replacing it".to_owned();
    assert_eq!(snap.runtime.state, RuntimeState::Preparing { step: shown });
    let next = message(&conv, &FX.prompts.probe);
    let tool = "Pi's ACP adapter".to_owned();
    assert_eq!(host.held(&next).await, Blocked::Updating { tool });
    // Neither may start a runtime under the update.
    host.send(Command::RestartRuntime);
    host.wait_logged("restart refused").await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_logged("switch to Hermes refused").await;
    assert_eq!(fakes.pi.starts(), 1);

    gate.notify_one();
    let updated = host.updated("pi-acp").await;
    assert_eq!(updated.source, Some(Source::Found), "it stays the owner's");
    let snap = host.wait_ready(RuntimeKind::Pi).await;
    let versions = snap.runtime.description.unwrap().versions;
    assert_eq!(versions["pi-acp"], NEW);
    assert_eq!((fakes.pi.prepares(), fakes.pi.starts()), (2, 2));
    assert_eq!(computer.model.steps(), [], "the model was left alone");
    host.echoes_next(&next).await;
    host.shutdown().await;
    computer.host.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_update_is_shown_and_only_i_have_it_tried_again() {
    let computer = Computer::new();
    let node = computer.tool("node");
    node.publish(NEW);
    node.fail_updates(Some(FakeFailure::WentBack));
    let mut host = computer.start().await;
    host.first_check();
    let failed = host.failed("node").await;
    let message = "Node.js could not be updated: it broke. The earlier version is back.";
    assert_eq!(failed.failure.as_deref(), Some(message));
    assert_eq!(failed.version.as_deref(), Some(OLD));
    assert_eq!(failed.actions, [ToolAction::Update]);
    host.wait_ready(RuntimeKind::Pi).await;
    host.prompt(None, &FX.prompts.probe).await.ok();
    assert_eq!(computer.host.fakes.pi.starts(), 2);

    // Not after another check, nor by the next host.
    let snap = host.checked(Host::next_check).await;
    assert_eq!(view(&snap, "node").activity, ToolActivity::Idle);
    assert_eq!(node.updates(), 1);
    host.shutdown().await;
    let mut host = computer.start().await;
    assert_eq!(view(&host.snap(), "node").failure.as_deref(), Some(message));
    let snap = host.checked(Host::first_check).await;
    assert_eq!(view(&snap, "node").activity, ToolActivity::Idle);
    assert_eq!(node.updates(), 1);

    host.change_tool("node", ToolAction::Update);
    waits::until("the update", TIMING.timeout(), || node.updates() == 2).await;
    host.failed("node").await;
    host.wait_ready(RuntimeKind::Pi).await;

    // A newer version is tried, and what failed is forgotten.
    node.publish("2.1.0");
    node.fail_updates(None);
    host.next_check();
    let updated = host
        .wait_tool("node", |t| t.version.as_deref() == Some("2.1.0"))
        .await;
    assert_eq!((updated.failure, node.updates()), (None, 3));
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_password_prompt_is_not_shown_again_until_i_ask() {
    let computer = Computer::new();
    let node = computer.tool("node");
    node.publish(NEW);
    node.fail_updates(Some(FakeFailure::Closed));
    let mut host = computer.start().await;
    host.first_check();
    host.failed("node").await;
    host.wait_ready(RuntimeKind::Pi).await;
    let snap = host.checked(Host::next_check).await;
    assert_eq!(view(&snap, "node").activity, ToolActivity::Idle);
    assert_eq!(node.updates(), 1);
    host.change_tool("node", ToolAction::Update);
    waits::until("the prompt", TIMING.timeout(), || node.updates() == 2).await;
    host.failed("node").await;
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;

    // Nor when EVY starts again. The button of its message asks for it too.
    let mut host = computer.start().await;
    let snap = host.checked(Host::first_check).await;
    assert_eq!(view(&snap, "node").activity, ToolActivity::Idle);
    assert_eq!(node.updates(), 2);
    let message = &snap.messages[0];
    assert_eq!(message.subject, "update:node");
    node.fail_updates(None);
    host.send(Command::AnswerMessage {
        message: message.id.clone(),
        revision: message.revision,
        choice: "ask_again".to_owned(),
    });
    host.updated("node").await;
    assert_eq!(node.updates(), 3);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_model_server_is_stopped_for_its_update_and_managed_again() {
    let official = [ModelStep::Pause, ModelStep::EndServers, ModelStep::Resume];
    for (way, before) in [
        (UpdateWay::Official(Some(Servers::EndBefore)), 2),
        // Homebrew leaves the old server running, which then ends after the update.
        (UpdateWay::Homebrew(Servers::EndAfter), 1),
    ] {
        let computer = Computer::new();
        let ollama = computer.tool("ollama");
        ollama.put(OLD, Source::InstalledByEvy);
        ollama.publish(NEW);
        ollama.updated_by(way.clone());
        let ended = Arc::new(Mutex::new(Vec::new()));
        {
            let (ended, model) = (ended.clone(), computer.model.clone());
            ollama.on_update(move || {
                *ended.lock().unwrap() = model.steps();
                model.say_version(NEW);
            });
        }
        let gate = ollama.hold_updates();
        let mut host = computer.start().await;
        host.first_check();
        let step = "replacing it".to_owned();
        let updating = ModelState::Updating { step };
        let snap = host
            .wait_snap("the model's update", |s| s.model.state == updating)
            .await;
        assert!(matches!(snap.blocked, Some(Blocked::Updating { .. })));
        assert_eq!(snap.runtime.state, RuntimeState::Ready, "Pi runs on");
        gate.notify_one();
        host.updated("ollama").await;
        host.wait_snap("the model", |s| {
            s.model.state == ModelState::Ready && s.blocked.is_none()
        })
        .await;
        assert_eq!(computer.model.steps(), official);
        assert_eq!(*ended.lock().unwrap(), official[..before], "{way:?}");
        assert_eq!(computer.host.fakes.pi.starts(), 1);
        host.shutdown().await;
    }
}

/// An update would end its servers, which are mine.
#[tokio::test]
async fn a_found_ollama_is_not_updated_or_stopped_by_evy_or_from_the_tools_panel() {
    let computer = Computer::new();
    let ollama = computer.tool("ollama");
    ollama.publish(NEW);
    ollama.updated_by(UpdateWay::Homebrew(Servers::EndAfter));
    let mut host = computer.start().await;
    let snap = host.checked(Host::first_check).await;
    let found = view(&snap, "ollama");
    assert_eq!(found.version.as_deref(), Some(OLD));
    assert_eq!(
        (found.update, found.actions),
        (UpdateState::Mine, Vec::new())
    );
    // Not offered, and refused if it is asked for all the same.
    host.change_tool("ollama", ToolAction::Update);
    host.checked(Host::next_check).await;
    assert_eq!((ollama.updates(), computer.model.steps()), (0, Vec::new()));
    assert_eq!(host.snap().blocked, None);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_a_tool_needs_is_updated_before_it() {
    let computer = Computer::new();
    let order = Arc::new(Mutex::new(Vec::new()));
    for name in ["pi-acp", "pi", "hermes", "node"] {
        let tool = computer.tool(name);
        tool.publish(NEW);
        let order = order.clone();
        tool.on_update(move || order.lock().unwrap().push(name));
    }
    let mut host = computer.start().await;
    host.first_check();
    host.updated("pi-acp").await;
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(*order.lock().unwrap(), ["node", "hermes", "pi", "pi-acp"]);
    // Pi runs on while Hermes is updated.
    assert_eq!(computer.host.fakes.pi.starts(), 4);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_an_unused_copy_that_evy_installed_is_removed() {
    let computer = Computer::new();
    computer.tool("node").put(OLD, Source::InstalledByEvy);
    let mut host = computer.start().await;
    for (name, says) in [
        ("node", "EVY uses Node.js, so it does not remove it."),
        ("hermes", "EVY did not install /fake/hermes"),
    ] {
        host.change_tool(name, ToolAction::Remove);
        let refused = host.failed(name).await;
        let failure = refused.failure.unwrap();
        assert!(failure.starts_with(says), "{failure}");
        assert!(refused.program.is_some());
    }

    host.shutdown().await;
    computer.hermes().put(OLD, Source::InstalledByEvy);
    let mut host = computer.start().await;
    host.change_tool("hermes", ToolAction::Remove);
    let gone = host.wait_tool("hermes", |t| t.program.is_none()).await;
    assert_eq!(gone.failure, None);
    let gone = host
        .wait_tool("hermes", |t| t.activity == ToolActivity::Idle)
        .await;
    assert_eq!(gone.actions, [ToolAction::Install]);
    assert_eq!(computer.hermes().program(), None);

    // And it can come back, while Pi goes on.
    host.change_tool("hermes", ToolAction::Install);
    let back = host.wait_tool("hermes", |t| t.program.is_some()).await;
    assert_eq!(back.source, Some(Source::InstalledByEvy));
    assert_eq!(computer.host.fakes.pi.starts(), 2, "one for each host");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn evy_checks_after_it_starts_and_then_at_an_interval_and_when_i_ask() {
    let computer = Computer::new();
    let mut host = computer.start().await;
    assert_eq!(view(&host.snap(), "pi").latest, None);
    host.checked(Host::first_check).await;
    let pi = host.wait_tool("pi", |t| t.latest.is_some()).await;
    assert_eq!(pi.latest.as_deref(), Some(OLD));
    host.checked(Host::next_check).await;
    // The time it is stamped with is another one.
    host.pass_ms(1);
    host.checked(|host| host.send(Command::CheckTools)).await;
    assert_eq!(computer.hermes().checks(), 3);
    assert_eq!(
        computer.hermes().locates(),
        1,
        "every later look only reads"
    );
    host.shutdown().await;
}

/// It might still run from the tool.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nothing_is_updated_under_a_runtime_that_did_not_stop() {
    let computer = Computer::new();
    let node = computer.tool("node");
    node.publish(NEW);
    let mut host = computer.start().await;
    computer.host.fakes.pi.fail_next_stop();
    host.first_check();
    let failure = host.failed("node").await.failure.unwrap();
    let says = "Node.js could not be updated: stopping Pi: ";
    assert!(failure.starts_with(says), "{failure}");
    assert_eq!(node.updates(), 0);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_version_that_cannot_be_looked_up_is_shown_until_it_can() {
    let computer = Computer::new();
    let node = computer.tool("node");
    node.publish_nothing();
    let mut host = computer.start().await;
    let snap = host.checked(Host::first_check).await;
    let node_view = view(&snap, "node");
    assert_eq!((node_view.latest, node_view.checked_at_ms), (None, None));
    let failure = node_view.failure.unwrap();
    let says = "The latest version of Node.js could not be looked up";
    assert!(failure.starts_with(says), "{failure}");
    node.publish(OLD);
    let snap = host.checked(Host::next_check).await;
    assert_eq!(view(&snap, "node").failure, None);
    assert_eq!(view(&snap, "node").update, UpdateState::UpToDate);
    host.shutdown().await;
}

/// What a check learned, and where an updated tool is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_is_known_of_the_tools_that_cannot_be_saved_stops_evy() {
    for table in ["tool_updates", "installed_programs"] {
        let computer = Computer::new();
        computer.tool("node").publish(NEW);
        let mut host = computer.start().await;
        let db = store_file(&computer.host, StartPart::ChatStore);
        let _fault = WriteFault::on(&db, table, &[Write::Insert]);
        host.first_check();
        let failure = host.failure().await;
        assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
        assert_eq!(failure.path, Some(db));
    }
}

/// A path the store cannot hold is a failure of that tool. The chat store works, so EVY goes on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_tool_whose_place_cannot_be_saved_is_shown_as_failed() {
    use std::os::unix::ffi::OsStrExt as _;
    let computer = Computer::new();
    let odd = PathBuf::from(std::ffi::OsStr::from_bytes(b"/fake/\xff/hermes"));
    computer.hermes().move_to(odd.clone());
    let mut host = computer.start().await;
    let failure = host.failed("hermes").await.failure.unwrap();
    assert!(failure.contains("not valid UTF-8"), "{failure}");
    host.wait_logged("saving where hermes is: ").await;
    let saved = |tool| host.store.installed_program(tool).unwrap();
    assert_eq!(saved("node"), computer.tool("node").program());
    assert_eq!(saved("hermes"), None);
    host.plant().await;
    host.shutdown().await;
    assert_eq!(host.observed.failure().await, None);
}

/// Whether or not the preparation succeeded: it may install one program before another fails.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn what_the_preparation_of_a_switch_installs_is_shown() {
    for fails in [false, true] {
        let mut computer = Computer::new();
        computer.tools[4] = FakeTool::new("hermes");
        let mut host = computer.start().await;
        assert_eq!(view(&host.snap(), "hermes").program, None);

        let fake = &computer.host.fakes.hermes;
        if fails {
            fake.fail_next_prepare();
        }
        let gate = fake.hold_next_prepare();
        host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
        waits::until("the preparation", TIMING.timeout(), || fake.prepares() == 1).await;
        computer.hermes().put(OLD, Source::InstalledByEvy);
        gate.notify_one();

        if fails {
            host.wait_rollback().await;
        } else {
            host.wait_ready(RuntimeKind::Hermes).await;
        }
        let hermes = host.wait_tool("hermes", |t| t.program.is_some()).await;
        assert_eq!(hermes.source, Some(Source::InstalledByEvy));
        assert_eq!(computer.hermes().checks(), 0, "a look asks nobody");
        host.shutdown().await;
    }
}
