//! Saved chats come from the engine: a view sends a [`HistoryRequest`] and applies the one reply
//! on the GPUI thread. This module holds what both views share.
//!
//! - [`list`] and [`open`] send a request and resolve with its reply. Sending needs no tokio
//!   runtime; the reply is awaited from a GPUI task (`cx.spawn`), so neither the event pump nor a
//!   render ever waits for a read.
//! - [`Requests`] keeps each view to **one request in flight** plus one follow-up flag: a burst of
//!   `StoreChanged` while a read runs costs exactly one more read, never one per event.
//! - A selection (or host) change starts a new **generation**. A reply carries the generation it
//!   was asked for; the view applies it only if that is still current, and otherwise drops it,
//!   success or error alike.
//! - [`spawn_reads`] runs a view's reads: one in flight, then the follow-up the reply asks for.
//!   Closing ([`Requests::close`]) stops every later read; dropping the task stops waiting.

use std::future::Future;

use evy_host::api::{ConversationHistory, ConversationSummary, HistoryRequest};
use gpui::{Context, Task};
use tokio::sync::{mpsc::UnboundedSender, oneshot};

/// What a view shows when the engine is gone and cannot answer.
pub fn engine_gone() -> String {
    "EVY closed.".to_owned()
}

/// Ask for the chat list.
pub fn list(
    history: &UnboundedSender<HistoryRequest>,
) -> impl Future<Output = Result<Vec<ConversationSummary>, String>> + use<> {
    let (reply, rx) = oneshot::channel();
    let sent = history.send(HistoryRequest::List { reply });
    answer(sent.is_ok(), rx)
}

/// Ask for one chat's title and saved turns.
pub fn open(
    history: &UnboundedSender<HistoryRequest>,
    conversation_id: String,
) -> impl Future<Output = Result<ConversationHistory, String>> + use<> {
    let (reply, rx) = oneshot::channel();
    let sent = history.send(HistoryRequest::Open {
        conversation_id,
        reply,
    });
    answer(sent.is_ok(), rx)
}

async fn answer<T>(sent: bool, rx: oneshot::Receiver<Result<T, String>>) -> Result<T, String> {
    if !sent {
        return Err(engine_gone());
    }
    rx.await.unwrap_or_else(|_| Err(engine_gone()))
}

/// Send the read `first`, apply its reply to the view on the GPUI thread, and send the follow-up
/// `apply` returns, until none is due. `send` asks the engine for a read; the reply never blocks
/// the event pump.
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
    /// `target`: whether the first target has something to read.
    pub fn new(target: bool) -> Self {
        Requests {
            generation: 0,
            in_flight: false,
            again: false,
            target,
            closed: false,
        }
    }

    /// The target changed (another chat, New chat, another host): replies to earlier requests
    /// are stale from now on. `fetch` says whether the new target needs a read; `false` (New chat)
    /// also drops a queued one. Returns the generation to dispatch now, if any.
    pub fn retarget(&mut self, fetch: bool) -> Option<u64> {
        self.generation += 1;
        self.again = false;
        self.target = fetch;
        self.request()
    }

    /// Ask for a read of the current target. `Some` means dispatch it now; `None` means one is in
    /// flight and exactly one more will follow it, or there is nothing to read (no target, or
    /// closed).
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
    fn an_error_releases_the_slot_without_retrying() {
        let mut r = Requests::new(true);
        let a = r.request().unwrap();
        let done = r.complete(a);
        assert!(done.current);
        assert_eq!(done.follow_up, None);
        assert!(r.request().is_some());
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
