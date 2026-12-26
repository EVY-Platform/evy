//! What a task changed with EVY's own tools, when it is started again: it gets the same answer, and
//! the change is not made twice.

use evy_contracts::runtime_names::mcp_tool_name;

use super::*;
use crate::scripts::same_prediction;

/// A task that asked for `tool` with `arguments` and was then cut by a crash, started again: the host,
/// the chat, and what the call was answered.
async fn cut_after(
    fixture: &HostFixture,
    mut host: Host,
    chat: &str,
    (tool, arguments): (&str, &Value),
) -> (Host, Value) {
    let first = host.call_tool(tool, arguments.clone()).await.unwrap();
    host.kill().await;
    drop(host);
    let mut host = restarted(fixture, Opts::default()).await;
    host.goes_on(chat).await;
    (host, first)
}

#[tokio::test]
async fn a_schedule_created_before_a_crash_is_not_created_twice() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let (tools, weekly) = (&FX.tools, &FX.schedule_tools.weekly);
    let (chat, _) = host.streaming(&FX.prompts.greeting).await;
    let call = (tools.create.as_str(), weekly);
    let (mut host, first) = cut_after(&fixture, host, &chat, call).await;
    drop(model);
    // The same tool asked for something else is another change.
    let daily = FX.schedule_tools.daily.clone();
    let other = host.call_tool(&tools.create, daily).await.unwrap();
    assert_ne!(other["schedule"]["id"], first["schedule"]["id"]);
    // A model that repeats the call gets that answer again.
    for _ in 0..2 {
        let again = host.call_tool(&tools.create, weekly.clone()).await;
        assert_eq!(again.unwrap(), first);
    }
    assert_eq!(host.store.schedules().unwrap().len(), 2);
    // Another change is made, and so is the same one when the task means a second.
    let by_id = json!({"id": first["schedule"]["id"]});
    host.call_tool(&tools.pause, by_id).await.unwrap();
    let second = host.call_tool(&tools.create, weekly.clone()).await;
    assert_ne!(second.unwrap(), first);
    assert_eq!(host.store.schedules().unwrap().len(), 3);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_run_queued_before_a_crash_is_not_queued_twice() {
    let (fixture, _model, mut host) = breakable(Opts::default()).await;
    let tools = &FX.tools;
    let (chat, _) = host.streaming(&FX.prompts.greeting).await;
    let created = host.call_tool(&tools.create, FX.schedule_tools.weekly.clone());
    let by_id = json!({"id": created.await.unwrap()["schedule"]["id"]});
    let call = (tools.run.as_str(), &by_id);
    let (mut host, first) = cut_after(&fixture, host, &chat, call).await;
    let again = host.call_tool(&tools.run, by_id).await.unwrap();
    assert_eq!(again, first);
    assert_eq!(host.store.runs().unwrap().len(), 1);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// It is saved with its task, and neither the classifier nor the permission store hears of it.
#[tokio::test]
async fn an_own_tool_change_has_no_classifier_score() {
    let scored = Arc::new(AtomicUsize::new(0));
    let (counted, script) = (scored.clone(), same_prediction("clears"));
    let classifier = TestClassifier::Scripted(Arc::new(move |inputs| {
        counted.fetch_add(1, Ordering::SeqCst);
        script(inputs)
    }));
    let (fixture, model, mut host) = breakable(Opts {
        classifier,
        ..Opts::default()
    })
    .await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let (create, weekly) = (&FX.tools.create, &FX.schedule_tools.weekly);
    let own = json!({"tool": mcp_tool_name(&MCP.server_name, create), "arguments": weekly});
    let reply = hook.check("own", &own).await;
    assert!(allowed(&reply), "{reply}");
    let created = host.call_tool(create, weekly.clone()).await.unwrap();
    assert!(hook.report(&reply).await.is_some());

    // It is done, so nothing is asked after a pause, and the agent is told so.
    host.break_and_go_on(&model, &chat).await;
    assert_eq!(host.snap().messages, []);
    let again = host.call_tool(create, weekly.clone()).await.unwrap();
    assert_eq!(again, created);
    fixture.fakes.pi.release_turns().unwrap();
    let told = host.finish(&chat).await.text;
    assert!(told.contains(&REPAIR_TEXT.resume_prompt.done), "{told}");
    assert!(told.contains(&format!("- {create} ")), "{told}");
    host.shutdown().await;
    assert_eq!(scored.load(Ordering::SeqCst), 0);
    let audit = permission_records(&fixture.dir).audit().unwrap();
    assert!(audit.is_empty(), "{audit:?}");
}
