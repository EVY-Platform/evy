//! A script stands for Claude Code. It leaves what it was given beside itself.

use std::path::Path;

use evy_test_support::environment::search_path;
use evy_test_support::timing::TIMING;
use evy_test_support::{processes, waits};
use serde_json::json;

use super::*;
use crate::config::Environment;
use crate::disk::write_atomic_executable;

const NOTES: &str = "#!/bin/sh\ncat > \"$0.input\"\nprintf '%s\\n' \"$@\" > \"$0.args\"\nenv > \"$0.env\"\npwd -P > \"$0.cwd\"\n";

struct Scripted {
    folder: tempfile::TempDir,
    claude: Claude,
}

/// Claude Code that does `body` once it noted what it was given.
fn scripted(body: &str) -> Scripted {
    let folder = tempfile::tempdir().unwrap();
    let program = folder.path().join("claude");
    write_atomic_executable(&program, format!("{NOTES}{body}\n").as_bytes()).unwrap();
    let env = Environment::from_pairs([
        ("EVY_CLAUDE", program.as_os_str()),
        ("EVY_CLAUDE_MODEL", "claude-tested".as_ref()),
    ]);
    let owner = HostEnvironment::from_vars([
        ("PATH".into(), search_path()),
        ("HOME".into(), "/home/me".into()),
        ("CLAUDE_CODE_OAUTH_TOKEN".into(), "its login".into()),
        ("ANTHROPIC_API_KEY".into(), "a billed key".into()),
    ]);
    let settings = Settings::resolve(&env).unwrap();
    let claude = Claude::new(&settings, folder.path().to_owned(), owner);
    Scripted { folder, claude }
}

fn printing(printed: &Value) -> Scripted {
    scripted(&format!("cat <<'END'\n{printed}\nEND"))
}

impl Scripted {
    fn noted(&self, what: &str) -> String {
        std::fs::read_to_string(self.folder.path().join(format!("claude.{what}"))).unwrap()
    }

    async fn ask(&self) -> Result<Value, ClaudeFault> {
        let schema = json!({ "type": "object" });
        let question = Question {
            system: "the rules",
            user: "my own words",
            schema: &schema,
        };
        self.claude.ask(question, TIMING.timeout()).await
    }
}

#[tokio::test]
async fn a_question_is_one_run_without_tools_on_the_owners_login() {
    let answer = json!({ "subject": "banking" });
    let scripted = printing(&json!({ "is_error": false, "structured_output": answer }));
    assert_eq!(scripted.ask().await, Ok(answer));

    assert_eq!(scripted.noted("input"), "my own words");
    let args = scripted.noted("args");
    assert!(!args.contains("my own words"), "other users could read it");
    let args: Vec<&str> = args.lines().collect();
    let value = |name: &str| args[args.iter().position(|arg| *arg == name).unwrap() + 1];
    assert_eq!(value("--model"), "claude-tested");
    assert_eq!(value("--system-prompt"), "the rules");
    assert_eq!(value("--json-schema"), r#"{"type":"object"}"#);
    assert_eq!(value("--tools"), "");
    assert_eq!(value("--setting-sources"), "");

    let env = scripted.noted("env");
    assert!(env.contains("HOME=/home/me") && env.contains("CLAUDE_CODE_OAUTH_TOKEN=its login"));
    assert!(!env.contains("ANTHROPIC_API_KEY"), "it would be billed");
    let cwd = scripted.folder.path().canonicalize().unwrap();
    assert_eq!(Path::new(scripted.noted("cwd").trim()), cwd);
}

#[tokio::test]
async fn a_refusal_is_in_claude_codes_own_words() {
    let refused = |why: &str| Err(ClaudeFault::Refused(why.to_owned()));
    let printed = json!({ "is_error": true, "result": "Not logged in" });
    let said = scripted(&format!("echo '{printed}'; exit 1"));
    assert_eq!(said.ask().await, refused("Not logged in"));
    assert_eq!(printing(&printed).ask().await, refused("Not logged in"));
    let said = scripted("echo 'unknown option' >&2; exit 1");
    assert_eq!(said.ask().await, refused("unknown option"));
}

#[tokio::test]
async fn an_answer_that_cannot_be_used_is_none() {
    let max = CLAUDE.code.max_output_bytes;
    for (body, fault) in [
        ("echo not json".to_owned(), ClaudeFault::WrongAnswer),
        (
            r#"echo '{ "is_error": false, "result": "banking" }'"#.to_owned(),
            ClaudeFault::WrongAnswer,
        ),
        (
            format!("head -c {} /dev/zero", max + 1),
            ClaudeFault::TooLong,
        ),
    ] {
        assert_eq!(scripted(&body).ask().await, Err(fault), "{body}");
    }
}

#[tokio::test]
async fn a_question_nobody_waits_for_ends_the_program() {
    let scripted = scripted("echo $$ > \"$0.pid\"; exec tail -f /dev/null");
    let schema = json!({});
    let question = Question {
        system: "",
        user: "",
        schema: &schema,
    };
    let late = scripted.claude.ask(question, Duration::ZERO).await;
    assert_eq!(late, Err(ClaudeFault::Late));

    let started = || {
        let pid = std::fs::read_to_string(scripted.folder.path().join("claude.pid")).ok()?;
        pid.trim().parse().ok()
    };
    let pid = tokio::select! {
        answer = scripted.claude.ask(question, TIMING.live()) => panic!("{answer:?}"),
        pid = waits::until_some("it runs", TIMING.timeout(), started) => pid,
    };
    processes::assert_exits(pid, TIMING.timeout(), "the question").await;
}

#[tokio::test]
async fn a_program_that_is_not_there_is_named() {
    let scripted = printing(&json!({}));
    let program = scripted.folder.path().join("claude");
    assert_eq!(scripted.claude.program(), Ok(program.clone()));
    std::fs::remove_file(&program).unwrap();
    let missing = ClaudeFault::NoProgram {
        program: program.display().to_string(),
    };
    assert_eq!(scripted.claude.program(), Err(missing.clone()));
    assert_eq!(scripted.ask().await, Err(missing));
}

#[test]
fn it_is_looked_for_on_the_search_path() {
    let folder = tempfile::tempdir().unwrap();
    let env = Environment::from_pairs([("PATH", folder.path())]);
    let settings = Settings::resolve(&env).unwrap();
    let owner = HostEnvironment::from_vars([]);
    let claude = Claude::new(&settings, folder.path().to_owned(), owner);
    let program = folder.path().join("claude");
    std::fs::write(&program, "").unwrap();
    assert!(claude.program().is_err(), "it cannot be run");
    write_atomic_executable(&program, b"").unwrap();
    assert_eq!(claude.program(), Ok(program));
}

#[tokio::test]
async fn the_plain_question_needs_the_right_answer() {
    let says = |answer: &str| {
        printing(&json!({ "is_error": false, "structured_output": { "answer": answer } }))
    };
    let right = says(&format!("{}.", MODEL.plain_question.answer));
    assert_eq!(right.claude.answers().await, Ok(()));
    assert_eq!(right.noted("input"), MODEL.plain_question.ask);
    let wrong = says("no idea").claude.answers().await;
    assert_eq!(wrong, Err(ClaudeFault::WrongAnswer));
}
