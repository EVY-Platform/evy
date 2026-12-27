//! The browser tools: what their calls come to when what they need is not there.

use std::sync::atomic::{AtomicBool, AtomicUsize};

use async_trait::async_trait;
use evy_contracts::messages::EvyMessage;
use evy_contracts::parts::{FixKind, REPAIR_TEXT};
use evy_host::deps::progress::ProgressSink;
use evy_host::engine::{Applies, FixFailed, FixHandler, FixWork, Need, ToolNeed};
use evy_host::runtime::fake::FakeAdapter;
use tokio::sync::{Notify, Semaphore};

use super::*;
use crate::fixes::{STOP, choices, fixed, fixes_in};
use crate::pausing::paused_text;
use crate::start::local_file;

const BY_HAND: &str = "Install one and ask again";
const STOPPED: &str = "I stopped the install of Chrome. EVY can’t use it until it is installed.";

/// The browsers of a computer that has none, until one is installed.
#[derive(Debug, Default)]
struct Shelf {
    there: AtomicBool,
    /// EVY has none to install, and says this.
    by_hand: Option<&'static str>,
    /// The next install fails for this.
    fails: Mutex<Option<&'static str>>,
    /// Each install waits for this.
    gate: Notify,
    looks: AtomicUsize,
    /// Looks wait until this closes, when it is there.
    held: Option<Semaphore>,
    installs: AtomicUsize,
}

#[async_trait]
impl ToolNeed for Shelf {
    fn missing(&self) -> Option<String> {
        let there = self.there.load(Ordering::SeqCst);
        (!there).then(|| REPAIR_TEXT.browser.missing.clone())
    }

    async fn check(&self) -> Result<(), String> {
        self.looks.fetch_add(1, Ordering::SeqCst);
        if let Some(held) = &self.held {
            held.acquire().await.unwrap_err();
        }
        self.missing().map_or(Ok(()), Err)
    }
}

#[async_trait]
impl FixWork for Shelf {
    fn applies(&self) -> Applies {
        (self.by_hand).map_or(Applies::Yes, |text| Applies::TellMe(text.to_owned()))
    }

    async fn run(&self, progress: ProgressSink) -> Result<(), FixFailed> {
        self.installs.fetch_add(1, Ordering::SeqCst);
        progress.report("downloading it");
        self.gate.notified().await;
        if let Some(why) = self.fails.lock().unwrap().take() {
            let reason = why.to_owned();
            return Err(FixFailed { reason, held: None });
        }
        self.there.store(true, Ordering::SeqCst);
        Ok(())
    }
}

impl Shelf {
    /// Looks wait for [`Bare::looks_end`].
    fn looking_long() -> Shelf {
        Shelf {
            held: Some(Semaphore::new(0)),
            ..Shelf::default()
        }
    }
}

/// A computer without a browser, and the host on it.
struct Bare {
    fixture: HostFixture,
    shelf: Arc<Shelf>,
}

impl Bare {
    fn new(shelf: Shelf) -> Bare {
        let bare = Bare {
            fixture: HostFixture::new(),
            shelf: Arc::new(shelf),
        };
        for agent in bare.agents() {
            agent.has_browser(false);
            agent.hold_turns().unwrap();
        }
        bare
    }

    fn agents(&self) -> [&Arc<FakeAdapter>; 2] {
        [&self.fixture.fakes.pi, &self.fixture.fakes.hermes]
    }

    fn agent(&self, kind: RuntimeKind) -> &Arc<FakeAdapter> {
        let [pi, hermes] = self.agents();
        match kind {
            RuntimeKind::Pi => pi,
            RuntimeKind::Hermes => hermes,
        }
    }

    /// The start is a large future: boxed, so each caller's own stays small.
    async fn ready_on(&self, kind: RuntimeKind) -> Host {
        self.ready_with(Opts {
            runtime: Some(kind),
            ..Opts::default()
        })
        .await
    }

    async fn ready_with(&self, opts: Opts) -> Host {
        let opts = self.needing_one(opts);
        Box::pin(Host::ready(&self.fixture.dir, &self.fixture.fakes, opts)).await
    }

    fn needing_one(&self, mut opts: Opts) -> Opts {
        opts.hooks.needs = vec![Need {
            tool: "browser".to_owned(),
            name: "Chrome".to_owned(),
            kind: FixKind::Install,
            handler: FixHandler::Work(self.shelf.clone()),
            need: self.shelf.clone(),
        }];
        opts
    }

    fn installs(&self) -> usize {
        self.shelf.installs.load(Ordering::SeqCst)
    }

    fn looks(&self) -> usize {
        self.shelf.looks.load(Ordering::SeqCst)
    }

    /// The looks that wait end, and none waits any more.
    fn looks_end(&self) {
        self.shelf.held.as_ref().unwrap().close();
    }

    /// I install one myself, or the install of EVY ends.
    fn brings_one(&self) {
        for agent in self.agents() {
            agent.has_browser(true);
        }
    }

    fn i_install_one(&self) {
        self.shelf.there.store(true, Ordering::SeqCst);
        self.brings_one();
    }

    fn install_ends(&self) {
        self.brings_one();
        self.shelf.gate.notify_one();
    }

    fn release_turns(&self) {
        for agent in self.agents() {
            agent.release_turns().unwrap();
        }
    }
}

/// The agent of the task that `hook` belongs to calls for a page, and is refused for `why`.
async fn refused(hook: &Hook, why: &str) {
    let page = hook.check("page", call("list_pages")).await;
    assert!(denied(&page, reason(why)), "{page}");
}

impl Host {
    /// The task in `chat`, which was paused, goes on in an agent whose browser tools work.
    async fn browses(&mut self, chat: &str) {
        self.goes_on(chat).await;
        let hook = self.hook(self.snap().runtime.session_id.unwrap());
        hook.list_pages("page").await;
    }

    /// The agent that the pause started again is up, and found no browser either.
    async fn agent_is_up(&mut self) {
        let up = |s: &HostSnapshot| s.blocked.is_none() && s.runtime.agent.is_some();
        self.wait_snap("the agent is up", up).await;
    }

    /// The message about the install, which waits for me to stop it.
    async fn installing_chrome(&mut self) -> EvyMessage {
        let step = "Installing Chrome: downloading it";
        self.fix("the install of Chrome", |m| {
            m.progress.as_deref() == Some(step) && choices(m) == [STOP]
        })
        .await
    }
}

#[tokio::test]
async fn hooks_a_browser_call_with_no_browser_pauses_installs_and_carries_on() {
    for kind in RuntimeKind::ALL {
        let bare = Bare::new(Shelf::default());
        let mut host = bare.ready_on(kind).await;
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        refused(&hook, "paused").await;
        host.paused(&chat).await;
        let missing = &REPAIR_TEXT.browser.missing;
        assert_eq!(host.said_in(&chat).await, [paused_text(missing)]);
        let message = host.installing_chrome().await;
        assert_eq!(message.conversation_id, chat);
        let working = fill(&REPAIR_TEXT.fix.working, &[("trouble", missing)]);
        assert_eq!(message.text, working);
        host.agent_is_up().await;

        bare.install_ends();
        assert_eq!(host.fixed().await.text, fixed(FixKind::Install, "Chrome"));
        host.browses(&chat).await;
        // Once for the pause, and once to find what came during it.
        assert_eq!((bare.installs(), bare.agent(kind).starts()), (1, 3));
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

#[tokio::test]
async fn hooks_a_scheduled_browser_call_gets_the_same_install() {
    let bare = Bare::new(Shelf::default());
    let mut host = bare.ready_on(RuntimeKind::Pi).await;
    let chat = scheduled_turn(&mut host).await.conversation_id;
    let hook = host.hook_for(&chat).await;
    refused(&hook, "paused").await;
    host.installing_chrome().await;
    bare.install_ends();
    host.browses(&chat).await;
    bare.release_turns();
    host.wait_event(|e| matches!(e, Event::TurnFinished { .. }))
        .await;
    host.shutdown().await;
}

#[tokio::test]
async fn hooks_two_browser_calls_at_once_both_count_as_not_started() {
    let bare = Bare::new(Shelf::looking_long());
    let mut host = bare.ready_on(RuntimeKind::Pi).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let calls = [("one", "list_pages"), ("two", "public_page")];
    let asked = calls.map(|(id, tool)| hook.ask(id, call(tool)));
    wait_until("both calls wait", || bare.looks() == 2).await;
    bare.looks_end();
    for reply in asked {
        let reply = reply.await.unwrap().unwrap();
        assert!(denied(&reply, reason("paused")), "{reply}");
    }
    host.installing_chrome().await;
    bare.install_ends();
    host.browses(&chat).await;
    assert_eq!(bare.installs(), 1);
    // The agent repeats what it was told.
    bare.release_turns();
    let told = host.finish(&chat).await.ok().to_owned();
    for (_, tool) in calls {
        let name = call(tool)["tool"].as_str().unwrap();
        assert!(
            told.contains(&format!("{name}\n")) || told.ends_with(name),
            "{told}"
        );
    }
    host.shutdown().await;
}

/// EVY has a browser that the agent does not find: one start for it is enough.
#[tokio::test]
async fn hooks_an_agent_that_never_finds_the_browser_is_not_started_for_ever() {
    let bare = Bare::new(Shelf::default());
    let mut host = bare.ready_on(RuntimeKind::Pi).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    refused(&hook, "paused").await;
    host.agent_is_up().await;
    bare.shelf.gate.notify_one();
    host.goes_on(&chat).await;
    assert_eq!(
        (bare.installs(), bare.agent(RuntimeKind::Pi).starts()),
        (1, 3)
    );
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn hooks_a_task_i_stop_while_evy_looks_for_a_browser_installs_none() {
    let bare = Bare::new(Shelf::looking_long());
    let mut host = bare.ready_on(RuntimeKind::Pi).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let asked = hook.ask("page", call("list_pages"));
    wait_until("the look", || bare.looks() == 1).await;
    assert!(host.stop(&chat).await.cancelled);
    bare.looks_end();
    let reply = asked.await.unwrap().unwrap();
    assert!(denied(&reply, reason("no_active_turn")), "{reply}");
    bare.release_turns();
    host.prompt(None, &FX.prompts.probe).await.ok();
    assert_eq!((fixes_in(&host.snap()), bare.installs()), (vec![], 0));
    host.shutdown().await;
}

#[tokio::test]
async fn hooks_a_look_for_a_browser_that_never_ends_refuses_only_its_call() {
    let bare = Bare::new(Shelf::looking_long());
    let opts = Opts::tuned(|o| o.timing.tools.observe_wait = TIMING.poll());
    let mut host = bare.ready_with(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    refused(&hook, "unavailable").await;
    bare.release_turns();
    let ended = host.finish(&chat).await;
    assert!(ended.error.is_none(), "{ended:?}");
    assert_eq!(bare.installs(), 0);
    host.shutdown().await;
}

#[tokio::test]
async fn hooks_a_browser_i_installed_myself_is_found_without_an_install() {
    // Also where EVY has none to install.
    for (kind, by_hand) in [
        (RuntimeKind::Pi, None),
        (RuntimeKind::Hermes, Some(BY_HAND)),
    ] {
        let bare = Bare::new(Shelf {
            by_hand,
            ..Shelf::default()
        });
        let mut host = bare.ready_on(kind).await;
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        bare.i_install_one();
        refused(&hook, "paused").await;
        host.browses(&chat).await;
        let there = fill(
            &REPAIR_TEXT.browser.there,
            &[("agent", kind.display_name())],
        );
        assert_eq!(host.said_in(&chat).await[0], paused_text(&there));
        assert_eq!((bare.installs(), bare.agent(kind).starts()), (0, 2));
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

#[tokio::test]
async fn hooks_a_browser_call_with_no_installer_ends_the_turn_with_instructions() {
    for kind in RuntimeKind::ALL {
        let bare = Bare::new(Shelf {
            by_hand: Some(BY_HAND),
            ..Shelf::default()
        });
        let mut host = bare.ready_on(kind).await;
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        refused(&hook, "no_browser").await;
        bare.release_turns();
        let ended = host.finish(&chat).await;
        assert_eq!(ended.error, Some(format!("{BY_HAND}.")));
        // Nothing else is affected.
        host.prompt(None, &FX.prompts.probe).await.ok();
        assert_eq!(fixes_in(&host.snap()), []);
        assert_eq!((bare.installs(), bare.agent(kind).starts()), (0, 1));
        host.shutdown().await;
    }
}

#[tokio::test]
async fn hooks_a_stopped_chrome_install_ends_its_task_and_is_not_tried_again() {
    let bare = Bare::new(Shelf::default());
    let mut host = bare.ready_on(RuntimeKind::Pi).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    refused(&hook, "paused").await;
    let message = host.installing_chrome().await;
    host.press(&message, STOP);
    assert_eq!(host.finish(&chat).await.error.as_deref(), Some(STOPPED));
    let held = json!([{"tool": "browser", "why": "stopped"}]);
    assert_eq!(local_file(&bare.fixture)["holds"], held);

    // A later call ends its task with the same words, and nothing is tried.
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    refused(&hook, "unavailable").await;
    bare.release_turns();
    assert_eq!(host.finish(&chat).await.error.as_deref(), Some(STOPPED));
    assert_eq!(bare.installs(), 1);

    let message = host.offers(&["go_on"]).await;
    assert_eq!(message.buttons[0].label, "Install now");
    host.press(&message, "go_on");
    host.installing_chrome().await;
    assert_eq!(local_file(&bare.fixture)["holds"], json!([]));
    bare.install_ends();
    assert_eq!(host.fixed().await.text, fixed(FixKind::Install, "Chrome"));
    assert_eq!(bare.installs(), 2);
    host.shutdown().await;
}

/// The browser I install by hand after my Stop or a failed install ends what waits for me: at the next
/// start of the agent, or at the next call that needs one.
#[tokio::test]
async fn hooks_a_browser_i_installed_afterwards_ends_what_waits_for_me() {
    for (restarts, stops) in [(true, true), (false, true), (true, false), (false, false)] {
        let bare = Bare::new(Shelf::default());
        let mut host = bare.ready_on(RuntimeKind::Pi).await;
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        refused(&hook, "paused").await;
        let message = host.installing_chrome().await;
        if stops {
            host.press(&message, STOP);
        } else {
            *bare.shelf.fails.lock().unwrap() = Some("the disk is full");
            bare.shelf.gate.notify_one();
        }
        host.finish(&chat).await;
        if restarts {
            bare.i_install_one();
            host.send(Command::RestartRuntime);
            assert_eq!(host.fixed().await.text, "Chrome works again.");
        } else {
            let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
            bare.i_install_one();
            refused(&hook, "paused").await;
            assert_eq!(host.fixed().await.text, "Chrome works again.");
            host.browses(&chat).await;
            assert!(host.stop(&chat).await.cancelled);
        }
        assert_eq!(local_file(&bare.fixture)["holds"], json!([]));
        assert_eq!(bare.installs(), 1);
        host.shutdown().await;
    }
}

#[tokio::test]
async fn hooks_a_chrome_install_that_fails_ends_its_task_and_says_why() {
    let bare = Bare::new(Shelf::default());
    *bare.shelf.fails.lock().unwrap() = Some("the disk is full");
    let mut host = bare.ready_on(RuntimeKind::Pi).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    refused(&hook, "paused").await;
    host.installing_chrome().await;
    bare.shelf.gate.notify_one();
    let told = host.offers(&["try_again"]).await;
    let details = told.details.as_deref().unwrap();
    assert!(details.contains("the disk is full"), "{details}");
    assert_eq!(host.finish(&chat).await.error, Some(told.text));
    assert_eq!(host.wait_ready(RuntimeKind::Pi).await.blocked, None);
    host.shutdown().await;
}

/// The task I stop needs no browser any more, and the next one does: the install goes on, once.
#[tokio::test]
async fn hooks_a_chrome_install_goes_on_after_i_stop_its_task_and_change_the_agent() {
    let bare = Bare::new(Shelf::default());
    let mut host = bare.ready_on(RuntimeKind::Pi).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    refused(&hook, "paused").await;
    host.installing_chrome().await;
    host.agent_is_up().await;
    assert!(host.stop(&chat).await.cancelled);
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_ready(RuntimeKind::Hermes).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    refused(&hook, "paused").await;
    host.paused(&chat).await;
    bare.install_ends();
    assert_eq!(host.fixed().await.text, fixed(FixKind::Install, "Chrome"));
    host.browses(&chat).await;
    assert_eq!(bare.installs(), 1);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// The task starts again with EVY, and ends with the reason: what was in hand is not tried twice without
/// my word.
#[tokio::test]
async fn hooks_an_evy_that_closed_during_the_chrome_install_says_so() {
    let bare = Bare::new(Shelf::default());
    let mut host = bare.ready_on(RuntimeKind::Pi).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    refused(&hook, "paused").await;
    host.installing_chrome().await;
    host.shutdown().await;
    drop(host);

    let opts = bare.needing_one(Opts::default());
    let mut host = Host::start(&bare.fixture.dir, &bare.fixture.fakes, opts);
    assert_eq!(host.wait_started().await.0, chat);
    host.goes_on(&chat).await;
    let hook = host.hook(host.snap().runtime.session_id.unwrap());
    refused(&hook, "unavailable").await;
    bare.release_turns();
    let told = host.offers(&["try_again"]).await;
    assert_eq!(host.finish(&chat).await.error, Some(told.text.clone()));
    assert_eq!(bare.installs(), 1);
    host.press(&told, "try_again");
    host.installing_chrome().await;
    bare.install_ends();
    assert_eq!(host.fixed().await.text, fixed(FixKind::Install, "Chrome"));
    host.shutdown().await;
}

/// Without a browser each agent starts and works. Only a call of a browser tool looks for one.
#[tokio::test]
async fn hooks_a_start_never_attaches_to_the_browser() {
    for kind in RuntimeKind::ALL {
        let bare = Bare::new(Shelf::default());
        let mut host = bare.ready_on(kind).await;
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        // Without an id it is refused at once, though not for want of a browser.
        let read = hook.check("", call("workspace_read")).await;
        assert!(denied(&read, reason("repeated_call")), "{read}");
        assert!(host.stop(&chat).await.cancelled);
        bare.release_turns();
        host.prompt(None, &FX.prompts.probe).await.ok();
        assert_eq!(host.snap().blocked, None);
        assert_eq!(fixes_in(&host.snap()), []);
        assert_eq!((bare.looks(), bare.installs()), (0, 0));
        host.shutdown().await;
    }
}

#[tokio::test]
async fn hooks_a_browser_call_without_the_server_is_refused_with_its_reason() {
    for kind in RuntimeKind::ALL {
        let fixture = HostFixture::new();
        for fake in [&fixture.fakes.pi, &fixture.fakes.hermes] {
            fake.lose_browser_server("npm could not install it");
            fake.hold_turns().unwrap();
        }
        let mut host = fixture.ready_on(kind).await;
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        let page = hook.check("page", call("list_pages")).await;
        assert!(denied(&page, reason("no_browser_tools")), "{page}");
        // The task goes on without them.
        for fake in [&fixture.fakes.pi, &fixture.fakes.hermes] {
            fake.release_turns().unwrap();
        }
        let ended = host.finish(&chat).await;
        assert!(ended.error.is_none(), "{ended:?}");
        host.shutdown().await;
    }
}

/// What the server of a browser that waits for my Allow says after its 60 seconds.
const TIMED_OUT: &str = "Error: timed out waiting for the browser connection to be established";

/// Chrome's own prompt is no broken part: EVY tells me what to click, and repairs nothing.
#[tokio::test]
async fn hooks_chromes_allow_prompt_is_waiting_for_me() {
    let [first, _, waiting] = FirstStep::each();
    let failed = Outcome::Failed;
    for kind in RuntimeKind::ALL {
        let bare = Bare::new(Shelf::default());
        bare.i_install_one();
        let mut host = bare.ready_on(kind).await;
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        for id in ["first", "again"] {
            waiting.report(&hook, kind, id, failed, TIMED_OUT).await;
        }
        // The two steps are told apart, and each is shown.
        let unreachable = format!("Error: {}", first.marker);
        first
            .report(&hook, kind, "unreachable", failed, &unreachable)
            .await;
        let snap = host.snap();
        assert_eq!((snap.blocked.clone(), fixes_in(&snap)), (None, vec![]));
        bare.release_turns();
        let ended = host.finish(&chat).await;
        assert!(ended.error.is_none(), "{ended:?}");
        assert_eq!((waiting.shown(&host), first.shown(&host)), (1, 1));
        assert_eq!((bare.installs(), bare.agent(kind).starts()), (0, 1));
        host.shutdown().await;
    }
}

/// Nobody is there to click.
#[tokio::test]
async fn hooks_a_scheduled_turn_ends_when_chrome_waits_for_me() {
    let [first, _, waiting] = FirstStep::each();
    let kind = RuntimeKind::Pi;
    let bare = Bare::new(Shelf::default());
    bare.i_install_one();
    let mut host = bare.ready_on(kind).await;
    let chat = scheduled_turn(&mut host).await.conversation_id;
    let hook = host.hook_for(&chat).await;
    let unreachable = format!("Error: {}", first.marker);
    first
        .report(&hook, kind, "unreachable", Outcome::Failed, &unreachable)
        .await;
    // That one leaves the task to go on.
    waiting
        .report(&hook, kind, "waits", Outcome::Failed, TIMED_OUT)
        .await;
    bare.release_turns();
    let failed = |e: &Event| matches!(e, Event::TurnFailed { .. } | Event::TurnFinished { .. });
    let Event::TurnFailed { error, .. } = host.wait_event(failed).await else {
        panic!("it goes on");
    };
    assert_eq!(error, waiting.text);
    host.shutdown().await;
}

/// A step of a turn I stopped may tell its end late: the next task has nothing to do with it.
#[tokio::test]
async fn hooks_a_late_word_of_chromes_prompt_leaves_the_next_task_alone() {
    let [.., waiting] = FirstStep::each();
    let kind = RuntimeKind::Pi;
    let bare = Bare::new(Shelf::default());
    bare.i_install_one();
    let mut host = bare.ready_on(kind).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let late = hook.check("late", call("list_pages")).await;
    assert!(allowed(&late), "{late}");
    assert!(host.stop(&chat).await.cancelled);

    let next = scheduled_turn(&mut host).await.conversation_id;
    host.hook_for(&next).await;
    let failed = Outcome::Failed;
    let result = FirstStep::result(kind, failed, TIMED_OUT);
    let told = (hook.report_with(&late, &json!(failed), Some(&result))).await;
    assert!(told.is_some());
    bare.release_turns();
    let ended = |e: &Event| matches!(e, Event::TurnFailed { .. } | Event::TurnFinished { .. });
    let end = host.wait_event(ended).await;
    assert!(matches!(end, Event::TurnFinished { .. }), "{end:?}");
    assert_eq!(waiting.shown(&host), 0);
    host.shutdown().await;
}
