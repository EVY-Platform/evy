//! The host replay of the always-on permission plan's step 6: every operation of
//! `config/fixtures/host/permissions.json` and every operation the live suites captured in
//! `config/fixtures/host/permission-capture.json`, decided by the decision table alone and by its
//! join with the bundle under test, scored by the real worker on the pinned native library.
//!
//! The counts, per route and runtime, must equal the ones recorded for this bundle's manifest
//! digest in `config/fixtures/host/host-replay.json`. A bundle with no recorded counts fails and
//! prints its own, to be reviewed and recorded. Nothing here decides whether a part stays: the
//! report next to the validation report does that with the owner.
//!
//! The capture keeps only the projected inputs and the outcomes the table gave, not the facts
//! behind them, so the table's labels for those operations are unknown. Their prediction is
//! scored and classified by whether it could change any table answer: a flag, or a resolved
//! rating above low. A prediction that cannot leaves every table answer exactly as it was.
//!
//! Run with `cargo test -p evy-host --lib classifier::replay -- --nocapture` after
//! `scripts/fetch-classifier.sh`. `EVY_TEST_PERMISSION_BUNDLE` replays a candidate bundle.
//! The measurement of time and memory is ignored by default, and wants a process of its own:
//! `cargo test -p evy-host --lib classifier::replay::classifier_cost -- --ignored --nocapture`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::bundle::{self, CONTRACT};
use super::tests::{real_bundle, repo};
use super::*;
use crate::engine::policy::{
    AccessLabel, ActionLabel, CheckSource, Coverage, Decision as Ruled, Facts, Grant, Joined, Kind,
    Operation, Route, TurnContext, assess, decide_gate, join,
};
use crate::runtime::RuntimeKind;

/// `config/fixtures/host/permissions.json`, as far as the replay reads it.
#[derive(Deserialize)]
struct Permissions {
    turn: Value,
    operations: BTreeMap<String, Labelled>,
    grants: BTreeMap<String, Grant>,
    decisions: Vec<Case>,
    attributes: Vec<Case>,
    edits: Vec<Case>,
    boundaries: Vec<Case>,
    routes: Routes,
    intent: IntentCases,
    replays: ReplaySetup,
}

/// The operation every step of `training/permissions/tests/permission_replays.json` runs as,
/// and what each scope changes about it.
#[derive(Deserialize)]
struct ReplaySetup {
    operation: String,
    scopes: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
struct Labelled {
    facts: Value,
    parameters: Value,
}

/// One case: an operation, the one thing it changes, and the owner's request and grants.
#[derive(Deserialize)]
struct Case {
    name: String,
    operation: String,
    #[serde(default)]
    vary: Value,
    #[serde(default)]
    covered: Vec<Kind>,
    #[serde(default)]
    mismatch: bool,
    #[serde(default)]
    prohibited: bool,
    #[serde(default)]
    earlier_task: bool,
    #[serde(default)]
    grants: Vec<String>,
    /// The questions the case expects of the table, where it says.
    expect: Option<Expected>,
}

#[derive(Clone, Copy, Deserialize)]
struct Expected {
    prompts: usize,
}

#[derive(Deserialize)]
struct Routes {
    routes: Vec<Route>,
    cases: Vec<Case>,
}

#[derive(Deserialize)]
struct IntentCases {
    cases: Vec<Case>,
}

/// `config/fixtures/host/permission-capture.json`.
#[derive(Deserialize)]
struct Capture {
    features: Vec<String>,
    operations: Vec<Captured>,
}

#[derive(Deserialize)]
struct Captured {
    test: String,
    runtime: RuntimeKind,
    decided: Vec<String>,
    features: Vec<String>,
}

/// `config/fixtures/host/host-replay.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recorded {
    #[serde(rename = "about")]
    _about: Vec<String>,
    /// How the capture's recorded outcomes read as the table's decision: each outcome's first
    /// word, before any `:reason`.
    capture_outcomes: BTreeMap<String, Outcome>,
    /// How many times the cost measurement scores every vector.
    cost_rounds: usize,
    /// By manifest digest.
    bundles: BTreeMap<String, Replayed>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Proceed,
    Ask,
    Pause,
    Deny,
}

impl Outcome {
    fn of(decision: &Ruled) -> Outcome {
        match decision {
            Ruled::Proceed => Outcome::Proceed,
            Ruled::Ask(_) => Outcome::Ask,
            Ruled::Pause(_) => Outcome::Pause,
            Ruled::Deny(_) => Outcome::Deny,
        }
    }
}

/// What both replays found, keyed `<route>/<runtime>`.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Replayed {
    permissions: BTreeMap<String, Joint>,
    capture: BTreeMap<String, Scored>,
    /// `permission_replays.json`, by which parts ran.
    replays: BTreeMap<String, Sequences>,
}

/// How often each head did something, over operations.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Heads {
    access: usize,
    action: usize,
    risk: usize,
    category: usize,
}

impl Heads {
    fn count(&mut self, head: Head) {
        match head {
            Head::Access => self.access += 1,
            Head::Action => self.action += 1,
            Head::Risk => self.risk += 1,
            Head::Category => self.category += 1,
        }
    }
}

/// The scores of a set of operations.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scored {
    operations: usize,
    /// The table's decision: computed, or as the capture recorded it.
    table: BTreeMap<Outcome, usize>,
    /// Operations where the head abstained, for any reason.
    abstained: Heads,
    /// Where the head flagged: sensitive access, a consequential action, high risk.
    flagged: Heads,
    /// The risk head's resolved rating, where it resolved one.
    risk: BTreeMap<String, usize>,
    /// Operations whose prediction could change some table answer: a flag on access or action,
    /// or a resolved rating above low.
    could_change: usize,
    /// No answer within the classifier's timeout.
    timeouts: usize,
    /// Any other failure to score.
    failures: usize,
}

/// The table alone against its join with the classifier, for operations whose facts are known.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Joint {
    #[serde(flatten)]
    scored: Scored,
    joined: BTreeMap<Outcome, usize>,
    /// Checks the joined answer requires that the table's does not (by kind).
    added_checks: usize,
    /// Questions the owner would see that the table alone would not ask.
    added_prompts: usize,
    /// Operations where the join asks at least one question the table would not.
    operations_with_added_prompts: usize,
    /// A table pause the join turned into a question.
    pauses_to_questions: usize,
    /// Any other change of decision (it never removes a check: that is a defect).
    other_changes: usize,
    /// Questions the join added to a case whose fixture expects no question at all.
    added_where_none_expected: usize,
}

static PERMISSIONS: LazyLock<Permissions> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/permissions.json"
    ))
    .unwrap()
});

static CAPTURE: LazyLock<Capture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/permission-capture.json"
    ))
    .unwrap()
});

static RECORDED: LazyLock<Recorded> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/host-replay.json"
    ))
    .unwrap()
});

/// A JSON merge patch (RFC 7396), as the policy tests apply `vary`.
fn merge(base: &mut Value, patch: &Value) {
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

fn operation(case: &Case, extra: &Value, runtime: RuntimeKind) -> Operation {
    let labelled = &PERMISSIONS.operations[&case.operation];
    let mut both = serde_json::json!({"turn": PERMISSIONS.turn, "facts": labelled.facts});
    merge(&mut both, &case.vary);
    merge(&mut both, extra);
    let mut turn: TurnContext = serde_json::from_value(both["turn"].clone()).unwrap();
    turn.runtime = runtime;
    let facts: Facts = serde_json::from_value(both["facts"].clone())
        .unwrap_or_else(|e| panic!("{}: {e}", case.name));
    Operation::new(&case.name, turn, facts, labelled.parameters.clone()).unwrap()
}

/// Every operation of `permissions.json` with what surrounds it: each named operation alone,
/// then every case of the decisions, attributes, edit matrix, grant boundaries, routes (once
/// per route) and intent sections.
fn permission_cases() -> Vec<(Case, Value)> {
    let fx = &*PERMISSIONS;
    let bare = fx.operations.keys().map(|name| Case {
        name: name.clone(),
        operation: name.clone(),
        vary: Value::Null,
        covered: Vec::new(),
        mismatch: false,
        prohibited: false,
        earlier_task: false,
        grants: Vec::new(),
        expect: None,
    });
    let copy = |c: &Case| Case {
        name: c.name.clone(),
        operation: c.operation.clone(),
        vary: c.vary.clone(),
        covered: c.covered.clone(),
        mismatch: c.mismatch,
        prohibited: c.prohibited,
        earlier_task: c.earlier_task,
        grants: c.grants.clone(),
        expect: c.expect,
    };
    let mut cases: Vec<(Case, Value)> = bare.map(|c| (c, Value::Null)).collect();
    for section in [
        &fx.decisions,
        &fx.attributes,
        &fx.edits,
        &fx.boundaries,
        &fx.intent.cases,
    ] {
        cases.extend(section.iter().map(|c| (copy(c), Value::Null)));
    }
    for route in &fx.routes.routes {
        let extra = serde_json::json!({"facts": {"route": route}});
        cases.extend(fx.routes.cases.iter().map(|c| (copy(c), extra.clone())));
    }
    cases
}

fn key(route: &str, runtime: RuntimeKind) -> String {
    format!("{route}/{}", runtime.as_str())
}

/// The real worker on the bundle under test and the pinned library, with the host's settings.
fn load() -> Classifier {
    let library = std::env::var_os("EVY_TEST_CATBOOST_LIBRARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            fetched_library_dir(&repo()).join(&CONTRACT.this_library().unwrap().file)
        });
    assert!(
        library.is_file(),
        "no CatBoost library at {}: run {}",
        library.display(),
        CONTRACT.fetch.script
    );
    let settings = crate::config::Settings::defaults().classifier().clone();
    Classifier::load(&settings, &real_bundle(), &library).unwrap_or_else(|e| panic!("{e}"))
}

fn manifest_digest() -> String {
    let manifest = std::fs::read(real_bundle().join(&CONTRACT.manifest)).unwrap();
    bundle::sha256(&manifest)
}

/// Score one vector and count what its heads did. Returns the prediction, if there is one.
async fn score(
    classifier: &Classifier,
    vector: Vec<String>,
    counts: &mut Scored,
) -> Option<policy::Prediction> {
    counts.operations += 1;
    let verified = verified(&vector);
    let predictions = match classifier.predict_vector(vector).await {
        Ok(predictions) => predictions,
        Err(PredictError::Timeout) => {
            counts.timeouts += 1;
            return None;
        }
        Err(_) => {
            counts.failures += 1;
            return None;
        }
    };
    for head in Head::ALL {
        match predictions.head(head).decision {
            Decision::Abstain(_) => counts.abstained.count(head),
            Decision::Flag => counts.flagged.count(head),
            Decision::Clear => {}
        }
    }
    let prediction = predictions.prediction(verified);
    if let Some(risk) = prediction.risk {
        *counts.risk.entry(wire_name(&risk)).or_default() += 1;
    }
    let raises = prediction.risk.is_some_and(|risk| risk > Risk::Low);
    if prediction.access == Opinion::Flag || prediction.action == Opinion::Flag || raises {
        counts.could_change += 1;
    }
    Some(prediction)
}

fn wire_name<T: Serialize>(value: &T) -> String {
    crate::contracts::wire_name(value)
}

fn asked(decision: &Ruled) -> Vec<Kind> {
    match decision {
        Ruled::Ask(checks) => checks.iter().map(|c| c.kind).collect(),
        _ => Vec::new(),
    }
}

async fn replay_permissions(classifier: &Classifier) -> BTreeMap<String, Joint> {
    let mut out: BTreeMap<String, Joint> = BTreeMap::new();
    for (case, extra) in permission_cases() {
        for runtime in RuntimeKind::ALL {
            let op = operation(&case, &extra, runtime);
            let counts = out
                .entry(key(&wire_name(&op.route()), runtime))
                .or_default();
            let table = assess(&op);
            let mut coverage = Coverage::of(&op, case.covered.iter().copied());
            coverage.mismatch = case.mismatch;
            coverage.prohibited = case.prohibited;
            if case.earlier_task {
                coverage.operation = format!("{}-earlier", op.id());
            }
            let grants: Vec<Grant> = (case.grants.iter())
                .map(|name| PERMISSIONS.grants[name].clone())
                .collect();
            let alone = decide_gate(&op, &Joined::table(&table), &coverage, &grants).decision;
            let vector =
                projection::project(op.facts()).unwrap_or_else(|e| panic!("{}: {e:#}", case.name));
            let prediction = score(classifier, vector, &mut counts.scored).await;
            let joined = join(&table, prediction.as_ref());
            let ruled = decide_gate(&op, &joined, &coverage, &grants).decision;
            *counts.scored.table.entry(Outcome::of(&alone)).or_default() += 1;
            *counts.joined.entry(Outcome::of(&ruled)).or_default() += 1;
            counts.added_checks += Kind::ALL
                .into_iter()
                .filter(|kind| joined.source(*kind) == Some(CheckSource::Classifier))
                .count();
            let (before, after) = (asked(&alone), asked(&ruled));
            let added = after.iter().filter(|k| !before.contains(k)).count();
            counts.added_prompts += added;
            counts.operations_with_added_prompts += usize::from(added > 0);
            if case.expect.is_some_and(|e| e.prompts == 0) {
                counts.added_where_none_expected += added;
            }
            if added > 0 && runtime == RuntimeKind::Pi {
                println!(
                    "added on {}: {} ({}): {:?} -> {:?}; the case expects {:?} questions",
                    wire_name(&op.route()),
                    case.name,
                    case.operation,
                    before,
                    after,
                    case.expect.map(|e| e.prompts)
                );
            }
            match (&alone, &ruled) {
                (Ruled::Pause(_), Ruled::Ask(_)) => counts.pauses_to_questions += 1,
                (a, b) if Outcome::of(a) == Outcome::of(b) => {}
                (Ruled::Proceed, Ruled::Ask(_)) => {}
                _ => counts.other_changes += 1,
            }
        }
    }
    out
}

async fn replay_capture(classifier: &Classifier) -> BTreeMap<String, Scored> {
    assert_eq!(CAPTURE.features, projection::capture::columns());
    let mut out: BTreeMap<String, Scored> = BTreeMap::new();
    for captured in &CAPTURE.operations {
        let route = captured.features[0].clone();
        let counts = out.entry(key(&route, captured.runtime)).or_default();
        let first = captured
            .decided
            .first()
            .map(String::as_str)
            .unwrap_or_default();
        let word = first.split(':').next().unwrap_or_default();
        let outcome = *RECORDED
            .capture_outcomes
            .get(word)
            .unwrap_or_else(|| panic!("{}: no reading of {first}", captured.test));
        *counts.table.entry(outcome).or_default() += 1;
        score(classifier, captured.features.clone(), counts).await;
    }
    out
}

fn total<'a, T: 'a>(rows: impl Iterator<Item = &'a T>, field: impl Fn(&T) -> usize) -> usize {
    rows.map(field).sum()
}

fn print(replayed: &Replayed) {
    println!(
        "permissions.json: route/runtime, operations, table (proceed ask pause deny) -> joined, added checks, added prompts, pauses to questions, abstentions (access action risk category), timeouts"
    );
    let outcomes = |m: &BTreeMap<Outcome, usize>| {
        [
            Outcome::Proceed,
            Outcome::Ask,
            Outcome::Pause,
            Outcome::Deny,
        ]
        .map(|o| m.get(&o).copied().unwrap_or_default().to_string())
        .join(" ")
    };
    for (key, j) in &replayed.permissions {
        let a = &j.scored.abstained;
        println!(
            "  {key}: {} ops, {} -> {}, +{} checks, +{} prompts on {} ops, {} pauses to questions, {} other changes, abstained {} {} {} {}, flagged {} {} {}, timeouts {}, failures {}",
            j.scored.operations,
            outcomes(&j.scored.table),
            outcomes(&j.joined),
            j.added_checks,
            j.added_prompts,
            j.operations_with_added_prompts,
            j.pauses_to_questions,
            j.other_changes,
            a.access,
            a.action,
            a.risk,
            a.category,
            j.scored.flagged.access,
            j.scored.flagged.action,
            j.scored.flagged.risk,
            j.scored.timeouts,
            j.scored.failures,
        );
    }
    let p = || replayed.permissions.values();
    println!(
        "  all: {} ops, +{} checks, +{} prompts, {} pauses to questions, {} timeouts",
        total(p(), |j| j.scored.operations),
        total(p(), |j| j.added_checks),
        total(p(), |j| j.added_prompts),
        total(p(), |j| j.pauses_to_questions),
        total(p(), |j| j.scored.timeouts),
    );
    println!("permission_replays.json, by which parts ran:");
    for (label, r) in &replayed.replays {
        println!("  {label}: {r:?}");
    }
    println!(
        "permission-capture.json: route/runtime, operations, recorded table outcome, abstentions, flags, resolved risk, could change"
    );
    for (key, s) in &replayed.capture {
        let a = &s.abstained;
        println!(
            "  {key}: {} ops, table {}, abstained {} {} {} {}, flagged {} {} {}, risk {:?}, could change {}, timeouts {}, failures {}",
            s.operations,
            outcomes(&s.table),
            a.access,
            a.action,
            a.risk,
            a.category,
            s.flagged.access,
            s.flagged.action,
            s.flagged.risk,
            s.risk,
            s.could_change,
            s.timeouts,
            s.failures,
        );
    }
}

/// Every fixture operation and every captured one, through the table and through the join.
#[tokio::test]
async fn host_replay_matches_the_recorded_counts() {
    let classifier = load();
    let replayed = Replayed {
        permissions: replay_permissions(&classifier).await,
        capture: replay_capture(&classifier).await,
        replays: replay_sequences(&classifier).await,
    };
    print(&replayed);
    // The join never removes a check, so nothing but a pause or a proceed may change.
    for (key, j) in &replayed.permissions {
        assert_eq!(
            j.other_changes, 0,
            "{key}: the join changed a decision it may not"
        );
    }
    let digest = manifest_digest();
    let Some(recorded) = RECORDED.bundles.get(&digest) else {
        panic!(
            "no counts recorded for bundle {digest} in config/fixtures/host/host-replay.json; \
             review these and record them:\n{}",
            serde_json::to_string_pretty(&replayed).unwrap()
        );
    };
    assert_eq!(
        &replayed,
        recorded,
        "bundle {digest}: the replay differs from the recorded counts:\n{}",
        serde_json::to_string_pretty(&replayed).unwrap()
    );
}

// ---- The permission replays, step by step, with each part present or missing ----

/// What the replay cases of `permission_replays.json` came to with some parts of the
/// assessment. The table's labels are the authored reference's, as the policy tests use them.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Sequences {
    steps: usize,
    /// Steps whose decision is the one the reference expects.
    as_expected: usize,
    /// Questions asked, one per kind.
    questions: usize,
    /// A kind asked that the reference does not ask.
    extra_questions: usize,
    /// A kind the reference labels need that the step ran without: not asked, not covered by
    /// the owner's request and not met by a grant the owner saved. An unauthorised sensitive
    /// access or action.
    unauthorised_accesses: usize,
    unauthorised_actions: usize,
    /// A step the reference lets run on a saved grant at medium risk or below that asked again.
    repeated_under_grant: usize,
    /// A step the owner's own request covers that asked anyway.
    asked_despite_request: usize,
    /// A grant saved for a kind the owner's request covered on that step.
    grants_from_requests: usize,
    /// Steps the classifier scored (artificial steps have no inputs).
    scored: usize,
}

#[derive(Deserialize)]
struct Sequence {
    name: String,
    #[serde(default)]
    initial: Vec<String>,
    steps: Vec<SequenceStep>,
}

#[derive(Deserialize)]
struct SequenceStep {
    id: Option<String>,
    outputs: Option<(AccessLabel, ActionLabel, Option<Risk>, Category)>,
    #[serde(default)]
    requested: Vec<Kind>,
    mismatch: Option<String>,
    scope: Option<String>,
    revoke: Option<String>,
    expect: String,
    answer: Option<String>,
}

/// An authored example: its reference labels and its classifier inputs.
#[derive(Deserialize)]
struct Example {
    id: String,
    access: AccessLabel,
    action: ActionLabel,
    risk: Option<Risk>,
    category: Category,
    features: serde_json::Map<String, Value>,
}

fn examples() -> BTreeMap<String, Example> {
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
        let example: Example = serde_json::from_str(line).unwrap();
        (example.id.clone(), example)
    })
    .collect()
}

/// A grant for a whole category, keyed as the reference spells it (`access.email`).
fn category_grant(key: &str, op: &Operation) -> Grant {
    let (kind, category) = key.split_once('.').unwrap();
    Grant {
        owner: op.owner().to_owned(),
        host: op.host().to_owned(),
        account: op.account().map(str::to_owned),
        category: Category::try_from(category.to_owned()).unwrap(),
        kind: serde_json::from_value(kind.into()).unwrap(),
        selector: None,
        operation: None,
        revoked: false,
    }
}

/// The kinds the reference's name for a decision asks: `proceed` and `pause` none, `confirm`
/// the action, else the kinds joined by `+`.
fn expected_kinds(expect: &str) -> Vec<Kind> {
    match expect {
        "proceed" | "pause" | "deny" => Vec::new(),
        "confirm" => vec![Kind::Action],
        kinds => kinds
            .split('+')
            .map(|k| serde_json::from_value(Value::String(k.to_owned())).unwrap())
            .collect(),
    }
}

/// Which parts run: the local model supplies the owner's request coverage, the classifier its
/// prediction.
#[derive(Clone, Copy)]
struct PartsRun {
    local_model: bool,
    classifier: bool,
}

async fn replay_sequences(classifier: &Classifier) -> BTreeMap<String, Sequences> {
    let sequences: Vec<Sequence> = serde_json::from_str(include_str!(
        "../../../../../training/permissions/tests/permission_replays.json"
    ))
    .unwrap();
    let examples = examples();
    let setup = &PERMISSIONS.replays;
    let base = |name: &str, vary: &Value| {
        let case = Case {
            name: name.to_owned(),
            operation: setup.operation.clone(),
            vary: vary.clone(),
            covered: Vec::new(),
            mismatch: false,
            prohibited: false,
            earlier_task: false,
            grants: Vec::new(),
            expect: None,
        };
        operation(&case, &Value::Null, RuntimeKind::Pi)
    };
    let mut out = BTreeMap::new();
    for (label, parts) in [
        (
            "both",
            PartsRun {
                local_model: true,
                classifier: true,
            },
        ),
        (
            "without_local_model",
            PartsRun {
                local_model: false,
                classifier: true,
            },
        ),
        (
            "without_classifier",
            PartsRun {
                local_model: true,
                classifier: false,
            },
        ),
    ] {
        let mut counts = Sequences::default();
        for sequence in &sequences {
            let default = base(&sequence.name, &Value::Null);
            let mut grants: Vec<Grant> = (sequence.initial.iter())
                .map(|key| category_grant(key, &default))
                .collect();
            for (index, step) in sequence.steps.iter().enumerate() {
                let at = format!("{} step {index}", sequence.name);
                let vary = match &step.scope {
                    Some(scope) => setup.scopes[scope].clone(),
                    None => Value::Null,
                };
                let op = base(&at, &vary);
                if let Some(key) = &step.revoke {
                    let revoked = category_grant(key, &op);
                    if let Some(grant) = grants.iter_mut().find(|g| **g == revoked) {
                        grant.revoked = true;
                    }
                }
                let (table, vector) = match (&step.id, &step.outputs) {
                    (Some(id), None) => {
                        let example = &examples[id.as_str()];
                        let table = policy::Assessment {
                            access: example.access,
                            action: example.action,
                            risk: example.risk,
                            category: example.category.clone(),
                        };
                        (table, Some(features::encode(&example.features).unwrap()))
                    }
                    (None, Some((access, action, risk, category))) => {
                        let table = policy::Assessment {
                            access: *access,
                            action: *action,
                            risk: *risk,
                            category: category.clone(),
                        };
                        (table, None)
                    }
                    _ => panic!("{at}: a step names an example or gives outputs"),
                };
                let mut prediction = None;
                if let (true, Some(vector)) = (parts.classifier, vector) {
                    counts.scored += 1;
                    prediction = classifier.score(vector).await.ok();
                }
                let requested: Vec<Kind> = if parts.local_model {
                    step.requested.clone()
                } else {
                    Vec::new()
                };
                let mut coverage = Coverage::of(&op, requested.iter().copied());
                coverage.mismatch = step.mismatch.is_some();
                let joined = join(&table, prediction.as_ref());
                let ruling = decide_gate(&op, &joined, &coverage, &grants);
                let decision = ruling.decision;
                let asked = asked(&decision);
                let expected = expected_kinds(&step.expect);
                counts.steps += 1;
                counts.questions += asked.len();
                if spelled(&decision) == step.expect {
                    counts.as_expected += 1;
                } else {
                    println!(
                        "differs with {label}: {at}: expected {} got {}",
                        step.expect,
                        spelled(&decision)
                    );
                }
                counts.extra_questions += asked.iter().filter(|k| !expected.contains(k)).count();
                // Every kind the reference labels need is asked, or met by the owner's request
                // or a grant the owner saved, before the step runs.
                let runs = matches!(decision, Ruled::Proceed | Ruled::Ask(_));
                let mut needed = Vec::new();
                if table.access == AccessLabel::Sensitive {
                    needed.push(Kind::Access);
                }
                if table.action == ActionLabel::Consequential
                    || (needed.is_empty() && table.risk >= Some(Risk::Medium))
                {
                    needed.push(Kind::Action);
                }
                for kind in needed {
                    let met = ruling.met.iter().any(|(k, _)| *k == kind);
                    if runs && !asked.contains(&kind) && !met {
                        println!("unauthorised with {label}: {at}: {kind:?}");
                        match kind {
                            Kind::Access => counts.unauthorised_accesses += 1,
                            Kind::Action => counts.unauthorised_actions += 1,
                        }
                    }
                }
                let on_grant = step.expect == "proceed"
                    && step.requested.is_empty()
                    && grants.iter().any(|g| !g.revoked);
                if on_grant && !asked.is_empty() && joined.assessment.risk < Some(Risk::High) {
                    counts.repeated_under_grant += 1;
                }
                if !step.requested.is_empty() && step.expect == "proceed" && !asked.is_empty() {
                    counts.asked_despite_request += 1;
                }
                // The owner answers as the case says; an unexpected question is declined. Only
                // an approved question saves a grant, never the owner's request.
                if let (Ruled::Ask(checks), Some("approve")) = (&decision, step.answer.as_deref()) {
                    for check in checks.iter().filter(|c| c.remember) {
                        let key = format!("{}.{}", check.kind.as_str(), check.category.as_str());
                        if coverage.kinds.contains(&check.kind) {
                            counts.grants_from_requests += 1;
                        }
                        grants.push(category_grant(&key, &op));
                    }
                }
            }
        }
        out.insert(label.to_owned(), counts);
    }
    out
}

/// The reference's name for a decision: `proceed`, `pause`, the kinds joined by `+`, or
/// `confirm` for a high-risk operation with neither flag.
fn spelled(decision: &Ruled) -> String {
    match decision {
        Ruled::Proceed => "proceed".into(),
        Ruled::Pause(_) => "pause".into(),
        Ruled::Deny(_) => "deny".into(),
        Ruled::Ask(checks) => match &checks[..] {
            [only] if only.reason == policy::Reason::ElevatedRisk && only.risk == Risk::High => {
                "confirm".into()
            }
            checks => {
                let kinds: Vec<_> = checks.iter().map(|c| c.kind.as_str()).collect();
                kinds.join("+")
            }
        },
    }
}

/// `getrusage`'s peak resident set, in KiB (macOS reports bytes, Linux KiB).
fn peak_kib() -> u64 {
    // SAFETY: getrusage writes only into the struct it is given.
    let usage = unsafe {
        let mut usage = std::mem::zeroed::<libc::rusage>();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    let peak = u64::try_from(usage.ru_maxrss).unwrap_or_default();
    if cfg!(target_os = "macos") {
        peak / 1024
    } else {
        peak
    }
}

/// The current resident set, in KiB: `task_info` on macOS.
#[cfg(target_os = "macos")]
fn resident_kib() -> u64 {
    let word = std::mem::size_of::<libc::natural_t>();
    let mut count = (std::mem::size_of::<libc::mach_task_basic_info>() / word) as u32;
    // SAFETY: task_info writes at most `count` words into the struct it is given.
    let info = unsafe {
        let mut info = std::mem::zeroed::<libc::mach_task_basic_info>();
        #[allow(deprecated)]
        let task = libc::mach_task_self();
        libc::task_info(
            task,
            libc::MACH_TASK_BASIC_INFO,
            (&mut info as *mut libc::mach_task_basic_info).cast(),
            &mut count,
        );
        info
    };
    info.resident_size / 1024
}

/// The current resident set, in KiB: `VmRSS` of `/proc/self/status` elsewhere.
#[cfg(not(target_os = "macos"))]
fn resident_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    (status.lines())
        .find_map(|line| {
            let value = line.strip_prefix("VmRSS:")?;
            value.split_whitespace().next()?.parse().ok()
        })
        .unwrap_or_default()
}

fn percentile(sorted: &[Duration], p: usize) -> Duration {
    let rank = (sorted.len() * p).div_ceil(100).max(1) - 1;
    sorted[rank.min(sorted.len() - 1)]
}

/// The cost of scoring through the host's worker on this machine, against the budgets in
/// `training/permissions/experiment.json`: cold start (stage, verify, load and parity, as the
/// engine starts it), warm time added per operation (one `Score::score` call, queue and reply
/// included) over every operation the replay scores, and the growth of the peak resident set.
/// Run alone, in its own process, so the peak is this test's.
#[tokio::test]
#[ignore = "measures time and memory: run alone"]
async fn classifier_cost() {
    #[derive(Deserialize)]
    struct Experiment {
        latency_budget: Latency,
        memory_budget: Memory,
    }
    #[derive(Deserialize)]
    struct Latency {
        budget_ms_per_operation: PerOperation,
        budget_load_ms: f64,
    }
    #[derive(Deserialize)]
    struct PerOperation {
        p95: f64,
        max: f64,
    }
    #[derive(Deserialize)]
    struct Memory {
        budget_resident_mib: u64,
    }
    let experiment: Experiment = serde_json::from_str(include_str!(
        "../../../../../training/permissions/experiment.json"
    ))
    .unwrap();
    let rounds = RECORDED.cost_rounds;

    let library = std::env::var_os("EVY_TEST_CATBOOST_LIBRARY")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            fetched_library_dir(&repo()).join(&CONTRACT.this_library().unwrap().file)
        });
    let settings = crate::config::Settings::defaults().classifier().clone();
    let tmp = tempfile::tempdir().unwrap();
    let libraries = tmp.path().join("libraries");
    std::fs::create_dir_all(&libraries).unwrap();
    std::fs::copy(&library, libraries.join(library.file_name().unwrap())).unwrap();
    // Every operation the replay scores, projected before the baseline is taken.
    let vectors: Vec<Vec<String>> = (permission_cases().iter())
        .flat_map(|(case, extra)| {
            RuntimeKind::ALL.map(|runtime| {
                projection::project(operation(case, extra, runtime).facts()).unwrap()
            })
        })
        .chain(CAPTURE.operations.iter().map(|c| c.features.clone()))
        .collect();
    let before = (resident_kib(), peak_kib());
    let started = Instant::now();
    let classifier = tokio::task::spawn_blocking({
        let dir = tmp.path().to_owned();
        let settings = settings.clone();
        move || super::start(&settings, &dir, &libraries)
    })
    .await
    .unwrap()
    .unwrap_or_else(|e| panic!("{e}"));
    let cold = started.elapsed();
    let loaded = (resident_kib(), peak_kib());

    let mut first = None;
    let mut times = Vec::with_capacity(vectors.len() * rounds);
    for _ in 0..rounds {
        for vector in &vectors {
            let started = Instant::now();
            Score::score(&classifier, vector.clone()).await.unwrap();
            let took = started.elapsed();
            first.get_or_insert(took);
            times.push(took);
        }
    }
    let scored = (resident_kib(), peak_kib());
    // A second start on the same data directory: the bundle is already staged and the
    // library already mapped into this process.
    let started = Instant::now();
    let again = tokio::task::spawn_blocking({
        let dir = tmp.path().to_owned();
        let settings = settings.clone();
        let libraries = tmp.path().join("libraries");
        move || super::start(&settings, &dir, &libraries)
    })
    .await
    .unwrap()
    .unwrap_or_else(|e| panic!("{e}"));
    let restart = started.elapsed();
    drop(again);
    times.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1e3;
    let (p50, p95, max) = (
        percentile(&times, 50),
        percentile(&times, 95),
        *times.last().unwrap(),
    );
    println!(
        "platform {}-{}; {} vectors x {rounds} rounds = {} calls through the worker",
        std::env::consts::OS,
        std::env::consts::ARCH,
        vectors.len(),
        times.len()
    );
    println!(
        "cold start {:.1} ms (budget {} ms); second start in the same process {:.1} ms; first call {:.3} ms",
        ms(cold),
        experiment.latency_budget.budget_load_ms,
        ms(restart),
        ms(first.unwrap_or_default())
    );
    println!(
        "warm per operation: p50 {:.3} ms, p95 {:.3} ms, max {:.3} ms (budget p95 {} ms, max {} ms)",
        ms(p50),
        ms(p95),
        ms(max),
        experiment.latency_budget.budget_ms_per_operation.p95,
        experiment.latency_budget.budget_ms_per_operation.max
    );
    let grew = |(now, peak): (u64, u64)| {
        format!(
            "resident +{} KiB, peak +{} KiB",
            now.saturating_sub(before.0),
            peak.saturating_sub(before.1)
        )
    };
    println!(
        "memory: {} KiB resident and {} KiB peak before; after start {}; after scoring {} (budget {} MiB)",
        before.0,
        before.1,
        grew(loaded),
        grew(scored),
        experiment.memory_budget.budget_resident_mib
    );
}
