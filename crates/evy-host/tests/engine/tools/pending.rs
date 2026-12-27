//! What becomes of an update that is made: the check of the agent that runs from it accepts it, or its
//! earlier version is put back.

use evy_contracts::messages::{EvyMessage, MessageKind};
use evy_contracts::parts::{FixKind, REPAIR_TEXT};
use evy_host::deps::provider::WentBack;
use evy_host::runtime::fake::FakeOpen;
use evy_test_support::processes::kill;

use super::*;
use crate::fixes::{failed, line, record};
use crate::parts::limit;
use crate::settings::limited;

/// What I read when `label` went back to the version before.
pub(in super::super) fn back_to_old(label: &str) -> String {
    format!(
        "{label} {NEW} doesn't work with EVY, so EVY went back to {label} {OLD}. It will try again \
         when a newer version is out."
    )
}

pub(in super::super) fn put_back() -> FakeSettled {
    let [new, old] = [NEW, OLD].map(str::to_owned);
    FakeSettled::PutBack(WentBack { new, old })
}

pub(in super::super) fn accepted() -> FakeSettled {
    FakeSettled::Accepted(NEW.to_owned())
}

impl Computer {
    /// The hook of the next `starts` of Pi after an update of its adapter does not attach.
    fn breaks_pi(&self, starts: usize) {
        let pi = self.host.fakes.pi.clone();
        (self.tool("pi-acp")).on_update(move || pi.end_check_as(&vec![FakeOpen::Die; starts]));
    }

    async fn settled(&self, name: &str) -> Vec<FakeSettled> {
        let tool = self.tool(name);
        waits::until("the update to be settled", TIMING.timeout(), || {
            !tool.settled().is_empty()
        })
        .await;
        tool.settled()
    }
}

impl Host {
    /// The next message of `kind` that is over.
    async fn told(&mut self, kind: MessageKind) -> EvyMessage {
        let over = |e: &Event| matches!(e, Event::MessageChanged(m) if m.kind == kind && !m.open);
        let Event::MessageChanged(message) = self.wait_event(over).await else {
            unreachable!()
        };
        message
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_is_accepted_once_the_hook_attached() {
    let computer = Computer::new();
    let (pi, adapter) = (&computer.host.fakes.pi, computer.tool("pi-acp"));
    let mut host = computer.start().await;
    adapter.publish(NEW);
    pi.hold_check().unwrap();
    host.first_check();
    waits::until("the start", TIMING.timeout(), || pi.starts() == 2).await;
    host.wait_tool("pi-acp", |t| t.version.as_deref() == Some(NEW))
        .await;
    assert_eq!(adapter.pending_version().as_deref(), Some(NEW));
    assert_eq!(adapter.settled(), []);
    pi.release_check().unwrap();
    assert_eq!(computer.settled("pi-acp").await, [accepted()]);
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!((pi.starts(), adapter.updates()), (2, 1));
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_whose_hook_does_not_attach_is_put_back_once_and_names_both_versions() {
    let computer = Computer::new();
    let adapter = computer.tool("pi-acp");
    computer.breaks_pi(1);
    adapter.publish(NEW);
    let mut host = computer.start().await;
    host.first_check();
    let message = host.told(MessageKind::Fix).await;
    let told = back_to_old("Pi's ACP adapter");
    assert_eq!(message.text, told);
    assert_eq!(adapter.settled(), [put_back()]);
    host.wait_ready(RuntimeKind::Pi).await;
    let view = host.wait_tool("pi-acp", |t| t.failure.is_some()).await;
    assert_eq!(view.failure, Some(told));
    assert_eq!(view.version.as_deref(), Some(OLD));

    // Not again by itself, and a newer version is another one.
    let snap = host.checked(Host::next_check).await;
    assert_eq!(view_of(&snap).activity, ToolActivity::Idle);
    assert_eq!(adapter.updates(), 1);
    computer.breaks_pi(0);
    adapter.publish("2.1.0");
    host.next_check();
    let newer = |t: &ToolView| t.version.as_deref() == Some("2.1.0") && t.failure.is_none();
    host.wait_tool("pi-acp", newer).await;
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

/// A check for new versions that was in hand when Pi broke ends before its update is put back.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_that_waits_to_be_put_back_outlives_a_check_for_new_versions() {
    let computer = Computer::new();
    let (pi, adapter) = (&computer.host.fakes.pi, computer.tool("pi-acp"));
    let mut host = computer.start().await;
    adapter.leave_pending(OLD, NEW, Source::Found);
    host.checked(|host| host.send(Command::CheckTools)).await;
    let (gate, checks) = (adapter.hold_next_check(), adapter.checks());
    host.send(Command::CheckTools);
    wait_until("the next check", || adapter.checks() == checks + 1).await;
    pi.end_check_as(&[FakeOpen::Die]);
    host.send(Command::RestartRuntime);
    let doing = &REPAIR_TEXT.fix.of(FixKind::PutBack).doing;
    let doing = fill(doing, &[("name", "Pi")]);
    host.wait_snap("the fix waits", |s| {
        let progress = s.messages.iter().filter_map(|m| m.progress.as_ref());
        progress.into_iter().any(|p| p.contains(&doing))
    })
    .await;
    assert_eq!(adapter.settled(), []);
    gate.notify_one();
    let message = host.told(MessageKind::Fix).await;
    assert_eq!(message.text, back_to_old("Pi's ACP adapter"));
    assert_eq!(adapter.settled(), [put_back()]);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

/// EVY ends in the middle of the way back, so nothing told how it ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_version_evy_was_going_back_from_is_not_brought_again() {
    let computer = Computer::new();
    let adapter = computer.tool("pi-acp");
    computer.breaks_pi(1);
    adapter.publish(NEW);
    let _never = adapter.hold_next_put_back();
    let mut host = computer.start().await;
    host.first_check();
    let goes_back = |t: &ToolView| matches!(&t.activity, ToolActivity::GoingBack { step } if step == "putting it back");
    host.wait_tool("pi-acp", goes_back).await;
    host.kill().await;
    drop(host);

    let mut host = computer.start().await;
    let snap = host.checked(Host::first_check).await;
    assert_eq!(view_of(&snap).update, UpdateState::Available);
    assert_eq!(view_of(&snap).activity, ToolActivity::Idle);
    assert_eq!(adapter.updates(), 1);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_that_cannot_be_put_back_says_why() {
    for works_after_all in [false, true] {
        let computer = Computer::new();
        let (pi, adapter) = (&computer.host.fakes.pi, computer.tool("pi-acp"));
        computer.breaks_pi(if works_after_all { 1 } else { 2 });
        adapter.publish(NEW);
        adapter.fail_next_put_back("the disk is full");
        let mut host = computer.start().await;
        host.first_check();
        if works_after_all {
            // Nothing was put back, so EVY does not say that it was.
            let message = host.told(MessageKind::Fix).await;
            assert_eq!(message.text, "Pi works again.");
        } else {
            let told = host.offers(&["try_again"]).await;
            let why = failed("the disk is full");
            assert_eq!(record(&told)[2], line(FixKind::PutBack, &why));
        }
        let failure = view_of(&host.snap()).failure.unwrap();
        let says = "Pi's ACP adapter doesn't work with EVY since its last update, and the earlier \
                    version could not be put back: the disk is full.";
        assert_eq!(failure, says);
        assert_eq!(pi.starts(), 3, "as EVY started, on the update and after it");
        host.shutdown().await;
    }
}

fn view_of(snap: &HostSnapshot) -> ToolView {
    view(snap, "pi-acp")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_copy_put_back_is_checked_too() {
    let computer = Computer::new();
    let (pi, adapter) = (&computer.host.fakes.pi, computer.tool("pi-acp"));
    adapter.publish(NEW);
    computer.breaks_pi(2);
    let mut host = computer.start().await;
    host.first_check();
    let told = host
        .wait_snap("what EVY tells", |s| {
            let failed = matches!(s.runtime.state, RuntimeState::Failed { .. });
            failed && s.messages.iter().any(|m| m.text.contains("What EVY tried"))
        })
        .await;
    assert_eq!(adapter.settled(), [put_back()]);
    // Once as EVY started, on the update and on the copy put back.
    assert_eq!(pi.starts(), 3);
    let message = &told.messages[0];
    assert!(
        message.text.contains("put back the earlier Pi"),
        "{message:?}"
    );
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pending_update_left_by_a_quit_is_settled_at_the_next_start() {
    for works in [true, false] {
        let computer = Computer::new();
        let adapter = computer.tool("pi-acp");
        adapter.leave_pending(OLD, NEW, Source::Found);
        if !works {
            computer.host.fakes.pi.end_check_as(&[FakeOpen::Die]);
        }
        let mut host = computer.start().await;
        let settled = if works { accepted() } else { put_back() };
        assert_eq!(computer.settled("pi-acp").await, [settled], "{works}");
        host.wait_ready(RuntimeKind::Pi).await;
        host.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_of_an_agent_not_in_use_waits_until_it_is_used() {
    let computer = Computer::new();
    computer.hermes().publish(NEW);
    let mut host = computer.start().await;
    let snap = host.checked(Host::first_check).await;
    let hermes = view(&snap, "hermes");
    assert_eq!(hermes.update, UpdateState::Available);
    assert_eq!(hermes.waits_for, Some(RuntimeKind::Hermes));
    assert_eq!(hermes.activity, ToolActivity::Idle);
    assert_eq!(hermes.actions, [ToolAction::Update]);
    assert_eq!(computer.hermes().updates(), 0);

    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    assert_eq!(host.updated("hermes").await.waits_for, None);
    assert_eq!(computer.settled("hermes").await, [accepted()]);
    host.wait_ready(RuntimeKind::Hermes).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_pending_update_of_the_agent_not_in_use_is_checked_at_start() {
    enum Ends {
        Attached,
        Dies,
        Silent,
    }
    for ends in [Ends::Attached, Ends::Dies, Ends::Silent] {
        let computer = Computer::new();
        let (pi, hermes) = (&computer.host.fakes.pi, &computer.host.fakes.hermes);
        computer.hermes().leave_pending(OLD, NEW, Source::Found);
        match ends {
            Ends::Attached => {}
            Ends::Dies => hermes.end_check_as(&[FakeOpen::Die]),
            Ends::Silent => hermes.skip_check_attach(),
        }
        let opts = limited(PartId::Hermes, Opts::default());
        let mut host = computer.start_with(opts).await;
        if matches!(ends, Ends::Silent) {
            host.wait_logged("the try of Hermes waits for its hook")
                .await;
            host.clock.advance(limit(PartId::Hermes));
        }
        if matches!(ends, Ends::Attached) {
            assert_eq!(computer.settled("hermes").await, [accepted()]);
        } else {
            let message = host.told(MessageKind::Notice).await;
            assert_eq!(message.text, back_to_old("Hermes"));
            assert_eq!(computer.hermes().settled(), [put_back()]);
        }
        assert_eq!((hermes.starts(), hermes.stops()), (1, 1));
        assert_eq!((pi.starts(), pi.stops()), (1, 0), "Pi runs on");
        // An update of my agent does not wait for it any longer.
        computer.tool("pi").publish(NEW);
        host.first_check();
        host.updated("pi").await;
        host.wait_ready(RuntimeKind::Pi).await;
        host.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_attach_accepts_only_the_tools_and_versions_it_ran_on() {
    let computer = Computer::new();
    // Another program has the same version.
    computer.tool("pi-acp").put(NEW, Source::Found);
    let mut host = computer.start().await;
    // Another host updates what Pi runs from, and Hermes, while EVY runs on the version before.
    computer.tool("node").leave_pending(OLD, NEW, Source::Found);
    host.checked(|host| host.send(Command::CheckTools)).await;
    host.send(Command::CheckPart(PartId::Pi));
    let checked = |e: &Event| matches!(e, Event::PartChecked(part) if part.id == PartId::Pi);
    host.wait_event(checked).await;
    host.checked(|host| {
        host.pass_ms(1);
        host.send(Command::CheckTools);
    })
    .await;
    assert_eq!(computer.tool("node").settled(), []);

    // The next launch runs on it.
    host.send(Command::RestartRuntime);
    assert_eq!(computer.settled("node").await, [accepted()]);
    assert_eq!(computer.hermes().settled(), []);
    host.shutdown().await;
}

/// Node.js is of Pi, and what gives Hermes a browser needs it too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_that_is_not_there_is_not_installed_to_judge_an_update() {
    for is_there in [true, false] {
        let computer = Computer::new();
        let (pi, node) = (&computer.host.fakes.pi, computer.tool("node"));
        let mut host = computer.start().await;
        host.switch(RuntimeKind::Hermes).await;
        if !is_there {
            computer.tool("pi").breaks_at(OLD);
        }
        let before = (pi.prepares(), pi.starts());
        node.publish(NEW);
        host.first_check();
        assert_eq!(computer.settled("node").await, [accepted()]);
        let tried = usize::from(is_there);
        let after = (before.0 + tried, before.1 + tried);
        assert_eq!((pi.prepares(), pi.starts()), after);
        host.wait_ready(RuntimeKind::Hermes).await;
        host.shutdown().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_update_of_the_browser_server_is_put_back_and_the_agent_stays_ready() {
    let computer = Computer::new();
    let browser = computer.tools[5].clone();
    browser.publish(NEW);
    browser.breaks_at(NEW);
    let mut host = computer.start().await;
    host.first_check();
    let message = host.told(MessageKind::Notice).await;
    assert_eq!(message.text, back_to_old("browser support"));
    assert_eq!(browser.settled(), [put_back()]);
    let snap = host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(snap.messages, []);
    assert_eq!(browser.installs(), 0, "nothing of it was fixed");
    let view = host.failed("chrome-devtools-mcp").await;
    assert_eq!(view.version.as_deref(), Some(OLD));
    // Pi ran from it: as EVY started, on the update, and on the one put back.
    assert_eq!(computer.host.fakes.pi.starts(), 3);
    host.shutdown().await;
}

/// An agent that breaks says nothing about its browser server.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_check_of_an_agent_never_puts_back_the_browser_server() {
    let computer = Computer::new();
    let (pi, browser) = (&computer.host.fakes.pi, computer.tools[5].clone());
    let mut opts = Opts::default();
    opts.hooks.restart_backoff = Some(Vec::new());
    let mut host = computer.start_with(opts).await;
    pi.hold_turns().unwrap();
    host.streaming(&FX.prompts.greeting).await;
    // It waits for my task to be put back.
    browser.leave_pending(OLD, NEW, Source::Found);
    browser.breaks_at(NEW);
    host.checked(|host| host.send(Command::CheckTools)).await;
    pi.fail_next_starts(usize::MAX);
    kill(pi.agent_pid().unwrap());
    let told = host.offers(&["try_again"]).await;
    let no_update = fill(
        &REPAIR_TEXT.fix.record.skipped,
        &[("reason", &REPAIR_TEXT.fix.record.no_update)],
    );
    let tried = record(&told);
    assert!(
        tried.contains(&line(FixKind::PutBack, &no_update)),
        "{tried:?}"
    );
    assert_eq!(browser.settled(), []);
    host.shutdown().await;
}

/// What the agent runs from is changed only between my tasks.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_that_no_agent_judges_is_put_back_after_my_task() {
    let computer = Computer::new();
    let (pi, browser) = (&computer.host.fakes.pi, computer.tools[5].clone());
    let mut host = computer.start().await;
    pi.hold_turns().unwrap();
    let chat = host.begin(None, &FX.prompts.greeting).await;
    browser.leave_pending(OLD, NEW, Source::Found);
    browser.breaks_at(NEW);
    host.checked(|host| host.send(Command::CheckTools)).await;
    let waits = |t: &ToolView| t.activity == ToolActivity::Waiting;
    host.wait_tool("chrome-devtools-mcp", waits).await;
    assert_eq!((browser.settled(), pi.starts()), (vec![], 1));
    pi.release_turns().unwrap();
    let reply = host.finish(&chat).await;
    assert!(reply.error.is_none(), "{reply:?}");
    assert_eq!(computer.settled("chrome-devtools-mcp").await, [put_back()]);
    host.wait_ready(RuntimeKind::Pi).await;
    host.prompt(None, &FX.prompts.probe).await.ok();
    // Going back is all it takes.
    let fix = |e: &Event| matches!(e, Event::MessageChanged(m) if m.kind == MessageKind::Fix);
    assert!(!host.seen.iter().any(fix), "{:?}", host.seen);
    assert_eq!(browser.installs(), 0);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_other_update_begins_until_one_is_judged() {
    let computer = Computer::new();
    let (fake, node, pi) = (
        &computer.host.fakes.pi,
        computer.tool("node"),
        computer.tool("pi"),
    );
    let mut host = computer.start().await;
    node.publish(NEW);
    pi.publish(NEW);
    fake.hold_check().unwrap();
    host.first_check();
    wait_until("the start on the new Node.js", || fake.starts() == 2).await;
    host.checked(|host| {
        host.pass_ms(1);
        host.send(Command::CheckTools);
    })
    .await;
    assert_eq!((node.updates(), pi.updates()), (1, 0));
    assert_eq!(node.settled(), []);
    fake.release_check().unwrap();
    host.updated("pi").await;
    assert_eq!(node.settled(), [accepted()]);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

/// Hermes itself does not run from Node.js, but what gives it a browser does.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_goes_back_from_all_that_was_updated_under_it() {
    let computer = Computer::new();
    let (hermes, node) = (computer.host.fakes.hermes.clone(), computer.tool("node"));
    let mut host = computer.start().await;
    host.switch(RuntimeKind::Hermes).await;
    node.publish(NEW);
    node.on_update(move || hermes.end_check_as(&[FakeOpen::Die]));
    host.first_check();
    let message = host.told(MessageKind::Fix).await;
    assert_eq!(message.text, back_to_old("Node.js"));
    assert_eq!(node.settled(), [put_back()]);
    host.wait_ready(RuntimeKind::Hermes).await;
    host.shutdown().await;
}

/// The try could fail for what keeps the agent in use from working.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn no_agent_is_tried_while_the_one_in_use_does_not_work() {
    let computer = Computer::new();
    let Fakes { pi, hermes } = &computer.host.fakes;
    let mut host = computer.start().await;
    pi.fail_next_starts(1);
    host.send(Command::RestartRuntime);
    host.offers(&["try_again"]).await;
    computer.hermes().leave_pending(OLD, NEW, Source::Found);
    for _ in 0..2 {
        host.checked(|host| {
            host.pass_ms(1);
            host.send(Command::CheckTools);
        })
        .await;
    }
    assert_eq!(
        (hermes.prepares(), computer.hermes().settled()),
        (0, vec![])
    );
    host.send(Command::RestartRuntime);
    assert_eq!(computer.settled("hermes").await, [accepted()]);
    host.shutdown().await;
}

/// It runs beside the one in use, from the profile a change of the model would write.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn neither_the_agent_nor_the_model_can_be_changed_while_one_is_tried() {
    let computer = Computer::new();
    computer.hermes().leave_pending(OLD, NEW, Source::Found);
    let gate = computer.host.fakes.hermes.hold_next_prepare();
    let mut host = computer.start().await;
    let hermes = [("agent", RuntimeKind::Hermes.display_name())];
    let texts = [
        fill(&REPAIR_TEXT.no_switch.trying, &hermes),
        fill(&REPAIR_TEXT.model.no_change.trying, &hermes),
    ];
    let why = |s: &HostSnapshot| {
        let model = &s.model_use;
        [&s.no_switch, &model.no_change, &model.no_pair_change].map(Clone::clone)
    };
    let [switch, model] = texts.map(Some);
    let tried = [switch, model.clone(), model];
    host.wait_snap("Hermes is tried", |s| why(s) == tried).await;
    gate.notify_one();
    host.wait_snap("both can be changed", |s| why(s) == [None, None, None])
        .await;
    host.shutdown().await;
}

/// Another host changed it meanwhile, so the try says nothing about the update.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_try_accepts_only_the_version_it_ran_on() {
    let computer = Computer::new();
    computer.hermes().leave_pending(OLD, NEW, Source::Found);
    let gate = computer.host.fakes.hermes.hold_next_prepare();
    let mut host = computer.start().await;
    computer.hermes().put("1.5.0", Source::Found);
    gate.notify_one();
    host.wait_logged("Hermes works").await;
    host.checked(|host| host.send(Command::CheckTools)).await;
    assert_eq!(computer.hermes().settled(), []);
    host.shutdown().await;
}

/// The hold in `local.json` is what an update asks, whichever host wrote it down.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_update_i_refused_waits_for_the_shared_hold_to_be_cleared() {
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
    // Only my own click shows the prompt again, and I close it again.
    host.change_tool("node", ToolAction::Update);
    waits::until("the prompt", TIMING.timeout(), || node.updates() == 2).await;
    host.failed("node").await;
    host.wait_ready(RuntimeKind::Pi).await;
    let held = start::local_file(&computer.host)["holds"].clone();
    assert_eq!(
        held,
        json!([{"tool": "node", "why": "closed_prompt", "update": true}])
    );
    host.shutdown().await;

    // Nor when EVY starts again, or another version is out.
    node.fail_updates(None);
    node.publish("2.1.0");
    let mut host = computer.start().await;
    let snap = host.checked(Host::first_check).await;
    assert_eq!(view(&snap, "node").activity, ToolActivity::Idle);
    assert_eq!(node.updates(), 2);
    let message = &snap.messages[0];
    assert_eq!(message.subject, "update:node");
    host.send(Command::AnswerMessage {
        message: message.id.clone(),
        revision: message.revision,
        choice: "ask_again".to_owned(),
    });
    host.wait_tool("node", |t| t.version.as_deref() == Some("2.1.0"))
        .await;
    assert_eq!(start::local_file(&computer.host)["holds"], json!([]));
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}
