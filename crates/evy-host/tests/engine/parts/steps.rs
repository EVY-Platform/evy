//! A step that arrives, or that I allow, while a part EVY needs does not work: it is refused,
//! whatever else goes on, and its task waits for the part.

use super::*;

/// A task of Pi that waits, on a host whose checks `script` says and whose model server is `model`.
async fn task(script: &Arc<Script>) -> (HostFixture, Arc<NoopModelManager>, Host, String, Hook) {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let model = Arc::new(NoopModelManager::new());
    let opts = Opts {
        model: model.clone(),
        ..checked_by(script)
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    (fixture, model, host, chat, hook)
}

/// The switch lets the task finish, but not past a part that does not work. It waits until the task
/// went on and ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_that_waits_for_the_task_lets_no_step_past_a_failed_part() {
    let (script, mut asks) = Script::holding(&[]);
    let (fixture, _model, mut host, chat, hook) = task(&script).await;
    let to = RuntimeKind::Hermes;
    host.send(Command::SwitchRuntime(to));
    let switching = Some(Blocked::Switching { to });
    host.wait_snap("the switch waits", |s| s.blocked == switching)
        .await;
    let waiting = hook.ask("page", call("mail_page"));
    host.questions(1).await;
    script.hold(&[Of::Model]);
    script.look_finds(Of::Model, Err(not_listed()));
    host.look();
    let health = failed(not_listed().reason());
    let snap = host.wait_part(PartId::LocalModel, health).await;
    assert_eq!(snap.blocked, switching);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(denied(&reply, reason("paused")), "{reply}");
    host.paused(&chat).await;
    script.look_finds(Of::Model, Ok(Vec::new()));
    asks.of(Of::Model).await.send(Ok(())).unwrap();
    host.goes_on(&chat).await;
    assert_eq!(host.snap().runtime.kind, RuntimeKind::Pi);
    fixture.fakes.pi.release_turns().unwrap();
    assert!(host.finish(&chat).await.turn_id.is_some());
    host.wait_ready(to).await;
    host.shutdown().await;
}

/// Its server stopped answering, and the check that follows has not said yet how it is. EVY's own tools
/// need neither the model nor the classifier.
#[tokio::test]
async fn a_step_that_arrives_while_a_part_is_checked_is_refused() {
    let (script, mut asks) = Script::holding(&[]);
    let (_fixture, model, mut host, chat, hook) = task(&script).await;
    script.hold(&[Of::Server]);
    model.say(|s| s.state = ModelState::Failed("Ollama stopped answering".to_owned()));
    let _checking = asks.of(Of::Server).await;
    let snap = host
        .wait_snap("Ollama is checked", |s| {
            waited_for(s).contains(&PartId::Ollama)
        })
        .await;
    let tool = mcp_tool_name(&MCP.server_name, &MCP.tools[0].name);
    let own = json!({"tool": tool, "arguments": {}});
    assert!(allowed(&hook.check("own", &own).await));
    let reply = hook.check("write", call("workspace_write")).await;
    assert!(denied(&reply, reason("paused")), "{reply}");
    host.paused_for(&chat, &snap).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// Each arrived while all worked. My answer comes after the model failed.
#[tokio::test]
async fn a_step_i_allow_after_a_part_failed_is_refused() {
    for decision in [OwnerDecision::Approve, OwnerDecision::Remember] {
        let (script, _asks) = Script::holding(&[]);
        let (fixture, _model, mut host, chat, hook) = task(&script).await;
        let waiting = hook.ask("page", call("mail_page"));
        let question = host.questions(1).await;
        script.hold(&[Of::Model]);
        script.look_finds(Of::Model, Err(not_listed()));
        host.look();
        let snap = host.wait_broken(&[PartId::LocalModel]).await;
        host.answer(&question, decision);
        let reply = waiting.await.unwrap().expect("an answer");
        assert!(denied(&reply, reason("paused")), "{reply}");
        host.paused_for(&chat, &snap).await;
        host.nothing_ran(&fixture);
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}
