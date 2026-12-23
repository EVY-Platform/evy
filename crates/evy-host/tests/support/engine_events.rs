//! Reading turns from the engine's event stream, as the UI sees them. Each harness keeps its own
//! waits, deadlines and timing; this only says which events count and how a turn reduces to a reply.

use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{ChunkKind, Event};

#[derive(Debug)]
pub(crate) struct TurnReply {
    pub conversation_id: String,
    pub runtime: RuntimeKind,
    pub turn_id: Option<String>,
    pub error: Option<String>,
    pub cancelled: bool,
    pub text: String,
    pub thoughts: usize,
}

impl TurnReply {
    #[track_caller]
    pub(crate) fn ok(&self) -> &str {
        assert!(self.turn_id.is_some(), "turn failed: {self:?}");
        &self.text
    }

    /// Reduces the events of one turn: `events[0]` is its `TurnStarted`, the last one its
    /// `TurnFinished` or `TurnFailed`. Chunks of other conversations are ignored. A committed
    /// turn must finish under the id it started with.
    #[track_caller]
    pub(crate) fn from_events(conversation_id: &str, events: &[Event]) -> TurnReply {
        let (runtime, started_id) = match events.first() {
            Some(Event::TurnStarted {
                runtime, turn_id, ..
            }) => (*runtime, turn_id.clone()),
            other => panic!("not a TurnStarted: {other:?}"),
        };
        let (mut text, mut thoughts) = (String::new(), 0);
        for e in events {
            if let Event::Chunk {
                conversation_id: c,
                kind,
                text: t,
            } = e
                && c == conversation_id
            {
                match kind {
                    ChunkKind::Message => text.push_str(t),
                    ChunkKind::Thought => thoughts += 1,
                }
            }
        }
        let mut reply = TurnReply {
            conversation_id: conversation_id.to_owned(),
            runtime,
            turn_id: None,
            error: None,
            cancelled: false,
            text,
            thoughts,
        };
        match events.last() {
            Some(Event::TurnFinished { turn_id, .. }) => {
                assert_eq!(
                    *turn_id, started_id,
                    "TurnFinished must carry the id TurnStarted announced"
                );
                reply.turn_id = Some(turn_id.clone());
            }
            Some(Event::TurnFailed {
                error, cancelled, ..
            }) => {
                reply.error = Some(error.clone());
                reply.cancelled = *cancelled;
            }
            other => panic!("not a turn end: {other:?}"),
        }
        reply
    }
}

/// What answers a `SendPrompt`: `TurnStarted`, or `TurnFailed` when the prompt is refused.
pub(crate) fn is_admission(e: &Event) -> bool {
    matches!(e, Event::TurnStarted { .. } | Event::TurnFailed { .. })
}

pub(crate) fn is_turn_end(e: &Event, conversation_id: &str) -> bool {
    match e {
        Event::TurnFinished {
            conversation_id: c, ..
        }
        | Event::TurnFailed {
            conversation_id: c, ..
        } => c == conversation_id,
        _ => false,
    }
}

pub(crate) fn is_message_chunk(e: &Event, conversation_id: &str) -> bool {
    matches!(e, Event::Chunk { conversation_id: c, kind: ChunkKind::Message, .. } if c == conversation_id)
}

pub(crate) fn is_thought_chunk(e: &Event, conversation_id: &str) -> bool {
    matches!(e, Event::Chunk { conversation_id: c, kind: ChunkKind::Thought, .. } if c == conversation_id)
}
