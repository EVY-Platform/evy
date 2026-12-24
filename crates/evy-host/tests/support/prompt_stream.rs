//! Reading the stream of one prompt, as the engine gets it from the ACP client.

use evy_host::acp::{PromptStream, TurnEvent, TurnOutcome};
use evy_test_support::timing::TIMING;
use tokio::time::timeout;

/// The rest of the stream: `Done` is its last event.
pub(crate) async fn collect(mut rx: PromptStream) -> (Vec<TurnEvent>, TurnOutcome) {
    let t = TIMING.timeout();
    let mut events = Vec::new();
    loop {
        match timeout(t, rx.recv()).await.expect("stream stalled") {
            Some(TurnEvent::Done(outcome)) => {
                let after = timeout(t, rx.recv()).await.expect("stream not closed");
                assert_eq!(after, None, "an event followed Done");
                return (events, outcome);
            }
            Some(ev) => events.push(ev),
            None => panic!("stream ended without Done; got {events:?}"),
        }
    }
}

pub(crate) fn message_text(events: &[TurnEvent]) -> String {
    events
        .iter()
        .filter_map(|e| match e {
            TurnEvent::MessageChunk(t) => Some(t.as_str()),
            _ => None,
        })
        .collect()
}
