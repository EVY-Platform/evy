//! Saved chats and permission history come from the engine: a view sends a [`HistoryRequest`] and
//! applies the reply on the GPUI thread, so neither the event pump nor a render waits for a read.
//!
//! - [`Requests`] keeps each view to one request in flight plus one follow-up: a burst of
//!   `StoreChanged` while a read runs costs one more read.
//! - A selection (or host) change starts a new generation; a reply asked for under an earlier
//!   one is dropped, success or error alike.

use std::future::Future;

use evy_host::api::{AuditView, ConversationHistory, ConversationSummary, HistoryRequest};
use gpui::{Context, Task};
use tokio::sync::{mpsc::UnboundedSender, oneshot};

/// What a view shows when the engine is gone and cannot answer.
pub fn engine_gone() -> String {
    "EVY closed.".to_owned()
}

/// Ask for recent permission decisions, newest first.
pub fn permissions(
    history: &UnboundedSender<HistoryRequest>,
) -> impl Future<Output = Result<Vec<AuditView>, String>> + use<> {
    let (reply, rx) = oneshot::channel();
    let _ = history.send(HistoryRequest::Permissions { reply });
    answer(rx)
}

/// Ask for the chat list.
pub fn list(
    history: &UnboundedSender<HistoryRequest>,
) -> impl Future<Output = Result<Vec<ConversationSummary>, String>> + use<> {
    let (reply, rx) = oneshot::channel();
    let _ = history.send(HistoryRequest::List { reply });
    answer(rx)
}

/// Ask for one chat's title and saved turns.
pub fn open(
    history: &UnboundedSender<HistoryRequest>,
    conversation_id: String,
) -> impl Future<Output = Result<ConversationHistory, String>> + use<> {
    let (reply, rx) = oneshot::channel();
    let _ = history.send(HistoryRequest::Open {
        conversation_id,
        reply,
    });
    answer(rx)
}

async fn answer<T>(rx: oneshot::Receiver<Result<T, String>>) -> Result<T, String> {
    rx.await.unwrap_or_else(|_| Err(engine_gone()))
}

/// Send the read `first`, apply its reply to the view on the GPUI thread, and send the follow-up
/// `apply` returns, until none is due.
pub fn spawn_reads<V, R, T, F>(
    cx: &mut Context<V>,
    first: R,
    send: impl Fn(&R) -> F + 'static,
    apply: impl Fn(&mut V, R, Result<T, String>, &mut Context<V>) -> Option<R> + 'static,
) -> Task<()>
where
    V: 'static,
    R: 'static,
    T: 'static,
    F: Future<Output = Result<T, String>> + 'static,
{
    cx.spawn(async move |this, cx| {
        let mut read = first;
        loop {
            let reply = send(&read).await;
            match this.update(cx, |view, cx| apply(view, read, reply, cx)) {
                Ok(Some(next)) => read = next,
                _ => return,
            }
        }
    })
}

/// One view's request bookkeeping (see the module docs).
#[derive(Debug)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent request flags, not one state"
)]
pub struct Requests {
    generation: u64,
    in_flight: bool,
    /// Another read of the current target was asked for while one ran.
    again: bool,
    /// The current target has something to read (a new chat has nothing).
    target: bool,
    /// The window is closing: nothing more is read.
    closed: bool,
}

/// What a finished request means for the view.
#[derive(Debug, PartialEq, Eq)]
pub struct Completion {
    /// The reply belongs to the current generation and may be applied.
    pub current: bool,
    /// Dispatch a read for this generation now (the slot is taken again).
    pub follow_up: Option<u64>,
}

impl Requests {
    pub fn new(target: bool) -> Self {
        Requests {
            generation: 0,
            in_flight: false,
            again: false,
            target,
            closed: false,
        }
    }

    /// The target changed: replies to earlier requests are stale from now on. `fetch` says
    /// whether the new target needs a read. Returns the generation to dispatch now, if any.
    pub fn retarget(&mut self, fetch: bool) -> Option<u64> {
        self.generation += 1;
        self.again = false;
        self.target = fetch;
        self.request()
    }

    /// Ask for a read of the current target. `Some` means dispatch it now; `None` means one
    /// more will follow the read in flight, or there is nothing to read.
    pub fn request(&mut self) -> Option<u64> {
        if self.closed || !self.target {
            None
        } else if self.in_flight {
            self.again = true;
            None
        } else {
            self.in_flight = true;
            Some(self.generation)
        }
    }

    /// The request asked for `generation` has answered (or its reply channel closed).
    pub fn complete(&mut self, generation: u64) -> Completion {
        self.in_flight = false;
        let follow_up = std::mem::take(&mut self.again)
            .then(|| self.request())
            .flatten();
        Completion {
            current: !self.closed && generation == self.generation,
            follow_up,
        }
    }

    /// The window is closing: replies still to come are stale and nothing more is read.
    pub fn close(&mut self) {
        self.closed = true;
        self.again = false;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_burst_while_a_read_runs_costs_one_more_read() {
        let mut r = Requests::new(true);
        let first = r.request().unwrap();
        for _ in 0..5 {
            assert_eq!(r.request(), None);
        }
        let done = r.complete(first);
        assert!(done.current);
        let again = done.follow_up.expect("one follow-up");
        assert_eq!(again, first);
        assert_eq!(
            r.complete(again),
            Completion {
                current: true,
                follow_up: None
            }
        );
    }

    #[test]
    fn a_reply_for_an_earlier_target_is_stale_and_the_latest_target_is_read_next() {
        let mut r = Requests::new(true);
        let a = r.retarget(true).unwrap();
        // B, then back to A, while A's first read runs: that read is stale anyway.
        assert_eq!(r.retarget(true), None);
        assert_eq!(r.retarget(true), None);
        let done = r.complete(a);
        assert!(
            !done.current,
            "an error or a success for the first A is dropped"
        );
        let latest = done.follow_up.expect("the latest target is read");
        assert_ne!(latest, a);
        assert!(r.complete(latest).current);
    }

    #[test]
    fn new_chat_drops_a_queued_read_and_completes_with_nothing_to_follow() {
        let mut r = Requests::new(false);
        assert_eq!(r.request(), None, "a new chat has nothing to read");
        let a = r.retarget(true).unwrap();
        assert_eq!(r.request(), None);
        assert_eq!(r.retarget(false), None);
        assert_eq!(r.request(), None);
        assert_eq!(
            r.complete(a),
            Completion {
                current: false,
                follow_up: None
            }
        );
        // Nothing in flight: the next read goes out at once.
        assert!(r.retarget(true).is_some());
    }

    #[test]
    fn closing_drops_the_queued_read_and_refuses_later_ones() {
        let mut r = Requests::new(true);
        let a = r.request().unwrap();
        assert_eq!(r.request(), None);
        r.close();
        assert_eq!(
            r.complete(a),
            Completion {
                current: false,
                follow_up: None
            }
        );
        assert_eq!(r.request(), None);
        assert_eq!(r.retarget(true), None);
    }

    #[test]
    fn a_closed_engine_answers_every_request_with_an_error() {
        let (history, rx) = tokio::sync::mpsc::unbounded_channel();
        drop(rx);
        // The reply needs no runtime and is ready at once.
        let mut reply = std::pin::pin!(list(&history));
        let polled = reply
            .as_mut()
            .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()));
        let std::task::Poll::Ready(reply) = polled else {
            panic!("a closed engine answers at once");
        };
        assert_eq!(reply.unwrap_err(), engine_gone());
    }
}
