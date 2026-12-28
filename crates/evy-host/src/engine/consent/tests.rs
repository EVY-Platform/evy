use std::sync::LazyLock;

use jiff::civil::date;
use serde::Deserialize;
use serde_json::{Value, json};

use super::*;
use crate::engine::facts::accounts::tests::{ACCOUNT, derived};
use crate::engine::facts::fixture::CONTEXT;
use crate::engine::facts::{Derived, Shown};
use crate::engine::policy::{self, Decision, Prediction, TaskSource};

/// The part of `config/fixtures/host/google.json` about my requests.
#[derive(Deserialize)]
struct Fixture {
    requests: Vec<Case>,
}

/// A verb or a term, what it is about, and my words for it.
type Read = (String, String, String);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Case {
    name: String,
    message: String,
    requests: Vec<Read>,
    #[serde(default)]
    exclusions: Vec<Read>,
    #[serde(default)]
    constraints: Vec<Read>,
    #[serde(default)]
    withdrawn: Vec<String>,
    #[serde(default)]
    unresolved: Vec<String>,
    #[serde(default)]
    spent: BTreeSet<usize>,
    /// The day I say it, unless that is `TODAY`.
    today: Option<String>,
    tool: String,
    arguments: Value,
    expect: Expect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Expect {
    Runs,
    Asks,
    Denied,
}

/// A Monday.
const TODAY: Date = date(2026, 12, 28);

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/google.json"
    ))
    .unwrap()
});

impl Case {
    fn candidates(&self) -> Candidates {
        let entries = |reads: &[Read], names: [&str; 2]| -> Vec<Value> {
            let entry = |(first, second, evidence): &Read| json!({names[0]: first, names[1]: second, "evidence": evidence});
            reads.iter().map(entry).collect()
        };
        let mut requests = entries(&self.requests, ["operation", "target"]);
        for request in &mut requests {
            let reads = request["operation"] == "read";
            request["kind"] = json!(if reads { "access" } else { "action" });
        }
        serde_json::from_value(json!({
            "withdrawn": self.withdrawn,
            "requests": requests,
            "constraints": entries(&self.constraints, ["term", "value"]),
            "exclusions": entries(&self.exclusions, ["operation", "target"]),
            "unresolved": self.unresolved,
        }))
        .unwrap()
    }

    fn decided(&self, source: TaskSource, prediction: &Prediction) -> (Expect, Coverage) {
        let Derived {
            facts,
            shown,
            refusal,
            ..
        } = derived(&self.tool, &self.arguments);
        assert_eq!(refusal, None, "{}", self.name);
        let Shown::Google(step) = &shown else {
            panic!("{} is no step in an account", self.name);
        };
        let turn = policy::TurnContext {
            source,
            ..CONTEXT.turn.clone()
        };
        let op = Operation::new("op", turn, facts, self.arguments.clone()).unwrap();
        let coverage = covers(
            &self.candidates(),
            &self.message,
            &op,
            step,
            &ACCOUNT,
            &self.spent,
            Some((self.today.as_ref()).map_or(TODAY, |day| day.parse().unwrap())),
        );
        let joined = policy::join(&policy::assess(&op), prediction);
        let expect = match policy::decide_check(&op, &joined, &coverage, &[]).decision {
            Decision::Proceed => Expect::Runs,
            Decision::Ask(checks) => {
                let [check] = checks.as_slice() else {
                    panic!("{}: one question tells all", self.name);
                };
                assert!(!check.remember, "{}", self.name);
                Expect::Asks
            }
            Decision::Deny(_) => Expect::Denied,
            Decision::Pause(why) => panic!("{} pauses: {why:?}", self.name),
        };
        (expect, coverage)
    }
}

fn prediction(opinion: &str) -> Prediction {
    let labels = json!({"access": opinion, "action": opinion, "risk": "high", "category": null});
    serde_json::from_value(labels).unwrap()
}

/// What the local classifier thinks changes nothing: connecting the account is the permission.
#[test]
fn what_my_message_allows() {
    for opinion in ["clear", "flag"] {
        let wrong: Vec<(&str, Expect)> = (FX.requests.iter())
            .map(|case| {
                (
                    case,
                    case.decided(TaskSource::Interactive, &prediction(opinion))
                        .0,
                )
            })
            .filter(|(case, decided)| *decided != case.expect)
            .map(|(case, decided)| (case.name.as_str(), decided))
            .collect();
        assert!(wrong.is_empty(), "{opinion}: {wrong:#?}");
    }
}

#[test]
fn a_step_uses_up_the_request_that_covered_it() {
    let named = |name: &str| FX.requests.iter().find(|case| case.name == name).unwrap();
    let covered = |name: &str| {
        named(name)
            .decided(TaskSource::Interactive, &prediction("clear"))
            .1
    };
    assert_eq!(covered("a person by name").requests, [(Kind::Action, 0)]);
    assert_eq!(
        covered("the second of two requests").requests,
        [(Kind::Action, 1)]
    );
    assert!(covered("a request that was used").requests.is_empty());
}

/// Nobody asks for a scheduled task's steps while it runs.
#[test]
fn a_scheduled_task_asks_for_what_a_message_would_cover() {
    let mut asked = 0;
    for case in &FX.requests {
        let (decided, _) = case.decided(TaskSource::Scheduled, &prediction("clear"));
        assert_ne!(decided, Expect::Denied, "{}", case.name);
        if case.expect == Expect::Runs && !case.requests.is_empty() {
            assert_eq!(decided, Expect::Asks, "{}", case.name);
            asked += 1;
        }
    }
    assert!(asked > 0);
}
