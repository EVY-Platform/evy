//! What a launch that is over can still reach.

use evy_host::runtime::endpoints::{HookEndpoint, ToolEndpoint};

use super::*;

/// The status EVY answers a call of `tool` with.
async fn call_status(tools: &ToolEndpoint, tool: &str) -> u16 {
    let call = json!({
        "jsonrpc": RPC.jsonrpc,
        "id": FX.tool_request_id,
        "method": MCP.methods.tools_call,
        "params": {"name": tool, "arguments": {}},
    });
    let sent = (reqwest::Client::new().post(tools.url()))
        .header(reqwest::header::AUTHORIZATION, tools.authorization())
        .json(&call)
        .send();
    sent.await.unwrap().status().as_u16()
}

impl Host {
    /// Where the launch that runs now reaches EVY.
    fn launch(&self) -> (HookEndpoint, ToolEndpoint) {
        let hook = &self.observed.hook;
        (hook.current().unwrap(), hook.tools().unwrap())
    }
}

#[tokio::test]
async fn both_tokens_are_new_at_every_launch() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let (hook, tools) = host.launch();
    let (attach, list) = (&WIRE["attach"], &FX.tools.list);
    assert_eq!(call_status(&tools, list).await, 200);
    host.send(Command::RestartRuntime);
    wait_until("a new Pi", || fixture.fakes.pi.starts() == 2).await;
    host.wait_ready(RuntimeKind::Pi).await;
    let (next_hook, next_tools) = host.launch();
    assert_ne!(next_hook.token(), hook.token());
    assert_ne!(next_tools.authorization(), tools.authorization());
    let unauthorized = 401;
    let asked = evy_host::runtime::fake::hook_post(&hook, attach).await;
    assert_eq!(asked.unwrap().0, unauthorized);
    assert_eq!(call_status(&tools, list).await, unauthorized);
    assert_eq!(call_status(&next_tools, list).await, 200);
    host.shutdown().await;
}

#[tokio::test]
async fn once_a_turn_is_pausing_checks_and_answers_are_refused() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let waiting = hook.ask("mail", call("mail_page"));
    let question = host.questions(1).await;
    let stop = fixture.fakes.pi.hold_next_stop();
    model.breaks();
    // The agent's processes are still being stopped.
    host.paused(&chat).await;
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("paused")));
    assert_eq!(
        hook.ask("late", call("workspace_read")).await.unwrap(),
        None
    );
    host.answer(&question, OwnerDecision::Approve);
    host.wait_snap("nothing is asked", |s| s.pending_approvals.is_empty())
        .await;
    host.nothing_ran(&fixture);
    stop.notify_one();
    host.shutdown().await;
}

#[tokio::test]
async fn a_reply_that_fails_revokes_both_tokens_before_the_parts_are_checked() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let mut host = fixture.ready().await;
    let (hook, tools) = host.launch();
    pi.hold_check().unwrap();
    let chat = host.begin(None, &FAKE.keywords.fail).await;
    host.paused(&chat).await;
    let asked = evy_host::runtime::fake::hook_post(&hook, &WIRE["attach"]).await;
    assert_eq!(asked.unwrap().0, 401);
    assert_eq!(call_status(&tools, &FX.tools.list).await, 401);
    assert!(!host.seen.iter().any(|e| is_turn_end(e, &chat)));
    pi.release_check().unwrap();
    assert!(host.finish(&chat).await.error.is_some());
    host.shutdown().await;
}

#[tokio::test]
async fn a_process_left_running_blocks_the_next_launch_and_the_replay() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let pi = &fixture.fakes.pi;
    let (chat, _) = host.streaming(&FX.prompts.greeting).await;
    pi.leave_running_on_next_stop(FX.left_running.clone());
    model.breaks();
    let ids: Vec<String> = FX.left_running.iter().map(u32::to_string).collect();
    let why = fill(
        &REPAIR_TEXT.reasons.left_running,
        &[("ids", &ids.join(", "))],
    );
    let left = |s: &HostSnapshot| matches!(&s.runtime.state, RuntimeState::Failed { error } if *error == why);
    host.wait_snap("Pi did not end", left).await;
    model.works();
    let next = message(&new_id(), &FX.prompts.probe);
    let Blocked::Failed { parts } = host.held(&next).await else {
        panic!("{:?}", host.snap().blocked)
    };
    assert_eq!(parts[0].id, PartId::Pi);
    host.paused(&chat).await;
    assert_eq!((pi.starts(), pi.prompted().len()), (1, 1));
    // A stop that ends it lets the task go on.
    host.send(Command::RestartRuntime);
    host.goes_on(&chat).await;
    wait_until("the agent has the prompt", || pi.prompted().len() == 2).await;
    assert_eq!(pi.starts(), 2);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_failed_cleanup_at_start_fails_the_agents_part() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.fail_next_cleanup();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let snap = host
        .wait_snap("Pi failed", |s| {
            matches!(s.runtime.state, RuntimeState::Failed { .. })
        })
        .await;
    let RuntimeState::Failed { error } = snap.runtime.state else {
        unreachable!()
    };
    assert!(error.contains("may still be running"), "{error}");
    assert_eq!(pi.starts(), 0);
    host.send(Command::RestartRuntime);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

/// For a part, for a reply that fails and for one the agent died in.
#[tokio::test]
async fn the_agent_process_is_stopped_at_every_pause() {
    for failing in [None, Some(&FAKE.keywords.fail), Some(&FAKE.keywords.crash)] {
        let (fixture, model, mut host) = breakable(Opts::default()).await;
        let pi = &fixture.fakes.pi;
        let old = pi.agent_pid().unwrap();
        pi.hold_check().unwrap();
        let chat = if let Some(failing) = failing {
            pi.release_turns().unwrap();
            host.begin(None, failing).await
        } else {
            let (chat, _) = host.streaming(&FX.prompts.greeting).await;
            model.breaks();
            chat
        };
        host.paused(&chat).await;
        wait_until("Pi is stopped", || pi.stops() == 1).await;
        assert_exits(old, TIMING.timeout(), "the agent of before the pause").await;
        host.shutdown().await;
    }
}

#[tokio::test]
async fn a_hook_request_with_the_old_token_is_refused_after_carrying_on() {
    let (_fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, old) = host.streaming(&FX.prompts.greeting).await;
    let running = old.check("write", call("workspace_read")).await;
    assert!(allowed(&running), "{running}");
    let new = host.break_and_go_on(&model, &chat).await;
    assert_eq!(new.session, old.session);
    let late = old.check_body("late", call("workspace_read"));
    assert_eq!(old.post(&late).await.unwrap().0, 401);
    assert!(old.report(&running).await.is_none());
    new.run("now", call("workspace_read")).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_schedule_change_with_the_old_tool_token_is_refused_after_carrying_on() {
    let (_fixture, model, mut host) = breakable(Opts::default()).await;
    let (chat, _) = host.streaming(&FX.prompts.greeting).await;
    let (_, old) = host.launch();
    host.break_and_go_on(&model, &chat).await;
    assert_eq!(call_status(&old, &FX.tools.create).await, 401);
    assert_eq!(call_status(&host.launch().1, &FX.tools.list).await, 200);
    assert_eq!(host.store.schedules().unwrap(), []);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// The token is right: the call was made in time, and reaches the engine too late.
#[tokio::test]
async fn an_own_tool_call_of_another_launch_or_another_turn_changes_nothing() {
    let (_fixture, _model, mut host) = breakable(Opts::default()).await;
    let (chat, _) = host.streaming(&FX.prompts.greeting).await;
    let (create, weekly) = (&FX.tools.create, &FX.schedule_tools.weekly);
    for (launch, turn) in [(-1, 0), (0, -1)] {
        host.observed.hook.shift_stamp(launch, turn);
        let refused = host.call_tool(create, weekly.clone()).await.unwrap_err();
        assert!(refused.contains("no longer active"), "{refused}");
        assert_eq!(host.store.schedules().unwrap(), []);
        host.observed.hook.shift_stamp(-launch, -turn);
    }
    host.call_tool(create, weekly.clone()).await.unwrap();
    assert_eq!(host.store.schedules().unwrap().len(), 1);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn an_opening_job_from_before_the_pause_writes_nothing() {
    let (fixture, model, mut host) = breakable(Opts::default()).await;
    let pi = &fixture.fakes.pi;
    pi.hold_sessions().unwrap();
    let chat = host.begin(None, &FX.prompts.greeting).await;
    host.break_for(&model, &chat).await;
    pi.release_sessions().unwrap();
    host.wait_snap("the new launch runs", |s| s.runtime.agent.is_some())
        .await;
    assert_eq!(host.store.counts().unwrap().runtime_sessions, 0);
    host.go_on_with(&model, &chat).await;
    let row = host.row(&chat, RuntimeKind::Pi);
    wait_until("the agent has the prompt", || pi.prompted().len() == 1).await;
    assert_eq!(pi.prompted(), [row.session_id]);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}
