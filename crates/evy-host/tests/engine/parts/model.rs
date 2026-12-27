//! EVY's own model: when its full check runs again, and whose fault a server that is gone is.

use super::*;

/// A host whose checks `script` says, once it works, and its model.
async fn ready(fixture: &HostFixture, script: &Arc<Script>) -> (Host, Arc<NoopModelManager>) {
    let model = Arc::new(NoopModelManager::new());
    let opts = Opts {
        model: model.clone(),
        ..checked_by(script)
    };
    let host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    (host, model)
}

/// The server unloads the model, and loads it again.
async fn idle(host: &mut Host, model: &NoopModelManager) {
    for loaded in [false, true] {
        model.say(|s| s.loaded = loaded);
        host.wait_snap("the model", |s| s.model.loaded == loaded)
            .await;
    }
}

#[tokio::test]
async fn a_model_loaded_again_after_idling_is_checked_again() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[]);
    let (mut host, model) = ready(&fixture, &script).await;
    assert_eq!(script.checks(Of::Model), 1);
    // Another report of a model that stays loaded is no reason.
    model.say(|s| s.runner = Some("another".to_owned()));
    script.hold(&[Of::Model]);
    idle(&mut host, &model).await;
    let again = asks.of(Of::Model).await;
    // It worked, and nothing says yet that it does not.
    assert_eq!(host.snap().blocked, None);
    again.send(Err(wrong())).unwrap();
    host.wait_broken(&[PartId::LocalModel]).await;
    assert_eq!(script.checks(Of::Model), 2);
    host.shutdown().await;
}

/// The agent and the check would ask the model at the same time, and the check would call it slow.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_check_of_a_model_that_works_is_put_off_until_the_task_ended() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let (script, mut asks) = Script::holding(&[]);
    let (mut host, model) = ready(&fixture, &script).await;
    script.hold(&[Of::Model]);
    idle(&mut host, &model).await;
    let mut early = asks.of(Of::Model).await;
    let (chat, _hook) = host.streaming(&FX.prompts.greeting).await;
    timeout(TIMING.timeout(), early.closed())
        .await
        .expect("still checking beside the task");
    assert_eq!(script.checks(Of::Model), 2);
    fixture.fakes.pi.release_turns().unwrap();
    assert!(host.finish(&chat).await.turn_id.is_some());
    asks.of(Of::Model).await.send(Ok(())).unwrap();
    host.send(Command::CheckPart(PartId::Settings));
    host.part_checked().await;
    assert_eq!(host.snap().blocked, None);
    host.shutdown().await;
}

#[tokio::test]
async fn a_server_that_does_not_answer_fails_ollama_not_the_model() {
    let no_server = || Err(CheckFault::from(unreachable("nothing answers")));
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Model]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    let first = asks.of(Of::Model).await;
    script.hold(&[Of::Server, Of::Model]);
    first.send(no_server()).unwrap();
    asks.of(Of::Server).await.send(Err(silent())).unwrap();
    let snap = host.wait_broken(&[PartId::Ollama]).await;
    let waits = part(&snap, PartId::LocalModel).waits_for;
    assert_eq!(waits, Some(PartId::Ollama));

    // A server that answers, and never for the model, is not checked for ever.
    host.look();
    asks.of(Of::Server).await.send(Ok(())).unwrap();
    asks.of(Of::Model).await.send(no_server()).unwrap();
    let snap = host.wait_broken(&[PartId::LocalModel]).await;
    assert_eq!(part(&snap, PartId::Ollama).health, PartHealth::Ready);
    host.shutdown().await;
}
