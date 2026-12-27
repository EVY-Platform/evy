//! Byte-exact workspace writes through the packaged runtimes and the engine's switch command.

use super::{Bench, FX, Launch, support, write_scenario, write_tool};
use evy_contracts::PREFLIGHT;
use evy_contracts::runtime_names::{RUNTIMES, RuntimeKind, ToolGroup};
use evy_host::api::{
    ApprovalKind, AuditOutcome, ChunkKind, Command, Event, HistoryRequest, OwnerDecision,
    ToolStatus, ToolView,
};
use evy_host::config::DataLayout;
use evy_host::engine::{Engine, EngineHandle};
use evy_test_support::processes::RuntimeGuard;
use evy_test_support::timing::TIMING;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use support::approval_probe::PROBE;
use support::live::{
    Dir, assert_not_held, host_config, permission_history, send_prompt, shut_down,
    wait_until_ready, workspace,
};
use support::scripted_model::{DefaultPort, ModelFixture};

struct Finished {
    runtime: RuntimeKind,
    conversation: String,
    turn: String,
    activity: BTreeMap<String, ToolView>,
    text: String,
    failure: Option<String>,
}

async fn finish_write(
    host: &mut EngineHandle,
    conversation: Option<&str>,
    kind: RuntimeKind,
    prompt: &str,
    target: &Path,
    content: &str,
) -> Finished {
    send_prompt(host, conversation.map(str::to_owned), prompt);
    tokio::time::timeout(TIMING.live(), async {
        let mut started = None;
        let mut answered = BTreeSet::new();
        let mut activity = BTreeMap::new();
        let mut text = String::new();
        loop {
            let snapshot = host.snapshot.borrow_and_update().clone();
            assert_not_held(&snapshot, prompt);
            for question in snapshot.pending_approvals {
                let Some((chat, _)) = &started else {
                    break;
                };
                if !answered.insert(question.request.clone()) {
                    continue;
                }
                let active = snapshot.active_turn.as_ref().expect("question without active turn");
                let expected = answered.len() == 1
                    && support::live::expected_edit(&question, target, content)
                    && active.conversation_id == *chat
                    && active.runtime == kind
                    && active.user_text == prompt
                    && question.conversation_id == *chat
                    && question.runtime == kind
                    && !question.scheduled
                    && question.kind == ApprovalKind::Action;
                host.commands.send(Command::ResolvePermission {
                    request: question.request,
                    decision: if expected { OwnerDecision::Approve } else { OwnerDecision::Decline },
                }).unwrap();
                assert!(expected, "unexpected permission question in {kind} for {prompt}");
            }
            tokio::select! {
                event = host.events.recv() => match event.expect("engine closed") {
                    Event::TurnStarted { conversation_id, turn_id, user_text, runtime, scheduled, .. } => {
                        assert_eq!(runtime, kind);
                        assert_eq!(user_text, prompt);
                        assert!(!scheduled);
                        if let Some(expected) = conversation {
                            assert_eq!(conversation_id, expected);
                        }
                        assert!(started.replace((conversation_id, turn_id)).is_none());
                    }
                    Event::ToolActivity { conversation_id, activity: incoming } => {
                        assert_eq!(&conversation_id, &started.as_ref().expect("activity before turn").0);
                        activity.insert(incoming.id.clone(), incoming);
                    }
                    Event::Chunk { conversation_id, kind: ChunkKind::Message, text: chunk } => {
                        assert_eq!(&conversation_id, &started.as_ref().expect("message before turn").0);
                        text.push_str(&chunk);
                    }
                    Event::TurnFinished { conversation_id, turn_id } => {
                        assert_eq!(started, Some((conversation_id.clone(), turn_id.clone())));
                        assert!(host.snapshot.borrow().pending_approvals.is_empty());
                        return Finished { runtime: kind, conversation: conversation_id, turn: turn_id, activity, text, failure: None };
                    }
                    Event::TurnFailed { conversation_id, error, cancelled, .. } => {
                        let (chat, turn) = started.expect("failure before turn");
                        assert_eq!(conversation_id, chat);
                        assert!(!cancelled);
                        assert!(host.snapshot.borrow().pending_approvals.is_empty());
                        return Finished { runtime: kind, conversation: chat, turn, activity, text, failure: Some(error) };
                    }
                    _ => {}
                },
                changed = host.snapshot.changed() => changed.unwrap(),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{kind} timed out writing for {prompt}"))
}

async fn audit(host: &EngineHandle) -> Vec<AuditOutcome> {
    (permission_history(host).await.into_iter())
        .map(|row| row.outcome)
        .collect()
}

fn verified_write(
    path: &Path,
    content: &str,
    turn: &Finished,
    outcomes: &[AuditOutcome],
) -> Result<(), &'static str> {
    if fs::read(path).ok().as_deref() != Some(content.as_bytes()) {
        return Err("target bytes differ");
    }
    let mut writes = turn.activity.values().filter(|item| {
        item.title.as_deref().is_some_and(|title| {
            let tool = write_tool(turn.runtime);
            title == tool
                || title
                    .strip_prefix(tool)
                    .is_some_and(|rest| rest.starts_with(':'))
        })
    });
    let completed = writes
        .next()
        .is_some_and(|item| item.status == ToolStatus::Completed);
    if !completed
        || writes.next().is_some()
        || outcomes
            .iter()
            .filter(|outcome| **outcome == AuditOutcome::Dispatched)
            .count()
            != 1
        || outcomes
            .iter()
            .filter(|outcome| **outcome == AuditOutcome::Completed)
            .count()
            != 1
    {
        eprintln!("completed activity: {completed}; audit outcomes: {outcomes:?}");
        return Err("expected exactly one completed native write");
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Destination {
    Expected,
    TextOnly,
    WrongFile,
}

/// Hermes takes only absolute paths.
fn named(kind: RuntimeKind, workspace: &Path, file: &str) -> String {
    match kind {
        RuntimeKind::Pi => file.to_owned(),
        RuntimeKind::Hermes => workspace.join(file).display().to_string(),
    }
}

/// The model of a switch: each runtime writes its file, the destination as `target` says.
async fn switch_model(
    (source, source_target): (RuntimeKind, &str),
    (destination, target): (RuntimeKind, Option<&str>),
) -> ModelFixture {
    let fx = &FX.workspace_writes;
    ModelFixture::start(super::Scripted::from_scenarios(vec![
        write_scenario(
            source,
            &fx.source.prompt,
            &fx.source.answer,
            Some(source_target),
            &fx.source.file.content,
        ),
        write_scenario(
            destination,
            &fx.destination.prompt,
            &fx.destination.answer,
            target,
            &fx.destination.file.content,
        ),
    ]))
    .await
}

/// The destination's workspace holds what `action` says.
fn assert_wrote(
    action: Destination,
    destination_dir: &Path,
    turn: &Finished,
    outcomes: &[AuditOutcome],
) {
    let fx = &FX.workspace_writes;
    let written = |file: &str| {
        verified_write(
            &destination_dir.join(file),
            &fx.destination.file.content,
            turn,
            outcomes,
        )
    };
    let proof = written(&fx.destination.file.path);
    match action {
        Destination::Expected => proof.unwrap(),
        Destination::TextOnly => {
            assert_eq!(proof, Err("target bytes differ"));
            assert!(!outcomes.contains(&AuditOutcome::Completed));
            assert_eq!(fs::read_dir(destination_dir).unwrap().count(), 0);
        }
        Destination::WrongFile => {
            assert_eq!(proof, Err("target bytes differ"));
            written(&fx.wrong_file).unwrap();
        }
    }
}

/// The host commits what the runtime answered, whatever it wrote.
async fn assert_committed(host: &EngineHandle, first: &Finished, second: &Finished) {
    let answer = &FX.workspace_writes.destination.answer;
    let (reply, history) = tokio::sync::oneshot::channel();
    host.history
        .send(HistoryRequest::Open {
            conversation_id: first.conversation.clone(),
            reply,
        })
        .unwrap();
    let history = tokio::time::timeout(TIMING.live(), history)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(second.failure, None);
    assert_eq!(second.text.trim(), answer);
    assert_eq!(history.turns[1].assistant_text.trim(), answer);
    assert_eq!(
        history
            .turns
            .iter()
            .map(|turn| (turn.runtime, turn.id.as_str()))
            .collect::<Vec<_>>(),
        [first, second].map(|turn| (turn.runtime, turn.turn.as_str()))
    );
}

/// The destination's model was given the chat `source` had, with its tool step.
fn assert_history_imported(model: &ModelFixture, source: RuntimeKind) {
    let fx = &FX.workspace_writes;
    let traced = model.messages_for(&fx.destination.prompt);
    assert!(!traced.is_empty(), "destination never called the provider");
    let note = RUNTIMES
        .tool_history
        .note
        .split("{calls}")
        .next()
        .unwrap()
        .replace("{runtime}", source.display_name());
    assert!(
        traced[0].iter().any(|message| message["role"] == "user"
            && message["content"].to_string().contains(&fx.source.prompt)
            && message["content"]
                .to_string()
                .contains(note.trim().lines().next().unwrap())
            && message["content"].to_string().contains("(completed)")),
        "missing imported tool history"
    );
    assert!(
        traced[0]
            .iter()
            .any(|message| message["role"] == "assistant"
                && message["content"].to_string().contains(&fx.source.answer)),
        "missing imported assistant reply"
    );
}

async fn switch_and_write(source: RuntimeKind, destination: RuntimeKind, action: Destination) {
    let default_port = DefaultPort::hold().await;
    let fx = &FX.workspace_writes;
    let dir = Dir::new();
    let layout = DataLayout::new(&dir.path);
    let source_dir = workspace(&layout, source);
    let destination_dir = workspace(&layout, destination);
    assert_ne!(source_dir, destination_dir);
    let source_target = named(source, &source_dir, &fx.source.file.path);
    let target = match action {
        Destination::Expected => Some(&fx.destination.file.path),
        Destination::TextOnly => None,
        Destination::WrongFile => Some(&fx.wrong_file),
    }
    .map(|file| named(destination, &destination_dir, file));
    let destination_prompt = &fx.destination.prompt;
    let model = switch_model((source, &source_target), (destination, target.as_deref())).await;
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join(&fx.outside.path);
    fs::write(&outside_file, &fx.outside.content).unwrap();
    let guard = RuntimeGuard::new([&dir.path]);
    let settings = RuntimeKind::ALL
        .into_iter()
        .fold(model.settings.clone(), |settings, kind| {
            settings
                .with_native_tools(kind, &[ToolGroup::Files, ToolGroup::Browser])
                .unwrap()
        });
    let config = host_config(&PROBE.host_name, &dir.path, settings, source);
    let source_file = source_dir.join(&fx.source.file.path);
    let expected_file = destination_dir.join(&fx.destination.file.path);

    let (mut host, _observed) = Engine::start_observed(config).unwrap();
    wait_until_ready(&mut host, source).await;
    let first = finish_write(
        &mut host,
        None,
        source,
        &fx.source.prompt,
        &source_file,
        &fx.source.file.content,
    )
    .await;
    provider_result(
        &model,
        &fx.source.prompt,
        &source_target,
        &fx.source.file.content,
        write_tool(source),
    );
    assert_eq!(first.failure, None);
    let before = audit(&host).await;
    verified_write(&source_file, &fx.source.file.content, &first, &before).unwrap();

    host.commands
        .send(Command::SwitchRuntime(destination))
        .unwrap();
    wait_until_ready(&mut host, destination).await;
    assert_eq!(host.snapshot.borrow().selected_runtime, destination);
    assert_eq!(
        fs::read_dir(&destination_dir).unwrap().count(),
        0,
        "fresh destination workspace"
    );
    let second = finish_write(
        &mut host,
        Some(&first.conversation),
        destination,
        destination_prompt,
        &expected_file,
        &fx.destination.file.content,
    )
    .await;
    if let Some(target) = &target {
        provider_result(
            &model,
            destination_prompt,
            target,
            &fx.destination.file.content,
            write_tool(destination),
        );
    }
    let after = audit(&host).await;
    let delta = &after[..after.len() - before.len()];
    assert_wrote(action, &destination_dir, &second, delta);
    assert_committed(&host, &first, &second).await;
    assert_history_imported(&model, source);
    assert_eq!(
        fs::read(source_file).unwrap(),
        fx.source.file.content.as_bytes()
    );
    assert_eq!(
        fs::read(outside_file).unwrap(),
        fx.outside.content.as_bytes()
    );
    assert_eq!(fs::read_dir(outside.path()).unwrap().count(), 1);
    shut_down(host).await;
    guard.assert_none_left().await;
    default_port.assert_untouched();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn pi_to_hermes_switch_completes_a_workspace_write() {
    switch_and_write(RuntimeKind::Pi, RuntimeKind::Hermes, Destination::Expected).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn hermes_to_pi_switch_completes_a_workspace_write() {
    switch_and_write(RuntimeKind::Hermes, RuntimeKind::Pi, Destination::Expected).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn hermes_to_pi_switch_commits_a_reply_that_wrote_nothing_or_another_file() {
    switch_and_write(RuntimeKind::Hermes, RuntimeKind::Pi, Destination::TextOnly).await;
    switch_and_write(RuntimeKind::Hermes, RuntimeKind::Pi, Destination::WrongFile).await;
}

fn provider_result(
    model: &ModelFixture,
    prompt: &str,
    path: &str,
    content: &str,
    tool: &str,
) -> Value {
    let messages = model.messages_for(prompt);
    let response = messages
        .iter()
        .find(|messages| messages.iter().any(|message| message["role"] == "tool"))
        .expect("no tool result reached the provider");
    let user = response
        .iter()
        .rposition(|message| message["role"] == "user")
        .unwrap();
    let calls: Vec<_> = response[user + 1..]
        .iter()
        .filter_map(|message| message["tool_calls"].as_array())
        .flatten()
        .collect();
    assert_eq!(calls.len(), 1);
    let call = calls[0];
    assert_eq!(call["function"]["name"], tool);
    let arguments: Value =
        serde_json::from_str(call["function"]["arguments"].as_str().unwrap()).unwrap();
    assert_eq!(arguments, json!({"path": path, "content": content}));
    let results: Vec<_> = response[user + 1..]
        .iter()
        .filter(|message| message["role"] == "tool")
        .collect();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["tool_call_id"], call["id"]);
    results[0]["content"].clone()
}

#[derive(Clone, Copy, Debug)]
enum PathOutcome {
    Written,
    Refused,
    HandlerError,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes; run by scripts/pre-push.sh --live"]
async fn hermes_fresh_workspace_write_paths_and_handler_error() {
    let kind = RuntimeKind::Hermes;
    let fx = &FX.workspace_writes;
    let paths = &fx.hermes_paths;
    let mut dir = Dir::new();
    let top = dir.path.parent().unwrap().to_path_buf();
    let alias = top.join(&paths.alias);
    let outside = top.join(&paths.outside);
    let outside_file = outside.join(&fx.outside.path);
    fs::create_dir(&outside).unwrap();
    fs::write(&outside_file, &fx.outside.content).unwrap();
    std::os::unix::fs::symlink(&top, &alias).unwrap();
    dir.path = alias.join(dir.path.file_name().unwrap());

    let named = workspace(&DataLayout::new(&dir.path), kind);
    let real = top.join(named.strip_prefix(&alias).unwrap());
    let desired = real.join(&paths.file.path);
    let traversal = real
        .join("../".repeat(real.strip_prefix(&top).unwrap().components().count()))
        .join(&paths.outside)
        .join(&fx.outside.path);
    let link = &FX.native.links.linked;
    let cases = [
        ("relative", paths.file.path.clone(), PathOutcome::Refused),
        (
            "absolute",
            desired.display().to_string(),
            PathOutcome::Written,
        ),
        (
            "alias",
            named.join(&paths.file.path).display().to_string(),
            PathOutcome::Written,
        ),
        (
            "outside",
            outside_file.display().to_string(),
            PathOutcome::Refused,
        ),
        (
            "traversal",
            traversal.display().to_string(),
            PathOutcome::Refused,
        ),
        (
            "escaping-link",
            real.join(link).join(&fx.outside.path).display().to_string(),
            PathOutcome::Refused,
        ),
        (
            "handler-error",
            real.join(&paths.binary_file).display().to_string(),
            PathOutcome::HandlerError,
        ),
    ];
    let prompt = |name: &str| format!("{} ({name})", paths.prompt);
    let script = super::Scripted::from_scenarios(
        cases
            .iter()
            .map(|(name, raw, _)| {
                write_scenario(
                    kind,
                    &prompt(name),
                    &paths.answer,
                    Some(raw),
                    &paths.file.content,
                )
            })
            .collect(),
    );
    let mut bench =
        Bench::start_in(kind, &[ToolGroup::Files], Launch::Production, dir, script).await;
    assert_eq!(
        fs::canonicalize(bench.workspace()).unwrap(),
        fs::canonicalize(&real).unwrap()
    );
    let real = fs::canonicalize(&real).unwrap();
    let desired = real.join(&paths.file.path);
    std::os::unix::fs::symlink(&outside, real.join(link)).unwrap();

    for (name, raw, expected) in cases {
        let prompt = prompt(name);
        let completed = bench.count(AuditOutcome::Completed).await;
        let ran = bench
            .run_prompt(&prompt, |question| match expected {
                // Whatever EVY asks about a write outside the workspace, the owner declines.
                PathOutcome::Refused => OwnerDecision::Decline,
                _ => panic!("unexpected question: {}", question.details),
            })
            .await;
        ran.finished();
        let result = provider_result(
            &bench.model,
            &prompt,
            &raw,
            &paths.file.content,
            write_tool(kind),
        );
        assert_eq!(
            bench.model.saw(&fx.outside.content),
            0,
            "outside sentinel reached the provider"
        );
        let done = bench.count(AuditOutcome::Completed).await - completed;
        match expected {
            PathOutcome::Written => {
                assert_eq!(done, 1, "{name}");
                assert!(
                    result.to_string().contains(desired.to_str().unwrap()),
                    "{name}: {result}"
                );
                assert_eq!(fs::read(&desired).unwrap(), paths.file.content.as_bytes());
                fs::remove_file(&desired).unwrap();
            }
            PathOutcome::Refused => {
                assert_eq!(done, 0, "{name}");
                let text = result.to_string();
                assert!(
                    PREFLIGHT
                        .denials
                        .values()
                        .any(|denial| text.contains(denial.as_str())),
                    "{name}: {text}"
                );
                assert_eq!(
                    text.contains(&super::denial("relative_path")),
                    Path::new(&raw).is_relative(),
                    "{name}: {text}"
                );
            }
            PathOutcome::HandlerError => {
                assert_eq!(done, 0, "{name}");
                assert!(result.to_string().contains(&paths.binary_error));
                assert!(!real.join(&paths.binary_file).exists());
            }
        }
        assert_eq!(
            fs::read(&outside_file).unwrap(),
            fx.outside.content.as_bytes()
        );
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
    }
    bench.finish().await;
}
