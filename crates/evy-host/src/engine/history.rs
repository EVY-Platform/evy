//! The history worker: answers the UI's [`HistoryRequest`]s from the engine's store, off both
//! the engine loop and the UI thread.
//!
//! - Requests are served one at a time, each read on a blocking thread. A request nobody waits
//!   for is skipped. A failed read is logged in full and answered with a plain message.
//! - Stop wins over waiting requests, which are refused by the closed reply channel. A read
//!   already running is awaited: the engine must not release its lock while one uses the
//!   database. If every history sender is dropped first, only the worker ends.

use std::sync::{Arc, Mutex};

use anyhow::Result;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::api::{HistoryRequest, LogSink, Reply};
use crate::config::Component;
use crate::store::Store;

/// [`super::EngineHooks::history_gate`]: each read first waits for one message on the gate (or
/// for its sender to be dropped).
pub type HistoryGate = Arc<Mutex<std::sync::mpsc::Receiver<()>>>;

/// The running worker, owned by the engine loop.
pub(super) struct HistoryWorker {
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    log: LogSink,
}

impl HistoryWorker {
    /// Spawn the worker on the current tokio runtime.
    pub fn start(
        store: Arc<Store>,
        gate: Option<HistoryGate>,
        requests: mpsc::UnboundedReceiver<HistoryRequest>,
        log: LogSink,
    ) -> Self {
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(run(store, gate, requests, stopped, log.clone()));
        HistoryWorker {
            stop: Some(stop),
            task: Some(task),
            log,
        }
    }

    /// Stop taking requests. Queued ones are dropped; a read already running finishes.
    pub fn signal_stop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
    }

    /// [`Self::signal_stop`], then wait for the worker (and any read it is running) to end.
    pub async fn join(&mut self) {
        self.signal_stop();
        if let Some(task) = self.task.take()
            && let Err(e) = task.await
        {
            self.log.error(
                Component::Engine,
                format!("the history worker ended badly: {e}"),
            );
        }
    }
}

async fn run(
    store: Arc<Store>,
    gate: Option<HistoryGate>,
    mut requests: mpsc::UnboundedReceiver<HistoryRequest>,
    mut stop: oneshot::Receiver<()>,
    log: LogSink,
) {
    loop {
        let request = tokio::select! {
            biased;
            _ = &mut stop => return,
            request = requests.recv() => match request {
                Some(request) => request,
                None => return,
            },
        };
        let (store, gate) = (store.clone(), gate.clone());
        match request {
            HistoryRequest::List { reply } => {
                let failed = "EVY couldn't load the chat list.";
                answer(
                    reply,
                    &log,
                    gate,
                    "the chat list".to_owned(),
                    failed,
                    move || store.history_summaries(),
                )
                .await
            }
            HistoryRequest::Open {
                conversation_id,
                reply,
            } => {
                let what = format!("chat {conversation_id}");
                let failed = "EVY couldn't load this chat.";
                answer(reply, &log, gate, what, failed, move || {
                    store.history(&conversation_id)
                })
                .await
            }
        }
    }
}

/// Answer `reply` with `read`, run on a blocking thread, unless nobody is waiting for it. A
/// failure is logged with its details and answered with the plain `failed` message.
async fn answer<T: Send + 'static>(
    reply: Reply<T>,
    log: &LogSink,
    gate: Option<HistoryGate>,
    what: String,
    failed: &str,
    read: impl FnOnce() -> Result<T> + Send + 'static,
) {
    if reply.is_closed() {
        return;
    }
    let gated = move || {
        if let Some(gate) = gate {
            let _ = gate.lock().unwrap_or_else(|e| e.into_inner()).recv();
        }
        read()
    };
    let result = match tokio::task::spawn_blocking(gated).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => {
            log.warn(Component::Engine, format!("reading {what}: {e:#}"));
            Err(failed.to_owned())
        }
        Err(e) => {
            log.error(Component::Engine, format!("reading {what} failed: {e}"));
            Err(failed.to_owned())
        }
    };
    let _ = reply.send(result);
}
