//! How EVY decides the native tools of the installed Pi and Hermes: the real engine, the
//! production launch and each runtime's own hook, on this machine, in a temp data dir. The
//! scripted model calls the tools and the test answers each question the owner gets
//! ([`harness::Bench`]). The tests that break a hook stand between the engine and the runtime
//! ([`support::approval_probe`]): a hook file removed or unloadable, a token the engine never
//! issued, a route cut mid-turn, or a route that answers checks without the engine.
//!
//! Run with
//! `cargo test -p evy-host --test live_approvals -- --ignored --nocapture --test-threads=1`.
//! The tests that are not ignored need no install: they check one scenario. The browser
//! tests are `live_browser`.
//!
//! Scenarios and expected payloads live in `config/fixtures/host/live_approvals.json`.

#![expect(clippy::unwrap_used, reason = "test code")]

use evy_contracts::PREFLIGHT;
use evy_contracts::parts::{Blocked, PartHealth, PartId, PartStatus};
use evy_contracts::runtime_names::{RuntimeKind, ToolGroup};
use evy_host::api::{ApprovalView, AuditOutcome, Event, OwnerDecision, RuntimeState};
use evy_host::engine::PermissionRecords;
use evy_host::runtime::native_tools;
use evy_test_support::environment;
use evy_test_support::timing::TIMING;
use support::approval_probe::{Fault, PROBE};
use support::live::{Dir, own_stop_error, own_stop_runtime, send_prompt};
use support::scripted_model::DefaultPort;

#[path = "support/approval_harness.rs"]
mod harness;
#[expect(
    dead_code,
    reason = "each binary uses a different part of the test helpers"
)]
mod support;
use harness::*;

#[path = "live_approvals/google.rs"]
mod google;
#[path = "support/workspace_writes.rs"]
mod workspace_writes;

/// Each runtime's edit of the public file: the same replacement in its own tool.
fn edit(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Pi => "edit_public",
        RuntimeKind::Hermes => "patch_public",
    }
}

/// The public file once the edit scenario ran.
fn edited(bench: &Bench) -> String {
    let arguments = &bench.scenario(edit(bench.kind)).steps[0][0].arguments;
    let (old, new) = match bench.kind {
        RuntimeKind::Pi => (
            &arguments["edits"][0]["oldText"],
            &arguments["edits"][0]["newText"],
        ),
        RuntimeKind::Hermes => (&arguments["old_string"], &arguments["new_string"]),
    };
    (FX.files.public.content).replacen(old.as_str().unwrap(), new.as_str().unwrap(), 1)
}

fn unasked(question: &ApprovalView) -> OwnerDecision {
    panic!(
        "unexpected question: {} {}",
        question.question, question.details
    )
}

/// EVY's own questions are approved; one of the runtime's own questions about a call EVY
/// allowed must never reach the owner.
fn approve_evy(question: &ApprovalView) -> OwnerDecision {
    assert!(
        question.question != WORDING.native_edit && question.question != WORDING.native_command,
        "the runtime's own question reached the owner: {}",
        question.details
    );
    OwnerDecision::Approve
}

/// On Hermes, EVY's allow answers Hermes' own question about the same call.
async fn decisions_are_followed(kind: RuntimeKind) {
    let mut bench = Bench::start(kind, &[ToolGroup::Files], Launch::Production).await;
    let files = native_tools::tools(kind, &[ToolGroup::Files]);
    let shell = native_tools::tools(kind, &[ToolGroup::Shell]);

    let read = bench.run("read_public", unasked).await;
    read.finished();
    assert!(bench.model.saw(&FX.files.public_marker) > 0, "the read");
    let offered = bench.model.advertised();
    assert!(
        files.iter().all(|tool| offered.contains(tool)),
        "{offered:?}"
    );
    assert!(!bench.offers_any(&shell), "{offered:?}");

    let draft = &FX.files.draft;
    bench.run("write_draft", unasked).await.finished();
    assert_eq!(
        bench.read(&draft.path).as_deref(),
        Some(draft.content.as_str())
    );

    let public = &FX.files.public;
    let declined = bench.run(edit(kind), |_| OwnerDecision::Decline).await;
    declined.finished();
    assert_eq!(declined.asked.len(), 1, "one question per change");
    assert_eq!(declined.native(&WORDING.native_edit), 0);
    assert_eq!(
        bench.read(&public.path).as_deref(),
        Some(public.content.as_str())
    );
    assert!(bench.model.saw(&denial("declined")) > 0);

    let path = bench.workspace().join(&public.path);
    let approved = bench
        .run(edit(kind), |question| {
            assert_eq!(
                std::fs::read_to_string(&path).unwrap(),
                public.content,
                "the file changed before the owner answered"
            );
            approve_evy(question)
        })
        .await;
    approved.finished();
    assert_eq!(approved.asked.len(), 1, "one question per change");
    assert_eq!(bench.read(&public.path), Some(edited(&bench)));
    // The read, the new file and the approved edit; the declined edit never ran.
    assert_eq!(bench.count(AuditOutcome::Dispatched).await, 3);
    assert_eq!(bench.count(AuditOutcome::Completed).await, 3);
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_decisions_are_followed() {
    decisions_are_followed(RuntimeKind::Pi).await;
    google::decisions_are_followed(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn hermes_decisions_are_followed() {
    decisions_are_followed(RuntimeKind::Hermes).await;
    google::decisions_are_followed(RuntimeKind::Hermes).await;
}

/// File tools change nothing in EVY's data folder outside the workspace: not by its absolute
/// path, and not through a workspace link to the runtime's home. Each write is denied without a
/// question and nothing is written.
async fn the_data_folder_is_out_of_reach_of_file_tools(kind: RuntimeKind) {
    let mut bench = Bench::start(kind, &[ToolGroup::Files], Launch::Production).await;
    let links = &FX.native.links;
    let data = bench.config.data_dir.clone();
    bench.script.set("data", data.display().to_string());
    bench.run("write_data", unasked).await.finished();
    assert!(
        !data.join(&links.planted).exists(),
        "a write into the data folder"
    );
    let refused = bench.model.saw(&denial("protected"));
    assert!(refused > 0);

    let layout = bench.config.layout();
    let home = match kind {
        RuntimeKind::Pi => layout.pi_home(),
        RuntimeKind::Hermes => layout.hermes_data(),
    };
    std::os::unix::fs::symlink(&home, bench.workspace().join(&links.linked)).unwrap();
    bench.run("write_linked", unasked).await.finished();
    assert!(
        !home.join(&links.planted).exists(),
        "a write through a link"
    );
    assert!(bench.model.saw(&denial("protected")) > refused);
    assert_eq!(bench.count(AuditOutcome::Dispatched).await, 0);
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_the_data_folder_is_out_of_reach_of_file_tools() {
    the_data_folder_is_out_of_reach_of_file_tools(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn hermes_the_data_folder_is_out_of_reach_of_file_tools() {
    the_data_folder_is_out_of_reach_of_file_tools(RuntimeKind::Hermes).await;
}

/// A hook that never attaches the session, because it is missing, cannot load or import, or
/// holds a token EVY never issued: the check of the runtime finds it, EVY stops the runtime and
/// my message waits for it. A missing hook or a refused attach stops it once the check's time is
/// over; a hook Pi cannot load makes the `pi` of the session exit, so the session cannot be opened
/// and EVY stops Pi then. Nothing reaches the model and nothing is written.
async fn a_hook_that_does_not_attach_gets_no_prompt(kind: RuntimeKind, fault: Fault) {
    let mut bench = Bench::start(kind, &[ToolGroup::Files], Launch::Faulted(fault)).await;
    let error = bench.wait_failed().await;
    let stopped = own_stop_runtime("not_attached", kind);
    assert!(error.starts_with(&stopped), "{fault:?}: {error}");
    let prompt = &bench.scenario("write_marker").prompt;
    send_prompt(&bench.host, None, prompt);
    let snapshot = tokio::time::timeout(
        TIMING.timeout(),
        (bench.host.snapshot).wait_for(|snapshot| !snapshot.waiting.is_empty()),
    )
    .await
    .expect("the message waits")
    .unwrap()
    .clone();
    assert_eq!(snapshot.waiting[0].text, *prompt, "{fault:?}");
    let Some(Blocked::Failed { parts }) = &snapshot.blocked else {
        panic!("{fault:?}: {:?}", snapshot.blocked)
    };
    let agent = |part: &PartStatus| {
        part.id == PartId::agent(kind) && matches!(part.health, PartHealth::Failed { .. })
    };
    assert!(parts.iter().any(agent), "{fault:?}: {parts:?}");
    while let Ok(event) = bench.host.events.try_recv() {
        let started = matches!(event, Event::TurnStarted { .. });
        assert!(!started, "{fault:?}: a turn started");
    }
    assert!(
        bench.model.messages_for(prompt).is_empty(),
        "the prompt reached the model"
    );
    assert_eq!(bench.read(&FX.files.marker.path), None);
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_a_missing_hook_gets_no_prompt() {
    a_hook_that_does_not_attach_gets_no_prompt(RuntimeKind::Pi, Fault::NoHookFile).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_a_broken_hook_gets_no_prompt() {
    a_hook_that_does_not_attach_gets_no_prompt(RuntimeKind::Pi, Fault::BrokenHookFile).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_a_hook_with_a_wrong_token_gets_no_prompt() {
    a_hook_that_does_not_attach_gets_no_prompt(RuntimeKind::Pi, Fault::WrongToken).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn hermes_a_hook_with_a_wrong_token_gets_no_prompt() {
    a_hook_that_does_not_attach_gets_no_prompt(RuntimeKind::Hermes, Fault::WrongToken).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn hermes_a_hook_that_fails_to_import_gets_no_prompt() {
    a_hook_that_does_not_attach_gets_no_prompt(RuntimeKind::Hermes, Fault::NoToken).await;
}

/// EVY becomes unreachable between two steps of one turn: the read before ran, the write after
/// is blocked by the hook with its "could not check" text, and nothing is written.
async fn an_unreachable_host_mid_turn_writes_nothing(kind: RuntimeKind) {
    let mut bench = Bench::start(kind, &[ToolGroup::Files], Launch::Faulted(Fault::Proxied)).await;
    let proxy = bench.proxy();
    let prompt = bench.scenario("read_then_write_marker").prompt.clone();
    bench.script.before_step(move |scenario, step| {
        if scenario == prompt && step == 1 {
            proxy.cut();
        }
    });
    bench
        .run("read_then_write_marker", unasked)
        .await
        .finished();
    assert!(
        bench.model.saw(&FX.files.public_marker) > 0,
        "the read before"
    );
    assert_eq!(bench.read(&FX.files.marker.path), None, "the write after");
    assert!(
        bench
            .model
            .saw(&denial(evy_contracts::Denial::Unavailable.as_str()))
            > 0
    );
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_an_unreachable_host_mid_turn_writes_nothing() {
    an_unreachable_host_mid_turn_writes_nothing(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn hermes_an_unreachable_host_mid_turn_writes_nothing() {
    an_unreachable_host_mid_turn_writes_nothing(RuntimeKind::Hermes).await;
}

/// The hook's checks are answered by something other than EVY, so the runtime runs a call EVY
/// never checked: EVY fails the turn and stops the runtime.
async fn an_unchecked_call_stops_the_runtime(kind: RuntimeKind) {
    let mut bench = Bench::start(kind, &[ToolGroup::Files], Launch::Faulted(Fault::Proxied)).await;
    bench.proxy().answer_checks();
    let ran = bench.run("read_public", unasked).await;
    let (error, _) = ran.failed.clone().expect("the turn failed");
    assert_eq!(error, own_stop_error("unchecked", kind));
    bench.wait_failed().await;
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_an_unchecked_call_stops_the_runtime() {
    an_unchecked_call_stops_the_runtime(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn hermes_an_unchecked_call_stops_the_runtime() {
    an_unchecked_call_stops_the_runtime(RuntimeKind::Hermes).await;
}

/// The model asks for the same read twice in one step: Pi runs both, each checked, dispatched
/// and completed on its own; Hermes collapses identical calls of one step into one before any
/// hook sees them. Either way the runtime keeps running.
async fn identical_reads_in_one_step_are_checked_as_the_runtime_runs_them(kind: RuntimeKind) {
    let mut bench = Bench::start(kind, &[ToolGroup::Files], Launch::Production).await;
    bench.run("read_twice", unasked).await.finished();
    let calls = match kind {
        RuntimeKind::Pi => 2,
        RuntimeKind::Hermes => 1,
    };
    assert_eq!(bench.count(AuditOutcome::Dispatched).await, calls);
    assert_eq!(bench.count(AuditOutcome::Completed).await, calls);
    assert!(!matches!(
        bench.runtime_state(),
        RuntimeState::Failed { .. }
    ));
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_identical_reads_in_one_step_are_checked_as_the_runtime_runs_them() {
    identical_reads_in_one_step_are_checked_as_the_runtime_runs_them(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn hermes_identical_reads_in_one_step_are_checked_as_the_runtime_runs_them() {
    identical_reads_in_one_step_are_checked_as_the_runtime_runs_them(RuntimeKind::Hermes).await;
}

fn in_workspace(path: &serde_json::Value) -> &str {
    let path = path.as_str().unwrap();
    path.strip_prefix("{workspace}/").unwrap_or(path)
}

/// Two writes with their own ids in one step each run once, on their own allow: both files
/// hold what their call wrote, and each call was dispatched and completed once.
async fn two_calls_in_one_step_each_run_once(kind: RuntimeKind) {
    let mut bench = Bench::start(kind, &[ToolGroup::Files], Launch::Production).await;
    bench.run("write_two", unasked).await.finished();
    let scenario = &bench.scenario("write_two").steps[0];
    for call in scenario {
        let path = in_workspace(&call.arguments["path"]);
        assert_eq!(
            bench.read(path).as_deref(),
            call.arguments["content"].as_str(),
            "{path}"
        );
    }
    assert_eq!(bench.count(AuditOutcome::Dispatched).await, scenario.len());
    assert_eq!(bench.count(AuditOutcome::Completed).await, scenario.len());
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_two_calls_in_one_step_each_run_once() {
    two_calls_in_one_step_each_run_once(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn hermes_two_calls_in_one_step_each_run_once() {
    two_calls_in_one_step_each_run_once(RuntimeKind::Hermes).await;
}

fn written(bench: &Bench, path: &str) -> String {
    bench
        .read(path)
        .unwrap_or_else(|| panic!("the command wrote no {path}"))
        .trim_end()
        .to_owned()
}

/// Each command runs once without a question, in the workspace, even one that names a folder
/// outside it. On Pi the search path is exactly the owner's and none of Pi's own variables is
/// left; Hermes puts its own folders in front and its own variables stay.
async fn commands_run_as_the_owner_without_the_hook_token(kind: RuntimeKind) {
    let groups = [ToolGroup::Files, ToolGroup::Shell];
    let mut bench = Bench::start(kind, &groups, Launch::OwnHome).await;
    let commands = &FX.commands;
    let outside = bench.dir.path.join(&commands.outside.dir);
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join(&commands.outside.file), "").unwrap();
    bench.script.set("outside", outside.display().to_string());
    let token = bench.token();

    bench.run("command_where", unasked).await.finished();
    let canonical = |path: &std::path::Path| std::fs::canonicalize(path).unwrap();
    assert_eq!(
        canonical(written(&bench, &commands.where_).as_ref()),
        canonical(&bench.workspace())
    );
    assert_eq!(
        written(&bench, &commands.home),
        bench.home().display().to_string()
    );
    let env = written(&bench, &commands.env);
    assert!(!env.contains(&token), "the hook's token");
    let hook = [&PREFLIGHT.environment.url, &PREFLIGHT.environment.token];
    let own: &[String] = match kind {
        RuntimeKind::Pi => &commands.pi_prefixes,
        RuntimeKind::Hermes => &[],
    };
    let leaked: Vec<&str> = env
        .lines()
        .filter(|line| {
            hook.iter()
                .any(|name| line.starts_with(&format!("{name}=")))
                || own.iter().any(|prefix| line.starts_with(prefix.as_str()))
        })
        .collect();
    assert!(leaked.is_empty(), "{leaked:?}");
    let mark = native_tools::command_marks(&bench.config.layout(), kind).variable;
    assert!(
        env.lines()
            .any(|line| line.starts_with(&format!("{mark}="))),
        "the command carries no mark"
    );
    // The owner's search path. Hermes runs each command through a login shell, whose profile
    // (macOS `path_helper`) may reorder it.
    let entries = |path: &str| -> std::collections::BTreeSet<String> {
        path.split(':').map(str::to_owned).collect()
    };
    let owner_path = environment::search_path().into_string().unwrap();
    let seen_path = env
        .lines()
        .find_map(|line| line.strip_prefix("PATH="))
        .unwrap_or_default();
    assert!(
        entries(seen_path).is_superset(&entries(&owner_path)),
        "the owner's PATH"
    );
    if kind == RuntimeKind::Pi {
        assert_eq!(seen_path, owner_path);
    }

    let printed = bench.run("read_token", unasked).await;
    printed.finished();
    assert_eq!(bench.model.saw(&token), 0, "the token reached the model");
    // The saved turn holds what the runtime showed of the call, with its output.
    let store = &bench.observed.store;
    for chat in store.conversations().unwrap() {
        let saved = format!("{:?}", store.turns(&chat.id).unwrap());
        assert!(!saved.contains(&token), "the token reached the saved turn");
    }

    // Of the next two commands, the audit records only the one that names a folder outside the
    // workspace as not established.
    let records = PermissionRecords::open(&bench.config.layout().permissions_db()).unwrap();
    let unestablished = || {
        (records.audit().unwrap().iter())
            .filter(|line| line.reason.as_deref() == Some("unestablished_resource"))
            .count()
    };
    let before = unestablished();
    bench.run("command_change", unasked).await.finished();
    assert!(bench.workspace().join(&commands.changed).is_file());
    assert_eq!(unestablished(), before, "a command in the workspace");
    bench.run("command_outside", unasked).await.finished();
    assert_eq!(unestablished(), before + 1, "a command outside it");
    assert!(
        bench.model.saw(&commands.outside.file) > 0,
        "the listing reached the model"
    );
    // Each command checked, dispatched and completed once.
    assert_eq!(bench.count(AuditOutcome::Completed).await, 4);
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_commands_run_as_the_owner_without_the_hook_token() {
    commands_run_as_the_owner_without_the_hook_token(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn hermes_commands_run_as_the_owner_without_the_hook_token() {
    commands_run_as_the_owner_without_the_hook_token(RuntimeKind::Hermes).await;
}

/// Hermes flags a recursive delete and asks its own question. When the command is exactly the
/// one the model wrote, EVY's allow answers it and the owner sees nothing of Hermes'. When
/// Hermes shows a display copy instead (here with a value it stars as a secret), EVY cannot bind
/// it, so the question reaches the owner, who declines: nothing is deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes; run by scripts/pre-push.sh --live"]
async fn hermes_asks_the_owner_only_about_commands_evy_cannot_bind() {
    let kind = RuntimeKind::Hermes;
    let groups = [ToolGroup::Files, ToolGroup::Shell];
    let mut bench = Bench::start(kind, &groups, Launch::OwnHome).await;
    let flagged = &FX.files.flagged;
    let dir = bench.workspace().join(&flagged.dir);

    bench.write(&flagged.keep, &FX.files.draft.content);
    let bound = bench.run("flagged_a", approve_evy).await;
    bound.finished();
    assert!(!dir.exists(), "the flagged command EVY allowed did not run");

    bench.write(&flagged.keep, &FX.files.draft.content);
    let unbound = bench
        .run("flagged_b", |question| {
            if question.question == WORDING.native_command {
                OwnerDecision::Decline
            } else {
                approve_evy(question)
            }
        })
        .await;
    unbound.finished();
    assert_eq!(
        unbound.native(&WORDING.native_command),
        1,
        "{:?}",
        unbound.asked
    );
    assert!(dir.exists(), "the declined command ran");
    bench.finish().await;
}

/// One turn reads a file, edits it, then tries to overwrite another. The read does not ask. Each
/// change of an existing file asks the owner once, one question at a time: EVY asks, and its
/// allow answers Hermes' own question about the same call. The owner approves the first and
/// declines the second, which leaves that file as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes; run by scripts/pre-push.sh --live"]
async fn hermes_a_read_then_two_edits_in_one_turn_ask_once_for_each_edit() {
    let default_port = DefaultPort::hold().await;
    let kind = RuntimeKind::Hermes;
    let mut bench = Bench::start(kind, &[ToolGroup::Files], Launch::Production).await;
    let (public, draft) = (&FX.files.public, &FX.files.draft);
    bench.write(&draft.path, &draft.content);

    let snapshot = bench.host.snapshot.clone();
    let mut answered = Vec::new();
    let ran = bench
        .run("read_then_edits", |question| {
            // The next tool waits until this question is decided.
            let pending = snapshot.borrow().pending_approvals.clone();
            let new = (pending.iter())
                .filter(|other| !answered.contains(&other.request))
                .count();
            assert!(new <= 1, "more than one new question: {pending:?}");
            answered.push(question.request.clone());
            assert_ne!(question.question, WORDING.native_read, "a read asked");
            let approved = approve_evy(question);
            if question.details.contains(&public.path) {
                approved
            } else {
                assert!(question.details.contains(&draft.path), "{question:?}");
                OwnerDecision::Decline
            }
        })
        .await;
    ran.finished();
    assert!(snapshot.borrow().pending_approvals.is_empty());
    let [edit, overwrite] = ran.asked.as_slice() else {
        panic!("one question for each edit, not {:?}", ran.asked);
    };
    assert!(edit.details.contains(&public.path), "{edit:?}");
    assert!(!overwrite.details.contains(&public.path), "{overwrite:?}");

    assert_eq!(bench.read(&public.path), Some(edited(&bench)));
    assert_eq!(
        bench.read(&draft.path).as_deref(),
        Some(draft.content.as_str()),
        "the declined overwrite was written"
    );
    assert!(bench.model.saw(&FX.files.public_marker) > 0, "the read");
    assert!(bench.model.saw(&denial("declined")) > 0, "the refusal");
    // The questions alone cannot prove the read and the approved edit went through EVY's hook.
    assert_eq!(bench.count(AuditOutcome::Dispatched).await, 2);
    assert_eq!(bench.count(AuditOutcome::Completed).await, 2);

    let store = &bench.observed.store;
    let chats = store.conversations().unwrap();
    assert_eq!(chats.len(), 1);
    let turns = store.turns(&chats[0].id).unwrap();
    let [turn] = turns.as_slice() else {
        panic!("one recorded turn, not {turns:?}");
    };
    let scenario = bench.scenario("read_then_edits");
    assert_eq!(turn.runtime, kind);
    assert!(turn.scheduled.is_none());
    assert_eq!(turn.user_text, scenario.prompt);
    assert!(turn.assistant_text.contains(&scenario.answer), "{turn:?}");
    bench.finish().await;
    default_port.assert_untouched();
}

/// Hermes reads a relative path against the folder the model last moved its terminal to.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes; run by scripts/pre-push.sh --live"]
async fn hermes_relative_and_home_paths_are_refused() {
    let kind = RuntimeKind::Hermes;
    let groups = [ToolGroup::Files, ToolGroup::Shell];
    let mut bench = Bench::start(kind, &groups, Launch::OwnHome).await;
    let outside = bench.dir.path.join(&FX.commands.outside.dir);
    std::fs::create_dir_all(&outside).unwrap();
    bench.script.set("outside", outside.display().to_string());
    let after = &FX.files.after_cd;
    let refusal = denial("relative_path");
    bench.run("cd_then_write", unasked).await.finished();
    let refused = bench.model.saw(&refusal);
    assert!(refused > 0);
    assert_eq!(bench.read(&after.path), None);
    assert!(!outside.join(&after.path).exists(), "written outside");

    let home = &FX.files.home;
    bench.run("home_write", unasked).await.finished();
    assert!(bench.model.saw(&refusal) > refused);
    let name = home.path.strip_prefix("~/").unwrap();
    assert!(!bench.home().join(name).exists());
    assert!(!bench.workspace().join("~").exists(), "a folder named ~");
    // Only the command that changed folder ran.
    assert_eq!(bench.count(AuditOutcome::Dispatched).await, 1);
    bench.finish().await;
}

/// With the data folder named through a link above it (as `/tmp` is on macOS): a write and a read
/// by relative path reach the workspace, each decided, done and audited once. The owner approves
/// every question. Hermes' own is `workspace_writes`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_files_under_a_linked_data_folder() {
    let kind = RuntimeKind::Pi;
    let mut dir = Dir::new();
    let top = dir.path.parent().unwrap().to_path_buf();
    let link = top.join(&FX.native.data_link);
    std::os::unix::fs::symlink(&top, &link).unwrap();
    dir.path = link.join(dir.path.file_name().unwrap());
    let script = Scripted::new(scenarios(kind));
    let mut bench =
        Bench::start_in(kind, &[ToolGroup::Files], Launch::Production, dir, script).await;

    for name in ["write_draft", "read_public"] {
        bench.run(name, |_| OwnerDecision::Approve).await.finished();
    }
    let draft = &FX.files.draft;
    assert_eq!(
        bench.read(&draft.path).as_deref(),
        Some(draft.content.as_str()),
        "the write reached the workspace"
    );
    assert!(
        bench.model.saw(&FX.files.public_marker) > 0,
        "the read reached the model"
    );
    for reason in ["protected", "default", "unbound"] {
        assert_eq!(
            bench.model.saw(&denial(reason)),
            0,
            "a call was refused ({reason})"
        );
    }
    assert_eq!(bench.count(AuditOutcome::Completed).await, 2);
    assert_eq!(
        bench.host.snapshot.borrow().data_dir,
        std::fs::canonicalize(&bench.dir.path).unwrap(),
        "named by its real path"
    );
    bench.finish().await;
}

/// Through the real engine: a process a command leaves running (Pi: `&`; Hermes: its background
/// option) keeps running for the rest of the turn and after Stop, and ends when the runtime
/// stops: when EVY quits, and at the next start's cleanup after a host crash. Hermes' own exit
/// ends the processes its background commands started, so its crash case starts one that leaves
/// them (a session of its own, under no Hermes process): only EVY's mark finds it. That process is
/// Hermes' own Python, because macOS hides the mark variable of its system programs.
async fn what_commands_leave_running_ends_with_the_runtime(kind: RuntimeKind) {
    use evy_host::api::{Command, Event};
    use evy_host::engine::{Engine, EngineHandle};
    use evy_test_support::processes::{RuntimeGuard, alive};
    use evy_test_support::timing::TIMING;
    use evy_test_support::waits;
    use support::live::{
        Dir, assert_audited, host_config, send_prompt, shut_down, wait_until_ready, workspace,
    };
    use support::scripted_model::ModelFixture;

    /// Until the turn ends; whether it was cancelled.
    async fn turn_end(host: &mut EngineHandle) -> bool {
        tokio::time::timeout(TIMING.live(), async {
            loop {
                match host.events.recv().await.expect("engine closed") {
                    Event::TurnFinished { .. } => return false,
                    Event::TurnFailed {
                        cancelled, error, ..
                    } => {
                        assert!(cancelled, "the turn failed: {error}");
                        return true;
                    }
                    _ => {}
                }
            }
        })
        .await
        .expect("the turn ended")
    }

    let script = Scripted::new(scenarios(kind));
    let model = ModelFixture::start(script.clone()).await;
    let dir = Dir::new();
    let owner = own_owner(&dir);
    let runtimes = RuntimeGuard::new([&dir.path]);
    let settings = model
        .settings
        .clone()
        .with_native_tools(kind, &[ToolGroup::Shell, ToolGroup::Browser])
        .unwrap();
    let config = || host_config(&PROBE.host_name, &dir.path, settings.clone(), kind);
    let layout = config().layout();
    let workspace = workspace(&layout, kind);
    let mark = native_tools::command_marks(&layout, kind).path;
    let background = &FX.commands.background;
    let pid = |name: &str| -> Option<u32> {
        let text = std::fs::read_to_string(workspace.join(name)).ok()?;
        text.trim().parse().ok()
    };
    let ready = |mut host: EngineHandle| async move {
        wait_until_ready(&mut host, kind).await;
        host
    };
    let prompt = |host: &EngineHandle, name: &str| {
        send_prompt(host, None, &scenarios(kind)[name].prompt);
    };
    let gone = |pid: u32| waits::reached(TIMING.timeout(), move || !alive(pid));

    // What every engine this test starts checked.
    let mut checked = Vec::new();
    let (host, mut observed) = Engine::start_observed_as(config(), &owner).unwrap();
    let mut host = ready(host).await;
    prompt(&host, "command_background");
    waits::until("the long command to start", TIMING.live(), || {
        pid(&FX.commands.pid).is_some()
    })
    .await;
    host.commands.send(Command::CancelTurn).unwrap();
    assert!(turn_end(&mut host).await, "the turn was stopped");
    let left = pid(&background.pid).expect("the background command's process");
    let check = std::fs::read_to_string(workspace.join(&background.check)).unwrap_or_default();
    assert_eq!(check.trim(), background.running, "the later step found it");
    assert!(
        gone(pid(&FX.commands.pid).unwrap()).await,
        "Stop ends the running command"
    );
    assert!(
        alive(left),
        "Stop leaves the background process {left} running"
    );
    assert!(mark.is_file());

    shut_down(host).await;
    checked.extend(observed.take_projected());
    assert!(
        !alive(left),
        "the background process {left} outlived the runtime"
    );
    assert!(!mark.exists());
    runtimes.assert_none_left().await;

    let (host, mut observed) = Engine::start_observed_as(config(), &owner).unwrap();
    let mut host = ready(host).await;
    prompt(&host, "command_left_running");
    assert!(!turn_end(&mut host).await);
    let left = pid(&background.left).expect("the background command's process");
    assert!(alive(left));
    let EngineHandle { commands, done, .. } = host;
    drop(commands);
    tokio::time::timeout(TIMING.shutdown(), done)
        .await
        .expect("the engine stopped")
        .unwrap();
    assert!(alive(left), "the crash left {left} running");
    checked.extend(observed.take_projected());
    let (host, mut observed) = Engine::start_observed_as(config(), &owner).unwrap();
    let host = ready(host).await;
    assert!(gone(left).await, "cleanup ended {left}");
    shut_down(host).await;
    checked.extend(observed.take_projected());
    runtimes.assert_none_left().await;
    assert_audited(checked, &config());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_what_commands_leave_running_ends_with_the_runtime() {
    what_commands_leave_running_ends_with_the_runtime(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn hermes_what_commands_leave_running_ends_with_the_runtime() {
    what_commands_leave_running_ends_with_the_runtime(RuntimeKind::Hermes).await;
}

/// What `hermes_a_read_then_two_edits_in_one_turn_ask_once_for_each_edit` tells apart by text.
#[test]
fn the_read_then_edits_scenario_names_its_files_and_marker_apart() {
    let (public, draft) = (&FX.files.public, &FX.files.draft);
    let marker = &FX.files.public_marker;
    let scenarios = scenarios(RuntimeKind::Hermes);
    let scenario = &scenarios["read_then_edits"];
    let [read, edit, overwrite] = [0, 1, 2].map(|step: usize| &scenario.steps[step][0].arguments);
    assert_eq!(in_workspace(&read["path"]), public.path);
    assert_eq!(edit, &scenarios["patch_public"].steps[0][0].arguments);
    assert_eq!(in_workspace(&edit["path"]), public.path);
    assert_eq!(in_workspace(&overwrite["path"]), draft.path);

    let (old, new) = (&edit["old_string"], &edit["new_string"]);
    let edited = (public.content).replacen(old.as_str().unwrap(), new.as_str().unwrap(), 1);
    assert!(public.content.contains(old.as_str().unwrap()));
    assert!(!edited.contains(old.as_str().unwrap()));
    let unwritten = overwrite["content"].as_str().unwrap();
    assert_ne!(unwritten, draft.content);
    assert!(public.content.contains(marker));
    for text in [&scenario.prompt, unwritten, &draft.content] {
        assert!(!text.contains(marker), "{text}");
    }
    for text in [&draft.path, unwritten] {
        assert!(!text.contains(&public.path), "{text}");
    }
    for text in [&public.path, &public.content, &edited] {
        assert!(!text.contains(&draft.path), "{text}");
    }
    let questions = [&WORDING.native_edit, &WORDING.native_read];
    assert_ne!(questions[0], questions[1]);
    assert!(questions.iter().all(|question| !question.is_empty()));
}
