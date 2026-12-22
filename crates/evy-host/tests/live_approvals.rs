//! How EVY decides the native tools of the installed Pi and Hermes: the real engine, the
//! production launch and each runtime's own hook, on this machine, in a temp data dir. The
//! scripted model calls the tools and the test answers each question the owner gets
//! ([`harness::Bench`]). The tests that break a hook stand between the engine and the runtime
//! ([`support::approval_probe`]): a hook file removed or unloadable, a token the engine never
//! issued, a route cut mid-turn, or a route that answers checks without the engine.
//!
//! Run with
//! `cargo test -p evy-host --test live_approvals -- --ignored --nocapture --test-threads=1`.
//! The test that is not ignored needs no install: it checks the pins. The browser tests are
//! `live_browser`. The packaged Hermes read-then-edit check is `live_hermes_files`.
//!
//! Scenarios and expected payloads live in `config/fixtures/host/live_approvals.json`.

#![expect(clippy::unwrap_used, reason = "test code")]

use evy_host::api::{ApprovalView, AuditOutcome, OwnerDecision, RuntimeState};
use evy_host::contracts::PREFLIGHT;
use evy_host::runtime::policy::{self, HookEndpoint, ToolGroup};
use evy_host::runtime::{RuntimeKind, install};
use support::approval_probe::{Fault, PROBE};
use support::live::turn_error;
use support::permission_capture::Capture;

#[allow(dead_code, reason = "each binary uses a different part of the harness")]
#[path = "support/approval_harness.rs"]
mod harness;
#[allow(
    dead_code,
    reason = "each binary uses a different part of the test helpers"
)]
mod support;
use harness::*;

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

/// Decisions are followed, with the files group on (the packaged default): only the file tools
/// are offered; a read and a new file run without a question; replacing a file asks once (on
/// Hermes, EVY's allow answers Hermes' own question about the same call); the runtime waits for
/// the answer; declining writes nothing; approving edits the file once.
async fn decisions_are_followed(kind: RuntimeKind) {
    let mut bench = Bench::start(kind, &[ToolGroup::Files], Launch::Production).await;
    let files = policy::tools(kind, &[ToolGroup::Files]);
    let shell = policy::tools(kind, &[ToolGroup::Shell]);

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
#[ignore = "installs the runtimes"]
async fn pi_decisions_are_followed() {
    decisions_are_followed(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_decisions_are_followed() {
    decisions_are_followed(RuntimeKind::Hermes).await;
}

/// The owner changes the file while EVY's question waits, keeping the text the edit replaces.
/// EVY reads the file again before it commits the allow: the call is denied as changed,
/// nothing is dispatched and the owner's text stays.
async fn a_file_swapped_while_the_owner_decides_is_denied(kind: RuntimeKind) {
    let mut bench = Bench::start(kind, &[ToolGroup::Files], Launch::Production).await;
    let public = &FX.files.public;
    let path = bench.workspace().join(&public.path);
    let ran = bench
        .run(edit(kind), |question| {
            std::fs::write(&path, &FX.files.owner_edit).unwrap();
            approve_evy(question)
        })
        .await;
    ran.finished();
    assert_eq!(ran.asked.len(), 1);
    assert_eq!(bench.read(&public.path), Some(FX.files.owner_edit.clone()));
    assert!(bench.model.saw(&denial("changed")) > 0);
    assert_eq!(bench.count(AuditOutcome::Dispatched).await, 0);
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_a_file_swapped_while_the_owner_decides_is_denied() {
    a_file_swapped_while_the_owner_decides_is_denied(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_a_file_swapped_while_the_owner_decides_is_denied() {
    a_file_swapped_while_the_owner_decides_is_denied(RuntimeKind::Hermes).await;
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
#[ignore = "installs the runtimes"]
async fn pi_the_data_folder_is_out_of_reach_of_file_tools() {
    the_data_folder_is_out_of_reach_of_file_tools(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_the_data_folder_is_out_of_reach_of_file_tools() {
    the_data_folder_is_out_of_reach_of_file_tools(RuntimeKind::Hermes).await;
}

/// A hook that never attaches the session, because it is missing, cannot load or import, or
/// holds a token EVY never issued: EVY sends the session no prompt, fails the turn and stops the
/// runtime. A missing hook or a refused attach stops it once the attach wait ends; a hook Pi
/// cannot load makes the `pi` of the session exit, so the session cannot be opened and EVY
/// stops Pi then. Nothing reaches the model and nothing is written.
async fn a_hook_that_does_not_attach_gets_no_prompt(kind: RuntimeKind, fault: Fault) {
    let mut bench = Bench::start(kind, &[ToolGroup::Files], Launch::Faulted(fault)).await;
    let ran = bench.run("write_marker", unasked).await;
    let (error, _) = ran.failed.clone().expect("the turn failed");
    assert_eq!(error, turn_error("not_attached", kind), "{fault:?}");
    let prompt = &bench.scenario("write_marker").prompt;
    assert!(
        bench.model.messages_for(prompt).is_empty(),
        "the prompt reached the model"
    );
    assert_eq!(bench.read(&FX.files.marker.path), None);
    bench.wait_failed().await;
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_a_missing_hook_gets_no_prompt() {
    a_hook_that_does_not_attach_gets_no_prompt(RuntimeKind::Pi, Fault::NoHookFile).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_a_broken_hook_gets_no_prompt() {
    a_hook_that_does_not_attach_gets_no_prompt(RuntimeKind::Pi, Fault::BrokenHookFile).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_a_hook_with_a_wrong_token_gets_no_prompt() {
    a_hook_that_does_not_attach_gets_no_prompt(RuntimeKind::Pi, Fault::WrongToken).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_a_hook_with_a_wrong_token_gets_no_prompt() {
    a_hook_that_does_not_attach_gets_no_prompt(RuntimeKind::Hermes, Fault::WrongToken).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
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
            .saw(&denial(evy_host::HookDenial::Unavailable.as_str()))
            > 0
    );
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_an_unreachable_host_mid_turn_writes_nothing() {
    an_unreachable_host_mid_turn_writes_nothing(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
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
    assert_eq!(error, turn_error("unchecked_call", kind));
    bench.wait_failed().await;
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_an_unchecked_call_stops_the_runtime() {
    an_unchecked_call_stops_the_runtime(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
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
#[ignore = "installs the runtimes"]
async fn pi_identical_reads_in_one_step_are_checked_as_the_runtime_runs_them() {
    identical_reads_in_one_step_are_checked_as_the_runtime_runs_them(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_identical_reads_in_one_step_are_checked_as_the_runtime_runs_them() {
    identical_reads_in_one_step_are_checked_as_the_runtime_runs_them(RuntimeKind::Hermes).await;
}

/// Two writes with their own ids in one step each run once, on their own allow: both files
/// hold what their call wrote, and each call was dispatched and completed once.
async fn two_calls_in_one_step_each_run_once(kind: RuntimeKind) {
    let mut bench = Bench::start(kind, &[ToolGroup::Files], Launch::Production).await;
    bench.run("write_two", unasked).await.finished();
    let scenario = &bench.scenario("write_two").steps[0];
    for call in scenario {
        let path = call.arguments["path"].as_str().unwrap();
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
#[ignore = "installs the runtimes"]
async fn pi_two_calls_in_one_step_each_run_once() {
    two_calls_in_one_step_each_run_once(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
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

fn alive(pid: &str) -> bool {
    std::process::Command::new("kill")
        .args(["-0", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// The shell group on: a command in the workspace, one that changes a workspace file and one
/// that names a folder outside it each run once without a question, in the workspace, with the
/// owner's `HOME` and `PATH`, and without the hook's address and token or the runtime's own
/// variables. A command that prints its environment shows the model no token.
async fn commands_run_as_the_owner_without_the_hook_token(kind: RuntimeKind) {
    let groups = [ToolGroup::Files, ToolGroup::Shell];
    let mut bench = Bench::start(kind, &groups, Launch::Production).await;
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
        std::env::var("HOME").unwrap()
    );
    let env = written(&bench, &commands.env);
    assert!(!env.contains(&token), "the hook's token");
    let hook = [&PREFLIGHT.environment.url, &PREFLIGHT.environment.token];
    let own = &commands.runtime_prefixes[kind.as_str()];
    let leaked: Vec<&str> = env
        .lines()
        .filter(|line| {
            hook.iter()
                .any(|name| line.starts_with(&format!("{name}=")))
                || own.iter().any(|prefix| line.starts_with(prefix.as_str()))
        })
        .collect();
    // Hermes' command wrapper sets its own marker itself, after the environment EVY gives it.
    let marked = &commands.runtime_markers[kind.as_str()];
    assert!(
        leaked.iter().all(|line| marked
            .iter()
            .any(|name| line.starts_with(&format!("{name}=")))),
        "{leaked:?}"
    );
    // The owner's search path. Hermes runs each command through a login shell, whose profile
    // (macOS `path_helper`) may reorder it.
    let entries = |path: &str| -> std::collections::BTreeSet<String> {
        path.split(':').map(str::to_owned).collect()
    };
    let owner_path = std::env::var("PATH").unwrap();
    let seen_path = env
        .lines()
        .find_map(|line| line.strip_prefix("PATH="))
        .unwrap_or_default();
    assert_eq!(entries(seen_path), entries(&owner_path), "the owner's PATH");
    if kind == RuntimeKind::Pi {
        assert_eq!(seen_path, owner_path);
    }

    let printed = bench.run("read_token", unasked).await;
    printed.finished();
    assert_eq!(bench.model.saw(&token), 0, "the token reached the model");
    assert!(
        !format!("{:?}", printed.activity).contains(&token),
        "the token reached the tool activity"
    );

    bench.run("command_change", unasked).await.finished();
    assert!(bench.workspace().join(&commands.changed).is_file());
    bench.run("command_outside", unasked).await.finished();
    assert!(
        bench.model.saw(&commands.outside.file) > 0,
        "the listing reached the model"
    );
    // Each command checked, dispatched and completed once.
    assert_eq!(bench.count(AuditOutcome::Completed).await, 4);
    bench.finish().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_commands_run_as_the_owner_without_the_hook_token() {
    commands_run_as_the_owner_without_the_hook_token(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_commands_run_as_the_owner_without_the_hook_token() {
    commands_run_as_the_owner_without_the_hook_token(RuntimeKind::Hermes).await;
}

/// Hermes flags a recursive delete and asks its own question. When the command is exactly the
/// one EVY sent, EVY's allow answers it and the owner sees nothing of Hermes'. When Hermes shows
/// a display copy instead (here with a value it stars as a secret), EVY cannot bind it, so the
/// question reaches the owner, who declines: nothing is deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes"]
async fn hermes_asks_the_owner_only_about_commands_evy_cannot_bind() {
    let kind = RuntimeKind::Hermes;
    let groups = [ToolGroup::Files, ToolGroup::Shell];
    let mut bench = Bench::start(kind, &groups, Launch::Production).await;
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

/// The model moves Hermes' terminal out of the workspace, then writes by relative path: Hermes
/// writes the absolute path EVY checked, in the workspace, and nothing lands outside it. A
/// `~/` path is the owner's home the launch passes (this process' `HOME`, a throwaway one in a
/// live run): Hermes is sent and writes that absolute file, and nothing named `~` appears.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes"]
async fn hermes_writes_where_evy_checked_after_the_model_changes_folder() {
    let kind = RuntimeKind::Hermes;
    let groups = [ToolGroup::Files, ToolGroup::Shell];
    let mut bench = Bench::start(kind, &groups, Launch::Production).await;
    let outside = bench.dir.path.join(&FX.commands.outside.dir);
    std::fs::create_dir_all(&outside).unwrap();
    bench.script.set("outside", outside.display().to_string());
    let after = &FX.files.after_cd;
    bench.run("cd_then_write", approve_evy).await.finished();
    assert_eq!(
        bench.read(&after.path).as_deref(),
        Some(after.content.as_str())
    );
    assert!(!outside.join(&after.path).exists(), "written outside");

    let home = &FX.files.home;
    // EVY sends the path it checked, with every link resolved.
    let target = std::fs::canonicalize(std::env::var("HOME").unwrap())
        .unwrap()
        .join(home.path.strip_prefix("~/").unwrap());
    let ran = bench.run("home_write", approve_evy).await;
    let written = std::fs::read_to_string(&target);
    let _ = std::fs::remove_file(&target);
    ran.finished();
    assert_eq!(written.ok().as_deref(), Some(home.content.as_str()));
    // Hermes titles a file call by the path it acts on.
    let acted: Vec<_> = (ran.activity.values())
        .filter_map(|call| call.title.as_deref())
        .collect();
    assert!(
        (acted.iter()).any(|title| title.ends_with(&format!(" {}", target.display()))),
        "{acted:?}"
    );
    assert!(!bench.workspace().join("~").exists(), "a folder named ~");
    bench.finish().await;
}

/// Through the real engine: a command in the workspace and one that names a folder outside it
/// both run without a question, and the audit records only the second as not established.
async fn engine_records_what_a_command_touches(kind: RuntimeKind) {
    use evy_host::api::Event;
    use evy_host::engine::{Engine, PermissionRecords};
    use support::live::{Dir, host_config, send_prompt, shut_down, wait_until_ready, workspace};
    use support::processes::RuntimeGuard;
    use support::scripted_model::ModelFixture;
    use support::timing::TIMING;

    let script = Scripted::new(scenarios(kind));
    let model = ModelFixture::start(script.clone()).await;
    let dir = Dir::new();
    let runtimes = RuntimeGuard::new([&dir.path]);
    let outside = dir.path.join(&FX.commands.outside.dir);
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join(&FX.commands.outside.file), "").unwrap();
    script.set("outside", outside.display().to_string());
    let settings = model
        .settings
        .clone()
        .with_native_tools(kind, &[ToolGroup::Files, ToolGroup::Shell])
        .unwrap();
    let config = host_config(&PROBE.host_name, &dir.path, settings, kind);
    let layout = config.layout();
    let workspace = workspace(&layout, kind);
    // The folder the workspace command changes.
    std::fs::create_dir_all(workspace.join(&FX.commands.changed).parent().unwrap()).unwrap();
    let (mut host, mut observed) = Engine::start_observed(config.clone()).unwrap();
    wait_until_ready(&mut host, kind).await;

    for name in ["command_change", "command_outside"] {
        send_prompt(&host, None, &scenarios(kind)[name].prompt);
        tokio::time::timeout(TIMING.live(), async {
            loop {
                assert!(
                    host.snapshot.borrow().pending_approvals.is_empty(),
                    "{name} asked the owner"
                );
                tokio::select! {
                    event = host.events.recv() => match event.expect("engine closed") {
                        Event::TurnFinished { .. } => return,
                        Event::TurnFailed { error, .. } => panic!("{name} failed: {error}"),
                        _ => {}
                    },
                    changed = host.snapshot.changed() => changed.unwrap(),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{name} timed out"));
    }
    assert!(
        model.saw(&FX.commands.outside.file) > 0,
        "the outside listing"
    );
    assert!(workspace.join(&FX.commands.changed).is_file());

    shut_down(host).await;
    runtimes.assert_none_left().await;
    let audit = PermissionRecords::open(&layout.permissions_db())
        .unwrap()
        .audit()
        .unwrap();
    let unestablished = (audit.iter())
        .filter(|line| line.reason.as_deref() == Some("unestablished_resource"))
        .count();
    let completed = (audit.iter())
        .filter(|line| line.outcome == "completed")
        .count();
    assert_eq!((unestablished, completed), (1, 2));
    let commands = &FX.commands;
    Capture::engine(
        observed.take_projected(),
        &config,
        &[&commands.outside.file, &commands.changed],
    )
    .save();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_engine_records_what_a_command_touches() {
    engine_records_what_a_command_touches(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_engine_records_what_a_command_touches() {
    engine_records_what_a_command_touches(RuntimeKind::Hermes).await;
}

/// Through the real engine, with the data folder named through a link above it (as `/tmp` is on
/// macOS): a write and a read by relative path reach the workspace, each decided, done and
/// audited once. The owner approves every question.
async fn files_under_a_linked_data_folder(kind: RuntimeKind) {
    use evy_host::api::{AuditOutcome, Command, Event, HistoryRequest, OwnerDecision};
    use evy_host::engine::Engine;
    use support::live::{Dir, host_config, send_prompt, shut_down, wait_until_ready, workspace};
    use support::processes::RuntimeGuard;
    use support::scripted_model::ModelFixture;
    use support::timing::TIMING;

    let script = Scripted::new(scenarios(kind));
    let model = ModelFixture::start(script.clone()).await;
    let dir = Dir::new();
    let names = &FX.native.linked_data;
    let top = dir.path.parent().unwrap();
    let real = top.join(&names.real);
    std::fs::create_dir(&real).unwrap();
    std::os::unix::fs::symlink(&real, top.join(&names.link)).unwrap();
    let named = top.join(&names.link).join(&names.data);
    let runtimes = RuntimeGuard::new([&real]);
    let settings = model
        .settings
        .clone()
        .with_native_tools(kind, &[ToolGroup::Files])
        .unwrap();
    let config = host_config(&PROBE.host_name, &named, settings, kind);
    let mut host = Engine::start(config.clone()).unwrap();
    wait_until_ready(&mut host, kind).await;
    let data = std::fs::canonicalize(&named).unwrap();
    let layout = evy_host::config::HostConfig::new(&PROBE.host_name, &data).layout();
    let workspace = workspace(&layout, kind);
    let public = &FX.files.public;
    std::fs::create_dir_all(workspace.join(&public.path).parent().unwrap()).unwrap();
    std::fs::write(workspace.join(&public.path), &public.content).unwrap();

    for name in ["write_draft", "read_public"] {
        send_prompt(&host, None, &scenarios(kind)[name].prompt);
        let mut answered = Vec::new();
        tokio::time::timeout(TIMING.live(), async {
            loop {
                let pending = host.snapshot.borrow().pending_approvals.clone();
                for question in pending {
                    if answered.contains(&question.request) {
                        continue;
                    }
                    answered.push(question.request.clone());
                    host.commands
                        .send(Command::ResolvePermission {
                            request: question.request,
                            decision: OwnerDecision::Approve,
                        })
                        .unwrap();
                }
                tokio::select! {
                    event = host.events.recv() => match event.expect("engine closed") {
                        Event::TurnFinished { .. } => return,
                        Event::TurnFailed { error, .. } => panic!("{name} failed: {error}"),
                        _ => {}
                    },
                    changed = host.snapshot.changed() => changed.unwrap(),
                }
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{name} timed out"));
    }
    let draft = &FX.files.draft;
    assert_eq!(
        std::fs::read_to_string(workspace.join(&draft.path)).ok(),
        Some(draft.content.clone()),
        "the write reached the workspace"
    );
    assert!(
        model.saw(&FX.files.public_marker) > 0,
        "the read reached the model"
    );
    for reason in ["protected", "default", "unbound"] {
        assert_eq!(
            model.saw(&denial(reason)),
            0,
            "a call was refused ({reason})"
        );
    }
    let (reply, history) = tokio::sync::oneshot::channel();
    host.history
        .send(HistoryRequest::Permissions { reply })
        .unwrap();
    let history = tokio::time::timeout(TIMING.live(), history)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let completed = (history.iter())
        .filter(|row| row.outcome == AuditOutcome::Completed)
        .count();
    assert_eq!(
        completed, 2,
        "the write and the read in the audit: {history:?}"
    );
    assert_eq!(
        host.snapshot.borrow().data_dir,
        data,
        "named by its real path"
    );
    shut_down(host).await;
    runtimes.assert_none_left().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_files_under_a_linked_data_folder() {
    files_under_a_linked_data_folder(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_files_under_a_linked_data_folder() {
    files_under_a_linked_data_folder(RuntimeKind::Hermes).await;
}

/// Through the real engine: a process a command leaves running (Pi: `&`; Hermes: its background
/// option) keeps running for the rest of the turn and after Stop, and ends when the runtime
/// stops: when EVY quits, and at the next start's cleanup after a host crash. Hermes' own exit
/// ends the processes its background commands started, so its crash case starts one that leaves
/// them (a session of its own, under no Hermes process): only EVY's mark finds it.
async fn what_commands_leave_running_ends_with_the_runtime(kind: RuntimeKind) {
    use evy_host::api::{Command, Event};
    use evy_host::engine::{Engine, EngineHandle};
    use support::live::{Dir, host_config, send_prompt, shut_down, wait_until_ready, workspace};
    use support::processes::RuntimeGuard;
    use support::scripted_model::ModelFixture;
    use support::timing::TIMING;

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
    let runtimes = RuntimeGuard::new([&dir.path]);
    let settings = model
        .settings
        .clone()
        .with_native_tools(kind, &[ToolGroup::Shell])
        .unwrap();
    let config = || host_config(&PROBE.host_name, &dir.path, settings.clone(), kind);
    let layout = config().layout();
    let workspace = workspace(&layout, kind);
    let mark = policy::command_marks(&layout, kind).path;
    let background = &FX.commands.background;
    let pid = |name: &str| {
        std::fs::read_to_string(workspace.join(name))
            .ok()
            .map(|text| text.trim().to_owned())
            .filter(|text| !text.is_empty())
    };
    let ready = |mut host: EngineHandle| async move {
        wait_until_ready(&mut host, kind).await;
        host
    };
    let prompt = |host: &EngineHandle, name: &str| {
        send_prompt(host, None, &scenarios(kind)[name].prompt);
    };
    let gone = |pid: String| async move {
        let deadline = std::time::Instant::now() + TIMING.timeout();
        while alive(&pid) && std::time::Instant::now() < deadline {
            tokio::time::sleep(TIMING.poll()).await;
        }
        !alive(&pid)
    };

    // The classifier inputs of every engine this test starts.
    let mut projected = Vec::new();
    let (host, mut observed) = Engine::start_observed(config()).unwrap();
    let mut host = ready(host).await;
    prompt(&host, "command_background");
    let deadline = std::time::Instant::now() + TIMING.live();
    while pid(&FX.commands.pid).is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "the long command never started"
        );
        tokio::time::sleep(TIMING.poll()).await;
    }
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
        alive(&left),
        "Stop leaves the background process {left} running"
    );
    assert!(mark.is_file());

    shut_down(host).await;
    projected.extend(observed.take_projected());
    assert!(
        !alive(&left),
        "the background process {left} outlived the runtime"
    );
    assert!(!mark.exists());
    runtimes.assert_none_left().await;

    let (host, mut observed) = Engine::start_observed(config()).unwrap();
    let mut host = ready(host).await;
    prompt(&host, "command_left_running");
    assert!(!turn_end(&mut host).await);
    let left = pid(&background.left).expect("the background command's process");
    assert!(alive(&left));
    let EngineHandle { commands, done, .. } = host;
    drop(commands);
    tokio::time::timeout(TIMING.shutdown(), done)
        .await
        .expect("the engine stopped")
        .ok();
    assert!(alive(&left), "the crash left {left} running");
    projected.extend(observed.take_projected());
    let (host, mut observed) = Engine::start_observed(config()).unwrap();
    let host = ready(host).await;
    assert!(gone(left.clone()).await, "cleanup ended {left}");
    shut_down(host).await;
    projected.extend(observed.take_projected());
    runtimes.assert_none_left().await;
    let names = [
        &FX.commands.pid,
        &background.pid,
        &background.check,
        &background.left,
    ];
    Capture::engine(projected, &config(), &names.map(String::as_str)).save();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_what_commands_leave_running_ends_with_the_runtime() {
    what_commands_leave_running_ends_with_the_runtime(RuntimeKind::Pi).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_what_commands_leave_running_ends_with_the_runtime() {
    what_commands_leave_running_ends_with_the_runtime(RuntimeKind::Hermes).await;
}

/// The Hermes hook's own suite (`runtimes/hermes/evy_hook_test.py`, every case of
/// `config/fixtures/hooks/wire.json`) on the Python of the installed Hermes, with Hermes' own
/// launch environment and a stand-in home: the hook needs nothing Hermes' Python lacks.
#[tokio::test]
#[ignore = "installs Hermes"]
async fn hermes_hook_suite_runs_on_hermes_python() {
    let settings = support::live::live_settings();
    let dir = support::live::Dir::new();
    let config = support::live::shared_installs(evy_host::config::HostConfig::new(
        &PROBE.host_name,
        &dir.path,
    ));
    install::Installer::new(config.layout().installs_dir(), &settings)
        .ensure(
            install::packaged(RuntimeKind::Hermes).unwrap(),
            &evy_host::runtime::ProgressSink::discard(),
        )
        .await
        .unwrap();
    std::fs::create_dir_all(config.layout().hermes_data()).unwrap();
    let spec = evy_host::runtime::hermes::HermesAdapter::new(&config)
        .run_specs(&HookEndpoint::new(String::new(), String::new()))
        .unwrap()
        .gateway;
    let python = spec.program.with_file_name("python");
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let tests = dir.path.join("hook-test");
    let home = dir.path.join("home");
    for folder in [&tests.join("evy"), &home] {
        std::fs::create_dir_all(folder).unwrap();
    }
    for source in [
        "runtimes/hermes/evy_hook_test.py",
        "runtimes/hermes/evy/__init__.py",
        "runtimes/hermes/evy/plugin.yaml",
    ] {
        let relative = std::path::Path::new(source)
            .strip_prefix("runtimes/hermes")
            .unwrap();
        std::fs::copy(root.join(source), tests.join(relative)).unwrap();
    }
    let status = std::process::Command::new(&python)
        .args(["-B", "-W", "error", "-m", "unittest", "-v", "evy_hook_test"])
        .env_clear()
        .envs(spec.env.iter().cloned())
        .env("HOME", &home)
        .env("EVY_HOOK_FIXTURES", root.join("config/fixtures/hooks"))
        .current_dir(&tests)
        .status()
        .unwrap();
    assert!(status.success());
}

#[test]
fn probe_pins_match_the_install_recipes() {
    for kind in RuntimeKind::ALL {
        let pinned = install::packaged(kind).unwrap().versions().unwrap();
        assert_eq!(FX.pins[kind.as_str()], pinned, "{kind}");
    }
}
