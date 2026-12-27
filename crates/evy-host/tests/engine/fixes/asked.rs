//! A fix that a call of a tool asks for, with no part that failed.

use std::sync::atomic::AtomicBool;

use evy_host::api::TurnStage;
use evy_host::engine::{Need, ToolNeed};

use super::*;
use crate::tools::elsewhere;

const WHY: &str = "Chrome is not installed";

/// Whether the browser is there.
#[derive(Debug, Default)]
pub(super) struct Chrome(AtomicBool);

#[async_trait]
impl ToolNeed for Chrome {
    fn missing(&self) -> Option<String> {
        (!self.0.load(Ordering::SeqCst)).then(|| WHY.to_owned())
    }

    async fn check(&self) -> Result<(), String> {
        self.missing().map_or(Ok(()), |_| Err(gone()))
    }
}

impl Chrome {
    pub(super) fn is_there(&self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

fn page_tool() -> &'static str {
    call("public_page")["tool"].as_str().unwrap()
}

/// `bench` makes the fix that brings `chrome`, which each public page needs.
pub(super) fn needs_chrome(bench: &Bench, chrome: &Arc<Chrome>) -> Need {
    // The part is only what the runs of a test tell of.
    let applies = Arc::new(Mutex::new(Applies::Yes));
    let work = bench.work(PI, FixKind::Install, applies);
    Need {
        tool: page_tool().to_owned(),
        name: "Chrome".to_owned(),
        kind: FixKind::Install,
        handler: FixHandler::Work(work),
        need: chrome.clone(),
    }
}

/// A host whose public pages need Chrome, which is not there. Its Pi keeps each turn open.
async fn needy() -> (Bench, Arc<Chrome>, Host) {
    let bench = Bench::new(&[(MODEL, FixKind::Install)]);
    let chrome = Arc::new(Chrome::default());
    let mut opts = bench.opts();
    opts.hooks.needs = vec![needs_chrome(&bench, &chrome)];
    bench.fixture.fakes.pi.hold_turns().unwrap();
    let host = bench.ready_with(opts).await;
    (bench, chrome, host)
}

/// The task in the returned chat asked for a page, and is paused for the fix.
pub(super) async fn paused_for_the_fix(host: &mut Host) -> String {
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let reply = hook.check("page", call("public_page")).await;
    assert!(denied(&reply, reason("paused")), "{reply}");
    host.paused(&chat).await;
    assert_eq!(host.said_in(&chat).await, [pausing::paused_text(WHY)]);
    chat
}

#[tokio::test]
async fn a_tool_call_can_ask_for_a_fix_with_no_failed_part() {
    let (mut bench, chrome, mut host) = needy().await;
    let chat = paused_for_the_fix(&mut host).await;
    let message = host.offers(&[STOP]).await;
    assert_eq!(message.conversation_id, chat);
    assert_eq!(message.text, fill(&texts().working, &[("trouble", WHY)]));
    let run = bench.run().await;
    let works = |s: &HostSnapshot| s.blocked.is_none() && s.runtime.agent.is_some();
    host.wait_snap("every part works", works).await;
    let stage = host.snap().active_turn.unwrap().stage;
    assert_eq!(stage, TurnStage::Paused, "until the fix is over");

    chrome.is_there();
    run.succeeds();
    assert_eq!(host.fixed().await.text, fixed(FixKind::Install, "Chrome"));
    host.goes_on(&chat).await;
    let hook = host.hook(host.snap().runtime.session_id.unwrap());
    hook.run("page", call("public_page")).await;
    assert!(host.stop(&chat).await.cancelled);
    bench.end(host).await;
}

/// The agent would have the task again only to be stopped for the new model.
#[tokio::test]
async fn a_fix_that_ends_while_the_model_i_chose_is_checked_leaves_the_task_paused() {
    let (mut bench, chrome, mut host) = needy().await;
    let pi = bench.fixture.fakes.pi.clone();
    let chat = paused_for_the_fix(&mut host).await;
    let run = bench.run().await;
    host.wait_snap("I can choose", |s| {
        s.blocked.is_none() && s.model_use.no_pair_change.is_none()
    })
    .await;
    let end = bench.checks.hold_next(MODEL);
    host.send(Command::ChangeModel(elsewhere()));
    host.wait_snap("the check", |s| s.blocked == Some(Blocked::ChangingModel))
        .await;
    chrome.is_there();
    run.succeeds();
    host.fixed().await;
    host.held_then_withdrawn().await;
    let stage = host.snap().active_turn.unwrap().stage;
    assert_eq!(stage, TurnStage::Paused, "until the check is over");
    assert_eq!(pi.prompted().len(), 1);

    end.send(()).unwrap();
    host.goes_on(&chat).await;
    assert_eq!(host.snap().model_use.pair, elsewhere());
    assert!(host.stop(&chat).await.cancelled);
    bench.end(host).await;
}

#[tokio::test]
async fn the_call_that_asked_is_closed_without_an_allow_and_counts_as_not_started() {
    let (mut bench, chrome, mut host) = needy().await;
    let chat = paused_for_the_fix(&mut host).await;
    host.nothing_ran(&bench.fixture);
    let run = bench.run().await;
    chrome.is_there();
    run.succeeds();
    host.goes_on(&chat).await;
    // It is told to the agent as not done, and nobody asks me whether it happened.
    let pi = &bench.fixture.fakes.pi;
    wait_until("the agent has the prompt", || pi.prompted().len() == 2).await;
    let asks = |m: &EvyMessage| m.kind == MessageKind::UnsureAction;
    assert!(!host.open(&chat).await.messages.iter().any(asks));
    assert!(host.stop(&chat).await.cancelled);
    bench.end(host).await;
}

#[tokio::test]
async fn a_requested_fix_that_fails_ends_only_its_task() {
    let (mut bench, chrome, mut host) = needy().await;
    let chat = paused_for_the_fix(&mut host).await;
    bench.run().await.fails("the disk is full");
    let told = host.offers(&["try_again"]).await;
    let ended = host.finish(&chat).await;
    assert_eq!(ended.error.as_ref(), Some(&told.text));
    assert_eq!(host.wait_ready(RuntimeKind::Pi).await.blocked, None);

    // A later call is refused with the same words, and nothing is tried.
    let (later, hook) = host.streaming(&FX.prompts.greeting).await;
    let reply = hook.check("page", call("public_page")).await;
    assert!(denied(&reply, reason("unavailable")), "{reply}");
    bench.fixture.fakes.pi.release_turns().unwrap();
    let ended = host.finish(&later).await;
    assert_eq!(ended.error.as_ref(), Some(&told.text));

    host.press(&told, "try_again");
    let run = bench.run().await;
    chrome.is_there();
    run.succeeds();
    host.fixed().await;
    bench.end(host).await;
}

#[tokio::test]
async fn stop_on_the_task_ends_the_task_and_the_fix_goes_on() {
    let (mut bench, chrome, mut host) = needy().await;
    let chat = paused_for_the_fix(&mut host).await;
    let run = bench.run().await;
    assert!(host.stop(&chat).await.cancelled);
    assert!(!run.end.is_closed());
    assert_eq!(choices(&fixes_in(&host.snap())[0]), [STOP]);
    chrome.is_there();
    run.succeeds();
    assert_eq!(host.fixed().await.text, fixed(FixKind::Install, "Chrome"));
    bench.end(host).await;
}

#[tokio::test]
async fn stop_on_the_fix_ends_its_task_and_keeps_my_waiting_messages() {
    let (mut bench, _chrome, mut host) = needy().await;
    let chat = paused_for_the_fix(&mut host).await;
    let next = waiting::message(&chat, &FX.prompts.probe);
    host.send_message(&next);
    host.wait_line(&[&next]).await;
    bench.fixture.fakes.pi.release_turns().unwrap();
    let run = bench.run().await;
    let shown = host.offers(&[STOP]).await;
    host.press(&shown, STOP);
    let ended = host.finish(&chat).await;
    let held = "I stopped the install of Chrome. EVY can’t use it until it is installed.";
    assert_eq!(ended.error.as_deref(), Some(held));
    assert!(run.end.is_closed());
    host.echoes_next(&next).await;
    host.shutdown().await;

    // For a part, the line waits until that works.
    let mut host = bench.ready().await;
    bench.fixture.fakes.pi.hold_turns().unwrap();
    let (chat, _) = host.streaming(&FX.prompts.greeting).await;
    bench.break_part(&host, MODEL);
    let run = bench.run_of(MODEL, FixKind::Install).await;
    host.paused(&chat).await;
    let next = waiting::message(&chat, &FX.prompts.probe);
    host.send_message(&next);
    let snap = host.wait_line(&[&next]).await;
    let fix = fixes_in(&snap).into_iter().find(|m| choices(m) == [STOP]);
    host.press(&fix.unwrap(), STOP);
    let ended = host.finish(&chat).await;
    let held = host
        .fix("it waits for me", |m| m.subject == "local_model")
        .await;
    assert_eq!(ended.error.as_ref(), Some(&held.text));
    assert!(run.end.is_closed());
    host.wait_line(&[&next]).await;
    bench.fixture.fakes.pi.release_turns().unwrap();
    bench.checks.works(MODEL);
    host.look_now();
    host.echoes_next(&next).await;
    bench.end(host).await;
}

/// As after a new start with an empty chat history, which has no message of it.
#[tokio::test]
async fn a_fix_that_i_stopped_is_not_made_for_the_next_call() {
    let mut bench = Bench::new(&[]);
    let chrome = Arc::new(Chrome::default());
    let mut opts = bench.opts();
    opts.hooks.needs = vec![needs_chrome(&bench, &chrome)];
    bench.fixture.fakes.pi.hold_turns().unwrap();
    let kept = bench.stopped_before(page_tool());
    let mut host = bench.ready_with(opts).await;
    let held = host.offers(&["go_on"]).await;
    assert!(held.text.contains("I stopped the install of Chrome."));
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let reply = hook.check("page", call("public_page")).await;
    assert!(denied(&reply, reason("unavailable")), "{reply}");
    bench.fixture.fakes.pi.release_turns().unwrap();
    assert_eq!(host.finish(&chat).await.error.as_ref(), Some(&held.text));
    assert!(bench.runs.try_recv().is_err(), "a fix was made");
    assert_eq!(bench.holds(), kept);

    host.press(&held, "go_on");
    let run = bench.run().await;
    assert_eq!(bench.holds(), json!([]));
    chrome.is_there();
    run.succeeds();
    host.fixed().await;
    bench.end(host).await;
}
