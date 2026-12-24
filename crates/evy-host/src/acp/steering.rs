//! Steering the turn in hand, in the two forms agents have. ACP v1 has none of its own.
//!
//! One is the extension method `_session/steering`, which answers what became of the message. The
//! other is a second `session/prompt` in the session of the one in flight ([`Steer`]), whose answer
//! is only a line of text.

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

/// Whether an agent's `initialize` result offers `_session/steering`.
pub(super) fn advertised(initialize: &Value) -> bool {
    initialize["_meta"]["steering"]["supported"] == true
}

/// The params of `_session/steering`. `promptRequired` asks the agent not to start a turn with the
/// message when none runs.
pub(super) fn request(session_id: &str, text: &str) -> Value {
    json!({
        "sessionId": session_id,
        "prompt": [{"type": "text", "text": text}],
        "_meta": {"steering": {"idleBehavior": "promptRequired"}},
    })
}

/// What `_session/steering` answers.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum Outcome {
    Injected,
    PromptRequired,
    Failed,
    #[serde(other)]
    Unknown,
}

impl Outcome {
    pub(super) fn of(result: &Value) -> Outcome {
        Outcome::deserialize(&result["outcome"]).unwrap_or(Outcome::Unknown)
    }
}

/// A steering message sent as a second `session/prompt`, until it is known what became of it.
pub(super) struct Steer<Event> {
    pub(super) session_id: String,
    /// How the message starts that says the running turn has it.
    pub(super) notice: String,
    /// The stream of the message's own prompt, should the agent run it as one.
    pub(super) events: mpsc::UnboundedSender<Event>,
    pub(super) answer: oneshot::Sender<Answer>,
}

impl<Event> Steer<Event> {
    pub(super) fn noticed(&self, session_id: &str, text: &str) -> bool {
        self.session_id == session_id && text.starts_with(&self.notice)
    }
}

/// What became of a [`Steer`].
pub(super) enum Answer {
    Taken,
    /// The agent runs it as its next prompt.
    Held,
    /// The agent answered something else.
    Unconfirmed,
}
