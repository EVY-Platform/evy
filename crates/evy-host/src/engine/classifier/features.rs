//! The ordered classifier input of `config/contracts/permission-features.json`. The training
//! scripts encode through [`super::reference`].
//!
//! Strict by design: a key outside the contract (a label, a grant, the owner's words, a service
//! name) or a value outside a field's vocabulary is rejected. A fact the adapter did not supply
//! takes the field's declared `missing` value, never a guess.

use std::collections::BTreeSet;
use std::sync::LazyLock;

use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Map, Value};

use crate::contracts::load;

/// Feature names in model order.
pub(super) fn columns() -> impl Iterator<Item = &'static str> {
    PERMISSION_FEATURES.fields.iter().map(|f| f.name.as_str())
}

/// Class order of one head (`access`, `action`, `risk` or `category`).
pub(super) fn classes(target: &str) -> Option<&'static [String]> {
    PERMISSION_FEATURES
        .targets
        .iter()
        .find(|t| t.name == target)
        .map(|t| t.classes.as_slice())
}

pub(super) fn encode(facts: &Map<String, Value>) -> Result<Vec<String>> {
    let fields = &PERMISSION_FEATURES.fields;
    if let Some(extra) = facts
        .keys()
        .find(|key| !fields.iter().any(|f| &f.name == *key))
    {
        bail!("out-of-contract feature: {extra}");
    }
    fields
        .iter()
        .map(|field| {
            let value = match facts.get(&field.name) {
                None => field.missing.as_str(),
                Some(Value::String(value)) => value.as_str(),
                Some(_) => bail!("{} must be a word", field.name),
            };
            if !field.values.iter().any(|v| v == value) {
                bail!("{} has a value outside its vocabulary", field.name);
            }
            Ok(value.to_owned())
        })
        .collect()
}

const FEATURES_JSON: &str =
    include_str!("../../../../../config/contracts/permission-features.json");
pub(crate) static PERMISSION_FEATURES: LazyLock<PermissionFeaturesContract> = LazyLock::new(|| {
    load(
        ("config/contracts/permission-features.json", FEATURES_JSON),
        PermissionFeaturesContract::validate,
    )
});

/// `config/contracts/permission-features.json`: the ordered classifier inputs and the class order
/// of each of the four heads, shared with `training/permissions/features.py`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PermissionFeaturesContract {
    pub fields: Vec<FeatureField>,
    pub targets: Vec<FeatureTarget>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FeatureField {
    pub name: String,
    /// Every input is categorical; deserialising rejects any other type.
    #[serde(rename = "type")]
    pub kind: FeatureKind,
    #[allow(dead_code, reason = "provenance, audited by the training pipeline")]
    pub producer: String,
    pub values: Vec<String>,
    /// The value an absent fact takes. Absent evidence is never the same as verified absence.
    pub missing: String,
}

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub(crate) enum FeatureKind {
    Categorical,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FeatureTarget {
    pub name: String,
    pub classes: Vec<String>,
}

impl PermissionFeaturesContract {
    fn validate(&self) -> Result<()> {
        let mut names = BTreeSet::new();
        for field in &self.fields {
            ensure!(names.insert(&field.name), "{} is repeated", field.name);
            let values: BTreeSet<_> = field.values.iter().collect();
            ensure!(
                values.len() == field.values.len(),
                "{} repeats a value",
                field.name
            );
            ensure!(
                values.contains(&field.missing),
                "{} cannot represent a missing fact",
                field.name
            );
        }
        let mut targets = BTreeSet::new();
        for target in &self.targets {
            ensure!(targets.insert(&target.name), "{} is repeated", target.name);
            let classes: BTreeSet<_> = target.classes.iter().collect();
            ensure!(
                !classes.is_empty() && classes.len() == target.classes.len(),
                "{} has no classes or repeats one",
                target.name
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `config/fixtures/host/permission-features.json`, also read by the Python tests.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        examples: Vec<Example>,
        /// Read by the `projection` tests.
        #[serde(rename = "projections")]
        _projections: serde::de::IgnoredAny,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Example {
        name: String,
        features: Map<String, Value>,
        vector: Vec<String>,
        /// Grant state is not a feature: examples that differ only here encode identically.
        #[serde(default)]
        #[allow(dead_code, reason = "deserialized only to accept the fixture field")]
        grant: Option<String>,
    }

    static FX: LazyLock<Fixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!(
            "../../../../../config/fixtures/host/permission-features.json"
        ))
        .unwrap()
    });

    fn example(name: &str) -> &'static Example {
        FX.examples.iter().find(|e| e.name == name).unwrap()
    }

    #[test]
    fn examples_encode_to_their_vectors() {
        for example in &FX.examples {
            assert_eq!(
                encode(&example.features).unwrap(),
                example.vector,
                "{}",
                example.name
            );
        }
    }

    #[test]
    fn leaks_and_unknown_values_are_rejected() {
        let base = |name: &str| example(name).features.clone();
        for target in PERMISSION_FEATURES.targets.iter().map(|t| &t.name) {
            let mut leaked = base("tax_return");
            leaked.insert(target.clone(), Value::String(String::new()));
            assert!(encode(&leaked).is_err(), "{target} leaked");
        }
        let mut odd = base("tax_return");
        let first = columns().next().unwrap().to_owned();
        odd.insert(first.clone(), Value::String(format!("{first}{first}")));
        assert!(encode(&odd).is_err());
    }
}
