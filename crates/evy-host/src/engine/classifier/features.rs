//! The ordered classifier input, shared with `training/permissions/features.py` through
//! `config/contracts/permission-features.json`.
//!
//! Strict by design: a key outside the contract (a label, a grant, the owner's words, a service
//! name) or a value outside a field's vocabulary is rejected. A fact
//! the adapter did not supply takes the field's declared `missing` value, never a guess. The
//! output order always comes from the contract, whatever order the facts arrive in.

use anyhow::{Result, bail};
use serde_json::{Map, Value};

use crate::contracts::PERMISSION_FEATURES;

/// Feature names in model order.
pub(crate) fn columns() -> impl Iterator<Item = &'static str> {
    PERMISSION_FEATURES.fields.iter().map(|f| f.name.as_str())
}

/// Class order of one head (`access`, `action`, `risk` or `category`).
pub(crate) fn classes(target: &str) -> Option<&'static [String]> {
    PERMISSION_FEATURES
        .targets
        .iter()
        .find(|t| t.name == target)
        .map(|t| t.classes.as_slice())
}

/// Project verified facts onto the ordered categorical vector.
pub(crate) fn encode(facts: &Map<String, Value>) -> Result<Vec<String>> {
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

#[cfg(test)]
mod tests {
    use std::sync::LazyLock;

    use serde::Deserialize;

    use super::*;

    /// `config/fixtures/host/permission-features.json`, also read by the Python tests.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Fixture {
        examples: Vec<Example>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Example {
        name: String,
        features: Map<String, Value>,
        vector: Vec<String>,
        /// Grant state is not a feature: examples that differ only here encode identically.
        #[serde(default)]
        #[allow(dead_code)]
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
    fn rust_encodes_like_python() {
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
    fn grants_never_change_the_vector() {
        assert_eq!(example("grant_none").vector, example("grant_exact").vector);
    }

    #[test]
    fn verified_effects_differ_and_withheld_ones_do_not() {
        assert_ne!(
            example("continue_departures").vector,
            example("continue_booking").vector
        );
        assert_eq!(
            example("continue_departures_withheld").vector,
            example("continue_booking_withheld").vector
        );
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

    #[test]
    fn every_head_has_its_classes() {
        for target in ["access", "action", "risk", "category"] {
            assert!(classes(target).is_some_and(|c| !c.is_empty()), "{target}");
        }
    }
}
