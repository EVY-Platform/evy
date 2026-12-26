//! A scheduled run that pauses.

use evy_contracts::schedule::RunState;
use evy_host::api::ChunkKind;

use super::*;

/// The state of each run of `schedule`.
fn runs_of(host: &Host, schedule: &Schedule) -> Vec<RunState> {
    let runs = host.store.runs().unwrap().into_iter();
    runs.filter(|run| run.occurrence.schedule_id == schedule.id)
        .map(|run| run.state)
        .collect()
}

#[tokio::test]
async fn a_claimed_scheduled_run_pauses_and_ends_interrupted_on_quit() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let schedule = scheduled_turn(&mut host).await;
    host.break_for(&model, &schedule.conversation_id).await;
    assert_eq!(runs_of(&host, &schedule), [RunState::Started]);
    host.shutdown().await;
    assert_eq!(runs_of(&host, &schedule), [RunState::Interrupted]);
    drop(host);

    let mut host = fixture.ready().await;
    host.pass_ms(FX.scheduling.missed.hour_ms);
    assert_eq!(runs_of(&host, &schedule), [RunState::Interrupted]);
    assert_eq!(host.snap().active_turn, None);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn a_claimed_run_carries_on_without_a_second_claim() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let schedule = scheduled_turn(&mut host).await;
    let chat = &schedule.conversation_id;
    host.break_and_go_on(&model, chat).await;
    assert_eq!(runs_of(&host, &schedule), [RunState::Started]);
    fixture.fakes.pi.release_turns().unwrap();
    host.wait_event(|e| matches!(e, Event::TurnFinished { .. }))
        .await;
    let [turn_id] = started(&host).try_into().unwrap();
    assert_eq!(runs_of(&host, &schedule), [RunState::Completed { turn_id }]);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn an_unclaimed_run_is_withdrawn_at_a_pause_and_records_no_decline() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let pi = &fixture.fakes.pi;
    pi.hold_sessions().unwrap();
    let now = now_ms();
    let due_in = FX.scheduling.scheduled_tool_due_in_ms;
    let schedule = schedule_for(&host, Frequency::Once, now, now + due_in);
    host.pass_ms(due_in);
    host.wait_snap("the run is being prepared", |s| s.active_turn.is_some())
        .await;
    model.breaks();
    host.wait_snap("the run is withdrawn", |s| s.active_turn.is_none())
        .await;
    assert_eq!(runs_of(&host, &schedule), []);
    assert_eq!(host.said_in(&schedule.conversation_id).await, [""; 0]);
    host.shutdown().await;
}

/// Quitting ends the run, so nothing of it starts again.
#[tokio::test]
async fn a_run_paused_for_the_classifier_says_that_it_ends_when_evy_closes() {
    let opts = Opts {
        classifier: approval_models::failing_classifier(approval_models::NoScore::Failed).0,
        ..Opts::default()
    };
    let (_fixture, _model, mut host) = breakable(opts).await;
    let schedule = scheduled_turn(&mut host).await;
    let chat = &schedule.conversation_id;
    let hook = host.hook_for(chat).await;
    let reply = hook.check("write", call("workspace_write")).await;
    assert!(denied(&reply, reason("paused")), "{reply}");
    host.paused(chat).await;
    let says = paused_until_restart(&REPAIR_TEXT.paused.run_until_restart);
    assert_eq!(host.said_in(chat).await, [says]);
    host.shutdown().await;
    assert_eq!(runs_of(&host, &schedule), [RunState::Interrupted]);
}

/// A run on a breakable host whose agent was let click in my mail: its chat, its hook and the answer.
async fn clicked() -> (HostFixture, Model, Host, String, Hook, Value) {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let chat = scheduled_turn(&mut host).await.conversation_id;
    let hook = host.hook_for(&chat).await;
    hook.list_pages("list").await;
    let reply = host.approve_all(&hook, "click").await;
    assert!(allowed(&reply), "{reply}");
    (fixture, model, host, chat, hook, reply)
}

/// The run asks me nothing: a step that may have happened is skipped, and its report says so.
#[tokio::test]
async fn a_scheduled_task_skips_an_unsure_change_and_reports_it() {
    let (fixture, model, mut host, chat, _, _) = Box::pin(clicked()).await;
    let hook = host.break_and_go_on(&model, &chat).await;
    assert_eq!(host.snap().messages, []);
    host.skips_the_click(&hook).await;
    host.report_says_skipped(&fixture, &chat).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// The permission store does not say that the step was done.
#[tokio::test]
async fn a_scheduled_task_skips_a_change_whose_record_was_started_fresh() {
    let (fixture, model, mut host, chat, hook, reply) = Box::pin(clicked()).await;
    assert!(hook.report(&reply).await.is_some());
    let db = rusqlite::Connection::open(DataLayout::new(&fixture.dir).db()).unwrap();
    (db.execute("UPDATE task_operations SET unsure = 1", [])).unwrap();
    drop(db);
    let hook = host.break_and_go_on(&model, &chat).await;
    host.skips_the_click(&hook).await;
    host.report_says_skipped(&fixture, &chat).await;
    host.shutdown().await;
}

impl Host {
    /// Checks the click `call_id` and approves whatever EVY asks about it.
    async fn approve_all(&mut self, hook: &Hook, call_id: &str) -> Value {
        let waiting = hook.ask(call_id, call("mail_send"));
        let mut question = self.questions(1).await;
        self.answer(&question, OwnerDecision::Approve);
        while question.kind != ApprovalKind::Action {
            question = self.next_question(&question).await;
            self.answer(&question, OwnerDecision::Approve);
        }
        waiting.await.unwrap().expect("an answer")
    }

    async fn skips_the_click(&self, hook: &Hook) {
        hook.list_pages("list again").await;
        let again = hook.check("again", call("mail_send")).await;
        assert!(denied(&again, reason("skipped")), "{again}");
    }

    /// The run in `chat` ends, and the reply that is saved is the one the app was shown.
    async fn report_says_skipped(&mut self, fixture: &HostFixture, chat: &str) {
        fixture.fakes.pi.release_turns().unwrap();
        self.wait_event(|e| matches!(e, Event::TurnFinished { .. }))
            .await;
        let [turn] = self.saved_turns(chat).try_into().unwrap();
        let tool = call("mail_send")["tool"].as_str().unwrap();
        let page = call("mail_page")["arguments"]["url"].as_str().unwrap();
        let step = format!("{tool} {page}");
        let line = fill(&REPAIR_TEXT.paused.skipped, &[("step", &step)]);
        let reply = &turn.assistant_text;
        assert_eq!(reply.matches(&line).count(), 1, "{reply}");
        let shown: String = (self.seen.iter())
            .filter_map(|e| match e {
                Event::Chunk {
                    kind: ChunkKind::Message,
                    text,
                    ..
                } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(*reply, shown);
    }
}
