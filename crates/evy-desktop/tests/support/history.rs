//! A stand-in for the engine's history worker, shared by the GPUI harnesses (`views`,
//! `screenshots`). It answers `HistoryRequest`s from a temp store the test seeds, on the GPUI test
//! executor, so `run_until_parked` delivers every reply deterministically.
//!
//! By default each request is answered as soon as it arrives, from the store as it is then. After
//! [`FakeHistory::hold`], requests queue until the test answers them one at a time with
//! [`FakeHistory::release`] (from the store as it is at that moment) or [`FakeHistory::fail`].
//! Only this module reads the store; the views see channel replies only.

#![allow(dead_code)] // each harness uses a different part

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use evy_host::api::{ConversationHistory, HistoryRequest};
use evy_host::store::Store;
use gpui::{ForegroundExecutor, Task};
use tokio::sync::mpsc;

/// What a request asked for, in arrival order (for assertions on traffic).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    List,
    Open(String),
}

struct State {
    store: Arc<Store>,
    holding: bool,
    held: VecDeque<HistoryRequest>,
    asked: Vec<Asked>,
}

pub struct FakeHistory {
    state: Rc<RefCell<State>>,
    _task: Task<()>,
}

impl FakeHistory {
    /// A history channel for an `EngineHandle` and the responder serving it from `store`.
    pub fn start(
        store: Arc<Store>,
        executor: &ForegroundExecutor,
    ) -> (mpsc::UnboundedSender<HistoryRequest>, FakeHistory) {
        let (tx, mut rx) = mpsc::unbounded_channel::<HistoryRequest>();
        let state = Rc::new(RefCell::new(State {
            store,
            holding: false,
            held: VecDeque::new(),
            asked: Vec::new(),
        }));
        let serving = state.clone();
        let task = executor.spawn(async move {
            while let Some(request) = rx.recv().await {
                let mut state = serving.borrow_mut();
                state.asked.push(asked(&request));
                if state.holding {
                    state.held.push_back(request);
                } else {
                    answer(&state.store, request);
                }
            }
        });
        (tx, FakeHistory { state, _task: task })
    }

    /// Queue requests from now on instead of answering them.
    pub fn hold(&self) {
        self.state.borrow_mut().holding = true;
    }

    /// Answer what is queued from the store as it is now, and every later request at once.
    pub fn resume(&self) {
        let mut state = self.state.borrow_mut();
        state.holding = false;
        while let Some(request) = state.held.pop_front() {
            answer(&state.store, request);
        }
    }

    /// Requests waiting for an answer.
    pub fn held(&self) -> Vec<Asked> {
        self.state.borrow().held.iter().map(asked).collect()
    }

    /// Answer the oldest queued request from the store as it is now. Panics if none is queued.
    pub fn release(&self) -> Asked {
        let mut state = self.state.borrow_mut();
        let request = state.held.pop_front().expect("a held history request");
        let what = asked(&request);
        answer(&state.store, request);
        what
    }

    /// Fail the oldest queued request with `message`. Panics if none is queued.
    pub fn fail(&self, message: &str) -> Asked {
        let request = self
            .state
            .borrow_mut()
            .held
            .pop_front()
            .expect("a held history request");
        let what = asked(&request);
        match request {
            HistoryRequest::List { reply } => {
                let _ = reply.send(Err(message.to_owned()));
            }
            HistoryRequest::Open { reply, .. } => {
                let _ = reply.send(Err(message.to_owned()));
            }
        }
        what
    }

    /// Answer the oldest queued request for `what` (skipping older ones for something else) from
    /// the store as it is now. Panics if none is queued.
    pub fn release_first(&self, what: &Asked) {
        let mut state = self.state.borrow_mut();
        let request = take_first(&mut state.held, what);
        answer(&state.store, request);
    }

    /// Fail the oldest queued request for `what` with `message`. Panics if none is queued.
    pub fn fail_first(&self, what: &Asked, message: &str) {
        let request = take_first(&mut self.state.borrow_mut().held, what);
        match request {
            HistoryRequest::List { reply } => {
                let _ = reply.send(Err(message.to_owned()));
            }
            HistoryRequest::Open { reply, .. } => {
                let _ = reply.send(Err(message.to_owned()));
            }
        }
    }

    /// Drop the oldest queued request unanswered (its reply channel closes).
    pub fn drop_next(&self) -> Asked {
        let request = self
            .state
            .borrow_mut()
            .held
            .pop_front()
            .expect("a held history request");
        asked(&request)
    }

    /// Every request received so far, in order. Clears the record.
    pub fn take_asked(&self) -> Vec<Asked> {
        std::mem::take(&mut self.state.borrow_mut().asked)
    }
}

fn take_first(held: &mut VecDeque<HistoryRequest>, what: &Asked) -> HistoryRequest {
    let at = held
        .iter()
        .position(|r| asked(r) == *what)
        .unwrap_or_else(|| panic!("a held {what:?} request"));
    held.remove(at).expect("in range")
}

fn asked(request: &HistoryRequest) -> Asked {
    match request {
        HistoryRequest::List { .. } => Asked::List,
        HistoryRequest::Open {
            conversation_id, ..
        } => Asked::Open(conversation_id.clone()),
    }
}

/// Answer as the engine's worker does: the list, or one chat's title and visible turns.
fn answer(store: &Store, request: HistoryRequest) {
    match request {
        HistoryRequest::List { reply } => {
            let rows = store
                .conversations()
                .map(|rows| rows.into_iter().map(Into::into).collect())
                .map_err(|e| format!("{e:#}"));
            let _ = reply.send(rows);
        }
        HistoryRequest::Open {
            conversation_id,
            reply,
        } => {
            let read = || -> anyhow::Result<ConversationHistory> {
                Ok(ConversationHistory {
                    title: store.conversation(&conversation_id)?.map(|c| c.title),
                    turns: store
                        .turn_rows(&conversation_id)?
                        .into_iter()
                        .map(Into::into)
                        .collect(),
                    conversation_id: conversation_id.clone(),
                })
            };
            let _ = reply.send(read().map_err(|e| format!("{e:#}")));
        }
    }
}
