//! The runtimes' own hooks: attaching, one check for each call, and file paths.

use super::support::engine_events::is_thought_chunk;
use super::support::live::own_stop_error;
use evy_contracts::Outcome;
use evy_contracts::parts::PartHealth;
use evy_host::runtime::fake::FakeOpen;

use super::waiting::message;
use super::*;

#[path = "hooks/browser.rs"]
mod browser;
#[path = "hooks/google.rs"]
mod google;
#[path = "hooks/notes.rs"]
mod notes;

/// The text the runtime is stopped with, once its stop ended in `stop`.
fn runtime_stop(why: &str, kind: RuntimeKind, stop: &str) -> String {
    let stops = &APPROVAL_TEXT["runtime_stops"];
    let stop = stops[stop].as_str().unwrap();
    let why = APPROVAL_TEXT["own_stops"][why]["runtime"].as_str().unwrap();
    fill(why, &[("runtime", kind.display_name()), ("stop", stop)])
}

/// The runtime EVY stopped for `why` stays failed until the owner restarts it, and the launch's
/// hook token opens nothing any more.
async fn stopped_for(host: &mut Host, why: &str, kind: RuntimeKind) {
    let expected = runtime_stop(why, kind, "exited");
    host.wait_snap(
        "the runtime stopped by EVY",
        |s| matches!(&s.runtime.state, RuntimeState::Failed { error } if *error == expected),
    )
    .await;
    assert!(host.observed.hook.current().is_none());
}

/// The session the engine opened for the live turn, once it waits for that session's hook (any
/// session but `before`, the one the snapshot showed until then).
async fn opened_session(host: &mut Host, before: Option<&str>) -> String {
    let before = before.map(str::to_owned);
    let snap = host
        .wait_snap("the turn's session opened", |s| {
            s.runtime.session_id.is_some() && s.runtime.session_id != before
        })
        .await;
    snap.runtime.session_id.unwrap()
}

/// Restarts `kind` on request and waits for the new launch to be ready.
async fn restart(host: &mut Host, kind: RuntimeKind) {
    let before = host.snap().runtime.started_at_ms;
    host.send(Command::RestartRuntime);
    host.wait_snap("restarted", |s| {
        s.runtime.kind == kind
            && s.runtime.state == RuntimeState::Ready
            && s.blocked.is_none()
            && s.runtime.started_at_ms.is_some()
            && s.runtime.started_at_ms != before
    })
    .await;
}

/// A hook that never attaches stops the runtime before the message is sent; attaches do not
/// outlive their launch.
#[tokio::test]
async fn hooks_a_session_is_prompted_only_after_its_hook_attached() {
    let pi = RuntimeKind::Pi;
    let wait = evy_host::config::Settings::defaults()
        .engine()
        .approvals
        .attach_wait;

    // The hook attaches after the session is ready: the turn waits for it, then runs.
    let fixture = HostFixture::new();
    fixture.fakes.pi.skip_attach();
    let mut host = fixture.ready().await;
    let chat = host.begin(None, &FX.prompts.greeting).await;
    let session = opened_session(&mut host, None).await;
    assert!(!fixture.fakes.pi.prompted().contains(&session));
    let attach = json!({
        "verb": WIRE["attach"]["verb"],
        "session_id": session,
    });
    assert_eq!(host.ask_hook(&attach).await, (200, json!({})));
    assert!(host.finish(&chat).await.turn_id.is_some());
    assert_eq!(fixture.fakes.pi.prompted(), std::slice::from_ref(&session));

    // A hook that never attaches: nothing is sent, and the runtime is stopped once the wait
    // that started when the session opened has passed.
    let next = host.begin(None, &FX.prompts.greeting).await;
    let unattached = opened_session(&mut host, Some(&session)).await;
    host.clock.advance(wait);
    let failed = host.finish(&next).await;
    assert_eq!(
        failed.error.as_deref(),
        Some(own_stop_error("not_attached", pi).as_str())
    );
    assert!(failed.text.is_empty() && !failed.cancelled, "{failed:?}");
    stopped_for(&mut host, "not_attached", pi).await;
    assert!(!fixture.fakes.pi.prompted().contains(&unattached));
    host.shutdown().await;

    // Attached on one launch, the chat's session is loaded on the next and must attach again.
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let first = host.prompt(None, &FX.prompts.greeting).await;
    assert!(first.turn_id.is_some(), "{first:?}");
    fixture.fakes.pi.skip_attach();
    restart(&mut host, pi).await;
    let again = host
        .begin(Some(&first.conversation_id), &FX.prompts.greeting)
        .await;
    let loaded = opened_session(&mut host, None).await;
    host.clock.advance(wait);
    let failed = host.finish(&again).await;
    assert_eq!(
        failed.error.as_deref(),
        Some(own_stop_error("not_attached", pi).as_str())
    );
    stopped_for(&mut host, "not_attached", pi).await;
    assert_eq!(fixture.fakes.pi.prompted(), [loaded]);
    host.shutdown().await;
}

/// Each ACP open is an attempt of its own. A Pi open that fails with the agent failing inside
/// before its hook attached (its `pi` exited because the hook did not load) stops Pi as a hook
/// that never attaches does. One that fails after its hook attached, or that the agent refuses
/// (an unknown session), is an ordinary failure: Pi stays. A load that fails is replaced by an
/// import, which must attach on its own: the failed load's attach does not vouch for it.
#[tokio::test]
async fn hooks_a_pi_open_that_fails_before_its_hook_attached_stops_pi() {
    let pi = RuntimeKind::Pi;
    for ordinary in [FakeOpen::Fail, FakeOpen::Refuse] {
        let fixture = HostFixture::new();
        fixture.fakes.pi.script_opens(&[ordinary]).unwrap();
        let mut host = fixture.ready().await;
        let failed = host.prompt(None, &FX.prompts.greeting).await;
        assert!(failed.turn_id.is_none(), "{ordinary:?}: {failed:?}");
        let error = failed.error.as_deref().unwrap();
        assert!(error.starts_with("EVY couldn't open this chat"), "{error}");
        host.wait_logged(&format!("failed: {error}")).await;
        assert_ne!(
            failed.error.as_deref(),
            Some(own_stop_error("not_attached", pi).as_str())
        );
        assert_eq!(
            host.snap().runtime.state,
            RuntimeState::Ready,
            "{ordinary:?}"
        );
        host.shutdown().await;
    }

    let fixture = HostFixture::new();
    fixture.fakes.pi.script_opens(&[FakeOpen::Die]).unwrap();
    let mut host = fixture.ready().await;
    let failed = host.prompt(None, &FX.prompts.greeting).await;
    assert_eq!(
        failed.error.as_deref(),
        Some(own_stop_error("not_attached", pi).as_str())
    );
    stopped_for(&mut host, "not_attached", pi).await;
    assert!(fixture.fakes.pi.prompted().is_empty());
    host.shutdown().await;

    // The chat's session is loaded again after a restart. A load refused as unknown, or one
    // that failed after attaching, is replaced by an import that attaches; one that failed
    // after attaching is replaced by an import whose `pi` exits before attaching: Pi stops.
    for (opens, commits) in [
        (&[FakeOpen::Refuse][..], true),
        (&[FakeOpen::Fail][..], true),
        (&[FakeOpen::Fail, FakeOpen::Die][..], false),
    ] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready().await;
        let first = host.prompt(None, &FX.prompts.greeting).await;
        assert!(first.turn_id.is_some(), "{first:?}");
        restart(&mut host, pi).await;
        fixture.fakes.pi.script_opens(opens).unwrap();
        let again = host
            .prompt(Some(&first.conversation_id), &FX.prompts.greeting)
            .await;
        if commits {
            assert!(again.turn_id.is_some(), "{opens:?}: {again:?}");
            assert_eq!(fixture.fakes.pi.imports().len(), 1, "{opens:?}");
        } else {
            assert_eq!(
                again.error.as_deref(),
                Some(own_stop_error("not_attached", pi).as_str()),
                "{opens:?}"
            );
            stopped_for(&mut host, "not_attached", pi).await;
        }
        host.shutdown().await;
    }
}

/// An open the owner stopped admits nothing, though its hook attached: the next prompt in the
/// chat opens its session again, and that open's attach lets it run.
#[tokio::test]
async fn hooks_a_stopped_open_leaves_nothing_and_the_chat_opens_again() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    fixture.fakes.pi.hold_sessions().unwrap();
    let chat = host.begin(None, &FX.prompts.greeting).await;
    host.send(Command::CancelTurn);
    host.wait_logged("cancelling the turn").await;
    fixture.fakes.pi.release_sessions().unwrap();
    assert!(host.finish(&chat).await.cancelled);
    let again = host.prompt(Some(&chat), &FX.prompts.greeting).await;
    assert!(again.turn_id.is_some(), "{again:?}");
    assert_eq!(host.snap().runtime.state, RuntimeState::Ready);
    host.shutdown().await;
}

/// Attaches are kept only for sessions being opened or admitted on this
/// launch. One outside any open is refused and kept nowhere, and a full launch makes room by
/// dropping the oldest attach instead of refusing the next session (the dropped session is
/// loaded, and attached, again when its chat is next used).
#[tokio::test]
async fn hooks_attaches_are_kept_only_for_open_or_admitted_sessions() {
    let fixture = HostFixture::new();
    let opts = Opts::tuned(|o| {
        o.limits.tools.max_attached_sessions = 1;
    });
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let attach = json!({
        "verb": WIRE["attach"]["verb"],
        "session_id": FX.prompts.greeting,
    });
    assert_eq!(host.ask_hook(&attach).await.0, 403);
    let session = &FX.prompts.greeting;
    host.wait_logged(&format!("attach of session {session:?} refused: no_open"))
        .await;
    let first = host.prompt(None, &FX.prompts.greeting).await;
    assert!(first.turn_id.is_some(), "{first:?}");
    let second = host.prompt(None, &FX.prompts.greeting).await;
    assert!(second.turn_id.is_some(), "{second:?}");
    let again = host
        .prompt(Some(&first.conversation_id), &FX.prompts.greeting)
        .await;
    assert!(again.turn_id.is_some(), "{again:?}");
    assert_eq!(host.snap().runtime.state, RuntimeState::Ready);
    host.shutdown().await;
}

/// A tool call the stream shows that no check allowed stops the runtime: Pi's completed call,
/// Pi's call still open with an empty id when the turn ends, and any call Hermes starts.
#[tokio::test]
async fn hooks_an_unchecked_tool_call_stops_the_runtime() {
    let keywords = &FAKE.keywords;
    for (kind, keyword) in [
        (RuntimeKind::Pi, &keywords.unchecked_call),
        (RuntimeKind::Pi, &keywords.unchecked_open),
        (RuntimeKind::Hermes, &keywords.unchecked_call),
    ] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready_on(kind).await;
        let reply = host.prompt(None, keyword).await;
        assert_eq!(
            reply.error.as_deref(),
            Some(own_stop_error("unchecked", kind).as_str()),
            "{kind} {keyword}: {reply:?}"
        );
        assert!(reply.turn_id.is_none() && !reply.cancelled, "{reply:?}");
        assert!(host.turn_ids(&reply.conversation_id).is_empty());
        host.wait_logged("which EVY did not check; stopping").await;
        stopped_for(&mut host, "unchecked", kind).await;
        // The owner restarts it, and it answers again.
        restart(&mut host, kind).await;
        assert!(
            host.prompt(None, &FX.prompts.greeting)
                .await
                .turn_id
                .is_some()
        );
        host.shutdown().await;
    }
}

/// A prompt that runs the fake hook `steps` in order.
pub(super) fn hook_steps(steps: &[&String]) -> String {
    let words: Vec<&str> = steps.iter().map(|step| step.as_str()).collect();
    format!("{} {}", FAKE.keywords.hook_steps, words.join(" "))
}

/// Each occurrence of a tool call needs its own check. Hermes may start a call once per allow,
/// even after the call was reported; Pi may not leave a second start of an allowed id open
/// because the first failed; a denied call Pi shows only the start of (an empty id) does not
/// stop it; and the stream is watched while the turn is being cancelled.
#[tokio::test]
async fn hooks_each_occurrence_of_a_call_needs_its_own_check() {
    let (pi, hermes) = (RuntimeKind::Pi, RuntimeKind::Hermes);
    let s = &FAKE.hook.steps;
    for (kind, steps) in [
        (hermes, &[&s.check, &s.start, &s.report, &s.start][..]),
        (pi, &[&s.check, &s.start, &s.start, &s.fail][..]),
    ] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready_on(kind).await;
        let reply = host.prompt(None, &hook_steps(steps)).await;
        assert_eq!(
            reply.error.as_deref(),
            Some(own_stop_error("unchecked", kind).as_str()),
            "{kind} {steps:?}: {reply:?}"
        );
        stopped_for(&mut host, "unchecked", kind).await;
        host.shutdown().await;
    }

    let fixture = HostFixture::new();
    let mut host = fixture.ready_on(pi).await;
    let refused = hook_steps(&[&s.check_empty, &s.start_empty]);
    let reply = host.prompt(None, &refused).await;
    assert_eq!(reply.ok(), FAKE.replies.echo(&refused));
    assert_eq!(host.snap().runtime.state, RuntimeState::Ready);
    host.shutdown().await;

    let fixture = HostFixture::new();
    let mut host = fixture.ready_on(hermes).await;
    let chat = host
        .begin(None, &hook_steps(&[&s.wait_cancel, &s.start]))
        .await;
    host.wait_event(|e| is_thought_chunk(e, &chat)).await;
    let reply = host.stop(&chat).await;
    assert_eq!(
        reply.error.as_deref(),
        Some(own_stop_error("unchecked", hermes).as_str()),
        "{reply:?}"
    );
    stopped_for(&mut host, "unchecked", hermes).await;
    host.shutdown().await;
}

/// A stop EVY makes itself is not reported failed until it ended, a restart
/// asked for meanwhile waits for it and does not stop the runtime again, a stop whose end was
/// not seen says so, the owner is told
/// what the runtime's commands left running (while any other stop only logs it and carries on),
/// and a launch that failed to start leaves no token behind.
#[tokio::test]
async fn hooks_a_stop_evy_makes_itself_ends_before_anything_starts() {
    let pi = RuntimeKind::Pi;
    let unchecked = hook_steps(&[&FAKE.hook.steps.start]);
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let gate = fixture.fakes.pi.hold_next_stop();
    let reply = host.prompt(None, &unchecked).await;
    assert_eq!(
        reply.error.as_deref(),
        Some(own_stop_error("unchecked", pi).as_str())
    );
    let stopping = runtime_stop("unchecked", pi, "stopping");
    let next = message(&new_id(), &FX.prompts.probe);
    let blocked = host.held(&next).await;
    assert!(
        matches!(&blocked, Blocked::Failed { parts }
        if matches!(&parts[0].health, PartHealth::Failed { reason }
            if reason.ends_with(&stopping))),
        "{blocked:?}"
    );
    assert_eq!(host.snap().runtime.state, RuntimeState::Stopped);
    let starts = fixture.fakes.pi.starts();
    host.send(Command::RestartRuntime);
    host.wait_snap("the restart waits for the stop", |s| {
        matches!(s.runtime.state, RuntimeState::Preparing { .. })
    })
    .await;
    assert_eq!(fixture.fakes.pi.starts(), starts);
    gate.notify_one();
    host.echoes_next(&next).await;
    host.wait_snap("restarted after the stop", |s| {
        s.runtime.state == RuntimeState::Ready && s.blocked.is_none()
    })
    .await;
    assert_eq!(fixture.fakes.pi.starts(), starts + 1);
    assert_eq!(
        fixture.fakes.pi.stops(),
        1,
        "the self-stop only: the restart does not stop it again"
    );
    host.shutdown().await;

    // A stop task that never saw the connection end reports that, not an exit.
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let once = std::sync::atomic::AtomicBool::new(false);
    let panic = "the stop broke";
    fixture.fakes.pi.on_stop(move || {
        assert!(once.swap(true, Ordering::SeqCst), "{panic}");
    });
    host.prompt(None, &unchecked).await;
    let unknown = APPROVAL_TEXT["runtime_stops"]["unknown"].as_str().unwrap();
    let state = host
        .wait_snap("the stop ended", |s| {
            matches!(s.runtime.state, RuntimeState::Failed { .. })
        })
        .await;
    let RuntimeState::Failed { error } = state.runtime.state else {
        unreachable!()
    };
    assert!(error.contains(unknown) && error.contains(panic), "{error}");
    host.shutdown().await;

    // What the runtime's commands left running is part of what the owner is told.
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let left = FX.left_running.clone();
    fixture.fakes.pi.leave_running_on_next_stop(left.clone());
    host.prompt(None, &unchecked).await;
    let ids: Vec<String> = left.iter().map(u32::to_string).collect();
    let stops = &APPROVAL_TEXT["runtime_stops"];
    let stop = fill(
        stops["left_running"].as_str().unwrap(),
        &[
            ("stop", stops["exited"].as_str().unwrap()),
            ("ids", &ids.join(", ")),
        ],
    );
    let expected = fill(
        APPROVAL_TEXT["own_stops"]["unchecked"]["runtime"]
            .as_str()
            .unwrap(),
        &[("runtime", pi.display_name()), ("stop", &stop)],
    );
    host.wait_snap(
        "the stop named what was left",
        |s| matches!(&s.runtime.state, RuntimeState::Failed { error } if *error == expected),
    )
    .await;
    host.shutdown().await;

    // Anywhere else, what a stop left running is only logged: a switch carries on.
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    fixture.fakes.pi.leave_running_on_next_stop(left);
    host.switch(RuntimeKind::Hermes).await;
    host.shutdown().await;

    // A launch that failed to start: its token opens nothing.
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    fixture.fakes.pi.fail_next_starts(1);
    host.send(Command::RestartRuntime);
    host.wait_snap("the restart failed", |s| {
        matches!(s.runtime.state, RuntimeState::Failed { .. })
    })
    .await;
    assert!(host.observed.hook.current().is_none());
    host.shutdown().await;
}

#[tokio::test]
async fn hooks_a_checked_call_runs_and_the_turn_commits() {
    for kind in RuntimeKind::ALL {
        let fixture = HostFixture::new();
        let mut host = fixture.ready_on(kind).await;
        let reply = host.prompt(None, &FAKE.keywords.checked_call).await;
        let allow = WIRE["replies"]["allow"]["decision"].as_str().unwrap();
        assert_eq!(reply.ok(), FAKE.replies.checked(allow), "{kind}");
        let turns = host.store.turns(&reply.conversation_id).unwrap();
        let called = &FAKE.hook.calls[&kind].tool_call_id;
        assert!(
            turns[0].tool_activity.iter().any(|a| a.id == *called),
            "{kind}: {:?}",
            turns[0].tool_activity
        );
        assert!(matches!(host.snap().runtime.state, RuntimeState::Ready));
        host.shutdown().await;
    }
}

/// A question about another command, one while two commands with the same text run (one of them
/// already questioned) and one about a command the stream showed ending are the owner's.
#[tokio::test]
async fn hooks_a_runtime_question_binds_to_an_allow_only_when_unambiguous() {
    let s = &FAKE.hook.steps;
    let (p, replies) = (&FAKE.permission, &FAKE.replies);
    let allowed = replies.permission(&replies.permission_selected(&p.allow.id), 1);
    let refused = replies.permission(&replies.permission_selected(&p.reject.id), 1);
    for (prompt, expected) in [
        (FAKE.keywords.checked_question_other.clone(), vec![&refused]),
        (
            hook_steps(&[
                &s.check_command,
                &s.ask_command,
                &s.check_command,
                &s.ask_command,
            ]),
            vec![&allowed, &refused],
        ),
        (
            hook_steps(&[&s.check_command, &s.end_command, &s.ask_command]),
            vec![&refused],
        ),
    ] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready_on(RuntimeKind::Hermes).await;
        let chat = host.begin(None, &prompt).await;
        let question = host.questions(1).await;
        host.answer(&question, OwnerDecision::Decline);
        let reply = host.finish(&chat).await;
        let expected: Vec<&str> = expected.iter().map(|text| text.as_str()).collect();
        assert_eq!(reply.ok(), expected.join("\n"), "{prompt}");
        host.shutdown().await;
    }
}

/// What the browser needs of the owner, its server's text that says so and how a runtime's hook carries a
/// browser step's failure (Hermes inside its envelope).
struct FirstStep {
    text: String,
    marker: String,
}

impl FirstStep {
    /// The step before the server can attach at all, the one when macOS blocks it, and the one each time
    /// it attaches, of the browser tried first, as the fake launch has it.
    fn each() -> [FirstStep; 3] {
        let browser: Value =
            serde_json::from_str(include_str!("../../../../config/runtimes/browser.json")).unwrap();
        let entry = &browser["browsers"][browser["preference"][0].as_str().unwrap()];
        let server = &browser["servers"][entry["server"].as_str().unwrap()];
        let steps = [
            ("first_step", "unreachable"),
            ("blocked_step", "blocked"),
            ("waiting_step", "waiting"),
        ];
        steps.map(|(step, texts)| {
            let marker = server[texts][0].as_str().unwrap().to_owned();
            let text = entry[step].as_str().unwrap().to_owned();
            FirstStep { text, marker }
        })
    }

    fn result(kind: RuntimeKind, outcome: Outcome, text: &str) -> String {
        match &FAKE.streams[&kind].result_envelope {
            None => text.to_owned(),
            Some(envelope) => {
                let key = match outcome {
                    Outcome::Completed => &envelope.result,
                    Outcome::Failed | Outcome::Unknown => &envelope.error,
                };
                json!({ key: text }).to_string()
            }
        }
    }

    /// Lists the pages under `id` and reports the listing ended as `outcome` with `text`.
    async fn report(&self, hook: &Hook, kind: RuntimeKind, id: &str, outcome: Outcome, text: &str) {
        let allow = hook.check(id, call("list_pages")).await;
        assert!(allowed(&allow), "{kind} {id}: {allow}");
        assert_eq!(allow["result"], wanted_result(), "{kind} {id}: {allow}");
        let result = FirstStep::result(kind, outcome, text);
        let recorded = (hook.report_with(&allow, &json!(outcome), Some(&result))).await;
        assert!(recorded.is_some(), "{kind} {id}");
    }

    /// How often the owner was shown the step so far.
    fn shown(&self, host: &Host) -> usize {
        (host.seen.iter())
            .filter(|e| {
                matches!(e, Event::ToolActivity { activity, .. }
                    if activity.title.as_deref() == Some(self.text.as_str()))
            })
            .count()
    }
}

/// When the browser server cannot reach the browser, the owner is told the one step that fixes
/// it, in the turn's tool activity: once in a turn, for a browser step that failed saying so.
/// A step that completed, or failed for another reason, shows nothing.
#[tokio::test]
async fn hooks_a_browser_that_cannot_be_reached_shows_the_owner_its_first_step_once() {
    for step in FirstStep::each() {
        shown_once_in_a_turn(&step).await;
    }
}

async fn shown_once_in_a_turn(step: &FirstStep) {
    let (completed, failed) = (Outcome::Completed, Outcome::Failed);
    let unreachable = format!("Error: {}. Is it running?", step.marker);
    let other = &FX.prompts.greeting;
    for kind in RuntimeKind::ALL {
        let fixture = HostFixture::new();
        fixture.fakes.pi.hold_turns().unwrap();
        fixture.fakes.hermes.hold_turns().unwrap();
        let mut host = fixture.ready_on(kind).await;
        // Events reach `seen` as the turn's end is awaited, so each count follows a stop.
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        step.report(&hook, kind, "completed", completed, &unreachable)
            .await;
        step.report(&hook, kind, "other failure", failed, other)
            .await;
        assert!(host.stop(&chat).await.cancelled);
        assert_eq!(step.shown(&host), 0, "{kind}");

        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        step.report(&hook, kind, "unreachable", failed, &unreachable)
            .await;
        step.report(&hook, kind, "unreachable again", failed, &unreachable)
            .await;
        assert!(host.stop(&chat).await.cancelled);
        assert_eq!(step.shown(&host), 1, "{kind}");

        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        step.report(&hook, kind, "next turn", failed, &unreachable)
            .await;
        assert!(host.stop(&chat).await.cancelled);
        assert_eq!(step.shown(&host), 2, "{kind}: once more in the next turn");
        host.shutdown().await;
    }
}

/// A runtime's own question about a command EVY allowed is answered by that allow, once; the
/// next one is the owner's.
#[tokio::test]
async fn hooks_the_owner_sees_the_models_own_command() {
    let hermes = RuntimeKind::Hermes;
    let s = &FAKE.hook.steps;
    let p = &FAKE.permission;
    let original = FAKE.hook.commands[&hermes].arguments["command"]
        .as_str()
        .unwrap();
    let fixture = HostFixture::new();
    let mut host = fixture.ready_on(hermes).await;
    let steps = hook_steps(&[&s.check_command, &s.ask_command, &s.ask_command]);
    let chat = host.begin(None, &steps).await;
    let question = host.questions(1).await;
    let titled = format!("{}: {original}", p.description);
    assert!(
        question.effect.iter().any(|fact| fact.value == titled),
        "{:?}",
        question.effect
    );
    let text = format!("{}\n$ {original}\n", p.description);
    assert!(question.details.contains(&text), "{}", question.details);
    assert!(
        question
            .choices
            .iter()
            .any(|c| c.decision == OwnerDecision::Approve),
        "{question:?}"
    );
    host.answer(&question, OwnerDecision::Decline);
    let answers = [&p.allow.id, &p.reject.id].map(|id| {
        FAKE.replies
            .permission(&FAKE.replies.permission_selected(id), 1)
    });
    assert_eq!(host.finish(&chat).await.ok(), answers.join("\n"));
    let turns = host.store.turns(&chat).unwrap();
    let activity = &turns[0].tool_activity[0];
    let title = format!("{}: {original}", FAKE.hook.commands[&hermes].tool);
    assert_eq!(activity.title.as_deref(), Some(title.as_str()));
    let input = activity.input.as_ref().unwrap();
    assert_eq!(input["command"], original);
    let output = activity.output.as_ref().unwrap();
    assert_eq!(
        output.pointer("/0/content/text").and_then(Value::as_str),
        Some(format!("$ {original}").as_str()),
        "{output}"
    );
    host.shutdown().await;
}

/// A file tool may not change EVY's own folder, wherever the path points from; reading it is
/// not refused for that.
#[tokio::test]
async fn hooks_file_tools_cannot_change_evys_own_folder() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let mut write = call("workspace_write").clone();
    let name = Path::new(write["arguments"]["path"].as_str().unwrap()).file_name();
    let inside = fixture.dir.join(name.unwrap());
    write["arguments"]["path"] = json!(inside.display().to_string());
    let reply = hook.check("protected", &write).await;
    assert!(denied(&reply, reason("protected")), "{reply}");
    // The refusal is in the audit, outside the workspace.
    let audit = permission_records(&fixture.dir).audit().unwrap();
    let [refused] = audit.as_slice() else {
        panic!("one refusal, not {audit:?}");
    };
    assert_eq!(refused.reason.as_deref(), Some(reason("protected")));
    assert!(refused.outside, "{refused:?}");
    let mut read = call("workspace_read").clone();
    read["arguments"]["path"] = json!(inside.display().to_string());
    assert!(!denied(
        &hook.check("read", &read).await,
        reason("protected")
    ));
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn hooks_hermes_file_tools_need_an_absolute_path() {
    let fixture = HostFixture::new();
    fixture.fakes.hermes.hold_turns().unwrap();
    let mut host = fixture.ready_on(RuntimeKind::Hermes).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let write = &call("workspace_write")["arguments"];
    let relative = write["path"].as_str().unwrap();
    let workspace = std::fs::canonicalize(fixture.fakes.hermes.describe().session_cwd).unwrap();
    let full = workspace.join(relative).display().to_string();
    let written = |path: &str| {
        json!({
            "tool": "write_file",
            "arguments": {"path": path, "content": write["content"]},
        })
    };
    let reply = hook.check("relative", &written(relative)).await;
    assert!(denied(&reply, reason("relative_path")), "{reply}");
    let audit = permission_records(&fixture.dir).audit().unwrap();
    let [refused] = audit.as_slice() else {
        panic!("one refusal, not {audit:?}");
    };
    assert_eq!(refused.reason.as_deref(), Some("relative_path"));
    hook.run("absolute", &written(&full)).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hooks_a_file_changed_while_the_store_is_busy_refuses_the_write() {
    let held = Gate::new();
    let hooks = EngineHooks {
        dispatch_gate: Some(held.gate.clone()),
        ..EngineHooks::default()
    };
    let opts = Opts {
        hooks,
        ..Opts::default()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let mut write = call("workspace_write").clone();
    let existing = publish_fake_write(&fixture.fakes.pi, &write);
    write["tool"] = json!("write");
    let waiting = hook.ask("busy", &write);
    let question = host.questions(1).await;
    let db = rusqlite::Connection::open(DataLayout::new(&fixture.dir).permissions_db()).unwrap();
    db.execute_batch("BEGIN IMMEDIATE").unwrap();
    host.answer(&question, OwnerDecision::Approve);
    held.wait_held().await;
    std::fs::write(&existing, FX.approvals.changed_content.as_bytes()).unwrap();
    held.release_one();
    db.execute_batch("ROLLBACK").unwrap();
    let reply = waiting.await.unwrap().unwrap();
    assert!(denied(&reply, reason("changed")), "{reply}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}
