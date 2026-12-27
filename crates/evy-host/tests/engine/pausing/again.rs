//! What I allowed, after a task paused.

use evy_host::runtime::fake::FakeOpen;

use super::*;

/// A task on the fixture request `case`, on a host that reads it.
async fn asked_for(case: &str) -> (HostFixture, Model, Host, String, Hook) {
    let opts = Opts {
        intent: scripted_intent(),
        ..Opts::default()
    };
    let (fixture, model, mut host) = breakable(opts).await;
    let case = &FX.approvals.intents[case];
    let (chat, hook) = host.streaming_request(case).await;
    (fixture, model, host, chat, hook)
}

impl Host {
    /// The page `hook` asks for is asked about, and I say no.
    pub(crate) async fn asks_about(&mut self, hook: &Hook, page: &str) {
        let waiting = hook.ask("asks", call(page));
        let question = self.questions(1).await;
        self.answer(&question, OwnerDecision::Decline);
        let reply = waiting.await.unwrap().unwrap();
        assert!(denied(&reply, reason("declined")), "{reply}");
    }
}

/// The same host started anew, after it quit with the task in `chat` paused: the task is started again.
async fn started_again(fixture: &HostFixture, mut host: Host, model: &Model, chat: &str) -> Host {
    host.break_for(model, chat).await;
    host.shutdown().await;
    drop(host);
    let opts = Opts {
        intent: scripted_intent(),
        ..Opts::default()
    };
    let mut host = restarted(fixture, opts).await;
    host.goes_on(chat).await;
    host
}

#[tokio::test]
async fn what_i_wrote_is_read_again_after_a_pause() {
    let (_fixture, model, mut host, chat, _) = asked_for("taxes").await;
    let hook = host.break_and_go_on(&model, &chat).await;
    hook.run("open", call("taxly_page")).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn words_already_spent_on_a_step_allow_no_other_step_after_carrying_on() {
    let (_fixture, model, mut host, chat, hook) = asked_for("taxes").await;
    hook.run("open", call("taxly_page")).await;
    let hook = host.break_and_go_on(&model, &chat).await;
    host.asks_about(&hook, "taxly_page").await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn an_approval_given_before_the_pause_allows_nothing_after_it() {
    let (_fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let reply = host.approve(&hook, "mail", call("mail_page")).await;
    assert!(hook.report(&reply).await.is_some());
    // This one still waits for my answer, which comes too late.
    let waiting = hook.ask("bank", call("bank_page"));
    let question = host.questions(1).await;
    host.break_for(&model, &chat).await;
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("paused")));
    host.answer(&question, OwnerDecision::Remember);
    let hook = host.go_on_with(&model, &chat).await;
    assert_eq!(host.snap().grants, []);
    host.asks_about(&hook, "mail_page").await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// My request covered the page, and I allowed the mail for good.
#[tokio::test]
async fn a_task_started_again_asks_for_every_permission() {
    let (fixture, model, mut host, chat, hook) = asked_for("taxes").await;
    let waiting = hook.ask("mail", call("mail_page"));
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Remember);
    assert!(
        hook.report(&waiting.await.unwrap().unwrap())
            .await
            .is_some()
    );
    let mut host = started_again(&fixture, host, &model, &chat).await;
    let hook = host.hook(host.snap().runtime.session_id.unwrap());
    host.asks_about(&hook, "taxly_page").await;
    // My standing word still holds.
    hook.run("mail", call("mail_page")).await;
    assert!(host.stop(&chat).await.cancelled);

    // A new task of the same words has what they allow.
    let (chat, hook) = (host.streaming_request(&FX.approvals.intents["taxes"])).await;
    hook.run("open", call("taxly_page")).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_prohibition_still_counts_in_a_task_started_again() {
    let (fixture, model, host, chat, _) = asked_for("prohibited_taxes").await;
    let mut host = started_again(&fixture, host, &model, &chat).await;
    let hook = host.hook(host.snap().runtime.session_id.unwrap());
    let reply = hook.check("open", call("taxly_page")).await;
    let deny = WIRE["replies"]["deny"]["reason"].as_str().unwrap();
    assert!(denied(&reply, deny), "{reply}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_task_whose_chat_is_gone_starts_again_and_says_so() {
    starts_again_and_says_so(true).await;
}

#[tokio::test]
async fn a_task_whose_chat_takes_no_prompt_starts_again_and_says_so() {
    starts_again_and_says_so(false).await;
}

async fn starts_again_and_says_so(refused: bool) {
    let (fixture, model, mut host, chat, _) = asked_for("taxes").await;
    host.break_for(&model, &chat).await;
    host.wait_snap("the new launch runs", |s| s.runtime.agent.is_some())
        .await;
    // It does not load, or the agent does not give up the turn that was cut in it.
    if refused {
        fixture.fakes.pi.script_opens(&[FakeOpen::Refuse]).unwrap();
    } else {
        fixture.fakes.pi.fail_next_lost_turn();
    }
    let hook = host.go_on_with(&model, &chat).await;
    let said = host.said_in(&chat).await;
    assert_eq!(said.last(), Some(&REPAIR_TEXT.paused.again), "{said:?}");
    assert!(!said.contains(&REPAIR_TEXT.paused.carries_on), "{said:?}");
    host.asks_about(&hook, "taxly_page").await;
    fixture.fakes.pi.release_turns().unwrap();
    let reply = host.finish(&chat).await;
    let mine = FAKE.replies.echo(&FX.approvals.intents["taxes"].text);
    assert!(reply.text.ends_with(&mine), "{}", reply.text);
    host.shutdown().await;
    fixture.assert_intact();
}

/// The chat had a turn before the task, which the agent's new chat is made of.
#[tokio::test]
async fn a_chat_rebuilt_from_saved_history_starts_the_task_again() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let pi = &fixture.fakes.pi;
    pi.release_turns().unwrap();
    let chat = host.plant().await;
    pi.hold_turns().unwrap();
    host.begin(Some(&chat), &FX.recall.code.ask).await;
    host.goes_on(&chat).await;
    host.break_for(&model, &chat).await;
    host.wait_snap("the new launch runs", |s| s.runtime.agent.is_some())
        .await;
    pi.script_opens(&[FakeOpen::Refuse]).unwrap();
    host.go_on_with(&model, &chat).await;
    pi.release_turns().unwrap();
    let reply = host.finish(&chat).await;
    assert!(reply.text.ends_with(&FX.recall.code.answer), "{reply:?}");
    assert_eq!(pi.imports().len(), 1);
    assert_eq!(
        host.said_in(&chat).await.last(),
        Some(&REPAIR_TEXT.paused.again)
    );
    host.shutdown().await;
    fixture.assert_intact();
}
