//! The browser server, which no agent needs to work: what EVY does when it cannot be had, when I stop
//! its install, and when it is gone or there again.

use evy_contracts::parts::{PartId, REPAIR_TEXT};
use evy_host::runtime::fake::FakeAdapter;

use super::*;
use crate::fixes::choices;

const SERVER: &str = "chrome-devtools-mcp";
const NAME: &str = "browser support";
/// What EVY says once it installed it again.
const AGAIN: &str = "EVY installed browser support again. Browser support works again.";

/// How long a preparation of these tests may say nothing.
fn quiet_time() -> Duration {
    Settings::defaults().engine().fixes.silent_timeout / 10
}

impl Computer {
    /// One where the browser server is not there, nor can an agent install it.
    fn without_server() -> Computer {
        let computer = Computer::new();
        computer.server().vanish();
        for agent in [&computer.host.fakes.pi, &computer.host.fakes.hermes] {
            agent.lose_browser_server("npm could not install it");
        }
        computer
    }

    fn server(&self) -> &Arc<FakeTool> {
        &self.tools[5]
    }

    /// Once the manager installs the server, `agent` finds it.
    fn shares_with(&self, agent: &Arc<FakeAdapter>) {
        let agent = agent.clone();
        self.server()
            .on_install(move || agent.find_browser_server());
    }
}

/// Why the agent `kind` has no browser tools, in its row of the parts.
fn row(snap: &HostSnapshot, kind: RuntimeKind) -> Option<String> {
    let part = (snap.parts.iter()).find(|part| part.id == PartId::agent(kind));
    let mut rows = part.unwrap().sub_checks.iter();
    rows.find(|row| row.name == NAME)?.failure.clone()
}

impl Host {
    /// The messages of EVY that say that the browser tools are off.
    fn told_off(&self) -> usize {
        let off = REPAIR_TEXT.browser.off.split('{').next().unwrap();
        let says = |e: &&Event| matches!(e, Event::MessageChanged(m) if m.text.starts_with(off));
        self.seen.iter().filter(says).count()
    }

    /// The launch of `agent` waits for its install of the server, and says so.
    async fn installing_server(&mut self) {
        let step = format!("installing {NAME}: downloading");
        self.wait_snap(&step, |s| s.installing.as_deref() == Some(&step))
            .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_is_gone_is_installed_again_between_my_tasks() {
    let computer = Computer::new();
    let pi = computer.host.fakes.pi.clone();
    let mut host = computer.start().await;
    pi.hold_turns().unwrap();
    let chat = host.begin(None, &FX.prompts.greeting).await;
    computer.server().vanish();
    host.checked(|host| host.send(Command::CheckTools)).await;
    host.wait_tool(SERVER, |tool| tool.program.is_none()).await;
    assert_eq!((computer.server().installs(), pi.starts()), (0, 1));
    pi.release_turns().unwrap();
    let reply = host.finish(&chat).await;
    assert!(reply.error.is_none(), "{reply:?}");
    assert_eq!(host.fixed().await.text, AGAIN);
    // The agent finds it only as it starts.
    waits::until("the next start", TIMING.timeout(), || pi.starts() == 2).await;
    host.wait_ready(RuntimeKind::Pi).await;
    host.prompt(None, &FX.prompts.probe).await.ok();
    assert_eq!((computer.server().installs(), pi.starts()), (1, 2));
    host.shutdown().await;
}

/// EVY gives up on it after one more try, and the agent runs on.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_cannot_be_installed_again_is_told_and_fails_no_agent() {
    let computer = Computer::new();
    let pi = &computer.host.fakes.pi;
    let mut host = computer.start().await;
    computer.server().fail_next_install("npm is not reachable");
    computer.server().vanish();
    host.send(Command::CheckTools);
    let told = host.offers(&["try_again"]).await;
    let trouble = format!("{NAME} is not working: it is not there");
    assert!(told.text.contains(&trouble), "{told:?}");
    let snap = host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(snap.blocked, None);
    host.prompt(None, &FX.prompts.probe).await.ok();
    assert_eq!((computer.server().installs(), pi.starts()), (1, 1));
    // I say so, and it goes better.
    host.press(&told, "try_again");
    host.fixed().await;
    waits::until("the next start", TIMING.timeout(), || pi.starts() == 2).await;
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_server_that_i_bring_after_evy_gave_up_ends_what_waits_for_me() {
    let computer = Computer::new();
    let pi = &computer.host.fakes.pi;
    let mut host = computer.start().await;
    computer.server().fail_next_install("npm is not reachable");
    computer.server().vanish();
    host.send(Command::CheckTools);
    host.offers(&["try_again"]).await;
    computer.server().put(OLD, Source::Found);
    host.send(Command::CheckTools);
    assert_eq!(host.fixed().await.text, "Browser support works again.");
    waits::until("the next start", TIMING.timeout(), || pi.starts() == 2).await;
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn why_the_server_cannot_run_is_told() {
    let computer = Computer::new();
    let mut host = computer.start().await;
    computer.server().fail_looks(Some("it does not run"));
    host.send(Command::CheckTools);
    let told = host.offers(&["try_again"]).await;
    let trouble = format!("{NAME} is not working: it does not run");
    assert!(told.text.contains(&trouble), "{told:?}");
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_starts_again_for_a_server_that_i_brought_myself() {
    let computer = Computer::without_server();
    let pi = &computer.host.fakes.pi;
    let mut host = computer.start().await;
    host.wait_tool(SERVER, |tool| tool.program.is_none()).await;
    assert!(row(&host.snap(), RuntimeKind::Pi).is_some());
    computer.server().put(OLD, Source::Found);
    pi.find_browser_server();
    host.send(Command::CheckTools);
    waits::until("the next start", TIMING.timeout(), || pi.starts() == 2).await;
    let snap = host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(row(&snap, RuntimeKind::Pi), None);
    host.prompt(None, &FX.prompts.probe).await.ok();
    assert_eq!((snap.messages.len(), host.told_off()), (0, 1));
    host.shutdown().await;
}

/// The manager has a copy that the agent does not find: one start for it is enough.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_does_not_find_the_server_that_is_there_is_not_started_for_ever() {
    let computer = Computer::without_server();
    let pi = &computer.host.fakes.pi;
    let mut host = computer.start().await;
    host.wait_tool(SERVER, |tool| tool.program.is_none()).await;
    computer.server().put(OLD, Source::Found);
    host.send(Command::CheckTools);
    waits::until("the next start", TIMING.timeout(), || pi.starts() == 2).await;
    host.wait_ready(RuntimeKind::Pi).await;
    host.checked(|host| host.send(Command::CheckTools)).await;
    host.prompt(None, &FX.prompts.probe).await.ok();
    assert_eq!(pi.starts(), 2);
    assert_eq!(computer.server().installs(), 0);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_on_the_install_of_the_server_starts_the_agent_without_it_until_i_say_so() {
    let computer = Computer::without_server();
    let pi = computer.host.fakes.pi.clone();
    let _never = pi.hold_browser_server_install();
    let mut host = computer.start_unseen(Opts::default());
    host.installing_server().await;
    // Twice, as a double click: only the server's install is there to stop.
    host.send(Command::StopInstall);
    host.send(Command::StopInstall);
    let snap = host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(snap.installing, None);
    let held = host.offers(&["go_on"]).await;
    let text = format!("I stopped the install of {NAME}. EVY can’t use it until it is installed.");
    assert_eq!(held.text, text);
    let holds = json!([{"tool": SERVER, "why": "stopped"}]);
    assert_eq!(start::local_file(&computer.host)["holds"], holds);
    host.prompt(None, &FX.prompts.probe).await.ok();
    assert_eq!(host.told_off(), 0, "its message says it, with a button");

    // The next start does not try it.
    host.send(Command::RestartRuntime);
    waits::until("the next start", TIMING.timeout(), || pi.starts() == 2).await;
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!((pi.browser_server_installs(), pi.prepares()), (1, 2));

    computer.shares_with(&pi);
    host.press(&held, "go_on");
    assert_eq!(host.fixed().await.text, AGAIN);
    waits::until("the start with it", TIMING.timeout(), || pi.starts() == 3).await;
    let snap = host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(row(&snap, RuntimeKind::Pi), None);
    assert_eq!(start::local_file(&computer.host)["holds"], json!([]));
    host.shutdown().await;
}

/// The install would go on for ever: only it ends, and the agent it is for starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_install_of_the_server_that_goes_quiet_ends_alone() {
    let computer = Computer::without_server();
    let pi = &computer.host.fakes.pi;
    let _never = pi.hold_browser_server_install();
    let mut host = computer.start_unseen(Opts::tuned(|o| {
        o.timing.fixes.silent_timeout = quiet_time();
    }));
    host.installing_server().await;
    host.clock.advance(quiet_time() * 2);
    let snap = host.wait_ready(RuntimeKind::Pi).await;
    let minutes = (quiet_time().as_secs() / 60).to_string();
    let silent = fill(&REPAIR_TEXT.fix.record.silent, &[("minutes", &minutes)]);
    assert_eq!(row(&snap, RuntimeKind::Pi), Some(silent));
    assert_eq!((pi.prepares(), pi.starts()), (1, 1));
    host.shutdown().await;
}

/// Hermes itself does not run from Node.js: a stopped install of it is about the browser tools.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_held_node_leaves_hermes_running() {
    let computer = Computer::new();
    let layout = DataLayout::new(&computer.host.dir);
    std::fs::create_dir_all(&computer.host.dir).unwrap();
    let holds = json!([{"tool": "node", "why": "stopped"}]);
    let local = json!({"stores": {}, "drafts": [], "computers": [], "holds": holds});
    std::fs::write(layout.local_file(), local.to_string()).unwrap();
    computer.tool("node").vanish();
    computer.server().vanish();
    let hermes = &computer.host.fakes.hermes;
    hermes.lose_browser_server("it needs Node.js");
    let mut host = computer.start_unseen(Opts {
        runtime: Some(RuntimeKind::Hermes),
        ..Opts::default()
    });
    host.wait_ready(RuntimeKind::Hermes).await;
    let held = host.offers(&["go_on"]).await;
    assert!(held.text.contains(NAME), "{held:?}");
    assert_eq!(choices(&held), ["go_on"]);
    host.prompt(None, &FX.prompts.probe).await.ok();
    assert_eq!(host.told_off(), 0, "its message says it, with a button");
    host.shutdown().await;
}

/// The agent is started again, and only the install of the server is in the way.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stop_on_a_fix_of_the_agent_ends_only_the_install_of_the_server() {
    let computer = Computer::without_server();
    let pi = &computer.host.fakes.pi;
    computer.tool("pi-acp").put(OLD, Source::InstalledByEvy);
    pi.fail_next_starts(1);
    let first = pi.hold_browser_server_install();
    start::ran_before(&computer.host);
    let mut host = computer.start_unseen(Opts::default());
    host.installing_server().await;
    let _never = pi.hold_browser_server_install();
    first.notify_one();
    waits::until("the install of the fix", TIMING.timeout(), || {
        pi.browser_server_installs() == 2
    })
    .await;
    let message = host.offers(&["stop"]).await;
    assert_eq!(message.subject, "agent.pi");
    host.press(&message, "stop");
    host.wait_ready(RuntimeKind::Pi).await;
    let holds = json!([{"tool": SERVER, "why": "stopped"}]);
    assert_eq!(start::local_file(&computer.host)["holds"], holds);
    host.shutdown().await;
}
