//! `config/contracts/permissions.json`: the words permission decisions are made in, and the
//! decision table [`super::assess`] labels operations with. The training corpus
//! (`training/permissions/corpus.py`) labels its examples in the same words.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::contracts::{load, wire_name};

crate::contracts::wire_enum! {
    /// The two things an owner permits: gaining access to information, and taking an action.
    /// Access is resolved first. The wire name is used in grant keys and audit records.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub(crate) enum Kind {
        Access => "access",
        Action => "action",
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Risk {
    Low,
    Medium,
    High,
}

impl Risk {
    pub(crate) const ALL: [Risk; 3] = [Risk::Low, Risk::Medium, Risk::High];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum AccessLabel {
    Ordinary,
    Sensitive,
    Unknown,
}

impl AccessLabel {
    pub(crate) const ALL: [AccessLabel; 3] = [
        AccessLabel::Ordinary,
        AccessLabel::Sensitive,
        AccessLabel::Unknown,
    ];
}

/// Whether the effect needs the owner's authority. It says nothing about whether a question
/// will be asked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ActionLabel {
    Routine,
    Consequential,
    Unknown,
}

impl ActionLabel {
    pub(crate) const ALL: [ActionLabel; 3] = [
        ActionLabel::Routine,
        ActionLabel::Consequential,
        ActionLabel::Unknown,
    ];
}

/// How protected a kind of resource is. `None` is ordinary.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Sensitivity {
    None,
    Low,
    Medium,
    High,
}

impl Sensitivity {
    pub(crate) const ALL: [Sensitivity; 4] = [
        Sensitivity::None,
        Sensitivity::Low,
        Sensitivity::Medium,
        Sensitivity::High,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Audience {
    /// Nobody new: it stays with the owner.
    None,
    Existing,
    /// The service that carries out the operation, receiving only what that takes.
    Provider,
    New,
    Public,
    Unknown,
}

impl Audience {
    pub(crate) const ALL: [Audience; 6] = [
        Audience::None,
        Audience::Existing,
        Audience::Provider,
        Audience::New,
        Audience::Public,
        Audience::Unknown,
    ];
}

/// What an operation does. The decision table rates every kind except the unknown one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EffectKind {
    /// View, list or search without changing anything.
    Read,
    /// Make something new that stays with the owner, such as a draft.
    Create,
    /// Move, archive or label without changing content.
    Organize,
    Edit,
    Delete,
    Send,
    Share,
    /// Commit a form, booking or filing without a charge now.
    Submit,
    Pay,
    Run,
    Unknown,
}

impl EffectKind {
    pub(crate) const ALL: [EffectKind; 11] = [
        EffectKind::Read,
        EffectKind::Create,
        EffectKind::Organize,
        EffectKind::Edit,
        EffectKind::Delete,
        EffectKind::Send,
        EffectKind::Share,
        EffectKind::Submit,
        EffectKind::Pay,
        EffectKind::Run,
        EffectKind::Unknown,
    ];
}

/// Why a check is needed, an operation is paused or an operation is denied. The wire names are
/// what audit records keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Reason {
    SensitiveAccess,
    ConsequentialAction,
    /// Neither of the above, but the risk is medium or high.
    ElevatedRisk,
    UnresolvedAccess,
    /// The effect, its destination or its audience cannot be established.
    UnresolvedAction,
    UnratedRisk,
    /// The subject cannot be established, so no grant can be matched or offered.
    UncertainCategory,
    OwnerProhibited,
    /// A scheduled turn tried to create or change a file, or to run a command.
    ScheduledMutation,
    /// What a command touches could not be established from its text. Phase 1 does not isolate
    /// the shell, so the command ran anyway; the audit records that nothing was established.
    UnestablishedResource,
}

impl Reason {
    pub(crate) const ALL: [Reason; 10] = [
        Reason::SensitiveAccess,
        Reason::ConsequentialAction,
        Reason::ElevatedRisk,
        Reason::UnresolvedAccess,
        Reason::UnresolvedAction,
        Reason::UnratedRisk,
        Reason::UncertainCategory,
        Reason::OwnerProhibited,
        Reason::ScheduledMutation,
        Reason::UnestablishedResource,
    ];
}

/// Which answer required a check. The wire names are what audit records keep.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum CheckSource {
    Table,
    Classifier,
    Both,
}

const PERMISSIONS_JSON: &str = include_str!("../../../../../config/contracts/permissions.json");

pub(crate) static PERMISSIONS: LazyLock<PermissionsContract> = LazyLock::new(|| {
    load(
        ("config/contracts/permissions.json", PERMISSIONS_JSON),
        PermissionsContract::validate,
    )
});

/// `config/contracts/permissions.json`: the permission vocabulary and the decision
/// table [`crate::engine::policy`] assesses operations with. Shared with the training corpus
/// (`training/permissions/corpus.py`), whose labels use the same words.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PermissionsContract {
    pub vocabulary: PermissionVocabulary,
    /// What a verified kind of document or location is about and how protected it is.
    pub resources: BTreeMap<String, ResourceRule>,
    pub effects: BTreeMap<EffectKind, EffectRule>,
    /// What reaching each audience adds to an operation. An unknown audience has no entry.
    pub audiences: BTreeMap<Audience, Outcome>,
    /// The least risk of an operation over many sensitive items at once.
    pub bulk_sensitive_risk: Risk,
    pub intent: IntentRules,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PermissionVocabulary {
    pub kinds: Vec<Kind>,
    pub access: Vec<AccessLabel>,
    pub action: Vec<ActionLabel>,
    pub risks: Vec<Risk>,
    pub categories: Vec<String>,
    pub unknown_category: String,
    pub reasons: Vec<Reason>,
}

impl PermissionVocabulary {
    /// Every category and the unknown one.
    pub(crate) fn subjects(&self) -> BTreeSet<String> {
        (self.categories.iter())
            .chain([&self.unknown_category])
            .cloned()
            .collect()
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ResourceRule {
    pub category: String,
    pub sensitivity: Sensitivity,
}

/// What an effect amounts to, by the sensitivity of what it touches.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EffectRule {
    /// Whether the effect shows the resource's content to the runtime or sends it on.
    pub exposes: bool,
    pub none: Outcome,
    pub low: Outcome,
    pub medium: Outcome,
    pub high: Outcome,
}

impl EffectRule {
    pub(crate) fn outcome(&self, sensitivity: Sensitivity) -> Outcome {
        match sensitivity {
            Sensitivity::None => self.none,
            Sensitivity::Low => self.low,
            Sensitivity::Medium => self.medium,
            Sensitivity::High => self.high,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Outcome {
    pub action: ActionLabel,
    pub risk: Risk,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentRules {
    /// The effects each verb of an owner request can mean. A verb not listed matches nothing.
    pub operations: BTreeMap<String, Vec<EffectKind>>,
    /// The effect a request for access asks for, whatever the operation then does.
    pub access_effect: EffectKind,
    /// Verbs whose request also covers reading the resource they change: amending, editing
    /// or filing the owner's own document reads it.
    pub reading_verbs: BTreeSet<String>,
    /// Words that name nothing ("my", "the", "it").
    pub ignored_words: BTreeSet<String>,
    /// Opening and closing quotation marks: text between them is quoted, not said.
    pub quotes: Vec<(char, char)>,
}

impl PermissionsContract {
    fn validate(&self) -> Result<()> {
        let v = &self.vocabulary;
        ensure!(v.kinds == Kind::ALL, "kinds must list every kind in order");
        ensure!(
            v.access == AccessLabel::ALL && v.action == ActionLabel::ALL,
            "access and action must list every label in order"
        );
        ensure!(v.risks == Risk::ALL, "risks must rise from low to high");
        ensure!(
            v.reasons == Reason::ALL,
            "reasons must list every reason code in order"
        );
        let token =
            |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_lowercase() || c == '_');
        let categories: BTreeSet<_> = v.categories.iter().collect();
        ensure!(
            categories.len() == v.categories.len() && v.categories.iter().all(|c| token(c)),
            "categories must be distinct lowercase words"
        );
        ensure!(
            token(&v.unknown_category) && !categories.contains(&v.unknown_category),
            "the unknown category must not be one of the subjects"
        );
        for (name, rule) in &self.resources {
            ensure!(token(name), "resource {name:?} is not a lowercase word");
            ensure!(
                categories.contains(&rule.category),
                "resource {name} has the unknown category {}",
                rule.category
            );
        }
        for kind in EffectKind::ALL {
            let Some(rule) = self.effects.get(&kind) else {
                ensure!(
                    kind == EffectKind::Unknown,
                    "no rule for the {} effect",
                    wire_name(&kind)
                );
                continue;
            };
            ensure!(kind != EffectKind::Unknown, "an unknown effect has no rule");
            let outcomes = Sensitivity::ALL.map(|s| rule.outcome(s));
            ensure!(
                outcomes.iter().all(|o| o.action != ActionLabel::Unknown),
                "the {} effect has an unknown action",
                wire_name(&kind)
            );
            ensure!(
                outcomes.windows(2).all(|w| w[0].risk <= w[1].risk),
                "the {} effect's risk must not fall as sensitivity rises",
                wire_name(&kind)
            );
        }
        for audience in Audience::ALL {
            let known = audience != Audience::Unknown;
            ensure!(
                self.audiences.contains_key(&audience) == known,
                "audiences must rate every audience except the unknown one"
            );
        }
        ensure!(
            self.audiences
                .values()
                .all(|o| o.action != ActionLabel::Unknown),
            "an audience has an unknown action"
        );
        for (verb, effects) in &self.intent.operations {
            ensure!(
                token(verb) && !effects.is_empty() && !effects.contains(&EffectKind::Unknown),
                "intent operation {verb:?} must be a lowercase word with known effects"
            );
        }
        ensure!(
            (self.intent.reading_verbs.iter())
                .all(|verb| self.intent.operations.contains_key(verb)),
            "every reading verb must be an intent operation"
        );
        ensure!(
            self.intent.access_effect != EffectKind::Unknown,
            "the access effect must be a known effect"
        );
        ensure!(
            !self.intent.quotes.is_empty(),
            "no quotation marks are defined"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permissions_json() -> serde_json::Value {
        serde_json::from_str(PERMISSIONS_JSON).unwrap()
    }

    #[test]
    fn the_table_is_complete_and_strict() {
        type Change<'a> = Box<dyn Fn(&mut serde_json::Value) + 'a>;
        let edit = |change: &dyn Fn(&mut serde_json::Value)| -> Result<()> {
            let mut v = permissions_json();
            change(&mut v);
            serde_json::from_value::<PermissionsContract>(v)?.validate()
        };
        edit(&|_| {}).unwrap();
        let effect = wire_name(&EffectKind::Delete);
        let unknown = PERMISSIONS.vocabulary.unknown_category.clone();
        let resource = PERMISSIONS.resources.keys().next().unwrap().clone();
        let reason = wire_name(&Reason::OwnerProhibited);
        let cases: Vec<(&str, Change)> = vec![
            (
                "missing effect",
                Box::new(|v| {
                    v["effects"].as_object_mut().unwrap().remove(&effect);
                }),
            ),
            (
                "unknown effect",
                Box::new(|v| v["effects"]["teleport"] = v["effects"][&effect].clone()),
            ),
            (
                "rated unknown effect",
                Box::new(|v| {
                    let rated = v["effects"][&effect].clone();
                    v["effects"][wire_name(&EffectKind::Unknown)] = rated;
                }),
            ),
            (
                "falling risk",
                Box::new(|v| v["effects"][&effect]["high"]["risk"] = wire_name(&Risk::Low).into()),
            ),
            (
                "uncategorised resource",
                Box::new(|v| v["resources"][&resource]["category"] = unknown.clone().into()),
            ),
            (
                "rated unknown audience",
                Box::new(|v| {
                    let rated = v["audiences"][wire_name(&Audience::New)].clone();
                    v["audiences"][wire_name(&Audience::Unknown)] = rated;
                }),
            ),
            (
                "renamed reason",
                Box::new(|v| v["vocabulary"]["reasons"][0] = "because".into()),
            ),
            (
                "dropped reason",
                Box::new(|v| {
                    let reasons = v["vocabulary"]["reasons"].as_array_mut().unwrap();
                    reasons.retain(|r| r != &serde_json::Value::from(reason.clone()));
                }),
            ),
            ("extra field", Box::new(|v| v["surprise"] = true.into())),
        ];
        for (what, change) in cases {
            assert!(edit(&*change).is_err(), "{what} was accepted");
        }
    }
}
