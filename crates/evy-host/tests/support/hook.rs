//! The permission route as a runtime's hook uses it, for the tests that stand in for one.

use evy_contracts::Verb;
use evy_host::runtime::endpoints::HookEndpoint;
use evy_host::runtime::fake::hook_post;
use serde_json::{Value, json};

#[derive(Clone)]
pub(crate) struct Hook {
    pub(crate) endpoint: HookEndpoint,
    pub(crate) session: String,
}

impl Hook {
    /// The status and the JSON answer (`Null` when there is none).
    pub(crate) async fn post(&self, body: &Value) -> reqwest::Result<(u16, Value)> {
        hook_post(&self.endpoint, body).await
    }

    pub(crate) fn check_body(&self, call_id: &str, call: &Value) -> Value {
        json!({
            "verb": Verb::Check,
            "session_id": self.session,
            "tool_call_id": call_id,
            "tool": call["tool"],
            "arguments": call["arguments"],
        })
    }
}

/// The report of the call `allow` let run.
pub(crate) fn report_body(allow: &Value, outcome: &Value, result: Option<&str>) -> Value {
    let mut body = json!({
        "verb": Verb::Report,
        "operation": allow["operation"],
        "outcome": outcome,
    });
    if let Some(result) = result {
        body["result"] = result.into();
    }
    body
}
