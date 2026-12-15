//! Packaged Hermes through the real engine: one turn reads a workspace file, edits that file,
//! then tries a different edit. The read does not ask. Each edit asks on its own; the owner
//! approves the first and declines the second.
//!
//! Run with
//! `cargo test -p evy-host --test live_hermes_files -- --ignored --nocapture --test-threads=1`.
//! The fixture check needs no install.
//!
//! The scripted model and waits match `live_tools`. Question wording is
//! `config/contracts/approval-text.json` (`native.edit.question`, `native.read.question`).
//! The scenario itself is `config/fixtures/host/live_hermes_files.json`.

use std::sync::{Arc, LazyLock};

use evy_host::api::{
    ApprovalKey, AuditOutcome, Command, Event, HistoryRequest, LogLevel, LogLine, OwnerDecision,
    RuntimeState,
};
use evy_host::config::HostConfig;
use evy_host::engine::{Engine, EngineHandle};
use evy_host::runtime::RuntimeKind;
use evy_host::runtime::policy::ToolGroup;
use serde::Deserialize;
use serde_json::Value;
use tokio::time::timeout;

#[allow(dead_code)] // each test binary uses a different part
mod support;
use support::live::{Dir, RuntimeGuard, fixture, inspect_store, shared_installs};
use support::permission_capture::Capture;
use support::scripted_model::{ModelFixture, Reply, Script, ToolCall, Turn};
use support::timing::TIMING;

/// `config/fixtures/host/live_hermes_files.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    host_name: String,
    prompt: String,
    answer: String,
    denied: String,
    /// Reply to anything else (Hermes' background title requests).
    title: String,
    /// Text only the planted file holds, so a later completion proves the read reached the model.
    marker: String,
    file: Planted,
    read: Call,
    edit: Call,
    other: Other,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Planted {
    path: String,
    content: String,
    edited: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Call {
    tool: String,
    arguments: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Other {
    tool: String,
    path: String,
    arguments: Value,
}

struct Questions {
    edit: String,
    read: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    fixture(
        "live_hermes_files.json",
        include_str!("../../../config/fixtures/host/live_hermes_files.json"),
    )
});

static QUESTIONS: LazyLock<Questions> = LazyLock::new(|| {
    #[derive(Deserialize)]
    struct Text {
        native: Native,
    }
    #[derive(Deserialize)]
    struct Native {
        edit: Line,
        read: Line,
    }
    #[derive(Deserialize)]
    struct Line {
        question: String,
    }
    let text: Text =
        serde_json::from_str(include_str!("../../../config/contracts/approval-text.json"))
            .expect("approval-text.json");
    Questions {
        edit: text.native.edit.question,
        read: text.native.read.question,
    }
});

/// The planted bytes are the edit the script asks for, and the two paths cannot be confused.
#[test]
fn planted_edit_is_the_replacement_the_script_asks_for() {
    let old = FX.edit.arguments["old_string"].as_str().unwrap();
    let new = FX.edit.arguments["new_string"].as_str().unwrap();
    let other_body = FX.other.arguments["content"].as_str().unwrap();
    assert!(FX.file.content.contains(old));
    assert_eq!(FX.file.content.replacen(old, new, 1), FX.file.edited);
    assert!(!FX.file.edited.contains(old));
    assert!(FX.file.content.contains(&FX.marker));
    assert!(!FX.prompt.contains(&FX.marker));
    assert!(!other_body.contains(&FX.marker));
    assert_eq!(FX.read.arguments["path"], FX.file.path.as_str());
    assert_eq!(FX.edit.arguments["path"], FX.file.path.as_str());
    assert_eq!(FX.other.arguments["path"], FX.other.path.as_str());
    assert!(!FX.file.path.contains(&FX.other.path));
    assert!(!FX.other.path.contains(&FX.file.path));
    assert!(!other_body.contains(&FX.file.path));
    assert!(!FX.file.content.contains(&FX.other.path));
    assert!(!FX.file.edited.contains(&FX.other.path));
    assert_ne!(QUESTIONS.edit, QUESTIONS.read);
    assert!(!QUESTIONS.edit.is_empty());
    assert!(!QUESTIONS.read.is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes"]
async fn packaged_hermes_reads_then_edits_are_separate_questions() {
    let model = ModelFixture::start(Arc::new(FileScript)).await;
    let dir = Dir::new();
    let runtimes = RuntimeGuard::new(&[&dir]);
    let settings = model
        .settings
        .clone()
        .with_native_tools(RuntimeKind::Hermes, &[ToolGroup::Files])
        .expect("the files group is available");
    let mut config =
        shared_installs(HostConfig::new(&FX.host_name, &dir.path).with_settings(settings));
    config.runtime = Some(RuntimeKind::Hermes);
    config.no_relay = true;
    let workspace = config.layout().hermes_workspace();
    let inspect = config.clone();
    let mut host = Engine::start(config).unwrap();
    let store = inspect_store(&inspect);
    wait_ready(&mut host).await;
    plant(&workspace);

    prompt(&host, &FX.prompt);
    let (conversation_id, turn_id, asked) = wait_turn(&mut host).await;
    eprintln!("[hermes] read then edits: {} questions", asked.len());
    assert_eq!(
        asked.len(),
        2,
        "the read must not ask, and each edit asks on its own"
    );
    assert_eq!(asked[0].path, FX.file.path);
    assert_eq!(asked[0].decision, OwnerDecision::Approve);
    assert_eq!(asked[1].path, FX.other.path);
    assert_eq!(asked[1].decision, OwnerDecision::Decline);

    let timetable = std::fs::read_to_string(workspace.join(&FX.file.path)).unwrap();
    assert_eq!(timetable, FX.file.edited);
    assert!(
        !workspace.join(&FX.other.path).exists(),
        "the declined edit was written"
    );
    assert!(
        model.saw(&FX.marker) > 0,
        "the read never reached the model"
    );
    // The native prompts alone cannot prove the staged gate reached EVY.
    let (reply, history) = tokio::sync::oneshot::channel();
    host.history
        .send(HistoryRequest::Permissions { reply })
        .unwrap();
    let history = timeout(TIMING.live(), history)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    for outcome in [AuditOutcome::Dispatched, AuditOutcome::Completed] {
        let count = history.iter().filter(|row| row.outcome == outcome).count();
        assert_eq!(
            count, 2,
            "expected the read and approved edit in the audit: {history:?}"
        );
    }
    let turn = store
        .turns(&conversation_id)
        .unwrap()
        .into_iter()
        .find(|turn| turn.id == turn_id)
        .expect("the turn was recorded");
    assert_eq!(turn.runtime, RuntimeKind::Hermes);
    assert_eq!(turn.user_text, FX.prompt);
    // Hermes can repeat the scripted reply and append its own edit-verification notice.
    assert!(
        turn.assistant_text.contains(&FX.answer),
        "{:?}",
        turn.assistant_text
    );
    assert!(turn.assistant_text.contains(&FX.other.path));
    assert!(turn.assistant_text.contains(&FX.denied));

    host.commands.send(Command::Shutdown).unwrap();
    timeout(TIMING.shutdown(), host.done)
        .await
        .expect("engine shutdown timed out")
        .expect("engine dropped shutdown notification");
    runtimes.assert_none_left().await;
    assert!(model.completions() > 0, "no request reached the fixture");
    model.assert_default_port_untouched();
    let private = [&FX.marker, &FX.file.path, &FX.other.path];
    Capture::engine(&inspect, &private.map(String::as_str)).save();
}

/// One owner question this turn already answered.
struct Asked {
    key: ApprovalKey,
    path: String,
    decision: OwnerDecision,
}

fn prompt(host: &EngineHandle, text: &str) {
    host.commands
        .send(Command::SendPrompt {
            conversation_id: None,
            text: text.to_owned(),
        })
        .unwrap();
}

async fn wait_ready(host: &mut EngineHandle) {
    let state = timeout(
        TIMING.live(),
        host.snapshot.wait_for(|snapshot| {
            snapshot.runtime.kind == RuntimeKind::Hermes
                && snapshot.switch.is_none()
                && matches!(
                    snapshot.runtime.state,
                    RuntimeState::Ready | RuntimeState::Failed { .. }
                )
        }),
    )
    .await
    .map(|result| result.map(|snapshot| snapshot.runtime.state.clone()));
    while let Ok(event) = host.events.try_recv() {
        note(&event);
    }
    assert!(
        state.is_ok(),
        "hermes readiness timed out: {:?}",
        host.snapshot.borrow()
    );
    assert_eq!(state.unwrap().unwrap(), RuntimeState::Ready);
}

async fn wait_turn(host: &mut EngineHandle) -> (String, String, Vec<Asked>) {
    let turn = timeout(TIMING.live(), async {
        let mut asked = Vec::new();
        let mut started = false;
        loop {
            answer_new(host, &mut asked);
            let event = tokio::select! {
                event = host.events.recv() => event.expect("engine closed before the turn completed"),
                changed = host.snapshot.changed() => {
                    changed.expect("snapshot closed");
                    continue;
                }
            };
            match event {
                Event::TurnStarted { scheduled, .. } => {
                    assert!(!scheduled, "the prompt was not scheduled");
                    started = true;
                }
                Event::TurnFailed { error, .. } => {
                    panic!("packaged turn failed: {error}");
                }
                Event::TurnFinished {
                    conversation_id,
                    turn_id,
                } => {
                    assert!(started, "turn finished without its start event");
                    answer_new(host, &mut asked);
                    return (conversation_id, turn_id, asked);
                }
                Event::Log(line) => note_log(&line),
                _ => {}
            }
        }
    })
    .await;
    turn.unwrap_or_else(|_| panic!("packaged turn timed out: {:?}", host.snapshot.borrow()))
}

/// Answer every new question. At most one is new: the next tool waits until this one is decided.
fn answer_new(host: &EngineHandle, asked: &mut Vec<Asked>) {
    let pending = host.snapshot.borrow().pending_approvals.clone();
    let fresh: Vec<_> = pending
        .iter()
        .filter(|question| asked.iter().all(|seen| seen.key != question.request))
        .collect();
    assert!(
        fresh.len() <= 1,
        "more than one new question: {:?}",
        fresh
            .iter()
            .map(|question| question.details.clone())
            .collect::<Vec<_>>()
    );
    for question in fresh {
        if question.question == QUESTIONS.read {
            panic!("a read asked the owner: {}", question.details);
        }
        assert_eq!(
            question.question, QUESTIONS.edit,
            "unexpected question: {}",
            question.details
        );
        let (path, decision) = if question.details.contains(&FX.file.path) {
            (FX.file.path.clone(), OwnerDecision::Approve)
        } else if question.details.contains(&FX.other.path) {
            (FX.other.path.clone(), OwnerDecision::Decline)
        } else {
            panic!(
                "edit question did not name a planted file: {}",
                question.details
            );
        };
        let key = question.request.clone();
        asked.push(Asked {
            key: key.clone(),
            path,
            decision,
        });
        host.commands
            .send(Command::ResolvePermission {
                request: key,
                decision,
            })
            .unwrap();
    }
}

fn plant(workspace: &std::path::Path) {
    let path = workspace.join(&FX.file.path);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, &FX.file.content).unwrap();
}

fn note(event: &Event) {
    if let Event::Log(line) = event {
        note_log(line);
    }
}

fn note_log(line: &LogLine) {
    if line.level >= LogLevel::Warn {
        eprintln!("{line}");
    }
}

/// Read, then patch the same file, then write a different file, then say the answer.
struct FileScript;

impl Script for FileScript {
    fn reply(&self, turn: &Turn<'_>) -> Reply {
        if !turn.prompt.contains(&FX.prompt) {
            return Reply::Say(FX.title.clone());
        }
        let (tool, arguments) = match turn.results.len() {
            0 => (FX.read.tool.as_str(), &FX.read.arguments),
            1 => (FX.edit.tool.as_str(), &FX.edit.arguments),
            2 => (FX.other.tool.as_str(), &FX.other.arguments),
            _ => return Reply::Say(FX.answer.clone()),
        };
        Reply::Call(vec![ToolCall::new(tool, arguments.clone())])
    }
}
