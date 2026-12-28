//! What a tool's server answered, from what a runtime's hook reports of the call.

use evy_contracts::PREFLIGHT;
use evy_contracts::runtime_names::ResultEnvelope;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

/// The answer of a tool's server in the `result` a hook reports, which is JSON: its structured content.
/// With the `envelope` of a runtime that keeps only the text of an answer that has both, that text too,
/// which says the same.
pub(super) fn reported_answer<T: DeserializeOwned>(
    result: &str,
    envelope: Option<&ResultEnvelope>,
) -> Option<T> {
    let mut reported: Map<String, Value> = serde_json::from_str(result).ok()?;
    let structured = reported.remove(&PREFLIGHT.report.structured_content);
    let answer = match structured.filter(|answer| !answer.is_null()) {
        Some(structured) => structured,
        None => match reported.remove(&envelope?.result)? {
            Value::String(text) => serde_json::from_str(&text).ok()?,
            value => value,
        },
    };
    serde_json::from_value(answer).ok()
}
