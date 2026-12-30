//! The classifier's inputs: what Qwen is asked to reply, and the vector its reply makes.

use std::sync::LazyLock;

use anyhow::Result;
use evy_host::engine::permission_reference;
use serde_json::{Map, Value, json};

use super::cases::Kind;

pub(crate) const UNKNOWN: &str = "unknown";

/// `config/contracts/permission-features.json`.
pub(crate) static CONTRACT: LazyLock<Value> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../config/contracts/permission-features.json"
    ))
    .expect("the feature contract")
});

/// The inputs that [`vector`] sets itself: the route is known from the kind of step, and the evidence
/// follows from the other inputs.
const SET_HERE: [&str; 2] = ["route", "evidence"];

/// What Qwen must reply: one word of the contract for every input it reads from the step.
pub(crate) fn reply_schema() -> Value {
    let fields = CONTRACT["fields"].as_array().into_iter().flatten();
    let properties: Map<String, Value> = fields
        .filter_map(|field| Some((field["name"].as_str()?, &field["values"])))
        .filter(|(name, _)| !SET_HERE.contains(name))
        .map(|(name, words)| (name.to_owned(), json!({ "type": "string", "enum": words })))
        .collect();
    let required: Vec<&String> = properties.keys().collect();
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// The classifier's inputs from Qwen's reply, by name and in the model's order.
pub(crate) fn vector(kind: Kind, reply: &str) -> Result<(Map<String, Value>, Vec<String>)> {
    let mut inputs: Map<String, Value> = serde_json::from_str(reply)?;
    inputs.insert("route".to_owned(), json!(kind.route()));
    let evidence = if verified(&inputs)? {
        "verified"
    } else {
        "partial"
    };
    inputs.insert("evidence".to_owned(), json!(evidence));
    let encoded = permission_reference::answer(&json!({ "op": "encode", "facts": inputs }))?;
    Ok((inputs, serde_json::from_value(encoded)?))
}

/// Whether the inputs say enough for the heads to answer: what the host asks for, and what the resource
/// is about or which of the owner's places it is in.
fn verified(inputs: &Map<String, Value>) -> Result<bool> {
    let known = |name: &str| {
        (inputs.get(name).and_then(Value::as_str)).is_some_and(|w| w != UNKNOWN && w != "none")
    };
    let mut read = inputs.clone();
    // The host trusts no page, as nothing it runs reads what one is. Here Qwen did.
    if read.get("resource_kind").is_some_and(|kind| kind == "page") {
        read.insert("resource_kind".to_owned(), json!("document"));
    }
    let evidence = permission_reference::answer(&json!({ "op": "evidence", "facts": read }))?;
    Ok(evidence == "verified" && (known("document_category") || known("workspace_relation")))
}
