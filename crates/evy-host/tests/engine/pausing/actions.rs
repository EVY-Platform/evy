//! What becomes of the steps of a task that pauses: a change that was done is not done twice, and one
//! that may have happened waits for my word.

use evy_host::api::{StartRequest, StoreName};

use super::*;
use crate::schedules::answer;

/// The words I am asked about the fixture call `workspace_write` with.
fn written(host: &Host) -> String {
    let call = call("workspace_write");
    let folder = host.snap().runtime.description.unwrap().session_cwd;
    let folder = Path::new(&folder).canonicalize().unwrap();
    let file = folder.join(call["arguments"]["path"].as_str().unwrap());
    format!("{} {}", call["tool"].as_str().unwrap(), file.display())
}

/// The outcome a hook reports.
fn outcome(word: evy_contracts::Outcome) -> Value {
    json!(word)
}

/// A task that did `workspace_write` with `ended` as its report, paused and went on. `None`: no report
/// came.
async fn went_on_after(
    ended: Option<evy_contracts::Outcome>,
) -> (HostFixture, Model, Host, String) {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let reply = hook.check("write", call("workspace_write")).await;
    assert!(allowed(&reply), "{reply}");
    if let Some(ended) = ended {
        let reported = hook.report_with(&reply, &outcome(ended), None).await;
        assert!(reported.is_some());
    }
    host.break_for(&model, &chat).await;
    model.works();
    (fixture, model, host, chat)
}

impl Host {
    async fn went_on(&mut self, chat: &str) -> Hook {
        self.goes_on(chat).await;
        self.hook(self.snap().runtime.session_id.unwrap())
    }
}

/// The prompt the task in `chat` went on with, as the agent echoes it.
async fn told(fixture: &HostFixture, host: &mut Host, chat: &str) -> String {
    fixture.fakes.pi.release_turns().unwrap();
    host.finish(chat).await.text
}

#[tokio::test]
async fn a_done_change_is_never_done_twice() {
    let done = Some(evy_contracts::Outcome::Completed);
    let (fixture, model, mut host, chat) = Box::pin(went_on_after(done)).await;
    let hook = host.went_on(&chat).await;
    let again = hook.check("again", call("workspace_write")).await;
    assert!(denied(&again, reason("already_done")), "{again}");
    // Nor after another pause. The same file with other words in it is no repeat, nor is another tool.
    let hook = host.break_and_go_on(&model, &chat).await;
    let again = hook.check("again", call("workspace_write")).await;
    assert!(denied(&again, reason("already_done")), "{again}");
    let mut reworded = call("workspace_write").clone();
    reworded["arguments"]["content"] = json!(FX.prompts.probe);
    hook.run("reworded", &reworded).await;
    hook.run("other", call("command")).await;
    let step = format!("- {}", written(&host));
    let told = told(&fixture, &mut host, &chat).await;
    assert!(told.contains(&REPAIR_TEXT.resume_prompt.done), "{told}");
    assert!(told.contains(&step), "{told}");
    host.shutdown().await;
}

/// With no pause between, the same step again is what the agent means.
#[tokio::test]
async fn a_change_asked_for_twice_in_one_go_is_no_repeat() {
    let (_fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    for id in ["one", "two"] {
        hook.run(id, call("command")).await;
    }
    let hook = host.break_and_go_on(&model, &chat).await;
    for id in ["three", "four"] {
        hook.run(id, call("workspace_write")).await;
    }
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_done_read_can_be_asked_for_again() {
    let (_fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    hook.run("read", call("workspace_read")).await;
    let hook = host.break_and_go_on(&model, &chat).await;
    hook.run("again", call("workspace_read")).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_step_that_failed_with_a_clear_error_is_not_done() {
    let failed = Some(evy_contracts::Outcome::Failed);
    let (_fixture, _model, mut host, chat) = Box::pin(went_on_after(failed)).await;
    let hook = host.went_on(&chat).await;
    assert_eq!(host.snap().messages, []);
    hook.run("again", call("workspace_write")).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_timed_out_step_is_unsure_not_failed() {
    let unknown = Some(evy_contracts::Outcome::Unknown);
    let (fixture, _model, mut host, chat) = Box::pin(went_on_after(unknown)).await;
    let question = host.unsure().await;
    assert_eq!(question.conversation_id, chat);
    assert_eq!(fixture.fakes.pi.prompted().len(), 1);
    assert!(host.stop(&chat).await.cancelled);
    host.wait_snap("nothing is asked any more", |s| s.messages.is_empty())
        .await;
    host.shutdown().await;
}

#[tokio::test]
async fn a_step_allowed_with_no_result_is_unsure() {
    let (_fixture, _model, mut host, chat) = Box::pin(went_on_after(None)).await;
    let question = host.unsure().await;
    let step = written(&host);
    let texts = &REPAIR_TEXT.paused;
    assert_eq!(question.text, fill(&texts.unsure, &[("step", &step)]));
    let labels: Vec<&str> = question.buttons.iter().map(|b| b.label.as_str()).collect();
    assert_eq!(labels, [&texts.repeat, &texts.skip]);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn an_unsure_read_is_repeated_without_a_question() {
    let (_fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    assert!(allowed(&hook.check("read", call("workspace_read")).await));
    let hook = host.break_and_go_on(&model, &chat).await;
    assert_eq!(host.snap().messages, []);
    hook.run("again", call("workspace_read")).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// Also through a quit.
#[tokio::test]
async fn an_unsure_change_asks_repeat_or_skip_and_waits_as_long_as_i_need() {
    let (fixture, _model, mut host, chat) = Box::pin(went_on_after(None)).await;
    let question = host.unsure().await;
    host.wait_snap("every part works", |s| s.blocked.is_none())
        .await;
    host.pass_ms(FX.scheduling.missed.hours * FX.scheduling.missed.hour_ms);
    let next = message(&new_id(), &FX.prompts.probe);
    host.send_message(&next);
    let snap = host.wait_line(&[&next]).await;
    assert_eq!(stage(&snap, &chat), Some(TurnStage::Paused));
    assert_eq!(snap.messages, std::slice::from_ref(&question));
    host.shutdown().await;
    drop(host);

    let mut host = restarted(&fixture, Opts::default()).await;
    host.paused(&chat).await;
    assert_eq!(host.unsure().await, question);
    assert_eq!(fixture.fakes.pi.prompted().len(), 1);
    host.send(answer(&question, "skip"));
    host.goes_on(&chat).await;
    assert_eq!(host.snap().messages, []);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// Everything that happens meanwhile leaves the stores alone, until I answer.
#[tokio::test]
async fn an_open_question_reads_the_stores_once() {
    let opts = Opts::default();
    let reads = opts.hooks.step_reads.clone();
    let (_fixture, model, mut host) = breakable(opts).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    assert!(allowed(&hook.check("write", call("workspace_write")).await));
    let before = reads.load(Ordering::Relaxed);
    host.break_for(&model, &chat).await;
    model.works();
    let question = host.unsure().await;
    host.wait_snap("every part works", |s| s.blocked.is_none())
        .await;
    for _ in 0..3 {
        let next = message(&new_id(), &FX.prompts.probe);
        host.send_message(&next);
        host.wait_line(&[&next]).await;
        host.send(Command::WithdrawWaiting {
            message_id: next.message_id,
        });
        host.wait_line(&[]).await;
    }
    assert_eq!(reads.load(Ordering::Relaxed), before + 1);
    host.send(answer(&question, "skip"));
    host.went_on(&chat).await;
    assert!(reads.load(Ordering::Relaxed) > before + 1);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// The question comes again each time: a page that needs my permission is not covered by the answer.
#[tokio::test]
async fn repeat_it_runs_the_step_once_with_fresh_checks() {
    let flags = scripted_classifier("flags_action");
    let (fixture, model, mut host) = breakable(Opts {
        classifier: flags,
        ..Opts::default()
    })
    .await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let write = call("workspace_write");
    assert!(allowed(&host.approve(&hook, "write", write).await));
    host.break_for(&model, &chat).await;
    let question = host.unsure().await;
    host.send(answer(&question, "repeat"));
    let hook = host.go_on_with(&model, &chat).await;
    let reply = host.approve(&hook, "again", write).await;
    assert!(allowed(&reply), "{reply}");
    // It is under way, and then it is done.
    let twice = hook.check("twice", write).await;
    assert!(denied(&twice, reason("already_done")), "{twice}");
    assert!(hook.report(&reply).await.is_some());
    let twice = hook.check("thrice", write).await;
    assert!(denied(&twice, reason("already_done")), "{twice}");
    let told = told(&fixture, &mut host, &chat).await;
    assert!(told.contains(&REPAIR_TEXT.resume_prompt.repeat), "{told}");
    host.shutdown().await;
}

#[tokio::test]
async fn skip_it_denies_the_step() {
    let (fixture, _model, mut host, chat) = Box::pin(went_on_after(None)).await;
    let question = host.unsure().await;
    host.send(answer(&question, "skip"));
    let hook = host.went_on(&chat).await;
    let again = hook.check("again", call("workspace_write")).await;
    assert!(denied(&again, reason("skipped")), "{again}");
    let told = told(&fixture, &mut host, &chat).await;
    assert!(told.contains(&REPAIR_TEXT.resume_prompt.skip), "{told}");
    host.shutdown().await;
}

#[tokio::test]
async fn a_crash_after_a_dispatch_asks_before_the_task_starts_again() {
    let (fixture, _model, mut host) = breakable(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    assert!(allowed(&hook.check("write", call("workspace_write")).await));
    host.kill().await;
    drop(host);
    let mut host = restarted(&fixture, Opts::default()).await;
    let question = host.unsure().await;
    assert_eq!(question.conversation_id, chat);
    host.paused(&chat).await;
    assert_eq!(fixture.fakes.pi.prompted().len(), 1);
    host.send(answer(&question, "repeat"));
    let hook = host.went_on(&chat).await;
    hook.run("again", call("workspace_write")).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// The chat store has the step, and the permission store never recorded it: it did not start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_link_is_saved_before_the_dispatch() {
    let (fixture, _model, mut host) = breakable(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let db = store_file(&fixture, StartPart::PermissionStore);
    let fault = WriteFault::on(&db, "operations", &[Write::Insert]);
    let step = hook.ask("write", call("workspace_write"));
    assert_eq!(host.failure().await.part, StartPart::PermissionStore);
    if let Some(reply) = step.await.unwrap() {
        assert!(!allowed(&reply), "{reply}");
    }
    drop((fault, host));
    let db = rusqlite::Connection::open(DataLayout::new(&fixture.dir).db()).unwrap();
    let count = "SELECT COUNT(*) FROM task_operations";
    let linked: i64 = db.query_row(count, [], |row| row.get(0)).unwrap();
    assert_eq!(linked, 1);
    drop(db);

    let mut host = restarted(&fixture, Opts::default()).await;
    let hook = host.went_on(&chat).await;
    assert_eq!(host.snap().messages, []);
    hook.run("write", call("workspace_write")).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_link_left_after_the_permission_store_was_started_fresh_is_unsure() {
    let (fixture, _model, mut host) = breakable(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    hook.run("write", call("workspace_write")).await;
    host.kill().await;
    drop(host);
    let mut window = start::Window::offline(&fixture.dir, &fixture.fakes);
    window.ask(StartRequest::StartFresh(StoreName::Permissions));
    let mut host = window.host().await;
    host.wait_started().await;
    let question = host.unsure().await;
    assert_eq!(question.conversation_id, chat);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}
