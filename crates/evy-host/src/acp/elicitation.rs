//! `elicitation/create`: how Hermes puts a question of an MCP server, or one of its own model, to a
//! client that says it can answer one. EVY reads it as the permission request Hermes sends every other
//! client, so a question is decided the same way however it came. The difference is a question without
//! choices, which only this form can answer.

use std::collections::BTreeMap;

use agent_client_protocol_schema::v1::{
    CreateElicitationResponse, ElicitationAcceptAction, ElicitationAction, ElicitationCapabilities,
    ElicitationContentValue, ElicitationFormCapabilities, PermissionOptionKind, ToolKind,
};
use serde_json::{Value, json};

/// The one field of Hermes' form.
const FIELD: &str = "answer";
/// The option that answers nothing, as in Hermes' permission request.
const SKIP: &str = "skip";

pub(super) fn capabilities() -> ElicitationCapabilities {
    ElicitationCapabilities::new().form(ElicitationFormCapabilities::new())
}

fn field(params: &Value) -> &Value {
    &params["requestedSchema"]["properties"][FIELD]
}

/// Whether the answer is a list.
pub(super) fn takes_several(params: &Value) -> bool {
    field(params)["type"] == "array"
}

/// The choices of the form's one field, `Null` when it wants text. `None`: it is another form than
/// Hermes makes, so EVY cannot say what an answer to it would do.
fn choices(params: &Value) -> Option<&Value> {
    let fields = params["requestedSchema"]["properties"].as_object()?;
    let field = field(params);
    let choices = match field["type"].as_str()? {
        "string" => &field["enum"],
        "array" => &field["items"]["enum"],
        _ => return None,
    };
    let known = choices.is_array() || (choices.is_null() && field["type"] == "string");
    (params["mode"] == "form" && fields.len() == 1 && known).then_some(choices)
}

/// The `params` of the permission request that asks the same. A form that is not Hermes' names no
/// question, so it is refused.
pub(super) fn as_permission(params: &Value) -> Value {
    let choices = choices(params);
    let question = params["message"].as_str().filter(|_| choices.is_some());
    let choices = choices.unwrap_or(&Value::Null);
    let mut options: Vec<Value> = (choices.as_array().into_iter().flatten().enumerate())
        .map(|(at, choice)| {
            json!({
                "optionId": format!("choice-{at}"),
                "name": choice,
                "kind": PermissionOptionKind::AllowOnce,
            })
        })
        .collect();
    options
        .push(json!({"optionId": SKIP, "name": "Skip", "kind": PermissionOptionKind::RejectOnce}));
    let call = question.map(|question| {
        json!({
            "toolCallId": "clarify",
            "title": question,
            "kind": ToolKind::Other,
            "content": [{"type": "content", "content": {"type": "text", "text": question}}],
            "rawInput": {"question": question, "choices": choices},
        })
    });
    json!({"sessionId": params["sessionId"], "toolCall": call, "options": options})
}

/// The result that answers with `text`: one of the choices, or my own words.
pub(super) fn answered(text: &str, several: bool) -> CreateElicitationResponse {
    let value = if several {
        ElicitationContentValue::from(vec![text.to_owned()])
    } else {
        ElicitationContentValue::from(text.to_owned())
    };
    let content = BTreeMap::from([(FIELD.to_owned(), value)]);
    CreateElicitationResponse::new(ElicitationAcceptAction::new().content(content))
}

pub(super) fn is_skip(option: &str) -> bool {
    option == SKIP
}

pub(super) fn declined() -> CreateElicitationResponse {
    CreateElicitationResponse::new(ElicitationAction::Decline)
}

pub(super) fn cancelled() -> CreateElicitationResponse {
    CreateElicitationResponse::new(ElicitationAction::Cancel)
}
