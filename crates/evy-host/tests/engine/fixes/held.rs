//! What waits for me: a fix I stopped, and a password I did not enter.

use super::*;
use crate::start::Window;
use crate::tools::elsewhere;
use evy_host::api::model::ModelState;
use evy_host::api::{StartRequest, StoreName};
use evy_host::model::ModelStep;

fn stopped(kind: FixKind, name: &str) -> String {
    let stopped = named(&of_kind(kind).stopped, name);
    let values = [("stopped", &*stopped), ("name", name)];
    fill(&texts().held.stopped.text, &values)
}

/// Nothing is done for what is held, however often EVY looks.
async fn left_alone(bench: &mut Bench, host: &mut Host) {
    host.look_now();
    host.held_then_withdrawn().await;
    host.look_now();
    host.held_then_withdrawn().await;
    assert!(bench.runs.try_recv().is_err(), "a fix was made");
}

/// EVY stopped the install of Ollama because I said so.
async fn stopped_install(bench: &mut Bench, host: &mut Host) -> EvyMessage {
    let run = bench.run_of(OLLAMA, FixKind::Install).await;
    let message = host.offers(&[STOP]).await;
    host.press(&message, STOP);
    let held = host.offers(&["go_on"]).await;
    assert!(run.end.is_closed());
    held
}

#[tokio::test]
async fn my_stop_is_not_retried_and_survives_a_restart() {
    let mut bench = Bench::new(&all_of_ollama());
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    let held = stopped_install(&mut bench, &mut host).await;
    assert_eq!(held.text, stopped(FixKind::Install, "Ollama"));
    assert_eq!(held.buttons[0].label, "Install now");
    let kept = json!([{"tool": "ollama", "why": "stopped"}]);
    assert_eq!(bench.holds(), kept);
    left_alone(&mut bench, &mut host).await;
    host.shutdown().await;

    let mut host = bench.start();
    host.wait_snap("it failed again", |s| {
        matches!(s.blocked, Some(Blocked::Failed { .. }))
    })
    .await;
    left_alone(&mut bench, &mut host).await;
    assert_eq!(fixes_in(&host.snap()), [held]);
    assert_eq!(bench.holds(), kept);
    bench.end(host).await;
}

#[tokio::test]
async fn a_closed_password_prompt_is_not_retried_and_survives_a_restart() {
    let mut bench = Bench::new(&all_of_ollama());
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    let closed = Some(HoldReason::ClosedPrompt);
    bench.run().await.ends_held("I closed it", closed);
    let held = host.offers(&["ask_again"]).await;
    let kept = json!([{"tool": "ollama", "why": "closed_prompt"}]);
    assert_eq!(bench.holds(), kept);
    left_alone(&mut bench, &mut host).await;
    host.shutdown().await;

    let mut host = bench.start();
    left_alone(&mut bench, &mut host).await;
    assert_eq!(fixes_in(&host.snap()), std::slice::from_ref(&held));
    host.press(&held, "ask_again");
    let run = bench.run_of(OLLAMA, FixKind::Install).await;
    assert_eq!(bench.holds(), json!([]));
    bench.checks.works(OLLAMA);
    run.succeeds();
    host.fixed().await;
    bench.end(host).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn my_stop_survives_start_with_a_new_chat_history_and_its_message_is_written_again() {
    let mut bench = Bench::new(&[]);
    let pi = bench.fixture.fakes.pi.clone();
    let first = pi.hold_next_prepare();
    pi.installed_by_evy();
    pi.speak_other_protocol_on_next_starts(1);
    let mut host = bench.start();
    wait_until("the first install", || pi.prepares() == 1).await;
    let _second = pi.hold_next_prepare();
    first.notify_one();
    let message = host
        .fix("it can be stopped", |m| choices(m).contains(&STOP))
        .await;
    host.press(&message, STOP);
    let held = host.offers(&["go_on"]).await;
    assert_eq!(held.text, stopped(FixKind::Reinstall, "Pi"));
    host.shutdown().await;
    drop(host);
    let kept = json!([{"tool": "pi-acp", "why": "stopped"}]);
    assert_eq!(bench.holds(), kept);

    bench.forget_holds();
    let mut window = Window::offline(&bench.fixture.dir, &bench.fixture.fakes);
    window.ask(StartRequest::StartFresh(StoreName::Chat));
    let mut host = window.started().await;
    let written = host.offers(&["go_on"]).await;
    assert_ne!(written.id, held.id);
    assert_eq!(written.text, stopped(FixKind::Install, "Pi"));
    assert_eq!(bench.holds(), kept);
    host.shutdown().await;
    assert!(bench.runs.try_recv().is_err());
}

#[tokio::test]
async fn a_held_tool_is_not_prepared_or_asked_for_at_start() {
    let bench = Bench::new(&[]);
    let pi = &bench.fixture.fakes.pi;
    pi.close_next_prompt();
    let mut host = bench.start();
    let held = host.offers(&["ask_again"]).await;
    assert_eq!((pi.prompts(), pi.starts()), (1, 0));
    host.shutdown().await;

    // It would be asked for again.
    pi.close_next_prompt();
    let mut host = bench.start();
    host.wait_snap("Pi failed", |s| {
        matches!(s.runtime.state, RuntimeState::Failed { .. })
    })
    .await;
    assert_eq!((pi.prompts(), pi.starts()), (1, 0));
    assert_eq!(fixes_in(&host.snap()), [held]);
    bench.end(host).await;
}

#[tokio::test]
async fn the_button_clears_that_tools_hold_and_starts_the_step() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install)]);
    let pi = bench.fixture.fakes.pi.clone();
    pi.close_next_prompt();
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    let run = bench.run().await;
    let message = host.offers(&[STOP, "ask_again"]).await;
    host.press(&message, STOP);
    let both = |m: &EvyMessage| m.buttons.len() == 2 && !choices(m).contains(&STOP);
    let message = host.fix("both wait for me", both).await;
    assert!(run.end.is_closed());
    let tools = |bench: &Bench| {
        let mut tools: Vec<String> = (bench.holds().as_array().unwrap().iter())
            .map(|hold| hold["tool"].as_str().unwrap().to_owned())
            .collect();
        tools.sort();
        tools
    };
    assert_eq!(tools(&bench), ["ollama", "pi-acp"]);

    host.press(&message, "ask_again");
    wait_until("Pi runs", || pi.starts() == 1).await;
    let message = host.offers(&["go_on"]).await;
    assert_eq!(tools(&bench), ["ollama"], "the other stays");
    assert!(bench.runs.try_recv().is_err());
    host.press(&message, "go_on");
    let run = bench.run_of(OLLAMA, FixKind::Install).await;
    assert_eq!(tools(&bench), [""; 0]);
    bench.checks.works(OLLAMA);
    run.succeeds();
    host.fixed().await;
    bench.end(host).await;
}

#[tokio::test]
async fn a_button_drawn_for_another_reason_clears_nothing() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install)]);
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    let network = Some(HoldReason::Network);
    bench.run().await.ends_held("no answer", network);
    let drawn = host.offers(&["try_again"]).await;
    host.press(&drawn, "try_again");
    let command = "sudo it".to_owned();
    let refused = Some(HoldReason::NoAdministrator { command });
    bench.run().await.ends_held("refused", refused);
    let held = |m: &EvyMessage| m.text.contains("sudo it");
    let now = host.fix("it waits for me", held).await;
    assert_eq!(choices(&now), choices(&drawn), "the same word");
    let kept = bench.holds();
    host.press(&drawn, "try_again");
    left_alone(&mut bench, &mut host).await;
    assert_eq!(bench.holds(), kept);
    assert_eq!(fixes_in(&host.snap()), std::slice::from_ref(&now));

    // Its installer was refused for something else since, which no message tells yet.
    let holds = bench.model.install_holds();
    holds.hold("ollama", HoldReason::ClosedPrompt);
    host.press(&now, "try_again");
    host.wait_logged("for another reason by now").await;
    left_alone(&mut bench, &mut host).await;
    assert_eq!(bench.holds(), kept);
    bench.end(host).await;
}

#[tokio::test]
async fn a_stopped_model_download_uses_the_same_button() {
    let mut bench = Bench::new(&[(MODEL, FixKind::DownloadAgain)]);
    bench.checks.breaks(MODEL);
    let mut host = bench.start();
    for _ in 0..2 {
        let run = bench.run_of(MODEL, FixKind::DownloadAgain).await;
        run.progress.report("42%");
        let message = host.offers(&[STOP]).await;
        host.press(&message, STOP);
        let held = host.offers(&["go_on"]).await;
        assert!(run.end.is_closed());
        assert_eq!(held.buttons[0].label, "Install now");
        let hold = json!([{"tool": "local_model", "why": "stopped"}]);
        assert_eq!(bench.holds(), hold);
        host.press(&held, "go_on");
    }
    let run = bench.run().await;
    bench.checks.works(MODEL);
    run.succeeds();
    host.fixed().await;
    bench.end(host).await;
}

#[tokio::test]
async fn stop_shows_stopping_until_the_installer_has_ended() {
    let bench = Bench::new(&[]);
    let pi = &bench.fixture.fakes.pi;
    pi.fail_next_starts(1);
    let mut host = bench.start();
    let told = host.offers(&["try_again"]).await;
    let gate = pi.hold_next_stop();
    host.press(&told, "try_again");
    let message = host.offers(&[STOP]).await;
    host.press(&message, STOP);
    let stopping = |m: &EvyMessage| m.progress.as_ref() == Some(&texts().stopping);
    let message = host.fix("it is stopping", stopping).await;
    assert!(message.buttons.is_empty());
    host.look_now();
    host.held_then_withdrawn().await;
    assert!(stopping(&fixes_in(&host.snap())[0]));
    let starts = pi.starts();
    gate.notify_one();
    host.offers(&["go_on"]).await;
    assert_eq!(pi.starts(), starts);
    bench.end(host).await;
}

#[tokio::test]
async fn a_stopped_install_that_cannot_be_ended_names_what_still_runs() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install)]);
    bench.checks.breaks(OLLAMA);
    *bench.left.lock().unwrap() = vec!["curl (4121)".to_owned()];
    let mut host = bench.start();
    let _run = bench.run().await;
    let message = host.offers(&[STOP]).await;
    host.press(&message, STOP);
    let named = fill(&texts().still_running, &[("left", "curl (4121)")]);
    let names = |m: &EvyMessage| m.progress.as_ref() == Some(&named);
    let message = host.fix("what still runs", names).await;
    assert!(message.buttons.is_empty());
    host.look_now();
    host.held_then_withdrawn().await;
    assert!(names(&fixes_in(&host.snap())[0]));
    bench.left.lock().unwrap().clear();
    host.look_now();
    host.offers(&["go_on"]).await;
    bench.end(host).await;
}

#[tokio::test]
async fn try_again_after_a_network_failure_does_not_meet_a_hold() {
    let bench = Bench::new(&[]);
    let pi = &bench.fixture.fakes.pi;
    pi.take_away();
    // As its install leaves it: nothing is tried for a while.
    (pi.install_holds()).hold(RuntimeKind::Pi.features_program(), HoldReason::Network);
    let mut host = bench.start();
    let told = host.offers(&["try_again"]).await;
    assert_eq!(bench.holds(), json!([]), "it is no decision of mine");
    assert_eq!(pi.starts(), 0);
    host.press(&told, "try_again");
    assert_eq!(host.fixed().await.text, named(&texts().works_again, "Pi"));
    host.wait_ready(RuntimeKind::Pi).await;
    bench.end(host).await;
}

#[tokio::test]
async fn the_four_refusals_read_differently() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install)]);
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    let mut read = Vec::new();
    let held = stopped_install(&mut bench, &mut host).await;
    read.push((held.text.clone(), held.buttons[0].label.clone()));
    host.press(&held, "go_on");
    let command = "sudo it".to_owned();
    for (reason, button, says) in [
        (
            HoldReason::ClosedPrompt,
            "ask_again",
            "I closed the password window",
        ),
        (
            HoldReason::NoAdministrator { command },
            "try_again",
            "sudo it",
        ),
        (HoldReason::Network, "try_again", "needs the internet"),
    ] {
        bench.run().await.ends_held("refused", Some(reason));
        let held = host.fix(says, |m| m.text.contains(says)).await;
        assert_eq!(choices(&held), [button]);
        read.push((held.text.clone(), held.buttons[0].label.clone()));
        host.press(&held, button);
    }
    let labels: Vec<&str> = read.iter().map(|(_, label)| label.as_str()).collect();
    assert_eq!(
        labels,
        ["Install now", "Ask me again", "Try again", "Try again"]
    );
    let run = bench.run().await;
    bench.checks.works(OLLAMA);
    run.succeeds();
    host.fixed().await;
    bench.end(host).await;
}

/// Whoever installs has it only from the file.
#[tokio::test]
async fn what_the_file_holds_is_held_whatever_an_installer_knows() {
    let mut bench = Bench::new(&all_of_ollama());
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    let held = stopped_install(&mut bench, &mut host).await;
    let kept = bench.holds();
    bench.forget_holds();
    left_alone(&mut bench, &mut host).await;
    assert_eq!(fixes_in(&host.snap()), [held]);
    assert_eq!(bench.holds(), kept);
    // It ends when the part works after all.
    bench.checks.works(OLLAMA);
    host.look_now();
    let works = named(&texts().works_again, "Ollama");
    assert_eq!(host.fixed().await.text, works);
    assert_eq!(bench.holds(), json!([]));
    bench.end(host).await;
}

#[tokio::test]
async fn a_stop_that_a_quit_cuts_short_is_still_a_stop() {
    let mut bench = Bench::new(&[
        (MODEL, FixKind::DownloadAgain),
        (MODEL, FixKind::StartAgain),
    ]);
    bench.checks.breaks(MODEL);
    *bench.left.lock().unwrap() = vec!["curl (4121)".to_owned()];
    let mut host = bench.start();
    let run = bench.run_of(MODEL, FixKind::DownloadAgain).await;
    let message = host.offers(&[STOP]).await;
    host.press(&message, STOP);
    host.fix("it is stopping", |m| m.buttons.is_empty()).await;
    let kept = bench.holds();
    host.shutdown().await;
    drop(run);

    let mut host = bench.start();
    let held = host.offers(&["go_on"]).await;
    assert_eq!(held.id, message.id);
    assert_eq!(record(&held).len(), record(&message).len(), "none is spent");
    left_alone(&mut bench, &mut host).await;
    assert_eq!(bench.holds(), kept);
    host.press(&held, "go_on");
    let run = bench.run_of(MODEL, FixKind::DownloadAgain).await;
    bench.checks.works(MODEL);
    run.succeeds();
    host.fixed().await;
    bench.end(host).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_switch_does_not_reinstall_an_agent_whose_install_i_stopped() {
    let bench = Bench::new(&[]);
    let pi = &bench.fixture.fakes.pi;
    let mut host = bench.fixture.ready_on(RuntimeKind::Hermes).await;
    host.shutdown().await;
    let kept = bench.stopped_before("pi-acp");
    pi.installed_by_evy();
    pi.speak_other_protocol_on_next_starts(1);
    let mut host = bench.start_with(Opts {
        runtime: Some(RuntimeKind::Hermes),
        ..bench.opts()
    });
    host.wait_ready(RuntimeKind::Hermes).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Pi));
    let back = |s: &HostSnapshot| {
        s.switch
            .as_ref()
            .is_some_and(|switch| switch.error.is_some())
            && s.runtime.kind == RuntimeKind::Hermes
            && s.blocked.is_none()
    };
    let snap = host.wait_snap("back on Hermes", back).await;
    let error = snap.switch.unwrap().error.unwrap();
    assert!(
        error.ends_with("EVY does not try again until I say so."),
        "{error}"
    );
    assert_eq!([pi.condemns(), pi.starts()], [0, 1]);
    assert_eq!(bench.holds(), kept);
    bench.end(host).await;
}

/// It is paused only to begin again.
#[tokio::test]
async fn my_stop_while_the_model_manager_begins_again_leaves_it_at_work() {
    let mut bench = Bench::new(&[(MODEL, FixKind::Install)]);
    let model = bench.model.clone();
    let why = "no answer".to_owned();
    let failure = ModelFailure::ServerUnreachable { why };
    model.say(|s| s.state = ModelState::Failed(failure));
    let mut host = bench.start();
    let gate = model.hold_next_pause();
    bench.run().await.succeeds();
    wait_until("the pause", || model.steps() == [ModelStep::Pause]).await;
    let message = host.offers(&[STOP]).await;
    host.press(&message, STOP);
    host.offers(&["go_on"]).await;
    gate.notify_one();
    host.fixed().await;
    assert_eq!(model.steps(), [ModelStep::Pause, ModelStep::Resume]);
    host.wait_ready(RuntimeKind::Pi).await;
    bench.end(host).await;
}

/// Another agent is no way around what I did not want installed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reinstall_whose_prompt_i_close_ends_the_list() {
    let bench = Bench::new(&[(PI, FixKind::OtherAgent)]);
    let pi = &bench.fixture.fakes.pi;
    pi.installed_by_evy();
    pi.speak_other_protocol_on_next_starts(1);
    let first = pi.hold_next_prepare();
    let mut host = bench.start();
    wait_until("the first install", || pi.prepares() == 1).await;
    let second = pi.hold_next_prepare();
    first.notify_one();
    wait_until("the reinstall", || pi.prepares() == 2).await;
    pi.close_next_prompt();
    second.notify_one();
    let held = host.offers(&["ask_again"]).await;
    assert_eq!(record(&held).len(), 1, "the reinstall is not spent");
    assert_eq!((pi.prompts(), pi.condemns()), (1, 1));
    bench.end(host).await;
}

/// Without Ollama here I use another computer's: EVY needs none here, and says nothing of it. What I
/// said of the install stays for when it does.
#[tokio::test]
async fn a_stopped_install_of_ollama_is_not_told_while_another_computer_has_the_model() {
    let mut bench = Bench::new(&all_of_ollama());
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    host.offers(&[STOP]).await;
    host.wait_snap("the agent runs", |s| s.runtime.state == RuntimeState::Ready)
        .await;
    let fixing = Some(REPAIR_TEXT.model.no_change.getting_ready.clone());
    assert_eq!(host.snap().model_use.no_pair_change, fixing);
    stopped_install(&mut bench, &mut host).await;
    let kept = bench.holds();
    host.wait_snap("I can choose", |s| s.model_use.no_pair_change.is_none())
        .await;
    host.send(Command::ChangeModel(elsewhere()));
    let quiet = |s: &HostSnapshot| {
        s.model_use.pair == elsewhere() && s.blocked.is_none() && fixes_in(s).is_empty()
    };
    host.wait_snap("no word of Ollama", quiet).await;
    host.look_now();
    host.prompt(None, &FX.prompts.probe).await.ok();
    assert_eq!(fixes_in(&host.snap()), []);
    host.shutdown().await;

    let mut host = bench.start();
    host.wait_snap("no word of Ollama after a restart", quiet)
        .await;
    host.prompt(None, &FX.prompts.probe).await.ok();
    assert_eq!(fixes_in(&host.snap()), []);
    assert_eq!(bench.holds(), kept);
    bench.end(host).await;
}
