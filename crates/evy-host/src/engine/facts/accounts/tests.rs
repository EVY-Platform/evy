use std::sync::LazyLock;

use serde::Deserialize;

use super::*;
use crate::engine::facts::contract::ToolRule;
use crate::engine::facts::{Derived, Shown, account_step};

/// `config/fixtures/host/google.json`, as far as the facts read it.
#[derive(Deserialize)]
pub(crate) struct Fixture {
    owner: String,
    answers: Vec<Answer>,
    steps: Vec<Case>,
}

#[derive(Deserialize)]
struct Answer {
    tool: String,
    arguments: Value,
    result: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    tool: String,
    arguments: Value,
    refused: Option<Denial>,
    #[serde(default)]
    reaches: Vec<String>,
    #[serde(default)]
    lines: Vec<(Line, String)>,
}

pub(crate) static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../../config/fixtures/host/google.json"
    ))
    .unwrap()
});

fn rule(tool: &str) -> &'static AccountTool {
    match &TOOL_FACTS.account_tools[tool] {
        ToolRule::Account(rule) => rule,
        other => panic!("{tool} has {other:?}"),
    }
}

/// My account once Google gave the fixture's answers.
pub(crate) static ACCOUNT: LazyLock<Account> = LazyLock::new(|| {
    let mut account = Account::new(FX.owner.clone(), 100);
    for answer in &FX.answers {
        let rule = rule(&answer.tool);
        let result = serde_json::json!({"structuredContent": answer.result}).to_string();
        completed(rule, &mut account, &answer.arguments, Some(&result), None);
    }
    account
});

pub(crate) fn derived(tool: &str, arguments: &Value) -> Derived {
    account_step(rule(tool), arguments, Some(&ACCOUNT))
}

#[test]
fn a_step_is_what_its_arguments_and_googles_answers_say() {
    for case in &FX.steps {
        let name = &case.name;
        let derived = derived(&case.tool, &case.arguments);
        assert_eq!(derived.refusal, case.refused, "{name}");
        let Shown::Account(step) = &derived.shown else {
            assert!(case.refused.is_some(), "{name}");
            continue;
        };
        let reached: Vec<&String> = step.people.iter().map(|person| &person.address).collect();
        assert_eq!(reached, case.reaches.iter().collect::<Vec<_>>(), "{name}");
        assert!(step.lines == case.lines, "{name}: {:?}", step.lines);
        let external = derived.facts.destination.place() == Place::External;
        assert_eq!(external, !case.reaches.is_empty(), "{name}");
    }
}

#[test]
fn without_an_account_no_step_runs() {
    let tool = "mcp__google_mail__search_threads";
    let derived = account_step(rule(tool), &serde_json::json!({}), None);
    assert_eq!(derived.refusal, Some(Denial::NotEnabled));
}
