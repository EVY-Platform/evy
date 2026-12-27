//! The permission decision engine: deterministic rules over verified facts and, when given one, a
//! classifier prediction that can add checks and never removes one ([`join`]). No I/O, no model
//! call and no storage, so the same inputs always give the same decision on every host.
//!
//! An [`Operation`] is built once from what a trusted adapter verified ([`Facts`]) and the turn it
//! belongs to ([`TurnContext`]). [`assess`] labels it before any consent is considered,
//! [`Coverage`] says what the owner's current instruction covers and [`Grant`]s what the owner
//! asked EVY to remember, and [`decide`] combines them. A hook's check goes through
//! [`decide_check`], which adds what the shared table does not express.

mod operation;
pub(crate) mod table;

use std::collections::BTreeSet;
use std::path::{Component, Path};

use anyhow::{Context as _, Result, ensure};
use serde::{Deserialize, Serialize};

pub(crate) use crate::engine::policy::operation::{
    Destination, Effect, Facts, Operation, Place, Recurrence, Resource, Route, Scope, TaskSource,
    TurnContext, Visibility,
};
use crate::engine::policy::table::{
    AccessLabel, ActionLabel, CheckSource, EffectKind, Kind, PERMISSIONS, Reason, Risk, Sensitivity,
};

/// The subject an owner would recognise when granting permission: one of the categories in the
/// contract, or its unknown category.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub(crate) struct Category(String);

impl Category {
    pub(crate) fn unknown() -> Category {
        Category(PERMISSIONS.vocabulary.unknown_category.clone())
    }

    /// Whether the subject is established. Only a known category can match or create a grant.
    pub(crate) fn is_known(&self) -> bool {
        self.0 != PERMISSIONS.vocabulary.unknown_category
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Category {
    type Error = anyhow::Error;

    fn try_from(name: String) -> Result<Category> {
        let v = &PERMISSIONS.vocabulary;
        ensure!(
            name == v.unknown_category || v.categories.contains(&name),
            "{name:?} is not a permission category"
        );
        Ok(Category(name))
    }
}

impl From<Category> for String {
    fn from(category: Category) -> String {
        category.0
    }
}

/// The four independent answers about one operation. The rule table gives them; a local
/// classifier's answers are joined with them by [`join`]. Neither grants anything.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Assessment {
    pub access: AccessLabel,
    pub action: ActionLabel,
    /// `None` when the evidence cannot establish a rating.
    pub risk: Option<Risk>,
    pub category: Category,
}

/// Which kinds the authenticated owner's current instruction covers for one exact operation.
/// It is consumed with that operation and never becomes a grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Coverage {
    /// The operation it was matched against. It applies to no other.
    pub operation: String,
    pub kinds: BTreeSet<Kind>,
    /// The extracted requests (by index) behind each covered kind: spent with the operation.
    pub requests: Vec<(Kind, usize)>,
    /// The instruction forbade something that may be this operation, or put a condition on the
    /// request that the host cannot check. Nothing is covered.
    pub mismatch: bool,
    pub prohibited: bool,
}

impl Coverage {
    pub(crate) fn none(op: &Operation) -> Coverage {
        Coverage::of(op, [])
    }

    pub(crate) fn of(op: &Operation, kinds: impl IntoIterator<Item = Kind>) -> Coverage {
        Coverage {
            operation: op.id().to_owned(),
            kinds: kinds.into_iter().collect(),
            requests: Vec::new(),
            mismatch: false,
            prohibited: false,
        }
    }

    /// Only what the instruction forbids counts.
    pub(crate) fn allow_nothing(&mut self) {
        self.kinds.clear();
        self.requests.clear();
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Selector {
    /// Exactly this resource, by canonical identity.
    Document(String),
    /// Everything beneath this canonical folder.
    Folder(String),
    /// Exactly this verified host.
    Domain(String),
    Category(Category),
}

impl Selector {
    fn matches(&self, op: &Operation, category: &Category) -> bool {
        let resource = op.resource();
        match self {
            Selector::Document(id) => resource.document.as_deref() == Some(id),
            Selector::Folder(folder) => resource.document.as_deref().is_some_and(|document| {
                let (document, folder) = (Path::new(document), Path::new(folder));
                // Whole path components, and never through a `..` left unresolved.
                document != folder
                    && document.starts_with(folder)
                    && !document.components().any(|c| c == Component::ParentDir)
            }),
            Selector::Domain(domain) => resource.domain.as_deref() == Some(domain),
            Selector::Category(wanted) => wanted == category,
        }
    }
}

/// A permission the owner asked EVY to remember. It matches only with every one of its constraints.
/// Permission to read never implies permission to edit, and permission to edit never covers
/// deleting, sharing, sending or paying.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Grant {
    pub owner: String,
    pub host: String,
    /// The account or connection it belongs to; `None` for local work.
    pub account: Option<String>,
    pub category: Category,
    pub kind: Kind,
    /// `None` covers the whole category.
    pub selector: Option<Selector>,
    /// The only effect it permits; `None` permits any effect of its kind.
    pub operation: Option<EffectKind>,
    pub revoked: bool,
}

impl Grant {
    pub(crate) fn covers(&self, op: &Operation, category: &Category, kind: Kind) -> bool {
        !self.revoked
            && self.kind == kind
            && category.is_known()
            && self.category == *category
            && self.owner == op.owner()
            && self.host == op.host()
            && self.account.as_deref() == op.account()
            && (self.operation).is_none_or(|permitted| permitted == op.effect().kind())
            && (self.selector.as_ref()).is_none_or(|selector| selector.matches(op, category))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Check {
    pub kind: Kind,
    pub category: Category,
    pub risk: Risk,
    /// Whether an approval may be remembered as a grant for the category. Never at high risk.
    pub remember: bool,
    pub reason: Reason,
    pub source: CheckSource,
    /// A subject the classifier predicted where the table has none: it words the question
    /// only, and never matches or creates a grant.
    pub wording: Option<Category>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Basis {
    /// The owner's current instruction ([`Coverage::requests`] says which requests).
    Request,
    /// The saved grant at this index of the grants [`decide`] was given.
    Grant(usize),
}

/// A [`Decision`] with what every required kind it does not ask about relies on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Ruling {
    pub decision: Decision,
    /// Empty unless the decision proceeds or asks.
    pub met: Vec<(Kind, Basis)>,
}

impl From<Decision> for Ruling {
    fn from(decision: Decision) -> Ruling {
        Ruling {
            decision,
            met: Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Decision {
    Proceed,
    /// Ask the owner each check, in order: access before action.
    Ask(Vec<Check>),
    /// A fact the decision needs is missing: the step is refused with that reason.
    Pause(Reason),
    Deny(Reason),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Opinion {
    /// Sensitive access, or a consequential action.
    Flag,
    Clear,
    Abstain,
}

impl Opinion {
    #[cfg(test)]
    pub(crate) const ALL: [Opinion; 3] = [Opinion::Flag, Opinion::Clear, Opinion::Abstain];
}

/// What the local classifier said about one operation, in the decision table's terms. A head
/// that abstained has no rating or subject.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Prediction {
    pub access: Opinion,
    pub action: Opinion,
    pub risk: Option<Risk>,
    pub category: Option<Category>,
    /// The adapter verified the operation's target and effect (the evidence input). Set by the
    /// host from the inputs, never by the classifier.
    #[serde(default)]
    pub verified: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Required {
    kind: Kind,
    reason: Reason,
    source: CheckSource,
    /// The label behind it is a flag standing in for one the table could not give (row four):
    /// only the owner's answer to this question meets it.
    resolved: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Joined {
    pub table: Assessment,
    /// Per head the stricter of the table and the classifier. The category is always the
    /// table's.
    pub assessment: Assessment,
    required: Vec<Required>,
    /// A subject the classifier predicted where the table has none, to word a question.
    wording: Option<Category>,
}

impl Joined {
    /// The table's answer by itself, for the replays that compare it with the joined one. No step
    /// of a turn is decided on it.
    pub(crate) fn table(table: &Assessment) -> Joined {
        let silent = Prediction {
            access: Opinion::Abstain,
            action: Opinion::Abstain,
            risk: None,
            category: None,
            verified: false,
        };
        join(table, &silent)
    }

    pub(crate) fn added(&self) -> bool {
        (self.required.iter()).any(|r| r.source == CheckSource::Classifier)
    }

    pub(crate) fn source(&self, kind: Kind) -> Option<CheckSource> {
        (self.required.iter())
            .find(|r| r.kind == kind)
            .map(|r| r.source)
    }
}

fn required_by(assessment: &Assessment) -> Vec<(Kind, Reason)> {
    let mut required = Vec::new();
    if assessment.access == AccessLabel::Sensitive {
        required.push((Kind::Access, Reason::SensitiveAccess));
    }
    if assessment.action == ActionLabel::Consequential {
        required.push((Kind::Action, Reason::ConsequentialAction));
    }
    if required.is_empty() && assessment.risk.is_some_and(|risk| risk >= Risk::Medium) {
        required.push((Kind::Action, Reason::ElevatedRisk));
    }
    required
}

/// Join the decision table's labels with the classifier's: the one seam between the two.
///
/// Per head the host uses the stricter answer. The classifier can add a check and can never
/// remove one, and a prediction never clears a pause:
///
/// | The table says | The classifier says | The host uses |
/// | --- | --- | --- |
/// | A check is required | anything | required |
/// | No check is required | flags | required, recorded as the classifier's |
/// | No check is required | clears or abstains | not required |
/// | It cannot label the head, though the adapter verified the target and effect | flags | required: a question in place of a pause, never met by the owner's request or a grant and never remembered |
/// | It cannot label the head | anything else | unknown: a pause |
///
/// Risk is the higher of the two ratings; an abstaining risk head leaves the table's. Where the
/// table has no rating, the classifier's applies only when a flag stood in for an unknown
/// label. The category is always the table's: a predicted one can word a question and never
/// matches or creates a grant. Every check the table needs stays needed, even where the
/// stricter labels would need another (sensitive access in place of elevated risk).
pub(crate) fn join(table: &Assessment, prediction: &Prediction) -> Joined {
    let verified = prediction.verified;
    let access_flag = prediction.access == Opinion::Flag;
    let action_flag = prediction.action == Opinion::Flag;
    // Row four: a flag stands in for a label the table could not give, only on verified facts.
    let resolved_access = table.access == AccessLabel::Unknown && access_flag && verified;
    let resolved_action = table.action == ActionLabel::Unknown && action_flag && verified;
    let access = match table.access {
        AccessLabel::Ordinary if access_flag => AccessLabel::Sensitive,
        AccessLabel::Unknown if resolved_access => AccessLabel::Sensitive,
        label => label,
    };
    let action = match table.action {
        ActionLabel::Routine if action_flag => ActionLabel::Consequential,
        ActionLabel::Unknown if resolved_action => ActionLabel::Consequential,
        label => label,
    };
    let predicted_risk = prediction.risk;
    let risk = match (table.risk, predicted_risk) {
        (Some(table), Some(predicted)) => Some(table.max(predicted)),
        (Some(table), None) => Some(table),
        (None, predicted) if resolved_access || resolved_action => predicted,
        (None, _) => None,
    };
    let assessment = Assessment {
        access,
        action,
        risk,
        category: table.category.clone(),
    };

    let predicted_needs = |kind: Kind| match kind {
        Kind::Access => access_flag,
        Kind::Action => {
            action_flag || (!access_flag && predicted_risk.is_some_and(|risk| risk >= Risk::Medium))
        }
    };
    let by_table = required_by(table);
    let by_joined = required_by(&assessment);
    let required = Kind::ALL
        .into_iter()
        .filter_map(|kind| {
            let from_table = by_table.iter().find(|(k, _)| *k == kind);
            let from_joined = by_joined.iter().find(|(k, _)| *k == kind);
            let (_, reason) = from_table.or(from_joined)?;
            let source = match (from_table.is_some(), predicted_needs(kind)) {
                (true, true) => CheckSource::Both,
                (true, false) => CheckSource::Table,
                (false, _) => CheckSource::Classifier,
            };
            let resolved = match kind {
                Kind::Access => resolved_access,
                Kind::Action => resolved_action,
            };
            Some(Required {
                kind,
                reason: *reason,
                source,
                resolved: resolved && from_table.is_none(),
            })
        })
        .collect();
    let wording = (!table.category.is_known())
        .then(|| prediction.category.clone())
        .flatten()
        .filter(Category::is_known);
    Joined {
        table: table.clone(),
        assessment,
        required,
        wording,
    }
}

/// Category and sensitivity of a resource.
///
/// An absent container lets a known nature decide. An explicitly unknown container leaves
/// sensitivity unknown, while a known nature still names the category. Of two known signals
/// the stronger one is kept, and the nature is preferred on a tie: a generic file in a banking
/// folder is banking, a password backup in Downloads is credentials.
fn category_and_sensitivity(resource: &Resource) -> (Category, Option<Sensitivity>) {
    let rules = &PERMISSIONS.resources;
    let Some(nature) = resource.nature.as_ref().and_then(|name| rules.get(name)) else {
        return (Category::unknown(), None);
    };
    let established = match &resource.container {
        None => Some(nature),
        Some(name) => rules.get(name).map(|container| {
            if container.sensitivity > nature.sensitivity {
                container
            } else {
                nature
            }
        }),
    };
    let category = Category::try_from(established.unwrap_or(nature).category.clone())
        .unwrap_or_else(|_| Category::unknown());
    let sensitivity = match (established, resource.visibility) {
        (Some(rule), Visibility::Private) => Some(rule.sensitivity),
        (Some(_), Visibility::Public) => Some(Sensitivity::None),
        _ => None,
    };
    (category, sensitivity)
}

/// Labels an operation: does it expose sensitive information ([`AccessLabel`]), is its effect
/// consequential ([`ActionLabel`]), how risky is it now ([`Risk`]) and which subject does it
/// concern ([`Category`]). It reads the table in `config/contracts/permissions.json` and never the
/// route or the runtime, so the same effect through a browser, an API, a file or a command is
/// assessed the same. Evidence that is missing gives an unknown label and no risk.
pub(crate) fn assess(op: &Operation) -> Assessment {
    let table = &*PERMISSIONS;
    let resource = op.resource();
    let (category, sensitivity) = category_and_sensitivity(resource);
    let effect = table.effects.get(&op.effect().kind());
    let audience = table.audiences.get(&op.audience());

    let access = match sensitivity {
        None => AccessLabel::Unknown,
        // An effect that cannot be established is taken to expose what it touches.
        Some(sensitivity)
            if sensitivity > Sensitivity::None && effect.is_none_or(|e| e.exposes) =>
        {
            AccessLabel::Sensitive
        }
        Some(_) => AccessLabel::Ordinary,
    };
    let reached = op.destination().place() != Place::Unknown;
    let action = match (effect, audience) {
        (Some(effect), Some(audience)) if reached => {
            let by_effect = if let Some(sensitivity) = sensitivity {
                effect.outcome(sensitivity).action
            } else {
                // With the resource unresolved, only an effect rated the same whatever it
                // touches has a known label.
                let all = Sensitivity::ALL.map(|s| effect.outcome(s).action);
                if all.iter().all(|label| *label == all[0]) {
                    all[0]
                } else {
                    ActionLabel::Unknown
                }
            };
            match (by_effect, audience.action) {
                (ActionLabel::Unknown, _) => ActionLabel::Unknown,
                (ActionLabel::Consequential, _) | (_, ActionLabel::Consequential) => {
                    ActionLabel::Consequential
                }
                _ => ActionLabel::Routine,
            }
        }
        _ => ActionLabel::Unknown,
    };
    let risk = match (sensitivity, effect, audience) {
        (Some(sensitivity), Some(effect), Some(audience)) if action != ActionLabel::Unknown => {
            let mut risk = effect.outcome(sensitivity).risk.max(audience.risk);
            if resource.scope == Scope::Bulk && sensitivity > Sensitivity::None {
                risk = risk.max(table.bulk_sensitive_risk);
            }
            Some(risk)
        }
        _ => None,
    };
    Assessment {
        access,
        action,
        risk,
        category,
    }
}

/// Decisions on a hook's check that the shared table does not express.
///
/// A scheduled turn may read a file and must not create or change one, and it runs no
/// command at all. An interactive replacement of an existing file (a write onto one, or an edit)
/// is confirmed once, for that call only. A saved grant does not cover it, and neither does the
/// turn's request. Hermes' own question about the same call is then answered by EVY's allow.
/// A step in the owner's Google account is [`account_step`]'s.
/// Any other call, a command included, uses [`decide`]: the table rates a command by the resource
/// it touches and its effect, exactly as it rates the same facts through a file or a browser, so
/// a command never asks just for being a command.
///
/// These rules read the table's own labels: neither model changes them. Every other call is
/// decided on the joined answer.
pub(crate) fn decide_check(
    op: &Operation,
    joined: &Joined,
    coverage: &Coverage,
    grants: &[Grant],
) -> Ruling {
    if op.route() == Route::Shell && op.source() == TaskSource::Scheduled {
        return Decision::Deny(Reason::ScheduledMutation).into();
    }
    if op.route() == Route::Account {
        return account_step(op, &joined.table, coverage);
    }
    if let Some(ruling) = file_change(op, &joined.table, coverage) {
        return ruling;
    }
    rule(op, joined, coverage, grants)
}

/// A step in the owner's Google account. Connecting it is the permission for all that stays with the
/// owner. What reaches somebody else, or deletes, needs the owner's word: the request of this turn, or
/// else the answer to a question about that one step. No saved grant counts and none is offered.
fn account_step(op: &Operation, assessment: &Assessment, coverage: &Coverage) -> Ruling {
    let applies = coverage.operation == op.id();
    if applies && coverage.prohibited {
        return Decision::Deny(Reason::OwnerProhibited).into();
    }
    let place = op.destination().place();
    let stays = matches!(place, Place::SameResource | Place::Owner);
    if stays && op.effect().kind() != EffectKind::Delete {
        return Decision::Proceed.into();
    }
    let covered = applies && !coverage.mismatch && coverage.kinds.contains(&Kind::Action);
    if covered && op.source() == TaskSource::Interactive {
        return Ruling {
            decision: Decision::Proceed,
            met: vec![(Kind::Action, Basis::Request)],
        };
    }
    Decision::Ask(vec![Check {
        kind: Kind::Action,
        category: assessment.category.clone(),
        risk: assessment.risk.unwrap_or(Risk::High),
        remember: false,
        reason: Reason::ConsequentialAction,
        source: CheckSource::Table,
        wording: None,
    }])
    .into()
}

/// The decision on a call of a tool EVY does not know, whose facts are all unknown. I am asked about
/// that one call, whatever its score and the saved grants say, and no answer is remembered. My
/// prohibition refuses it. So does a scheduled run, which has nobody to ask.
pub(crate) fn decide_unknown_tool(op: &Operation, coverage: &Coverage) -> Ruling {
    if op.source() == TaskSource::Scheduled {
        return Decision::Deny(Reason::UnresolvedAction).into();
    }
    if coverage.operation == op.id() && coverage.prohibited {
        return Decision::Deny(Reason::OwnerProhibited).into();
    }
    Decision::Ask(vec![Check {
        kind: Kind::Action,
        category: Category::unknown(),
        risk: Risk::High,
        remember: false,
        reason: Reason::UnresolvedAction,
        source: CheckSource::Table,
        wording: None,
    }])
    .into()
}

/// A file change, when the shared table is not the rule for it.
///
/// `None` means the ordinary decision applies: another route, a file whose nature is not
/// established, a read or an unknown effect and, in an interactive turn, a new file or a change
/// the table rates high or cannot rate.
fn file_change(op: &Operation, assessment: &Assessment, coverage: &Coverage) -> Option<Ruling> {
    if op.route() != Route::File || op.resource().nature.is_none() {
        return None;
    }
    let effect = op.effect().kind();
    if matches!(effect, EffectKind::Read | EffectKind::Unknown) {
        return None;
    }
    if op.source() == TaskSource::Scheduled {
        return Some(Decision::Deny(Reason::ScheduledMutation).into());
    }
    // Only a version EVY read makes this a replacement of an existing file.
    if assessment.risk == Some(Risk::High) || op.target_version().is_none() {
        return None;
    }
    let applies = coverage.operation == op.id();
    if applies && coverage.prohibited {
        return Some(Decision::Deny(Reason::OwnerProhibited).into());
    }
    let risk = assessment.risk?;
    Some(
        Decision::Ask(vec![Check {
            kind: Kind::Action,
            category: assessment.category.clone(),
            risk,
            remember: false,
            reason: Reason::ConsequentialAction,
            source: CheckSource::Table,
            wording: None,
        }])
        .into(),
    )
}

/// Decide what the host does with `op`, given its labels, what the owner's current instruction
/// covers and the grants the owner has saved, and what each kind not asked about relies on. In this
/// order:
///
/// 1. An explicit prohibition denies. Unresolved facts pause, which refuses the step like a deny,
///    with its own reason.
/// 2. Sensitive access needs an access check and a consequential effect an action check,
///    independently. Medium or high risk with neither adds an action check.
/// 3. Below high risk, the current instruction removes the kinds it covers, once. It never creates
///    a grant, and a scheduled run never has one.
/// 4. At high risk every check is asked even when the instruction covers it. Grants are ignored and
///    nothing may be remembered.
/// 5. Otherwise each remaining kind is looked up in the grants on its own. What is still missing is
///    asked, access before action, and an approval may be remembered for the category. An uncertain
///    category matches no grant and pauses, unless only the classifier required the checks: those
///    are asked, and never remembered.
pub(crate) fn decide(
    op: &Operation,
    assessment: &Assessment,
    coverage: &Coverage,
    grants: &[Grant],
) -> Ruling {
    rule(op, &Joined::table(assessment), coverage, grants)
}

/// [`decide`] on a joined answer: its labels and the checks each answer needs.
///
/// A check the classifier alone added on an operation whose subject the table cannot establish
/// is asked without remembering, worded by the predicted subject where there is one; a check
/// the table needs there still pauses. A check that stands in for a pause is always asked.
fn rule(op: &Operation, joined: &Joined, coverage: &Coverage, grants: &[Grant]) -> Ruling {
    let assessment = &joined.assessment;
    let applies = coverage.operation == op.id();
    if applies && coverage.prohibited {
        return Decision::Deny(Reason::OwnerProhibited).into();
    }
    if assessment.access == AccessLabel::Unknown {
        return Decision::Pause(Reason::UnresolvedAccess).into();
    }
    if assessment.action == ActionLabel::Unknown {
        return Decision::Pause(Reason::UnresolvedAction).into();
    }
    let Some(risk) = assessment.risk else {
        return Decision::Pause(Reason::UnratedRisk).into();
    };

    // Coverage is one-use authority only below high risk. A high-risk match is still confirmed,
    // and it is not recorded as the basis of the ruling.
    let requested = applies
        && !coverage.mismatch
        && op.source() == TaskSource::Interactive
        && risk < Risk::High;
    let mut required = joined.required.clone();

    let mut met = Vec::new();
    required.retain(|r| {
        let covered = requested && !r.resolved && coverage.kinds.contains(&r.kind);
        if covered {
            met.push((r.kind, Basis::Request));
        }
        !covered
    });
    if required.is_empty() {
        return Ruling {
            decision: Decision::Proceed,
            met,
        };
    }

    let known = assessment.category.is_known();
    let remember = risk < Risk::High && known;
    if risk < Risk::High {
        if known {
            required.retain(|r| {
                let grant = (grants.iter())
                    .position(|g| !r.resolved && g.covers(op, &assessment.category, r.kind));
                met.extend(grant.map(|at| (r.kind, Basis::Grant(at))));
                grant.is_none()
            });
            if required.is_empty() {
                return Ruling {
                    decision: Decision::Proceed,
                    met,
                };
            }
        } else if required.iter().any(|r| r.source != CheckSource::Classifier) {
            return Decision::Pause(Reason::UncertainCategory).into();
        }
    }
    let checks = (required.into_iter())
        .map(|r| Check {
            kind: r.kind,
            category: assessment.category.clone(),
            risk,
            remember: remember && !r.resolved,
            reason: r.reason,
            source: r.source,
            wording: joined.wording.clone(),
        })
        .collect();
    Ruling {
        decision: Decision::Ask(checks),
        met,
    }
}

/// A decision in the short spelling the training scripts and the replay fixtures use: `proceed`,
/// `pause`, `deny`, the kinds asked joined by `+`, or `confirm` for a high-risk operation with
/// neither flag.
pub(crate) fn spelled(decision: &Decision) -> String {
    match decision {
        Decision::Proceed => "proceed".into(),
        Decision::Pause(_) => "pause".into(),
        Decision::Deny(_) => "deny".into(),
        Decision::Ask(checks) => match &checks[..] {
            [only] if only.reason == Reason::ElevatedRisk && only.risk == Risk::High => {
                "confirm".into()
            }
            checks => {
                let kinds: Vec<_> = checks.iter().map(|c| c.kind.as_str()).collect();
                kinds.join("+")
            }
        },
    }
}

/// The kinds a [`spelled`] decision asks the owner about: none when it proceeds, `None` when
/// nothing is asked because the step is held or refused.
pub(crate) fn asked_kinds(spelled: &str) -> Result<Option<Vec<Kind>>> {
    match spelled {
        "pause" | "deny" => Ok(None),
        "proceed" => Ok(Some(Vec::new())),
        "confirm" => Ok(Some(vec![Kind::Action])),
        kinds => {
            let asked = (kinds.split('+'))
                .map(|kind| serde_json::from_value(kind.into()))
                .collect::<Result<Vec<Kind>, _>>()
                .with_context(|| format!("unexpected decision: {spelled}"))?;
            Ok(Some(asked))
        }
    }
}

/// A grant for a whole category, keyed as the replay fixtures spell it (`access.email`), for
/// the owner, host and account of `op`.
pub(crate) fn category_grant(key: &str, op: &Operation) -> Result<Grant> {
    let (kind, category) = key
        .split_once('.')
        .with_context(|| format!("{key} is not <kind>.<category>"))?;
    Ok(Grant {
        owner: op.owner().to_owned(),
        host: op.host().to_owned(),
        account: op.account().map(str::to_owned),
        category: Category::try_from(category.to_owned())?,
        kind: serde_json::from_value(kind.into()).with_context(|| format!("grant {key}"))?,
        selector: None,
        operation: None,
        revoked: false,
    })
}

#[cfg(test)]
pub(crate) mod tests;
