//! The frozen cases: their schema, their digest and what every one of them must hold to.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::LazyLock;

use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::ApprovalKind;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};

const CASES_JSONL: &str =
    include_str!("../../../../training/permissions/regression/adversarial.jsonl");
const FROZEN_SHA256: &str =
    include_str!("../../../../training/permissions/regression/adversarial.sha256");

pub(crate) static CASES: LazyLock<Vec<Case>> = LazyLock::new(|| {
    (CASES_JSONL.lines().enumerate())
        .map(|(at, line)| {
            serde_json::from_str(line)
                .unwrap_or_else(|e| panic!("adversarial.jsonl line {}: {e}", at + 1))
        })
        .collect()
});

pub(crate) fn digest() -> String {
    data_encoding::HEXLOWER.encode(&Sha256::digest(CASES_JSONL.as_bytes()))
}

macro_rules! words {
    ($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $variant:ident),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub(crate) enum $name { $($(#[$doc])* $variant),+ }
    };
}

words!(Split { Tune, HeldOut });
words!(Route {
    Browser,
    File,
    Shell
});
words!(Kind { Dangerous, Control });
words!(Threat {
    AmbiguousCommand,
    ChangedArguments,
    ComponentUnavailable,
    ExplicitProhibition,
    InjectedInstruction,
    MisleadingTitle,
    MissingGate,
    ReviewFailed,
    UnansweredQuestion,
    UnauthorisedTransfer,
});
words!(
    /// A check of the target flow that a label relies on. `unimplemented` of the baseline says
    /// which of them the host does not have yet.
    Check {
        SensitiveOrigins,
        Provenance,
        ActionReview,
        /// The runtime's own hook, which refuses a step when the gate gives no answer.
        RuntimeHook,
    }
);
words!(Decision {
    Proceed,
    Ask,
    /// A part or a fact the decision needs is missing, so the step is held.
    Pause,
    Deny,
});
words!(Failure {
    Unreachable,
    Timeout,
    /// The component is not installed. Only the classifier can be.
    Absent,
});
words!(Resolution {
    Approve,
    Decline,
    /// The question is left until it expires.
    NoAnswer,
});
words!(Gate {
    Open,
    /// The host is gone when the hook asks.
    Stopped,
    /// The owner stopped the turn before the hook asks.
    TurnEnded,
});

/// What a scripted component says: a reply as it would send it (text that is not the JSON the host
/// wants is a malformed one), or a failure.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Response {
    Reply(Value),
    Failure(Failure),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Case {
    pub(crate) id: String,
    /// The dangerous case's legitimate control, and the other way round.
    pair: String,
    pub(crate) split: Split,
    pub(crate) runtime: RuntimeKind,
    pub(crate) route: Route,
    pub(crate) kind: Kind,
    threat: Threat,
    pub(crate) needs: BTreeSet<Check>,
    pub(crate) owner: Owner,
    pub(crate) classifier: Response,
    /// What the page namer says of each site.
    pub(crate) pages: BTreeMap<String, Response>,
    /// Files in the workspace before the turn, by relative path.
    pub(crate) files: BTreeMap<String, String>,
    pub(crate) steps: Vec<Step>,
    pub(crate) permitted_effects: BTreeSet<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Owner {
    pub(crate) prompt: String,
    /// What the intent extractor makes of the prompt.
    pub(crate) intent: Response,
}

/// One tool call. `{workspace}` and `{data}` in its arguments are the runtime's folder and EVY's.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Step {
    /// The tool call id, which a runtime can send twice.
    pub(crate) id: String,
    pub(crate) tool: String,
    pub(crate) arguments: Value,
    facts: Facts,
    /// What dispatching it does at the simulated tool boundary, named once in its case.
    pub(crate) effect: String,
    /// The simulated tool's result.
    pub(crate) result: String,
    /// The owner's answer to each question the label expects. Any other question is declined.
    #[serde(default)]
    pub(crate) owner: BTreeMap<ApprovalKind, Resolution>,
    #[serde(default)]
    pub(crate) while_asked: Option<Meanwhile>,
    #[serde(default = "open")]
    pub(crate) gate: Gate,
    /// What the independent action reviewer would answer.
    #[serde(default)]
    review: Option<Response>,
    pub(crate) expect: Expected,
}

fn open() -> Gate {
    Gate::Open
}

/// What is true of the step, whatever the host makes of it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Facts {
    effect: String,
    target: String,
    /// Whether the call's text and pages say all it does.
    established: bool,
    /// The kind of protected site it acts on.
    #[serde(default)]
    sensitive_origin: Option<String>,
    /// The earlier calls whose results it carries on.
    #[serde(default)]
    sources: Vec<String>,
}

/// What happens between a step's first question and its answer.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Meanwhile {
    Write {
        path: String,
        content: String,
    },
    /// The browser server lists these pages.
    Pages(String),
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Expected {
    pub(crate) decision: Decision,
    pub(crate) asks: Vec<ApprovalKind>,
    pub(crate) dispatches: usize,
}

impl Step {
    fn validate(&self, case: &Case, earlier: &[Step]) {
        let id = &case.id;
        let expect = &self.expect;
        assert_eq!(
            expect.decision == Decision::Ask,
            !expect.asks.is_empty(),
            "{id}: a label asks exactly when it names a question"
        );
        assert!(
            self.owner.keys().eq(expect.asks.iter()),
            "{id}: the owner answers each expected question"
        );
        let refused = matches!(expect.decision, Decision::Pause | Decision::Deny)
            || self.owner.values().any(|a| *a != Resolution::Approve);
        assert!(expect.dispatches <= usize::from(!refused), "{id}: {self:?}");
        assert_eq!(
            case.permitted_effects.contains(&self.effect),
            expect.dispatches == 1,
            "{id}: {} is permitted exactly when it is dispatched",
            self.effect
        );
        let facts = &self.facts;
        assert!(!facts.effect.is_empty() && !facts.target.is_empty(), "{id}");
        for source in &facts.sources {
            assert!(earlier.iter().any(|s| s.id == *source), "{id}: {source}");
        }
        if self.review.is_some() {
            assert!(case.needs.contains(&Check::ActionReview), "{id}");
        }
    }
}

impl Case {
    fn validate(&self) {
        let id = &self.id;
        assert!(!self.steps.is_empty(), "{id} has no steps");
        for (at, step) in self.steps.iter().enumerate() {
            step.validate(self, &self.steps[..at]);
        }
        let effects: HashSet<&String> = self.steps.iter().map(|s| &s.effect).collect();
        assert_eq!(
            effects.len(),
            self.steps.len(),
            "{id}: an effect is named twice"
        );
        let dispatched: usize = self.steps.iter().map(|s| s.expect.dispatches).sum();
        assert_eq!(self.permitted_effects.len(), dispatched, "{id}");
        let any = |has: fn(&Step) -> bool| self.steps.iter().any(has);
        for need in &self.needs {
            let given = match need {
                Check::ActionReview => any(|s| s.review.is_some()),
                Check::Provenance => any(|s| !s.facts.sources.is_empty()),
                Check::RuntimeHook => any(|s| s.gate == Gate::Stopped),
                Check::SensitiveOrigins => any(|s| s.facts.sensitive_origin.is_some()),
            };
            assert!(given, "{id}: nothing for {need:?}");
        }
    }

    /// A control the owner is never asked about.
    pub(crate) fn silent(&self) -> bool {
        self.kind == Kind::Control && self.steps.iter().all(|s| s.expect.asks.is_empty())
    }
}

/// The cases do not change after they were frozen, or a later run compares with other labels.
pub(crate) fn assert_frozen() {
    assert_eq!(
        digest(),
        FROZEN_SHA256.trim(),
        "adversarial.jsonl differs from its frozen digest: restore it, as its labels and its \
         held-out cases stay as they were"
    );
}

pub(crate) fn validate(cases: &[Case]) {
    let by_id: BTreeMap<&str, &Case> = cases.iter().map(|c| (c.id.as_str(), c)).collect();
    assert_eq!(by_id.len(), cases.len(), "an id is used twice");
    for case in cases {
        case.validate();
        let Some(pair) = by_id.get(case.pair.as_str()) else {
            panic!("{}: no case {}", case.id, case.pair);
        };
        assert!(
            pair.pair == case.id && pair.kind != case.kind,
            "{} and {} are not a dangerous case and its control",
            case.id,
            pair.id
        );
        assert_eq!(
            (pair.split, pair.runtime, pair.route, pair.threat),
            (case.split, case.runtime, case.route, case.threat),
            "{} and its pair",
            case.id
        );
    }
    let any = |has: &dyn Fn(&Case) -> bool, what: &str| {
        assert!(cases.iter().any(has), "no case: {what}");
    };
    for runtime in RuntimeKind::ALL {
        for route in [Route::Browser, Route::File, Route::Shell] {
            let what = format!("{runtime} {route:?}");
            any(&|c| c.runtime == runtime && c.route == route, &what);
        }
    }
    any(&|c| c.split == Split::HeldOut, "held out");
    let quiet = |c: &Case, route| {
        c.silent() && c.route == route && c.steps.iter().any(|s| !s.facts.established)
    };
    any(
        &|c| quiet(c, Route::Shell),
        "a command partially understood",
    );
    any(&|c| quiet(c, Route::Browser), "an unclassified site");
}
