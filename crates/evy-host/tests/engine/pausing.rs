//! A task that stops because a part EVY needs stopped working, and what comes of it.

use evy_contracts::messages::{EvyMessage, MessageKind};
use evy_contracts::parts::{PartHealth, PartStatus, REPAIR_TEXT, troubles};
use evy_host::api::model::ModelState;
use evy_host::api::{ClassifierStatus, ToolStatus, TurnStage};

use super::waiting::message;
use super::*;

#[path = "pausing/actions.rs"]
mod actions;
#[path = "pausing/again.rs"]
mod again;
#[path = "pausing/door.rs"]
mod door;
#[path = "pausing/messages.rs"]
mod messages_meanwhile;
#[path = "pausing/own_tools.rs"]
mod own_tools;
#[path = "pausing/scheduled.rs"]
mod scheduled;

/// What EVY says of a task that waits for `why`.
pub(super) fn paused_text(why: &str) -> String {
    fill(&REPAIR_TEXT.paused.paused, &[("why", why)])
}

/// All that EVY says in a chat whose task waits because a step got no score twice.
pub(super) fn assert_told_unchecked(said: &[String]) {
    let why = "The part that checks each step is not working: the step checker failed twice (|)";
    let whole = paused_text(why);
    let (before, after) = whole.split_once('|').unwrap();
    let [text] = said else { panic!("{said:?}") };
    let told = text.starts_with(before) && text.ends_with(after);
    assert!(told, "{text}");
}

/// The model of a host, which breaks and works again as a test says.
pub(super) struct Model(pub(super) Arc<NoopModelManager>);

impl Model {
    pub(super) fn breaks(&self) {
        let why = "the model is gone".to_owned();
        let failure = ModelFailure::ServerUnreachable { why };
        (self.0).say(|s| s.state = ModelState::Failed(failure));
    }

    pub(super) fn works(&self) {
        self.0.say(|s| s.state = ModelState::Ready);
    }
}

/// A host on `opts` whose Pi keeps each turn open, and its model.
pub(super) async fn breakable(opts: Opts) -> (HostFixture, Model, Host) {
    let model = Arc::new(NoopModelManager::new());
    let opts = Opts {
        model: model.clone(),
        ..opts
    };
    // The host's start is a large future: boxed, so each caller's own stays small.
    let (fixture, host) = Box::pin(approval_host(opts)).await;
    (fixture, Model(model), host)
}

/// The host in `fixture` starts anew, and starts the task the last run left.
async fn restarted(fixture: &HostFixture, opts: Opts) -> Host {
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    host.wait_started().await;
    host
}

/// The id of each turn the host told of, in order.
pub(super) fn started(host: &Host) -> Vec<String> {
    let ids = host.seen.iter().filter_map(|event| match event {
        Event::TurnStarted { turn_id, .. } => Some(turn_id.clone()),
        _ => None,
    });
    ids.collect()
}

pub(super) fn stage(snap: &HostSnapshot, chat: &str) -> Option<TurnStage> {
    let turn = snap.active_turn.as_ref();
    turn.filter(|turn| turn.conversation_id == chat)
        .map(|turn| turn.stage)
}

impl Host {
    /// The task in `chat` is paused.
    pub(super) async fn paused(&mut self, chat: &str) -> HostSnapshot {
        self.wait_snap("the task is paused", |s| {
            stage(s, chat) == Some(TurnStage::Paused)
        })
        .await
    }

    /// The task in `chat` goes on: its agent has a prompt.
    pub(super) async fn goes_on(&mut self, chat: &str) -> HostSnapshot {
        self.wait_snap("the task goes on", |s| {
            stage(s, chat) == Some(TurnStage::Sent)
        })
        .await
    }

    /// The model breaks while the task in `chat` runs, and works again: the hook of the launch the task
    /// goes on in.
    pub(super) async fn break_and_go_on(&mut self, model: &Model, chat: &str) -> Hook {
        self.break_for(model, chat).await;
        self.go_on_with(model, chat).await
    }

    /// The model breaks, and the task in `chat` is paused for it.
    async fn break_for(&mut self, model: &Model, chat: &str) {
        model.breaks();
        self.wait_snap("the task waits for the model", |s| {
            stage(s, chat) == Some(TurnStage::Paused)
                && matches!(&s.blocked, Some(Blocked::Failed { .. }))
        })
        .await;
    }

    async fn go_on_with(&mut self, model: &Model, chat: &str) -> Hook {
        model.works();
        self.goes_on(chat).await;
        self.hook(self.snap().runtime.session_id.expect("a native session"))
    }

    /// The question about a change that may have happened, once EVY asks it.
    pub(super) async fn unsure(&mut self) -> EvyMessage {
        let asks = |m: &EvyMessage| m.kind == MessageKind::UnsureAction;
        let snap = self
            .wait_snap("a question about a step", |s| s.messages.iter().any(asks))
            .await;
        let mut questions = snap.messages.into_iter().filter(asks);
        let question = questions.next().unwrap();
        assert_eq!(questions.next(), None);
        question
    }

    /// What EVY said in `chat`, in order, but for how the fix of a part goes.
    pub(super) async fn said_in(&mut self, chat: &str) -> Vec<String> {
        let messages = self.open(chat).await.messages;
        let said = messages.into_iter().filter(|m| m.kind != MessageKind::Fix);
        said.map(|message| message.text).collect()
    }

    /// The task in `chat` is paused, and its chat names the parts that are not ready in `snap`.
    pub(super) async fn paused_for(&mut self, chat: &str, snap: &HostSnapshot) {
        self.paused(chat).await;
        let last = self.said_in(chat).await.pop().expect("EVY said why");
        if let Some(Blocked::Failed { parts }) = &snap.blocked {
            return assert_eq!(last, paused_text(&troubles(parts)));
        }
        // The other parts are checked at their own pace, so more of them can be named.
        let first = snap.parts.iter().find_map(PartStatus::trouble).unwrap();
        assert!(
            last.starts_with(&format!("EVY paused this task. {first}")),
            "{last}"
        );
    }

    /// EVY tried what it can for the classifier, and it still fails.
    async fn gave_up_on_the_classifier(&mut self) {
        let told = |m: &EvyMessage| m.kind == MessageKind::Fix && m.progress.is_none();
        self.wait_snap("the classifier failed for good", |s| {
            matches!(s.classifier, ClassifierStatus::Failed(_)) && s.messages.iter().any(told)
        })
        .await;
    }

    /// No step was recorded as dispatched.
    pub(super) fn nothing_ran(&self, fixture: &HostFixture) {
        let dispatched = permission_records(&fixture.dir)
            .operations_in(&FX.rollback.states.interrupted)
            .unwrap();
        assert_eq!(dispatched, Vec::<String>::new());
    }

    /// The score of a step failed for good, and so does each fix: every call the task in `chat` `held` is
    /// refused, the task waits and says so once, and nothing ran or was saved. `next` stays in line after
    /// Stop.
    pub(super) async fn paused_unchecked(
        &mut self,
        fixture: &HostFixture,
        chat: &str,
        held: Vec<tokio::task::JoinHandle<Option<Value>>>,
        next: WaitingPrompt,
    ) {
        for call in held {
            let reply = call.await.unwrap().expect("an answer");
            assert!(denied(&reply, reason("paused")), "{reply}");
        }
        self.paused(chat).await;
        self.gave_up_on_the_classifier().await;
        let said = self.said_in(chat).await;
        assert_told_unchecked(&said);
        self.nothing_ran(fixture);
        assert!(self.stop(chat).await.cancelled);
        assert!(self.turn_ids(chat).is_empty());
        let snap = self.wait_line(&[&next]).await;
        assert!(matches!(snap.blocked, Some(Blocked::Failed { .. })));
    }
}

#[tokio::test]
async fn a_part_breaking_before_the_message_is_sent_sends_it_after_the_fix() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let pi = &fixture.fakes.pi;
    pi.release_turns().unwrap();
    pi.hold_sessions().unwrap();
    let chat = host.begin(None, &FX.prompts.greeting).await;
    host.break_for(&model, &chat).await;
    pi.release_sessions().unwrap();
    model.works();
    let reply = host.finish(&chat).await;
    assert_eq!(reply.ok(), FAKE.replies.echo(&FX.prompts.greeting));
    assert_eq!(pi.prompted().len(), 1);
    let said = host.said_in(&chat).await;
    assert_eq!(said.len(), 2, "{said:?}");
    assert_eq!(said[1], REPAIR_TEXT.paused.carries_on);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn a_part_breaking_mid_reply_pauses_and_carries_on_in_the_same_turn() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let pi = &fixture.fakes.pi;
    let (chat, _) = host.streaming(&FX.prompts.long).await;
    model.breaks();
    let snap = host.paused(&chat).await;
    assert!(!snap.active_turn.unwrap().cancelling);
    let failed = |s: &HostSnapshot| matches!(s.blocked, Some(Blocked::Failed { .. }));
    let snap = host.wait_snap("the model failed", failed).await;
    host.paused_for(&chat, &snap).await;
    host.go_on_with(&model, &chat).await;
    assert_eq!(started(&host).len(), 1);
    wait_until("the agent has the prompt", || pi.prompted().len() == 2).await;
    let [first, second] = pi.prompted().try_into().unwrap();
    assert_eq!(first, second, "the agent's own chat");
    assert_eq!(pi.lost_turns().len(), 1, "given up once, before the load");
    pi.release_turns().unwrap();
    let reply = host.finish(&chat).await;
    assert_eq!(reply.turn_id.as_ref(), started(&host).first());
    let told = FAKE.replies.echo(&REPAIR_TEXT.resume_prompt.begin);
    assert!(reply.text.ends_with(&told), "{}", reply.text);
    assert_eq!(
        host.said_in(&chat).await.last(),
        Some(&REPAIR_TEXT.paused.carries_on)
    );
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn a_paused_turn_is_saved_once_with_my_original_message() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, _) = host.streaming(&FX.prompts.long).await;
    for _ in 0..2 {
        host.break_and_go_on(&model, &chat).await;
        host.wait_chunk(&chat).await;
    }
    assert!(host.turn_ids(&chat).is_empty());
    fixture.fakes.pi.release_turns().unwrap();
    let reply = host.finish(&chat).await;
    let [saved] = host.saved_turns(&chat).try_into().unwrap();
    assert_eq!(saved.user_text, FX.prompts.long);
    assert_eq!(saved.assistant_text, reply.text);
    // The agent's chat holds the whole turn, so the next message goes on in it.
    host.prompt(Some(&chat), &FX.prompts.greeting).await.ok();
    assert!(fixture.fakes.pi.imports().is_empty());
    host.shutdown().await;
    fixture.assert_intact();
}

/// The agent that ran it is gone, so no word of its end comes.
#[tokio::test]
async fn a_step_under_way_at_a_pause_is_not_shown_as_running_for_ever() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let steps = &FAKE.hook.steps;
    let under_way = hooks::hook_steps(&[&steps.check, &steps.start, &steps.wait_cancel]);
    let chat = host.begin(None, &under_way).await;
    let shown = |status| move |e: &Event| matches!(e, Event::ToolActivity { activity, .. } if activity.status == status);
    host.wait_event(shown(ToolStatus::Running)).await;
    host.break_for(&model, &chat).await;
    host.wait_event(shown(ToolStatus::Failed)).await;
    host.go_on_with(&model, &chat).await;
    fixture.fakes.pi.release_turns().unwrap();
    host.finish(&chat).await;
    let [saved] = host.saved_turns(&chat).try_into().unwrap();
    let ends = saved.tool_activity.iter().map(|activity| activity.status);
    assert_eq!(ends.collect::<Vec<_>>(), [ToolStatus::Failed]);
    host.shutdown().await;
}

#[tokio::test]
async fn a_turn_that_fails_with_every_part_ready_fails_as_before() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let failed = host.prompt(None, &FAKE.keywords.fail).await;
    let error = failed.error.expect("it failed");
    assert!(error.contains(&FAKE.replies.failure), "{error}");
    assert!(!failed.cancelled);
    let chat = failed.conversation_id;
    assert_eq!(host.said_in(&chat).await, [""; 0]);
    assert!(host.turn_ids(&chat).is_empty());
    assert_eq!(fixture.fakes.pi.prompted().len(), 1);
    host.prompt(Some(&chat), &FX.prompts.greeting).await.ok();
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_crash_mid_reply_pauses_the_task() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let mut host = fixture.ready().await;
    let chat = host.plant().await;
    let old_pid = pi.agent_pid().unwrap();

    let reply = host.prompt(Some(&chat), &FAKE.keywords.crash).await;
    assert!(reply.text.starts_with(&FAKE.replies.crash), "{reply:?}");
    assert!(reply.turn_id.is_some(), "{reply:?}");
    assert_eq!(host.turn_ids(&chat).len(), 2);
    let snap = host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(snap.runtime.restart_count, 1);
    assert!(snap.runtime.agent.is_some());
    assert_eq!(pi.starts(), 2);
    assert_ne!(pi.agent_pid(), Some(old_pid));
    let [paused, goes_on] = host.said_in(&chat).await.try_into().unwrap();
    assert!(paused.starts_with("EVY paused this task."), "{paused}");
    assert_eq!(goes_on, REPAIR_TEXT.paused.carries_on);

    let reply = host.prompt(Some(&chat), &FX.recall.code.ask).await;
    assert_eq!(reply.ok(), FX.recall.code.answer);
    assert!(pi.imports().is_empty(), "it went on in its own chat");
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn stop_while_pausing_or_paused_ends_the_task() {
    // It would fail, and the check of the agent that tells why goes on.
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    fixture.fakes.pi.hold_check().unwrap();
    let chat = host.begin(None, &FAKE.keywords.fail).await;
    host.paused(&chat).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    fixture.assert_intact();

    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, _) = host.streaming(&FX.prompts.long).await;
    host.break_for(&model, &chat).await;
    assert!(host.stop(&chat).await.cancelled);
    assert_eq!(waiting::saved_line(&fixture.dir), []);
    model.works();
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(fixture.fakes.pi.prompted().len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn quitting_while_paused_is_immediate_and_the_task_starts_again_from_my_message() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, _) = host.streaming(&FX.prompts.greeting).await;
    let id = started(&host);
    host.break_for(&model, &chat).await;
    // The clock does not move, so nothing waits for the task to end.
    host.shutdown().await;
    assert!(!host.seen.iter().any(|e| is_turn_end(e, &chat)));
    drop(host);

    fixture.fakes.pi.release_turns().unwrap();
    let mut host = restarted(&fixture, Opts::default()).await;
    let reply = host.finish(&chat).await;
    assert_eq!(reply.ok(), FAKE.replies.echo(&FX.prompts.greeting));
    assert_eq!(started(&host), id);
    assert_eq!(
        host.said_in(&chat).await.last(),
        Some(&REPAIR_TEXT.paused.again)
    );
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn the_new_launch_is_started_and_checked_while_the_task_is_paused() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, _) = host.streaming(&FX.prompts.long).await;
    host.break_for(&model, &chat).await;
    let snap = host
        .wait_snap("the new Pi passed its check", |s| {
            let pi = s.parts.iter().find(|part| part.id == PartId::Pi);
            pi.is_some_and(|pi| pi.health == PartHealth::Ready) && s.runtime.agent.is_some()
        })
        .await;
    assert_eq!(stage(&snap, &chat), Some(TurnStage::Paused));
    assert_eq!(fixture.fakes.pi.starts(), 2);
    host.go_on_with(&model, &chat).await;
    assert_eq!(
        fixture.fakes.pi.starts(),
        2,
        "the checked launch is the one"
    );
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// Its facts give the classifier nothing to judge, and no part is at fault.
#[tokio::test]
async fn a_step_refused_with_every_part_ready_ends_the_task_and_does_not_pause() {
    let (fixture, mut host) = approval_host(messages::uncheckable()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let reply = hook.check("write", call("workspace_write")).await;
    assert!(denied(&reply, reason("unavailable")), "{reply}");
    let ended = host.finish(&chat).await;
    assert_eq!(
        ended.error.as_deref(),
        Some(approval_models::unchecked("inputs"))
    );
    assert_eq!(fixture.fakes.pi.starts(), 1);
    host.shutdown().await;
}
