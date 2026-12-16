//! A stand-in for the engine's history worker, shared by the GPUI harnesses (`views`,
//! `screenshots`). It answers `HistoryRequest`s from a temp store the test seeds, on the GPUI test
//! executor, so `run_until_parked` delivers every reply deterministically.
//!
//! By default each request is answered as soon as it arrives, from the store as it is then. After
//! [`FakeHistory::hold`], requests queue until the test answers them one at a time with
//! [`FakeHistory::release`] (from the store as it is at that moment) or [`FakeHistory::fail`].
//! Only this module reads the store; the views see channel replies only.

#![allow(dead_code, reason = "each harness uses a different part")]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::sync::Arc;

use evy_host::api::{AuditView, HistoryRequest};
use evy_host::store::Store;
use gpui::{ForegroundExecutor, Task};
use tokio::sync::mpsc;

/// What a request asked for, in arrival order (for assertions on traffic).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    Permissions,
    List,
    Open(String),
}

struct State {
    store: Arc<Store>,
    /// Seeded by the test. Permission history is not read from SQLite here.
    permissions: Vec<AuditView>,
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
            permissions: Vec::new(),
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
                    answer(&state, request);
                }
            }
        });
        (tx, FakeHistory { state, _task: task })
    }

    /// What [`HistoryRequest::Permissions`] answers with until the next call. Empty by default.
    pub fn set_permissions(&self, rows: Vec<AuditView>) {
        self.state.borrow_mut().permissions = rows;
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
            answer(&state, request);
        }
    }

    /// Requests waiting for an answer.
    pub fn held(&self) -> Vec<Asked> {
        self.state.borrow().held.iter().map(asked).collect()
    }

    /// Answer the oldest queued request from the store as it is now. Panics if none is queued.
    pub fn release(&self) -> Asked {
        let mut state = self.state.borrow_mut();
        let request = pop(&mut state.held, None);
        let what = asked(&request);
        answer(&state, request);
        what
    }

    /// Fail the oldest queued request with `message`. Panics if none is queued.
    pub fn fail(&self, message: &str) {
        let request = pop(&mut self.state.borrow_mut().held, None);
        reject(request, message);
    }

    /// Answer the oldest queued request for `what` (skipping older ones for something else) from
    /// the store as it is now. Panics if none is queued.
    pub fn release_first(&self, what: &Asked) {
        let mut state = self.state.borrow_mut();
        let request = pop(&mut state.held, Some(what));
        answer(&state, request);
    }

    /// Fail the oldest queued request for `what` with `message`. Panics if none is queued.
    pub fn fail_first(&self, what: &Asked, message: &str) {
        reject(pop(&mut self.state.borrow_mut().held, Some(what)), message);
    }

    /// Every request received so far, in order. Clears the record.
    pub fn take_asked(&self) -> Vec<Asked> {
        std::mem::take(&mut self.state.borrow_mut().asked)
    }
}

/// The oldest queued request (for `what`, if given). Panics if none is queued.
fn pop(held: &mut VecDeque<HistoryRequest>, what: Option<&Asked>) -> HistoryRequest {
    let at = held
        .iter()
        .position(|r| what.is_none_or(|w| asked(r) == *w))
        .unwrap_or_else(|| panic!("a held {what:?} history request"));
    held.remove(at).expect("in range")
}

fn asked(request: &HistoryRequest) -> Asked {
    match request {
        HistoryRequest::Permissions { .. } => Asked::Permissions,
        HistoryRequest::List { .. } => Asked::List,
        HistoryRequest::Open {
            conversation_id, ..
        } => Asked::Open(conversation_id.clone()),
    }
}

/// Answer as the engine's worker does. Chats come from the store. Permission rows come from
/// [`FakeHistory::set_permissions`], never from the permission database.
fn answer(state: &State, request: HistoryRequest) {
    match request {
        HistoryRequest::Permissions { reply } => drop(reply.send(Ok(state.permissions.clone()))),
        HistoryRequest::List { reply } => {
            let _ = reply.send(
                state
                    .store
                    .history_summaries()
                    .map_err(|e| format!("{e:#}")),
            );
        }
        HistoryRequest::Open {
            conversation_id,
            reply,
        } => {
            let _ = reply.send(
                state
                    .store
                    .history(&conversation_id)
                    .map_err(|e| format!("{e:#}")),
            );
        }
    }
}

fn reject(request: HistoryRequest, message: &str) {
    let message = message.to_owned();
    match request {
        HistoryRequest::Permissions { reply } => drop(reply.send(Err(message))),
        HistoryRequest::List { reply } => drop(reply.send(Err(message))),
        HistoryRequest::Open { reply, .. } => drop(reply.send(Err(message))),
    }
}
