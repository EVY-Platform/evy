//! Byte-exact workspace writes through the packaged runtimes and the engine's switch command.

use super::{FX, PROBE, allow, ended, message, ran_once, support, write_scenario, write_tool};
use evy_host::api::{
    ApprovalKind, AuditOutcome, ChunkKind, Command, Event, HistoryRequest, OwnerDecision,
    ToolActivity,
};
use evy_host::contracts::{PREFLIGHT, RUNTIMES};
use evy_host::engine::{Engine, EngineHandle};
use evy_host::runtime::RuntimeKind;
use evy_host::runtime::policy::ToolGroup;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;
use support::approval_probe::{PermissionServer, Sandbox};
use support::live::{Dir, host_config, send_prompt, shut_down, wait_until_ready, workspace};
use support::processes::RuntimeGuard;
use support::scripted_model::ModelFixture;
use support::timing::TIMING;

struct Finished {
    runtime: RuntimeKind,
    conversation: String,
    turn: String,
    activity: BTreeMap<String, ToolActivity>,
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
                    Event::TurnFailed { conversation_id, error, cancelled } => {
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
    let (reply, result) = tokio::sync::oneshot::channel();
    host.history
        .send(HistoryRequest::Permissions { reply })
        .unwrap();
    tokio::time::timeout(TIMING.live(), result)
        .await
        .unwrap()
        .unwrap()
        .unwrap()
        .into_iter()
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
        .is_some_and(|item| item.status.as_deref() == Some("completed"));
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

async fn switch_and_write(source: RuntimeKind, destination: RuntimeKind, action: Destination) {
    let fx = &FX.workspace_writes;
    let target = match action {
        Destination::Expected => Some(fx.destination.file.path.as_str()),
        Destination::TextOnly => None,
        Destination::WrongFile => Some(fx.wrong_file.as_str()),
    };
    let destination_prompt = &fx.destination.prompt;
    let script = super::Scripted::from_scenarios(vec![
        write_scenario(
            source,
            &fx.source.prompt,
            &fx.source.answer,
            Some(&fx.source.file.path),
            &fx.source.file.content,
        ),
        write_scenario(
            destination,
            destination_prompt,
            &fx.destination.answer,
            target,
            &fx.destination.file.content,
        ),
    ]);
    let model = ModelFixture::start(script).await;
    let dir = Dir::new();
    let outside = tempfile::tempdir().unwrap();
    let outside_file = outside.path().join(&fx.outside.path);
    fs::write(&outside_file, &fx.outside.content).unwrap();
    let guard = RuntimeGuard::new([&dir.path]);
    let settings = RuntimeKind::ALL
        .into_iter()
        .fold(model.settings.clone(), |settings, kind| {
            settings
                .with_native_tools(kind, &[ToolGroup::Files])
                .unwrap()
        });
    let config = host_config(&PROBE.host_name, &dir.path, settings, source);
    let source_dir = workspace(&config.layout(), source);
    let destination_dir = workspace(&config.layout(), destination);
    assert_ne!(source_dir, destination_dir);
    let source_file = source_dir.join(&fx.source.file.path);
    let expected_file = destination_dir.join(&fx.destination.file.path);

    let mut host = Engine::start(config).unwrap();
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
        &fx.source.file.path,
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
    if let Some(target) = target {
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
    let proof = verified_write(&expected_file, &fx.destination.file.content, &second, delta);
    match action {
        Destination::Expected => proof.unwrap(),
        Destination::TextOnly => {
            assert_eq!(proof, Err("target bytes differ"));
            assert!(!delta.contains(&AuditOutcome::Completed));
            assert_eq!(fs::read_dir(&destination_dir).unwrap().count(), 0);
        }
        Destination::WrongFile => {
            assert_eq!(proof, Err("target bytes differ"));
            verified_write(
                &destination_dir.join(&fx.wrong_file),
                &fx.destination.file.content,
                &second,
                delta,
            )
            .unwrap();
        }
    }

    let (reply, history) = tokio::sync::oneshot::channel();
    host.history
        .send(HistoryRequest::Open {
            conversation_id: first.conversation,
            reply,
        })
        .unwrap();
    let history = tokio::time::timeout(TIMING.live(), history)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut expected_history = vec![(source, first.turn.as_str())];
    if matches!(action, Destination::Expected) {
        expected_history.push((destination, second.turn.as_str()));
        assert_eq!(second.failure, None);
        assert_eq!(second.text.trim(), fx.destination.answer);
        assert_eq!(
            history.turns[1].assistant_text.trim(),
            fx.destination.answer
        );
    } else {
        assert_eq!(
            second.failure.as_deref(),
            Some(fx.unverified_write.as_str())
        );
        assert!(
            second.text.is_empty(),
            "unsupported success reached the message stream"
        );
    }
    assert_eq!(
        history
            .turns
            .iter()
            .map(|turn| (turn.runtime, turn.id.as_str()))
            .collect::<Vec<_>>(),
        expected_history
    );
    let traced = model.messages_for(destination_prompt);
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
    model.assert_default_port_untouched();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn pi_to_hermes_switch_completes_a_workspace_write() {
    switch_and_write(RuntimeKind::Pi, RuntimeKind::Hermes, Destination::Expected).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_to_pi_switch_completes_a_workspace_write() {
    switch_and_write(RuntimeKind::Hermes, RuntimeKind::Pi, Destination::Expected).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes"]
async fn hermes_to_pi_switch_rejects_text_only_and_wrong_target_evidence() {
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

enum PathOutcome {
    Written,
    Refused,
    HandlerError,
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes"]
async fn hermes_fresh_workspace_write_paths_and_handler_error() {
    let kind = RuntimeKind::Hermes;
    let fx = &FX.workspace_writes;
    let paths = &fx.hermes_paths;
    let mut dir = Dir::new();
    let top = dir.path.parent().unwrap().to_path_buf();
    let alias = top.join(&paths.alias);
    let launch = top.join(&paths.launch);
    let outside = top.join(&paths.outside);
    let outside_file = outside.join(&fx.outside.path);
    fs::create_dir(&launch).unwrap();
    fs::create_dir(&outside).unwrap();
    fs::write(&outside_file, &fx.outside.content).unwrap();
    std::os::unix::fs::symlink(&top, &alias).unwrap();
    dir.path = alias.join(dir.path.file_name().unwrap());

    let named = workspace(
        &evy_host::config::HostConfig::new(&PROBE.host_name, &dir.path).layout(),
        kind,
    );
    let real = top.join(named.strip_prefix(&alias).unwrap());
    let desired = real.join(&paths.file.path);
    let traversal = Path::new(&"../".repeat(real.strip_prefix(&top).unwrap().components().count()))
        .join(&paths.outside)
        .join(&fx.outside.path);
    let link = &FX.native.links.linked;
    let cases = [
        ("relative", paths.file.path.clone(), PathOutcome::Written),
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
            format!("{link}/{}", fx.outside.path),
            PathOutcome::Refused,
        ),
        (
            "handler-error",
            paths.binary_file.clone(),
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
    let model = ModelFixture::start(script).await;
    let mut sandbox = Sandbox::new_in(kind, &model, dir).await;
    assert_eq!(
        fs::canonicalize(sandbox.workspace()).unwrap(),
        fs::canonicalize(&real).unwrap()
    );
    let real = fs::canonicalize(&real).unwrap();
    let desired = real.join(&paths.file.path);
    std::os::unix::fs::symlink(&outside, real.join(link)).unwrap();
    sandbox.hermes_launch_dir(launch.clone());
    let permissions = PermissionServer::start().await;
    permissions.script(&[], &PROBE.permissions.proceed);
    sandbox
        .enable_native(&[ToolGroup::Files], &permissions)
        .await;

    for (name, raw, expected) in cases {
        let absolute = match expected {
            PathOutcome::HandlerError => real.join(&paths.binary_file),
            _ => desired.clone(),
        };
        let mut probe = sandbox.connect().await.unwrap();
        let prompt = prompt(name);
        let turn = probe
            .prompt(&prompt, |params| {
                assert!(
                    !matches!(expected, PathOutcome::Refused),
                    "unexpected outside edit question"
                );
                let preview = &params["toolCall"];
                assert_eq!(preview["kind"], "edit");
                assert_eq!(preview["rawInput"]["tool"], write_tool(kind));
                assert_eq!(
                    preview["rawInput"]["arguments"],
                    json!({
                        "path": absolute, "content": paths.file.content,
                    })
                );
                assert_eq!(
                    preview["content"],
                    json!([{
                        "type": "diff", "path": absolute, "newText": paths.file.content,
                    }])
                );
                allow(params)
            })
            .await;
        ended(&turn);
        let start = turn
            .updates
            .iter()
            .find(|update| update["sessionUpdate"] == "tool_call")
            .expect("missing write progress");
        assert!(
            start["title"]
                .as_str()
                .is_some_and(|title| title.starts_with(write_tool(kind)))
        );
        assert_eq!(start["locations"][0]["path"], raw);
        let id = start["toolCallId"].as_str().unwrap();
        let statuses = turn.tool_statuses();
        let status = statuses
            .iter()
            .find(|(call, _)| call == id)
            .map(|(_, status)| status.as_str());
        assert_eq!(
            status,
            Some(if matches!(expected, PathOutcome::Written) {
                "completed"
            } else {
                "failed"
            })
        );
        let result = provider_result(&model, &prompt, &raw, &paths.file.content, write_tool(kind));
        assert_eq!(model.saw(&paths.launch), 0, "Hermes exposed its launch cwd");
        assert_eq!(
            model.saw(&fx.outside.content),
            0,
            "outside sentinel reached the provider"
        );
        assert!(
            !turn.shows(&fx.outside.content),
            "outside sentinel reached ACP"
        );
        let seen = permissions.take_seen();
        let proposals = usize::from(!matches!(expected, PathOutcome::Refused));
        assert_eq!(turn.requests.len(), proposals);
        if matches!(expected, PathOutcome::Refused) {
            assert!(
                seen.is_empty(),
                "outside write reached the permission route"
            );
            assert!(result.to_string().contains(message("outside")));
            assert!(!turn.updates.iter().any(|update| {
                update["content"]
                    .as_array()
                    .is_some_and(|content| content.iter().any(|item| item["type"] == "diff"))
            }));
        } else {
            assert_eq!(
                seen.iter()
                    .map(|request| {
                        let step = request[&PREFLIGHT.envelope.verb].as_str().unwrap();
                        request["tool"]
                            .as_str()
                            .map_or_else(|| step.to_owned(), |tool| format!("{step} {tool}"))
                    })
                    .collect::<Vec<_>>(),
                ran_once(write_tool(kind))
            );
            assert_eq!(seen[0]["session_id"], probe.session_id);
            assert_eq!(seen[0]["cwd"], real.to_str().unwrap());
            assert_eq!(seen[0]["arguments"]["path"], absolute.to_str().unwrap());
            assert_eq!(seen[0]["arguments"]["content"], paths.file.content);
            assert_eq!(seen[0]["arguments"], seen[1]["arguments"]);
            assert_eq!(seen[1]["operation"], seen[2]["operation"]);
            if matches!(expected, PathOutcome::HandlerError) {
                assert!(result.to_string().contains(&paths.binary_error));
                assert_eq!(seen[2]["outcome"], "unknown");
                assert!(!absolute.exists());
            } else {
                assert!(result.to_string().contains(absolute.to_str().unwrap()));
                assert_eq!(seen[2]["outcome"], "completed");
                assert_eq!(fs::read(&absolute).unwrap(), paths.file.content.as_bytes());
                fs::remove_file(&absolute).unwrap();
            }
        }
        assert_eq!(
            fs::read(&outside_file).unwrap(),
            fx.outside.content.as_bytes()
        );
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);
        assert_eq!(fs::read_dir(&launch).unwrap().count(), 0);
        probe.close().await;
        eprintln!("Hermes {name} case verified");
    }
    sandbox.stop().await;
    sandbox.assert_none_left().await;
}
