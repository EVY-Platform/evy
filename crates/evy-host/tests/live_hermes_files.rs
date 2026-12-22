//! Packaged Hermes through the real engine, with EVY's hook: one turn reads a workspace file,
//! edits that file, then tries to overwrite a different one. The read does not ask. Each change
//! of an existing file asks the owner once: EVY asks, and its allow answers Hermes' own question
//! about the same call, which never reaches the owner. The owner approves the first and declines
//! the second, which leaves that file as it was.
//!
//! Run with
//! `cargo test -p evy-host --test live_hermes_files -- --ignored --nocapture --test-threads=1`.
//! The fixture check needs no install.
//!
//! The scripted model and waits match `live_tools`. Question wording is
//! `config/contracts/approval-text.json` (`native.edit.question` and `native.read.question` are
//! Hermes' own questions as the owner would see them).
//! The scenario itself is `config/fixtures/host/live_hermes_files.json`.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::sync::{Arc, LazyLock};

use evy_host::api::{
    ApprovalKey, AuditOutcome, Command, Event, HistoryRequest, LogLevel, LogLine, OwnerDecision,
};
use evy_host::engine::{Engine, EngineHandle};
use evy_host::runtime::RuntimeKind;
use evy_host::runtime::native_tools::ToolGroup;
use serde::Deserialize;
use serde_json::Value;
use tokio::time::timeout;

#[allow(dead_code, reason = "each test binary uses a different part")]
mod support;
use support::live::{Dir, fixture, host_config, send_prompt, shut_down, wait_until_ready};
use support::permission_capture::Capture;
use support::processes::RuntimeGuard;
use support::scripted_model::{ModelFixture, Reply, Script, ToolCall, Turn};
use support::timing::TIMING;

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
    /// What the file holds before the turn, and after it: the owner declines the overwrite.
    content: String,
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
    assert_ne!(other_body, FX.other.content);
    assert!(!FX.other.content.contains(&FX.marker));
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
    let runtimes = RuntimeGuard::new([&dir.path]);
    let settings = model
        .settings
        .clone()
        .with_native_tools(RuntimeKind::Hermes, &[ToolGroup::Files])
        .expect("the files group is available");
    let config = host_config(&FX.host_name, &dir.path, settings, RuntimeKind::Hermes);
    let workspace = config.layout().hermes_workspace();
    let inspect = config.clone();
    let (mut host, mut observed) = Engine::start_observed(config).unwrap();
    let store = observed.store.clone();
    wait_until_ready(&mut host, RuntimeKind::Hermes).await;
    plant(&workspace);

    send_prompt(&host, None, &FX.prompt);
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
    assert_eq!(
        std::fs::read_to_string(workspace.join(&FX.other.path)).unwrap(),
        FX.other.content,
        "the declined overwrite was written"
    );
    assert!(
        model.saw(&FX.marker) > 0,
        "the read never reached the model"
    );
    // The questions alone cannot prove each call went through EVY's hook.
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
    assert!(
        turn.assistant_text.contains(&FX.answer),
        "{:?}",
        turn.assistant_text
    );
    // The hook blocked the declined call with EVY's reason, which the model then read.
    assert!(model.saw(&FX.denied) > 0, "the model never saw the refusal");

    shut_down(host).await;
    runtimes.assert_none_left().await;
    assert!(model.completions() > 0, "no request reached the fixture");
    model.assert_default_port_untouched();
    let private = [&FX.marker, &FX.file.path, &FX.other.path];
    Capture::engine(
        observed.take_projected(),
        &inspect,
        &private.map(String::as_str),
    )
    .save();
}

struct Asked {
    key: ApprovalKey,
    path: String,
    decision: OwnerDecision,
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
        assert!(
            question.question != QUESTIONS.read,
            "a read asked the owner: {}",
            question.details
        );
        assert!(
            question.question != QUESTIONS.edit,
            "Hermes' own question reached the owner: {}",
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
    for (relative, content) in [
        (&FX.file.path, &FX.file.content),
        (&FX.other.path, &FX.other.content),
    ] {
        let path = workspace.join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, content).unwrap();
    }
}

fn note_log(line: &LogLine) {
    if line.level >= LogLevel::Warn {
        eprintln!("{line}");
    }
}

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
