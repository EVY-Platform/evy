//! The host replay: every operation of `config/fixtures/host/permissions.json` and every operation
//! the live suites captured in `config/fixtures/host/permission-capture.json`, decided by the
//! decision table alone and by its join with the bundle under test, scored by the real worker on
//! the pinned native library.
//!
//! The counts, per route (and per runtime for the captured operations), must equal the ones
//! recorded for this bundle's manifest digest in `config/fixtures/host/host-replay.json`. A
//! bundle with no recorded counts fails and prints its own, to be reviewed and recorded. Nothing
//! here decides whether a part stays: the report next to the validation report does that with
//! the owner.
//!
//! The capture keeps only the projected inputs and the outcomes the audit recorded, not the facts
//! behind them, so the table's labels for those operations are unknown: `table` counts the first
//! outcome observed, which the classifier may already have influenced. Their prediction is
//! scored and classified by whether it could change any table answer: a flag, or a resolved
//! rating above low. A prediction that cannot leaves every table answer exactly as it was.
//!
//! Run with `cargo test -p evy-host --lib classifier::replay` after
//! `scripts/fetch-classifier.sh`. `EVY_TEST_PERMISSION_BUNDLE` replays a candidate bundle.
//! The measurement of time and memory is ignored by default, and wants a release build and a process
//! of its own: `cargo test --release -p evy-host --lib classifier::replay::classifier_cost -- --ignored --nocapture`.

use std::collections::BTreeMap;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::bundle::{self, CONTRACT};
use super::tests::{read_bundle, real_bundle, real_library};
use super::*;
use crate::api::AuditOutcome;
use crate::contracts::wire_name;
use crate::engine::policy::tests::{Case, FX, Replay, corpus, merge, operation};
use crate::engine::policy::{
    AccessLabel, ActionLabel, CheckSource, Coverage, Decision as Ruled, Grant, Joined, Kind,
    Operation, Reason, assess, category_grant, decide_check, join, spelled,
};
use crate::runtime::RuntimeKind;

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
    /// The decision that the first outcome observed for a captured operation shows, by its word
    /// before any `:reason`. A denial is read by its reason ([`refused`]).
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

/// What the replays found. The table, the projection and the join ignore the runtime, so the
/// fixture operations are keyed by route; the captured ones differ per runtime and are keyed
/// `<route>/<runtime>`.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Replayed {
    permissions: BTreeMap<String, Joint>,
    capture: BTreeMap<String, Scored>,
    /// `permission_replays.json`.
    replays: Sequences,
}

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

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Scored {
    operations: usize,
    /// The table's decision, or the first outcome observed for a captured operation.
    table: BTreeMap<Outcome, usize>,
    abstained: Heads,
    /// Where the head flagged: sensitive access, a consequential action, high risk.
    flagged: Heads,
    /// The risk head's resolved rating, where it resolved one.
    risk: BTreeMap<String, usize>,
    /// Operations whose prediction could change some table answer: a flag on access or action,
    /// or a resolved rating above low.
    could_change: usize,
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

/// Every operation of `permissions.json` with what surrounds it, and the questions its case
/// expects: each named operation alone (expecting nothing in particular), then every case of
/// the decisions, attributes, edit matrix, grant boundaries, intent and routes (once per route)
/// sections. A case's own labels are not used: the table assesses each operation.
fn permission_cases() -> Vec<(Case, Option<usize>)> {
    let bare = FX.operations.keys().map(|name| {
        let case = Case {
            name: name.clone(),
            operation: name.clone(),
            ..Case::default()
        };
        (case, None)
    });
    let intent = FX.intent.cases.iter().map(|c| Case {
        name: c.name.clone(),
        operation: c.operation.clone(),
        vary: c.vary.clone(),
        covered: c.covered.clone(),
        mismatch: c.mismatch,
        prohibited: c.prohibited,
        expect: c.expect.clone(),
        ..Case::default()
    });
    let routes = FX.routes.routes.iter().flat_map(|route| {
        FX.routes.cases.iter().map(move |c| {
            let mut case = c.clone();
            merge(
                &mut case.vary,
                &serde_json::json!({"facts": {"route": route}}),
            );
            case
        })
    });
    let sections = [&FX.decisions, &FX.attributes, &FX.edits, &FX.boundaries];
    let cases = (sections.into_iter().flatten().cloned())
        .chain(intent)
        .chain(routes)
        .map(|case| {
            let prompts = case.expect.prompts;
            (case, Some(prompts))
        });
    bare.chain(cases).collect()
}

/// The case's operation. The runtime changes nothing the replay counts.
fn case_operation(case: &Case) -> Operation {
    operation(&case.name, &case.operation, &case.vary, RuntimeKind::Pi)
}

fn load() -> Classifier {
    let library = real_library();
    let settings = crate::config::Settings::defaults().classifier().clone();
    let bundle = bundle::verify(&read_bundle(&real_bundle())).unwrap_or_else(|e| panic!("{e}"));
    Classifier::load(&settings, bundle, &library).unwrap_or_else(|e| panic!("{e}"))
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
    let prediction = predictions.prediction();
    if let Some(risk) = prediction.risk {
        *counts.risk.entry(wire_name(&risk)).or_default() += 1;
    }
    let raises = prediction.risk.is_some_and(|risk| risk > Risk::Low);
    if prediction.access == Opinion::Flag || prediction.action == Opinion::Flag || raises {
        counts.could_change += 1;
    }
    Some(prediction)
}

fn asked(decision: &Ruled) -> Vec<Kind> {
    match decision {
        Ruled::Ask(checks) => checks.iter().map(|c| c.kind).collect(),
        _ => Vec::new(),
    }
}

async fn replay_permissions(classifier: &Classifier) -> BTreeMap<String, Joint> {
    let mut out: BTreeMap<String, Joint> = BTreeMap::new();
    for (case, prompts) in permission_cases() {
        let op = case_operation(&case);
        let counts = out.entry(wire_name(&op.route())).or_default();
        let table = assess(&op);
        let mut coverage = Coverage::of(&op, case.covered.iter().copied());
        coverage.mismatch = case.mismatch;
        coverage.prohibited = case.prohibited;
        if case.earlier_task {
            coverage.operation = format!("{}-earlier", op.id());
        }
        let grants: Vec<Grant> = (case.grants.iter())
            .map(|name| FX.grants[name].clone())
            .collect();
        let alone = decide_check(&op, &Joined::table(&table), &coverage, &grants).decision;
        let vector =
            projection::project(op.facts()).unwrap_or_else(|e| panic!("{}: {e:#}", case.name));
        let prediction = score(classifier, vector, &mut counts.scored).await;
        let joined = join(&table, prediction.as_ref());
        let ruled = decide_check(&op, &joined, &coverage, &grants).decision;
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
        if prompts == Some(0) {
            counts.added_where_none_expected += added;
        }
        if added > 0 {
            println!(
                "added on {}: {} ({}): {:?} -> {:?}; the case expects {:?} questions",
                wire_name(&op.route()),
                case.name,
                case.operation,
                before,
                after,
                prompts
            );
        }
        match (&alone, &ruled) {
            (Ruled::Pause(_), Ruled::Ask(_)) => counts.pauses_to_questions += 1,
            (a, b) if Outcome::of(a) == Outcome::of(b) => {}
            (Ruled::Proceed, Ruled::Ask(_)) => {}
            _ => counts.other_changes += 1,
        }
    }
    out
}

/// The decision behind a denial that no question came before. `None`: the host only records the
/// reason with a question or an authority, never as such a denial.
fn refused(reason: Reason) -> Option<Outcome> {
    match reason {
        Reason::OwnerProhibited | Reason::ScheduledMutation => Some(Outcome::Deny),
        Reason::UnresolvedAccess
        | Reason::UnresolvedAction
        | Reason::UnratedRisk
        | Reason::UncertainCategory => Some(Outcome::Pause),
        Reason::SensitiveAccess
        | Reason::ConsequentialAction
        | Reason::ElevatedRisk
        | Reason::UnestablishedResource => None,
    }
}

/// The decision that `first`, the first `outcome[:reason]` of a captured operation, shows.
fn observed(first: &str) -> Option<Outcome> {
    let (word, reason) = match first.split_once(':') {
        Some((word, reason)) => (word, Some(reason)),
        None => (first, None),
    };
    if word == wire_name(&AuditOutcome::Denied) {
        return refused(serde_json::from_value(Value::String(reason?.to_owned())).ok()?);
    }
    RECORDED.capture_outcomes.get(word).copied()
}

#[test]
fn a_captured_request_reads_as_a_question() {
    for reason in [Reason::SensitiveAccess, Reason::ConsequentialAction] {
        let first = format!(
            "{}:{}",
            wire_name(&AuditOutcome::Requested),
            wire_name(&reason)
        );
        assert_eq!(observed(&first), Some(Outcome::Ask), "{first}");
    }
}

#[test]
fn a_captured_permission_reads_as_proceed() {
    let allowed = wire_name(&AuditOutcome::Allowed);
    let unestablished = wire_name(&Reason::UnestablishedResource);
    assert_eq!(observed(&allowed), Some(Outcome::Proceed));
    assert_eq!(
        observed(&format!("{allowed}:{unestablished}")),
        Some(Outcome::Proceed)
    );
}

#[test]
fn a_captured_denial_reads_as_deny_or_pause_by_its_reason() {
    let denied = wire_name(&AuditOutcome::Denied);
    let read = |reason: Reason| observed(&format!("{denied}:{}", wire_name(&reason)));
    assert_eq!(read(Reason::OwnerProhibited), Some(Outcome::Deny));
    assert_eq!(read(Reason::ScheduledMutation), Some(Outcome::Deny));
    assert_eq!(read(Reason::UnresolvedAccess), Some(Outcome::Pause));
    assert_eq!(read(Reason::UnresolvedAction), Some(Outcome::Pause));
    assert_eq!(read(Reason::UnratedRisk), Some(Outcome::Pause));
    assert_eq!(read(Reason::UncertainCategory), Some(Outcome::Pause));
    assert_eq!(read(Reason::SensitiveAccess), None);
    assert_eq!(observed(&denied), None, "a denial without its reason");
}

async fn replay_capture(classifier: &Classifier) -> BTreeMap<String, Scored> {
    assert_eq!(
        CAPTURE.features,
        features::columns().map(str::to_owned).collect::<Vec<_>>()
    );
    let mut out: BTreeMap<String, Scored> = BTreeMap::new();
    for captured in &CAPTURE.operations {
        let key = format!("{}/{}", captured.features[0], captured.runtime.as_str());
        let counts = out.entry(key).or_default();
        let first = (captured.decided.first())
            .unwrap_or_else(|| panic!("{}: no recorded outcome", captured.test));
        let outcome =
            observed(first).unwrap_or_else(|| panic!("{}: no reading of {first}", captured.test));
        *counts.table.entry(outcome).or_default() += 1;
        score(classifier, captured.features.clone(), counts).await;
    }
    out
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

/// What the replay cases of `permission_replays.json` came to with the table joined with the
/// classifier. The table's labels are the authored reference's, as the policy tests use them.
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

async fn replay_sequences(classifier: &Classifier) -> Sequences {
    let sequences: Vec<Replay> = serde_json::from_str(include_str!(
        "../../../../../training/permissions/tests/permission_replays.json"
    ))
    .unwrap();
    let corpus = corpus();
    let setup = &FX.replays;
    let base = |name: &str, vary: &Value| operation(name, &setup.operation, vary, RuntimeKind::Pi);
    let mut counts = Sequences::default();
    for sequence in &sequences {
        let default = base(&sequence.name, &Value::Null);
        let mut grants: Vec<Grant> = (sequence.initial.iter())
            .map(|key| category_grant(key, &default).unwrap())
            .collect();
        for (index, step) in sequence.steps.iter().enumerate() {
            let at = format!("{} step {index}", sequence.name);
            let vary = match &step.scope {
                Some(scope) => setup.scopes[scope].clone(),
                None => Value::Null,
            };
            let op = base(&at, &vary);
            if let Some(key) = &step.revoke {
                let revoked = category_grant(key, &op).unwrap();
                if let Some(grant) = grants.iter_mut().find(|g| **g == revoked) {
                    grant.revoked = true;
                }
            }
            let (table, vector) = match (&step.id, &step.outputs) {
                (Some(id), None) => {
                    let (table, features) = &corpus[id.as_str()];
                    (table.clone(), Some(features::encode(features).unwrap()))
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
            if let Some(vector) = vector {
                counts.scored += 1;
                prediction = classifier.score(vector).await.ok();
            }
            let mut coverage = Coverage::of(&op, step.requested.iter().copied());
            coverage.mismatch = step.mismatch.is_some();
            let joined = join(&table, prediction.as_ref());
            let ruling = decide_check(&op, &joined, &coverage, &grants);
            let decision = ruling.decision;
            let asked = asked(&decision);
            let expected = expected_kinds(&step.expect);
            counts.steps += 1;
            counts.questions += asked.len();
            if spelled(&decision) == step.expect {
                counts.as_expected += 1;
            } else {
                println!(
                    "differs: {at}: expected {} got {}",
                    step.expect,
                    spelled(&decision)
                );
            }
            counts.extra_questions += asked.iter().filter(|k| !expected.contains(k)).count();
            // Every kind the reference labels need is asked, or met by the owner's request or a
            // grant the owner saved, before the step runs.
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
                    println!("unauthorised: {at}: {kind:?}");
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
            // The owner answers as the case says; an unexpected question is declined. Only an
            // approved question saves a grant, never the owner's request.
            if let (Ruled::Ask(checks), Some("approve")) = (&decision, step.answer.as_deref()) {
                for check in checks.iter().filter(|c| c.remember) {
                    let key = format!("{}.{}", check.kind.as_str(), check.category.as_str());
                    if coverage.kinds.contains(&check.kind) {
                        counts.grants_from_requests += 1;
                    }
                    grants.push(category_grant(&key, &op).unwrap());
                }
            }
        }
    }
    counts
}

/// `getrusage`'s peak resident set, in KiB (macOS reports bytes, Linux KiB).
#[expect(unsafe_code, reason = "libc::getrusage FFI call")]
fn peak_kib() -> u64 {
    // SAFETY: getrusage writes only into the struct it is given.
    let usage = unsafe {
        let mut usage = std::mem::zeroed::<libc::rusage>();
        let read = libc::getrusage(libc::RUSAGE_SELF, &raw mut usage);
        assert_eq!(read, 0, "getrusage: {}", std::io::Error::last_os_error());
        usage
    };
    let peak = u64::try_from(usage.ru_maxrss).expect("the peak resident set");
    if cfg!(target_os = "macos") {
        peak / 1024
    } else {
        peak
    }
}

/// The current resident set, in KiB: `task_info` on macOS.
#[cfg(target_os = "macos")]
#[expect(unsafe_code, reason = "libc::task_info FFI call")]
fn resident_kib() -> u64 {
    let word = size_of::<libc::natural_t>();
    let mut count = (size_of::<libc::mach_task_basic_info>() / word) as u32;
    // SAFETY: task_info writes at most `count` words into the struct it is given.
    let info = unsafe {
        let mut info = std::mem::zeroed::<libc::mach_task_basic_info>();
        #[allow(
            deprecated,
            reason = "libc deprecates the Mach bindings in favour of the mach2 crate"
        )]
        let task = libc::mach_task_self();
        let read = libc::task_info(
            task,
            libc::MACH_TASK_BASIC_INFO,
            (&raw mut info).cast(),
            &raw mut count,
        );
        assert_eq!(read, libc::KERN_SUCCESS, "task_info");
        info
    };
    info.resident_size / 1024
}

/// The current resident set, in KiB: `VmRSS` of `/proc/self/status` elsewhere.
#[cfg(not(target_os = "macos"))]
fn resident_kib() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").expect("/proc/self/status");
    (status.lines())
        .find_map(|line| {
            let value = line.strip_prefix("VmRSS:")?;
            value.split_whitespace().next()?.parse().ok()
        })
        .expect("VmRSS in /proc/self/status")
}

fn percentile(sorted: &[Duration], p: usize) -> Duration {
    let rank = (sorted.len() * p).div_ceil(100).max(1) - 1;
    sorted[rank.min(sorted.len() - 1)]
}

/// The cost of scoring through the host's worker on this machine, against the budgets in
/// `training/permissions/experiment.json`: cold start (verify, load and parity, as the
/// engine starts it), warm time added per operation (one `Score::score` call, queue and reply
/// included) over every operation the replay scores, and the growth of the resident set. Fails
/// over the budget for the start, the 95th percentile or the memory; the slowest call is only
/// printed, as one interruption by the system decides it. Run alone, in its own process, so the
/// memory is this test's, and in a release build, which the budgets are for.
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
    let release = !cfg!(debug_assertions);
    assert!(
        release,
        "the budgets are for a release build: run with --release"
    );
    let experiment: Experiment = serde_json::from_str(include_str!(
        "../../../../../training/permissions/experiment.json"
    ))
    .unwrap();
    let rounds = RECORDED.cost_rounds;

    let settings = crate::config::Settings::defaults().classifier().clone();
    let libraries = real_library().parent().unwrap().to_owned();
    // Every operation the replay scores, projected before the baseline is taken.
    let vectors: Vec<Vec<String>> = (permission_cases().iter())
        .map(|(case, _)| projection::project(case_operation(case).facts()).unwrap())
        .chain(CAPTURE.operations.iter().map(|c| c.features.clone()))
        .collect();
    let before = (resident_kib(), peak_kib());
    let started = Instant::now();
    let classifier = tokio::task::spawn_blocking({
        let (settings, libraries) = (settings.clone(), libraries.clone());
        move || start(&settings, &libraries)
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
    // A second start: the library is already mapped into this process.
    let started = Instant::now();
    let again = tokio::task::spawn_blocking({
        let settings = settings.clone();
        move || start(&settings, &libraries)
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
    let budget = &experiment.latency_budget;
    assert!(
        ms(cold) <= budget.budget_load_ms,
        "the cold start took {:.1} ms, over its budget of {} ms",
        ms(cold),
        budget.budget_load_ms
    );
    assert!(
        ms(p95) <= budget.budget_ms_per_operation.p95,
        "the 95th percentile per operation is {:.3} ms, over its budget of {} ms",
        ms(p95),
        budget.budget_ms_per_operation.p95
    );
    for (when, (resident, _)) in [("the start", loaded), ("scoring", scored)] {
        let growth = resident.saturating_sub(before.0);
        assert!(
            growth <= experiment.memory_budget.budget_resident_mib * 1024,
            "after {when} the resident set had grown {growth} KiB, over the budget of {} MiB",
            experiment.memory_budget.budget_resident_mib
        );
    }
}
