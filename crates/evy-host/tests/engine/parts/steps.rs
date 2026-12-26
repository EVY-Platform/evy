//! A step that arrives, or that I allow, while a part EVY needs does not work: it is refused,
//! whatever else goes on.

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

impl Host {
    /// The task in `chat` ended because `part` held back the step `hook` asked about.
    async fn step_refused_for(&mut self, hook: &Hook, chat: &str, part: &PartStatus) {
        let reply = hook.check("write", call("workspace_write")).await;
        self.ended_for(&reply, chat, part).await;
    }

    async fn ended_for(&mut self, reply: &Value, chat: &str, part: &PartStatus) {
        assert!(denied(reply, reason("unavailable")), "{reply}");
        let error = self.finish(chat).await.error.unwrap();
        assert!(error.contains(&part.trouble().unwrap()), "{error}");
    }
}

/// The switch lets the task finish, but not past a part that does not work.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_that_waits_for_the_task_lets_no_step_past_a_failed_part() {
    let (script, _asks) = Script::holding(&[]);
    let (_fixture, _model, mut host, chat, hook) = task(&script).await;
    let to = RuntimeKind::Hermes;
    host.send(Command::SwitchRuntime(to));
    let switching = Some(Blocked::Switching { to });
    host.wait_snap("the switch waits", |s| s.blocked == switching)
        .await;
    script.hold(&[Of::Model]);
    script.look_finds(Of::Model, Err(not_listed()));
    host.look();
    let health = failed(not_listed().reason());
    let snap = host.wait_part(PartId::LocalModel, health).await;
    assert_eq!(snap.blocked, switching);
    let model = part(&snap, PartId::LocalModel);
    host.step_refused_for(&hook, &chat, model).await;
    host.shutdown().await;
}

/// Its server stopped answering, and the check that follows has not said yet how it is.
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
    let ollama = part(&snap, PartId::Ollama);
    host.step_refused_for(&hook, &chat, ollama).await;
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
        let model = part(&snap, PartId::LocalModel);
        host.ended_for(&reply, &chat, model).await;
        let dispatched = permission_records(&fixture.dir)
            .operations_in(&FX.rollback.states.interrupted)
            .unwrap();
        assert_eq!(dispatched, Vec::<String>::new());
        host.shutdown().await;
    }
}
