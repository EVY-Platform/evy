//! What the strings of a recipe may name.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Result, ensure};
use serde_json::Value;

use crate::disk::path_text;

#[derive(Clone, Debug)]
pub(super) struct Values {
    pairs: Vec<(String, String)>,
}

impl Values {
    /// `inputs` win over toolchain values of the same name. `{NAME|short}` is the first `short_chars`
    /// characters of `{NAME}`.
    pub(super) fn new(
        toolchain_values: &BTreeMap<String, String>,
        inputs: &BTreeMap<String, String>,
        short_chars: usize,
        root: &Path,
    ) -> Result<Values> {
        let mut known: BTreeMap<String, String> = toolchain_values.clone();
        known.insert("root".to_owned(), path_text(root)?.to_owned());
        known.extend(inputs.clone());
        // Inputs may name each other; each pass resolves one more level.
        for _ in 0..=inputs.len() {
            let snapshot: Vec<(String, String)> =
                known.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            for value in known.values_mut() {
                *value = fill_pairs(value, &snapshot);
            }
        }
        let shorts: Vec<(String, String)> = known
            .iter()
            .map(|(k, v)| (format!("{k}|short"), v.chars().take(short_chars).collect()))
            .collect();
        let mut pairs: Vec<(String, String)> = known.into_iter().collect();
        pairs.extend(shorts);
        let values = Values { pairs };
        for value in &values.pairs {
            values.check_filled(&value.1)?;
        }
        Ok(values)
    }

    pub(super) fn fill(&self, template: &str) -> Result<String> {
        let text = fill_pairs(template, &self.pairs);
        self.check_filled(&text)?;
        Ok(text)
    }

    fn check_filled(&self, text: &str) -> Result<()> {
        for (name, _) in &self.pairs {
            ensure!(
                !text.contains(&format!("{{{name}}}")),
                "{text:?} still names {{{name}}}"
            );
        }
        Ok(())
    }

    pub(super) fn fill_json(&self, value: &Value) -> Result<Value> {
        Ok(match value {
            Value::String(text) => Value::String(self.fill(text)?),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|v| self.fill_json(v))
                    .collect::<Result<_>>()?,
            ),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| Ok((k.clone(), self.fill_json(v)?)))
                    .collect::<Result<_>>()?,
            ),
            other => other.clone(),
        })
    }
}

fn fill_pairs(template: &str, pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .fold(template.to_owned(), |text, (name, value)| {
            text.replace(&format!("{{{name}}}"), value)
        })
}
