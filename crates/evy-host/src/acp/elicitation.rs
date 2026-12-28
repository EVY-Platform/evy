//! `elicitation/create`: how Hermes puts a question of an MCP server, or one of its own model, to a
//! client that says it can answer one. [`super::permission`] makes of it what it makes of the permission
//! request Hermes sends every other client, so a question is decided the same way however it came. The
//! difference is a question without choices, which only this form can answer.

use std::collections::BTreeMap;

use agent_client_protocol_schema::v1::{
    CreateElicitationResponse, ElicitationAcceptAction, ElicitationAction, ElicitationCapabilities,
    ElicitationContentValue, ElicitationFormCapabilities,
};
use serde_json::Value;

/// The one field of Hermes' form.
const FIELD: &str = "answer";
/// The option that answers nothing, as in Hermes' permission request.
pub(super) const SKIP: &str = "skip";

/// A form as Hermes makes it.
pub(super) struct Form<'a> {
    pub session: &'a str,
    pub question: &'a str,
    /// `None`: it wants text.
    pub choices: Option<Vec<&'a str>>,
}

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

impl<'a> Form<'a> {
    /// `Err` says why EVY cannot tell what an answer to it would do. The text is safe to log.
    pub(super) fn of(params: &'a Value) -> Result<Form<'a>, &'static str> {
        let fields = params["requestedSchema"]["properties"].as_object();
        if params["mode"] != "form" || fields.is_none_or(|fields| fields.len() != 1) {
            return Err("it is not a form with one field");
        }
        let field = field(params);
        let choices = match field["type"].as_str() {
            Some("string") if field["enum"].is_null() => None,
            Some("string") => Some(&field["enum"]),
            Some("array") => Some(&field["items"]["enum"]),
            _ => return Err("its field is neither text nor a choice"),
        };
        let texts = |choices: &'a Value| -> Option<Vec<&'a str>> {
            choices.as_array()?.iter().map(Value::as_str).collect()
        };
        Ok(Form {
            session: params["sessionId"].as_str().ok_or("it names no session")?,
            question: params["message"].as_str().ok_or("it asks nothing")?,
            choices: match choices {
                Some(choices) => Some(texts(choices).ok_or("its choices are not a list of texts")?),
                None => None,
            },
        })
    }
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
