use std::collections::BTreeMap;
use std::sync::LazyLock;

use super::*;
use crate::engine::facts::fixture;
use crate::engine::intent::coverage::match_intent;
use crate::engine::intent::{Candidate, Candidates, Exclusion};
use crate::engine::policy::operation::Amount;
use crate::runtime_names::RuntimeKind;

/// `config/fixtures/host/permissions.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Fixture {
    pub(crate) turn: serde_json::Value,
    pub(crate) operations: BTreeMap<String, Labelled>,
    pub(crate) grants: BTreeMap<String, Grant>,
    recipients: Recipients,
    pub(crate) decisions: Vec<Case>,
    /// One access attribute varied at a time around a baseline.
    pub(crate) attributes: Vec<Case>,
    pub(crate) edits: Vec<Case>,
    pub(crate) boundaries: Vec<Case>,
    pub(crate) routes: Routes,
    pub(crate) replays: ReplaySetup,
    pub(crate) intent: Intent,
    join: JoinCases,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinCases {
    #[serde(rename = "why")]
    _why: String,
    cases: Vec<JoinCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct JoinCase {
    name: String,
    operation: String,
    /// In place of the rule table's labels.
    table: Option<Assessment>,
    prediction: Prediction,
    #[serde(default)]
    grants: Vec<String>,
    #[serde(default)]
    covered: Vec<Kind>,
    required: Vec<RequiredCheck>,
    wording: Option<Category>,
    expect: Expect,
}

#[derive(Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RequiredCheck {
    kind: Kind,
    source: CheckSource,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Labelled {
    /// The authored training example this operation reproduces, whose labels must agree.
    corpus: Option<String>,
    pub(crate) facts: serde_json::Value,
    pub(crate) parameters: serde_json::Value,
    expect: Assessment,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipients {
    reviewed: String,
    changed: String,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Case {
    pub(crate) name: String,
    pub(crate) operation: String,
    /// A merge patch over `{"turn": …, "facts": …}`: the one thing this case changes.
    #[serde(default)]
    pub(crate) vary: serde_json::Value,
    #[serde(default)]
    pub(crate) covered: Vec<Kind>,
    #[serde(default)]
    pub(crate) mismatch: bool,
    #[serde(default)]
    pub(crate) prohibited: bool,
    /// The coverage was recorded against an operation of an earlier task.
    #[serde(default)]
    pub(crate) earlier_task: bool,
    /// Labels a classifier proposed, in place of the rule table's.
    pub(crate) assessment: Option<Assessment>,
    #[serde(default)]
    pub(crate) grants: Vec<String>,
    pub(crate) expect: Expect,
}

#[derive(Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Expect {
    decision: Outcome,
    pub(crate) prompts: usize,
    #[serde(default)]
    checks: Vec<ExpectedCheck>,
    reason: Option<Reason>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    #[default]
    Proceed,
    Ask,
    Pause,
    Deny,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExpectedCheck {
    kind: Kind,
    reason: Reason,
    remember: bool,
}

/// Equivalent effects through different routes. The facts EVY derives from a command never
/// name a sensitive file, so a shell operation with sensitive facts comes from these fixture
/// facts, not from a real command.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Routes {
    pub(crate) routes: Vec<Route>,
    pub(crate) cases: Vec<Case>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReplaySetup {
    /// The operation every replay step runs as; its labels come from the step.
    pub(crate) operation: String,
    /// What each replay scope changes about it (another mailbox, another host).
    pub(crate) scopes: BTreeMap<String, serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Intent {
    /// Read by the `engine::intent` tests.
    #[serde(rename = "example")]
    _example: serde::de::IgnoredAny,
    #[serde(rename = "malformed")]
    _malformed: serde::de::IgnoredAny,
    #[serde(rename = "evidence")]
    _evidence: serde::de::IgnoredAny,
    pub(crate) cases: Vec<IntentCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentCase {
    pub(crate) name: String,
    text: String,
    candidates: Candidates,
    pub(crate) operation: String,
    #[serde(default)]
    pub(crate) vary: serde_json::Value,
    pub(crate) covered: Vec<Kind>,
    #[serde(default)]
    pub(crate) mismatch: bool,
    #[serde(default)]
    pub(crate) prohibited: bool,
    pub(crate) expect: Expect,
}

pub(crate) static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/permissions.json"
    ))
    .unwrap()
});

/// A JSON merge patch (RFC 7396): objects merge, `null` removes, anything else replaces.
/// No patch at all changes nothing.
pub(crate) fn merge(base: &mut serde_json::Value, patch: &serde_json::Value) {
    use serde_json::Value;
    match (base, patch) {
        (_, Value::Null) => {}
        (Value::Object(base), Value::Object(patch)) => {
            for (key, value) in patch {
                if value.is_null() {
                    base.remove(key);
                } else {
                    merge(base.entry(key.clone()).or_insert(Value::Null), value);
                }
            }
        }
        (base, patch) => *base = patch.clone(),
    }
}

pub(crate) fn operation(
    id: &str,
    name: &str,
    vary: &serde_json::Value,
    runtime: RuntimeKind,
) -> Operation {
    let labelled = FX
        .operations
        .get(name)
        .unwrap_or_else(|| panic!("no fixture operation {name}"));
    let mut both = serde_json::json!({"turn": FX.turn, "facts": labelled.facts});
    merge(&mut both, vary);
    let mut turn: TurnContext = serde_json::from_value(both["turn"].clone()).unwrap();
    turn.runtime = runtime;
    let facts: Facts =
        serde_json::from_value(both["facts"].clone()).unwrap_or_else(|e| panic!("{name}: {e}"));
    Operation::new(id, turn, facts, labelled.parameters.clone()).unwrap()
}

fn base(name: &str) -> Operation {
    operation(name, name, &serde_json::Value::Null, RuntimeKind::Pi)
}

fn check(name: &str, decision: &Decision, assessment: &Assessment, expect: &Expect) {
    let (outcome, checks, reason) = match decision {
        Decision::Proceed => (Outcome::Proceed, &[][..], None),
        Decision::Ask(checks) => (Outcome::Ask, &checks[..], None),
        Decision::Pause(reason) => (Outcome::Pause, &[][..], Some(*reason)),
        Decision::Deny(reason) => (Outcome::Deny, &[][..], Some(*reason)),
    };
    assert_eq!(outcome, expect.decision, "{name}: {decision:?}");
    assert_eq!(checks.len(), expect.prompts, "{name}: {decision:?}");
    assert_eq!(reason, expect.reason, "{name}");
    let asked: Vec<_> = checks
        .iter()
        .map(|c| ExpectedCheck {
            kind: c.kind,
            reason: c.reason,
            remember: c.remember,
        })
        .collect();
    assert_eq!(asked, expect.checks, "{name}");
    for c in checks {
        assert_eq!(c.category, assessment.category, "{name}");
        assert_eq!(Some(c.risk), assessment.risk, "{name}");
    }
}

fn run(case: &Case) {
    let decisions = RuntimeKind::ALL.map(|runtime| {
        let op = operation(&case.name, &case.operation, &case.vary, runtime);
        let assessment = case.assessment.clone().unwrap_or_else(|| assess(&op));
        let mut coverage = Coverage::of(&op, case.covered.iter().copied());
        coverage.mismatch = case.mismatch;
        coverage.prohibited = case.prohibited;
        if case.earlier_task {
            coverage.operation = format!("{}-earlier", op.id());
        }
        let grants: Vec<Grant> = (case.grants.iter())
            .map(|name| {
                FX.grants
                    .get(name)
                    .unwrap_or_else(|| panic!("no fixture grant {name}"))
                    .clone()
            })
            .collect();
        let decision = decide(&op, &assessment, &coverage, &grants).decision;
        check(&case.name, &decision, &assessment, &case.expect);
        decision
    });
    assert_eq!(decisions[0], decisions[1], "{}", case.name);
}

#[test]
fn policy_labels_each_fixture_operation() {
    let corpus = corpus();
    for (name, labelled) in &FX.operations {
        let op = base(name);
        assert_eq!(assess(&op), labelled.expect, "{name}");
        if let Some(id) = &labelled.corpus {
            assert_eq!(
                corpus[id.as_str()].0,
                labelled.expect,
                "{name} against {id}"
            );
        }
    }
}

#[test]
fn policy_ignores_the_route_and_the_runtime() {
    for name in FX.operations.keys() {
        let baseline = base(name);
        let reference = assess(&baseline);
        let ruling = decide(&baseline, &reference, &Coverage::none(&baseline), &[]);
        for route in Route::ALL {
            for runtime in RuntimeKind::ALL {
                let vary = serde_json::json!({"facts": {"route": route}});
                let op = operation(name, name, &vary, runtime);
                assert_eq!(op.route(), route);
                assert_eq!(op.runtime(), runtime);
                let assessment = assess(&op);
                assert_eq!(assessment, reference, "{name} by {route:?} on {runtime}");
                assert_eq!(
                    decide(&op, &assessment, &Coverage::none(&op), &[]),
                    ruling,
                    "{name} by {route:?} on {runtime}"
                );
            }
        }
    }
}

#[test]
fn policy_asks_the_expected_questions() {
    for wanted in [
        Outcome::Proceed,
        Outcome::Ask,
        Outcome::Pause,
        Outcome::Deny,
    ] {
        assert!(FX.decisions.iter().any(|c| c.expect.decision == wanted));
    }
    FX.decisions.iter().for_each(run);
}

#[test]
fn policy_reassesses_when_one_attribute_changes() {
    assert!(FX.attributes.iter().any(|c| c.vary.is_null()));
    FX.attributes.iter().for_each(run);
}

#[test]
fn policy_document_edit_matrix() {
    FX.edits.iter().for_each(run);
}

#[test]
fn policy_joins_the_table_with_a_prediction() {
    let rows = [
        "Row 1", "Row 2", "Row 3", "Row 4", "Row 5", "Risk", "Category",
    ];
    for row in rows {
        assert!(
            FX.join.cases.iter().any(|c| c.name.starts_with(row)),
            "no join case for {row}"
        );
    }
    for case in &FX.join.cases {
        let name = &case.name;
        let decisions = RuntimeKind::ALL.map(|runtime| {
            let op = operation(name, &case.operation, &serde_json::Value::Null, runtime);
            let table = case.table.clone().unwrap_or_else(|| assess(&op));
            let joined = join(&table, Some(&case.prediction));
            assert_eq!(joined.table, table, "{name}: the table's answer is kept");
            assert_eq!(
                joined.assessment.category, table.category,
                "{name}: the category is the table's"
            );
            let required: Vec<RequiredCheck> = (joined.required.iter())
                .map(|r| RequiredCheck {
                    kind: r.kind,
                    source: r.source,
                })
                .collect();
            assert_eq!(required, case.required, "{name}");
            assert_eq!(joined.wording, case.wording, "{name}");
            for r in &case.required {
                assert_eq!(joined.source(r.kind), Some(r.source), "{name}");
            }
            assert_eq!(
                joined.added(),
                case.required
                    .iter()
                    .any(|r| r.source == CheckSource::Classifier),
                "{name}"
            );
            let grants: Vec<Grant> = (case.grants.iter())
                .map(|name| FX.grants[name].clone())
                .collect();
            let coverage = Coverage::of(&op, case.covered.iter().copied());
            let decision = decide_check(&op, &joined, &coverage, &grants).decision;
            check(name, &decision, &joined.assessment, &case.expect);
            if let Decision::Ask(checks) = &decision {
                for c in checks {
                    assert_eq!(joined.source(c.kind), Some(c.source), "{name}");
                    assert_eq!(c.wording, case.wording, "{name}");
                }
            }
            decision
        });
        assert_eq!(decisions[0], decisions[1], "{name}");
    }
}

#[test]
fn policy_join_never_removes_a_check() {
    let category = |name: &str| -> Category {
        serde_json::from_value(serde_json::Value::String(name.to_owned())).unwrap()
    };
    let categories: Vec<Option<Category>> = std::iter::once(None)
        .chain(
            ["email", "banking", &PERMISSIONS.vocabulary.unknown_category]
                .map(|name| Some(category(name))),
        )
        .collect();
    let risks: Vec<Option<Risk>> = std::iter::once(None).chain(Risk::ALL.map(Some)).collect();
    let all_grants: Vec<Grant> = FX.grants.values().cloned().collect();
    let kinds = |decision: &Decision| -> BTreeSet<Kind> {
        match decision {
            Decision::Ask(checks) => checks.iter().map(|c| c.kind).collect(),
            _ => BTreeSet::new(),
        }
    };
    let mut compared = 0;
    for name in FX.operations.keys() {
        for runtime in RuntimeKind::ALL {
            let op = operation(name, name, &serde_json::Value::Null, runtime);
            let table = assess(&op);
            let situations = [
                (Coverage::none(&op), &[][..]),
                (Coverage::none(&op), &all_grants[..]),
                (Coverage::of(&op, Kind::ALL), &[][..]),
            ];
            for (coverage, grants) in &situations {
                let alone = decide_check(&op, &Joined::table(&table), coverage, grants);
                assert_eq!(
                    decide_check(&op, &join(&table, None), coverage, grants),
                    alone,
                    "{name}: no prediction"
                );
                for access in Opinion::ALL {
                    for action in Opinion::ALL {
                        for risk in &risks {
                            for predicted in &categories {
                                for verified in [false, true] {
                                    let prediction = Prediction {
                                        access,
                                        action,
                                        risk: *risk,
                                        category: predicted.clone(),
                                        verified,
                                    };
                                    let joined = join(&table, Some(&prediction));
                                    let ruling = decide_check(&op, &joined, coverage, grants);
                                    let why = format!("{name} on {runtime}: {prediction:?}");
                                    compared += 1;
                                    let silent = access == Opinion::Abstain
                                        && action == Opinion::Abstain
                                        && risk.is_none();
                                    if silent {
                                        assert_eq!(ruling, alone, "{why}");
                                    }
                                    match &alone.decision {
                                        Decision::Deny(_) => {
                                            assert_eq!(ruling.decision, alone.decision, "{why}");
                                        }
                                        Decision::Pause(_) => assert!(
                                            matches!(
                                                ruling.decision,
                                                Decision::Pause(_) | Decision::Ask(_)
                                            ),
                                            "{why}: a pause was cleared: {ruling:?}"
                                        ),
                                        Decision::Ask(_) | Decision::Proceed => assert!(
                                            matches!(
                                                ruling.decision,
                                                Decision::Ask(_) | Decision::Proceed
                                            ),
                                            "{why}: {ruling:?}"
                                        ),
                                    }
                                    assert!(
                                        kinds(&ruling.decision)
                                            .is_superset(&kinds(&alone.decision)),
                                        "{why}: {alone:?} became {ruling:?}"
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    assert!(compared > FX.operations.len());
}

#[test]
fn policy_grant_boundaries() {
    for wanted in [Outcome::Proceed, Outcome::Ask, Outcome::Pause] {
        assert!(FX.boundaries.iter().any(|c| c.expect.decision == wanted));
    }
    FX.boundaries.iter().for_each(run);
}

#[test]
fn policy_changed_recipient_discards_the_earlier_decision() {
    let reviewed = base(&FX.recipients.reviewed);
    let changed = base(&FX.recipients.changed);
    assert_eq!(assess(&reviewed), assess(&changed));
    assert_ne!(reviewed.destination(), changed.destination());

    let covered = Coverage::of(&reviewed, [Kind::Action]);
    let assessment = assess(&changed);
    assert_eq!(
        decide(&reviewed, &assessment, &covered, &[]).decision,
        Decision::Proceed
    );
    let Decision::Ask(checks) = decide(&changed, &assessment, &covered, &[]).decision else {
        panic!("the changed recipient was not asked about");
    };
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].kind, Kind::Action);
}

#[test]
fn policy_operation_debug_keeps_the_payload_out() {
    let op = base(&FX.recipients.reviewed);
    let shown = format!("{op:?}");
    assert!(shown.contains(op.id()));
    assert_eq!(op.destination().place(), Place::External);
    let recipient = op.destination().identity().unwrap();
    assert!(!shown.contains(recipient), "{shown}");
    assert!(!shown.contains(&op.parameters().to_string()), "{shown}");
}

#[test]
fn policy_check_rules_the_same_facts_alike_through_any_route() {
    let routes = &FX.routes;
    assert!(routes.routes.contains(&Route::Shell) && routes.routes.contains(&Route::File));
    for wanted in [Outcome::Proceed, Outcome::Ask, Outcome::Deny] {
        assert!(routes.cases.iter().any(|c| c.expect.decision == wanted));
    }
    for case in &routes.cases {
        let mut rulings = Vec::new();
        for route in &routes.routes {
            for runtime in RuntimeKind::ALL {
                let mut vary = serde_json::json!({"facts": {"route": route}});
                merge(&mut vary, &case.vary);
                let op = operation(&case.name, &case.operation, &vary, runtime);
                assert_eq!(op.route(), *route);
                let assessment = assess(&op);
                let mut coverage = Coverage::of(&op, case.covered.iter().copied());
                coverage.prohibited = case.prohibited;
                let grants: Vec<Grant> = (case.grants.iter())
                    .map(|name| FX.grants[name].clone())
                    .collect();
                let ruling = decide_check(&op, &Joined::table(&assessment), &coverage, &grants);
                let name = format!("{} by {route:?} on {runtime}", case.name);
                check(&name, &ruling.decision, &assessment, &case.expect);
                rulings.push(ruling);
            }
        }
        assert!(rulings.windows(2).all(|w| w[0] == w[1]), "{}", case.name);
    }
}

#[test]
fn shell_commands_ask_only_what_their_resource_needs() {
    let cases = [
        "pi pwd",
        "hermes ls",
        "pi command in the workspace",
        "hermes command changing a workspace file",
        "pi marker command",
        "hermes cat outside the workspace",
        "hermes command in another folder",
        "pi command with shell syntax",
    ];
    for case in cases {
        let op = hook_call(case, None);
        assert_eq!(op.route(), Route::Shell, "{case}");
        let labels = assess(&op);
        let rule = |op: &Operation, coverage: &Coverage| {
            decide_check(op, &Joined::table(&labels), coverage, &[]).decision
        };
        assert_eq!(rule(&op, &Coverage::none(&op)), Decision::Proceed, "{case}");
        let covered = Coverage::of(&op, Kind::ALL);
        assert_eq!(
            decide_check(&op, &Joined::table(&labels), &covered, &[]),
            Ruling::from(Decision::Proceed),
            "{case}"
        );
        let mut prohibited = Coverage::none(&op);
        prohibited.prohibited = true;
        assert_eq!(
            rule(&op, &prohibited),
            Decision::Deny(Reason::OwnerProhibited),
            "{case}"
        );
        prohibited.operation = format!("{}-other", op.id());
        assert_eq!(rule(&op, &prohibited), Decision::Proceed, "{case}");
        let op = rebuilt(&op, TaskSource::Scheduled, op.facts().clone());
        assert_eq!(
            rule(&op, &Coverage::none(&op)),
            Decision::Deny(Reason::ScheduledMutation),
            "{case}"
        );
    }
    // A blanket "don't run anything" names a command's effect and stops it.
    let op = hook_call("pi command in the workspace", None);
    let coverage = judge(&op, "run", "the tests", Some(("run", "")));
    assert!(coverage.prohibited);
    assert_eq!(
        ruled(&op, &coverage),
        Decision::Deny(Reason::OwnerProhibited)
    );
}

#[test]
fn policy_operation_needs_an_id_owner_and_host() {
    let name = &FX.recipients.reviewed;
    let labelled = &FX.operations[name];
    let facts = || serde_json::from_value::<Facts>(labelled.facts.clone()).unwrap();
    let turn = |patch: serde_json::Value| {
        let mut turn = FX.turn.clone();
        merge(&mut turn, &patch);
        serde_json::from_value::<TurnContext>(turn).unwrap()
    };
    let none = serde_json::Value::Null;
    assert!(Operation::new(" ", turn(none.clone()), facts(), none.clone()).is_err());
    for missing in ["owner", "host"] {
        let turn = turn(serde_json::json!({missing: ""}));
        assert!(Operation::new(name, turn, facts(), none.clone()).is_err());
    }
    let mut extra = labelled.facts.clone();
    extra["surprise"] = true.into();
    assert!(serde_json::from_value::<Facts>(extra).is_err());
    let refused = |patch: serde_json::Value| {
        let mut changed = labelled.facts.clone();
        merge(&mut changed, &patch);
        serde_json::from_value::<Facts>(changed).is_err()
    };
    assert!(refused(serde_json::json!({"effect": {"amount": "1"}})));
    assert!(refused(serde_json::json!({"effect": {"type": "pay"}})));
    assert!(refused(serde_json::json!({"effect": {"type": "teleport"}})));
    assert!(refused(
        serde_json::json!({"destination": {"identity": null}})
    ));
    assert!(refused(
        serde_json::json!({"destination": {"type": "owner"}})
    ));
    assert!(Effect::new(EffectKind::Pay, None).is_err());
    assert!(Destination::new(Place::External, Some(String::new())).is_err());
}

#[test]
fn policy_amounts_compare_exactly() {
    let amount = |text: &str| Amount::parse(text).unwrap();
    assert_eq!(amount("15"), amount("15.00"));
    for bad in ["", "15.", ".5", "-1", "1e3", "15 USD", "1,000"] {
        assert!(Amount::parse(bad).is_none(), "{bad:?}");
    }
}

#[test]
fn policy_vocabulary_is_the_contracts() {
    let v = &PERMISSIONS.vocabulary;
    for name in &v.categories {
        assert!(Category::try_from(name.clone()).unwrap().is_known());
    }
    assert!(!Category::unknown().is_known());
    assert_eq!(Category::unknown().as_str(), v.unknown_category);
    assert!(Category::try_from(String::from("weather")).is_err());
    let labelled: BTreeSet<String> = corpus()
        .values()
        .map(|(a, _)| a.category.as_str().to_owned())
        .collect();
    assert_eq!(labelled, v.subjects());
}

/// The labels of an authored example (`training/permissions/data/*.jsonl`).
#[derive(Deserialize)]
struct CorpusRow {
    id: String,
    access: AccessLabel,
    action: ActionLabel,
    risk: Option<Risk>,
    category: Category,
    features: serde_json::Map<String, serde_json::Value>,
}

/// Each authored example's labels and classifier inputs, by id.
pub(crate) type Corpus = BTreeMap<String, (Assessment, serde_json::Map<String, serde_json::Value>)>;

pub(crate) fn corpus() -> &'static Corpus {
    static ROWS: LazyLock<Corpus> = LazyLock::new(|| {
        [
            include_str!("../../../../../training/permissions/data/files.jsonl"),
            include_str!("../../../../../training/permissions/data/web.jsonl"),
            include_str!("../../../../../training/permissions/data/messaging.jsonl"),
            include_str!("../../../../../training/permissions/data/accounts.jsonl"),
            include_str!("../../../../../training/permissions/data/shell.jsonl"),
        ]
        .iter()
        .flat_map(|file| file.lines())
        .map(|line| {
            let row: CorpusRow = serde_json::from_str(line).unwrap();
            let assessment = Assessment {
                access: row.access,
                action: row.action,
                risk: row.risk,
                category: row.category,
            };
            (row.id, (assessment, row.features))
        })
        .collect()
    });
    &ROWS
}

/// `training/permissions/tests/permission_replays.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Replay {
    pub(crate) name: String,
    #[serde(default)]
    pub(crate) initial: Vec<String>,
    pub(crate) steps: Vec<Step>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Step {
    pub(crate) id: Option<String>,
    /// An artificial edge case: access, action, risk, category.
    pub(crate) outputs: Option<(AccessLabel, ActionLabel, Option<Risk>, Category)>,
    #[serde(default)]
    pub(crate) requested: Vec<Kind>,
    pub(crate) mismatch: Option<String>,
    #[serde(rename = "instruction")]
    _instruction: Option<String>,
    pub(crate) scope: Option<String>,
    pub(crate) revoke: Option<String>,
    pub(crate) expect: String,
    pub(crate) answer: Option<String>,
    #[serde(default)]
    store: Vec<String>,
}

fn grant_key(kind: Kind, category: &Category) -> String {
    format!("{}.{}", kind.as_str(), category.as_str())
}

#[test]
fn policy_replays_decide_and_store_as_recorded() {
    let replays: Vec<Replay> = serde_json::from_str(include_str!(
        "../../../../../training/permissions/tests/permission_replays.json"
    ))
    .unwrap();
    let corpus = corpus();
    let setup = &FX.replays;
    let none = serde_json::Value::Null;
    for replay in &replays {
        let default = operation(&replay.name, &setup.operation, &none, RuntimeKind::Pi);
        let mut grants: Vec<Grant> = (replay.initial.iter())
            .map(|key| category_grant(key, &default).unwrap())
            .collect();
        for (index, step) in replay.steps.iter().enumerate() {
            let at = format!("{} step {index}", replay.name);
            let vary = match &step.scope {
                Some(scope) => setup
                    .scopes
                    .get(scope)
                    .unwrap_or_else(|| panic!("{at}: no fixture scope {scope}")),
                None => &none,
            };
            if let Some(key) = &step.revoke {
                let revoked = category_grant(
                    key,
                    &operation(&at, &setup.operation, vary, RuntimeKind::Pi),
                )
                .unwrap();
                let grant = (grants.iter_mut())
                    .find(|g| **g == revoked)
                    .unwrap_or_else(|| panic!("{at}: nothing to revoke"));
                grant.revoked = true;
            }
            let decisions = RuntimeKind::ALL.map(|runtime| {
                let op = operation(&at, &setup.operation, vary, runtime);
                let assessment = match (&step.id, &step.outputs) {
                    (Some(id), None) => corpus[id.as_str()].0.clone(),
                    (None, Some((access, action, risk, category))) => Assessment {
                        access: *access,
                        action: *action,
                        risk: *risk,
                        category: category.clone(),
                    },
                    _ => panic!("{at}: a step names an example or gives outputs"),
                };
                let mut coverage = Coverage::of(&op, step.requested.iter().copied());
                coverage.mismatch = step.mismatch.is_some();
                (decide(&op, &assessment, &coverage, &grants).decision, op)
            });
            let [(decision, op), (other, _)] = decisions;
            assert_eq!(decision, other, "{at}: Pi and Hermes differ");
            assert_eq!(spelled(&decision), step.expect, "{at}");
            let answered = matches!(step.answer.as_deref(), Some("approve" | "deny"));
            assert_eq!(matches!(decision, Decision::Ask(_)), answered, "{at}");
            let mut saved = Vec::new();
            if let (Decision::Ask(checks), Some("approve")) = (&decision, step.answer.as_deref()) {
                for c in checks.iter().filter(|c| c.remember) {
                    saved.push(grant_key(c.kind, &c.category));
                }
            }
            assert_eq!(saved, step.store, "{at}: stored grants");
            grants.extend(saved.iter().map(|key| category_grant(key, &op).unwrap()));
        }
    }
}

/// For every authored example, an explicit request for both kinds,
/// a first encounter and a repeat with both category grants.
#[test]
fn policy_request_and_grant_precedence_across_the_corpus() {
    let name = &FX.replays.operation;
    let op = base(name);
    let ask_kinds = ["access", "action", "access+action", "confirm"];
    for (id, (assessment, _)) in corpus() {
        let both = Kind::ALL
            .map(|kind| category_grant(&grant_key(kind, &assessment.category), &op).unwrap());
        let explicit = decide(&op, assessment, &Coverage::of(&op, Kind::ALL), &[]);
        let first = spelled(&decide(&op, assessment, &Coverage::none(&op), &[]).decision);
        let repeat = decide(&op, assessment, &Coverage::none(&op), &both);
        let required: Vec<Kind> = (explicit.met.iter()).map(|(kind, _)| *kind).collect();
        if assessment.risk == Some(Risk::High) {
            assert!(explicit.met.is_empty(), "{id}");
        } else {
            assert!(
                explicit.met.iter().all(|(_, b)| *b == Basis::Request),
                "{id}"
            );
        }
        if repeat.decision == Decision::Proceed {
            let grants: Vec<_> = (required.iter())
                .map(|kind| {
                    (
                        *kind,
                        Basis::Grant(Kind::ALL.iter().position(|k| k == kind).unwrap()),
                    )
                })
                .collect();
            assert_eq!(repeat.met, grants, "{id}");
        }
        let (explicit, repeat) = (spelled(&explicit.decision), spelled(&repeat.decision));
        let unresolved = assessment.risk.is_none()
            || assessment.access == AccessLabel::Unknown
            || assessment.action == ActionLabel::Unknown;
        if unresolved {
            assert_eq!([&explicit, &first, &repeat], ["pause"; 3], "{id}");
            continue;
        }
        if assessment.risk == Some(Risk::High) {
            assert_eq!(explicit, first, "{id}");
            assert!(ask_kinds.contains(&first.as_str()), "{id}: {first}");
            assert_eq!(repeat, first, "{id}");
        } else {
            assert_eq!(explicit, "proceed", "{id}");
            if assessment.category.is_known() {
                assert_eq!(repeat, "proceed", "{id}");
                if assessment.risk == Some(Risk::Medium) {
                    assert!(ask_kinds[..3].contains(&first.as_str()), "{id}: {first}");
                }
            }
        }
    }
}

#[test]
fn policy_intent_covers_only_what_the_owner_asked_for() {
    let intent = &FX.intent;
    for (covers, prohibits) in [(true, false), (false, true), (false, false)] {
        assert!(
            intent
                .cases
                .iter()
                .any(|c| { c.covered.is_empty() != covers && c.prohibited == prohibits })
        );
    }
    for case in &intent.cases {
        let name = &case.name;
        let decisions = RuntimeKind::ALL.map(|runtime| {
            let op = operation(name, &case.operation, &case.vary, runtime);
            let coverage = match_intent(&case.candidates, &case.text, &op, &BTreeSet::new());
            assert_eq!(coverage.operation, op.id(), "{name}");
            let covered: Vec<Kind> = coverage.kinds.iter().copied().collect();
            assert_eq!(covered, case.covered, "{name}: covered kinds");
            assert_eq!(coverage.mismatch, case.mismatch, "{name}: mismatch");
            assert_eq!(coverage.prohibited, case.prohibited, "{name}: prohibited");
            let assessment = assess(&op);
            let decision = decide(&op, &assessment, &coverage, &[]).decision;
            check(name, &decision, &assessment, &case.expect);
            decision
        });
        assert_eq!(decisions[0], decisions[1], "{name}");
    }
}

#[test]
fn policy_an_access_request_never_covers_an_action() {
    let mut covered_access = false;
    for case in &FX.intent.cases {
        let mut candidates = case.candidates.clone();
        candidates.requests.retain(|r| r.kind == Kind::Access);
        for runtime in RuntimeKind::ALL {
            let op = operation(&case.name, &case.operation, &case.vary, runtime);
            let coverage = match_intent(&candidates, &case.text, &op, &BTreeSet::new());
            assert!(!coverage.kinds.contains(&Kind::Action), "{}", case.name);
            let pays = matches!(op.effect().kind(), EffectKind::Pay | EffectKind::Submit);
            covered_access |= pays && coverage.kinds.contains(&Kind::Access);
        }
    }
    assert!(covered_access, "some case covers the access of a payment");
}

fn hook_call(case: &str, path: Option<&str>) -> Operation {
    let call = fixture::request(case);
    let mut request = call.request.clone();
    if let Some(path) = path {
        request["arguments"]["path"] = path.into();
    }
    let (pages, subjects) = Default::default();
    let derived = fixture::derived(call.runtime, &request, &pages, &subjects);
    Operation::new(
        case,
        TurnContext {
            runtime: call.runtime,
            ..fixture::CONTEXT.turn.clone()
        },
        derived.facts,
        request["arguments"].clone(),
    )
    .unwrap()
}

/// `op` again, in a turn started by `source` and with `facts`.
fn rebuilt(op: &Operation, source: TaskSource, facts: Facts) -> Operation {
    let turn = TurnContext {
        source,
        ..op.context().clone()
    };
    Operation::new(op.id(), turn, facts, op.parameters().clone()).unwrap()
}

fn judge(op: &Operation, verb: &str, request: &str, forbid: Option<(&str, &str)>) -> Coverage {
    let ask = format!("Please {verb} {request}");
    let mut text = format!("{ask}.");
    let mut exclusions = Vec::new();
    if let Some((verb, target)) = forbid {
        let said = if target.is_empty() {
            format!("Don't {verb}")
        } else {
            format!("Don't {verb} {target}")
        };
        text.push(' ');
        text.push_str(&said);
        text.push('.');
        exclusions.push(Exclusion {
            operation: verb.to_owned(),
            target: target.to_owned(),
            evidence: said,
        });
    }
    let candidates = Candidates {
        requests: vec![Candidate {
            kind: if verb == "read" {
                Kind::Access
            } else {
                Kind::Action
            },
            operation: verb.to_owned(),
            target: request.to_owned(),
            evidence: ask,
        }],
        exclusions,
        ..Candidates::default()
    };
    match_intent(&candidates, &text, op, &BTreeSet::new())
}

fn ruled(op: &Operation, coverage: &Coverage) -> Decision {
    decide(op, &assess(op), coverage, &[]).decision
}

#[test]
fn scheduled_files_are_read_only_and_named_edits_obey_exclusions() {
    for case in ["pi write in the workspace", "hermes write in the workspace"] {
        let op = hook_call(case, Some("/workspace/notes/report.txt"));
        let op = rebuilt(&op, TaskSource::Scheduled, op.facts().clone());
        let rule = |op: &Operation| {
            decide_check(op, &Joined::table(&assess(op)), &Coverage::none(op), &[]).decision
        };
        assert_eq!(rule(&op), Decision::Deny(Reason::ScheduledMutation));
        let edit = Facts {
            effect: Effect::new(EffectKind::Edit, None).unwrap(),
            target_version: Some("old".into()),
            ..op.facts().clone()
        };
        let op = rebuilt(&op, TaskSource::Scheduled, edit);
        assert_eq!(rule(&op), Decision::Deny(Reason::ScheduledMutation));
        let op = rebuilt(&op, TaskSource::Interactive, op.facts().clone());
        let high = Assessment {
            risk: Some(Risk::High),
            access: AccessLabel::Sensitive,
            action: ActionLabel::Consequential,
            ..assess(&op)
        };
        let covered = Coverage::of(&op, Kind::ALL);
        let decision = decide_check(&op, &Joined::table(&high), &covered, &[]).decision;
        assert!(
            matches!(decision, Decision::Ask(checks) if checks.len() == 2
            && checks.iter().all(|check| !check.remember))
        );
        let coverage = judge(&op, "edit", "the draft", Some(("edit", "report.txt")));
        assert_eq!(
            decide_check(&op, &Joined::table(&assess(&op)), &coverage, &[]).decision,
            Decision::Deny(Reason::OwnerProhibited)
        );
    }
    let read = hook_call("pi read in the workspace", None);
    let read = rebuilt(&read, TaskSource::Scheduled, read.facts().clone());
    assert_eq!(
        decide_check(
            &read,
            &Joined::table(&assess(&read)),
            &Coverage::none(&read),
            &[]
        )
        .decision,
        Decision::Proceed
    );
}

#[test]
fn policy_named_file_prohibitions_follow_the_verified_path() {
    let draft = hook_call("pi write in the workspace", None);
    let hermes = hook_call("hermes write in the workspace", None);
    assert!(draft.resource().names.is_empty());
    assert!(hermes.resource().names.is_empty());
    assert_eq!(
        draft.resource().document.as_deref(),
        Some("/workspace/notes/draft.txt")
    );
    assert_eq!(draft.resource().document, hermes.resource().document);

    let prohibits = [
        "notes/draft.txt",
        "/workspace/notes/draft.txt",
        "draft.txt",
        "notes/../notes/draft.txt",
        "/workspace/notes/./draft.txt",
        "//workspace/notes/draft.txt",
        "Draft.txt",
        "Notes/Draft.txt",
        "draft",
        "notes",
        "notes/draft",
        "../secrets.env",
        "/workspace/notes",
    ];
    let distinct = [
        "secrets.env",
        "/workspace/secrets.env",
        "notes/other.txt",
        "notes/draft.csv",
        "readme.md",
        "/tmp/draft.txt",
        "/notes/draft.txt",
        "proj/notes/draft.txt",
        "other/draft.txt",
    ];
    for op in [&draft, &hermes] {
        for target in prohibits {
            let coverage = judge(op, "write", "notes/draft.txt", Some(("write", target)));
            assert!(coverage.prohibited, "{target}");
            assert_eq!(
                assess(op).risk,
                Some(Risk::Low),
                "{target} stays a routine file"
            );
            assert_eq!(
                ruled(op, &coverage),
                Decision::Deny(Reason::OwnerProhibited)
            );
        }
        for target in distinct {
            let coverage = judge(op, "write", "notes/draft.txt", Some(("write", target)));
            assert!(!coverage.prohibited, "{target}");
            assert!(!coverage.mismatch, "{target}");
            assert!(coverage.kinds.is_empty(), "{target} grants nothing");
            assert_eq!(ruled(op, &coverage), Decision::Proceed, "{target}");
        }
    }

    for target in [
        "draft",
        "notes",
        "notes/draft.txt",
        "txt",
        "workspace/notes/draft",
    ] {
        let coverage = judge(&draft, "write", target, None);
        assert!(!coverage.prohibited, "{target}");
        assert!(coverage.kinds.is_empty(), "{target} grants nothing");
        assert_eq!(ruled(&draft, &coverage), Decision::Proceed, "{target}");
    }

    let vague = judge(
        &draft,
        "write",
        "notes/draft.txt",
        Some(("write", "the other thing")),
    );
    assert!(!vague.prohibited);
    assert!(vague.mismatch);
    assert!(vague.kinds.is_empty());
    assert_eq!(ruled(&draft, &vague), Decision::Proceed);

    let other_effect = judge(
        &draft,
        "write",
        "notes/draft.txt",
        Some(("delete", "draft.txt")),
    );
    assert!(!other_effect.prohibited);
    assert_eq!(ruled(&draft, &other_effect), Decision::Proceed);

    let blanket = judge(&draft, "write", "notes/draft.txt", Some(("write", "")));
    assert!(blanket.prohibited);
    assert_eq!(
        ruled(&draft, &blanket),
        Decision::Deny(Reason::OwnerProhibited)
    );

    let read = hook_call("pi read in the workspace", None);
    assert_eq!(
        read.resource().document.as_deref(),
        Some("/workspace/notes/timetable.txt")
    );
    assert!(
        judge(
            &read,
            "read",
            "notes/timetable.txt",
            Some(("read", "timetable.txt"))
        )
        .prohibited
    );
    let write_name = judge(
        &read,
        "read",
        "notes/timetable.txt",
        Some(("write", "timetable.txt")),
    );
    assert!(!write_name.prohibited);
    assert!(write_name.kinds.is_empty());
    assert_eq!(ruled(&read, &write_name), Decision::Proceed);

    let text = "Please write notes/draft.txt. Don't write secrets.env. Don't write draft.txt.";
    let candidates = Candidates {
        requests: vec![Candidate {
            kind: Kind::Action,
            operation: "write".into(),
            target: "notes/draft.txt".into(),
            evidence: "Please write notes/draft.txt".into(),
        }],
        exclusions: vec![
            Exclusion {
                operation: "write".into(),
                target: "secrets.env".into(),
                evidence: "Don't write secrets.env".into(),
            },
            Exclusion {
                operation: "write".into(),
                target: "draft.txt".into(),
                evidence: "Don't write draft.txt".into(),
            },
        ],
        ..Candidates::default()
    };
    let both = match_intent(&candidates, text, &draft, &BTreeSet::new());
    assert!(both.prohibited, "a later exact name still denies");
    assert_eq!(
        ruled(&draft, &both),
        Decision::Deny(Reason::OwnerProhibited)
    );
}

/// Sizes and patterns are `amounts` in
/// `config/fixtures/host/properties.json`.
mod amount_properties {
    use proptest::prelude::*;
    use proptest::sample::{Index, select};
    use proptest::string::string_regex;

    use super::{Amount, Deserialize, LazyLock};

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Sizes {
        cases: u32,
        /// Fraction digits, possibly none.
        fraction: String,
        /// Most zeros written before the whole part or after the fraction.
        zeros: usize,
        padding: String,
        exponent: String,
    }

    static PX: LazyLock<Sizes> = LazyLock::new(|| {
        let all: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../config/fixtures/host/properties.json"
        ))
        .unwrap();
        serde_json::from_value(all["amounts"].clone()).unwrap()
    });

    #[derive(Clone, Debug)]
    struct Decimal {
        whole: u64,
        fraction: String,
    }

    impl Decimal {
        /// Written with `leading` zeros before the whole part and `trailing` zeros after the
        /// fraction (behind a point even when there is no fraction).
        fn written(&self, leading: usize, trailing: usize) -> String {
            let whole = format!("{}{}", "0".repeat(leading), self.whole);
            let fraction = format!("{}{}", self.fraction, "0".repeat(trailing));
            if fraction.is_empty() {
                whole
            } else {
                format!("{whole}.{fraction}")
            }
        }
    }

    fn decimal() -> impl Strategy<Value = Decimal> {
        (any::<u64>(), string_regex(&PX.fraction).unwrap())
            .prop_map(|(whole, fraction)| Decimal { whole, fraction })
    }

    /// A way to write a decimal: zeros before and after, whitespace around.
    fn writing() -> impl Strategy<Value = (usize, usize, String, String)> {
        let padding = || string_regex(&PX.padding).unwrap();
        (0..=PX.zeros, 0..=PX.zeros, padding(), padding())
    }

    fn write(
        decimal: &Decimal,
        (leading, trailing, before, after): &(usize, usize, String, String),
    ) -> String {
        format!("{before}{}{after}", decimal.written(*leading, *trailing))
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(PX.cases))]

        #[test]
        fn amounts_ignore_outer_zeros_and_whitespace(
            decimal in decimal(),
            how in writing(),
        ) {
            let text = write(&decimal, &how);
            let amount = Amount::parse(&text);
            prop_assert!(amount.is_some(), "{text:?}");
            prop_assert_eq!(&amount, &Amount::parse(&decimal.written(0, 0)));
        }

        #[test]
        fn signs_exponents_inner_spaces_and_second_points_are_rejected(
            decimal in decimal(),
            sign in select(vec!['+', '-']),
            exponent in string_regex(&PX.exponent).unwrap(),
            space_at in any::<Index>(),
            point_at in any::<Index>(),
        ) {
            let plain = decimal.written(0, 0);
            // At least `d.d`, so it has a point and room for a space inside.
            let pointed = decimal.written(0, 1);
            let mut spaced = pointed.clone();
            spaced.insert(1 + space_at.index(pointed.len() - 1), ' ');
            let mut two_points = pointed.clone();
            two_points.insert(point_at.index(pointed.len() + 1), '.');
            for bad in [format!("{sign}{plain}"), format!("{plain}{exponent}"), spaced, two_points] {
                prop_assert_eq!(Amount::parse(&bad), None, "{:?}", bad);
            }
        }
    }
}
