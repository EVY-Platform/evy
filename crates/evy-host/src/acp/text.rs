//! What an agent says: the text of its reply and of its thinking.

use serde_json::Value;

use super::{Dispatcher, TurnEvent};
use crate::config::Component;
use crate::text::clip;

impl Dispatcher {
    /// A chunk of `kind` as the reply or as thinking. pi-acp sends what an extension of Pi tells
    /// the user as a chunk of the reply too, marked in its `_meta`. The model did not say that, so
    /// it goes to the log.
    pub(super) fn text_chunk(&self, kind: &str, update: &Value) -> Option<TurnEvent> {
        let max = self.shared.settings.limits.clip_bytes;
        let content = &update["content"];
        let is_text = content
            .get("type")
            .and_then(Value::as_str)
            .is_none_or(|t| t == "text");
        let Some(text) = content["text"].as_str().filter(|_| is_text) else {
            self.log.debug(
                Component::Acp,
                format!(
                    "non-text {kind} ignored: {}",
                    clip(&content.to_string(), max)
                ),
            );
            return None;
        };
        if let Some(level) = update["_meta"]["piAcp"]["notify"]["level"].as_str() {
            let line = format!(
                "{} from an extension of Pi: {}",
                clip(level, max),
                clip(text.trim(), max)
            );
            if level == "info" {
                self.log.info(Component::Acp, line);
            } else {
                self.log.warn(Component::Acp, line);
            }
            return None;
        }
        Some(if kind == "agent_message_chunk" {
            TurnEvent::MessageChunk(text.to_owned())
        } else {
            TurnEvent::ThoughtChunk(text.to_owned())
        })
    }
}
