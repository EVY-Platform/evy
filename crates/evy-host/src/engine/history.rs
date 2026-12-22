//! The history worker: answers the UI's [`HistoryRequest`]s from the engine's store, off both
//! the engine loop and the UI thread.
//!
//! - Requests are served one at a time, each read on a blocking thread. A request nobody waits
//!   for is skipped. A failed read is logged in full and answered with a plain message.
//! - Stop wins over waiting requests, which are refused by the closed reply channel. A read
//!   already running is awaited: the engine must not release its lock while one uses the
//!   database. If every history sender is dropped first, only the worker ends.

use super::grants::PermissionStore;
use rusqlite::{Connection, OpenFlags};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::api::{HistoryRequest, LogSink, Reply};
use crate::config::Component;
use crate::store::Store;

/// [`super::EngineHooks::history_gate`] and [`super::EngineHooks::write_hash_gate`]: each read
/// says it arrived, then waits to be let through.
#[derive(Clone, Debug)]
pub struct Gate {
    /// Told once per read, when it reaches the gate.
    pub arrived: mpsc::UnboundedSender<()>,
    /// One message lets one read through; a dropped sender lets every read through.
    pub release: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl Gate {
    /// Says it arrived, then blocks until let through.
    pub(super) fn pass(&self) {
        let _ = self.arrived.send(());
        let _ = (self.release.lock())
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .recv();
    }
}

/// Published only after recovery succeeds. A read never takes the writer's mutex.
#[derive(Clone)]
struct PermissionHistory {
    path: PathBuf,
    timeout: Duration,
    limit: usize,
}

pub(super) struct HistoryWorker {
    stop: Option<oneshot::Sender<()>>,
    task: Option<JoinHandle<()>>,
    log: LogSink,
}

impl HistoryWorker {
    pub fn start(
        store: Arc<Store>,
        permissions: Option<&PermissionStore>,
        gate: Option<Gate>,
        requests: mpsc::UnboundedReceiver<HistoryRequest>,
        log: LogSink,
    ) -> Self {
        let (stop, stopped) = oneshot::channel();
        let permissions = permissions.map(|store| PermissionHistory {
            path: store.path().to_owned(),
            timeout: store.settings().busy_timeout,
            limit: store.settings().limits.history_rows,
        });
        let task = tokio::spawn(run(
            store,
            gate,
            requests,
            stopped,
            log.clone(),
            permissions,
        ));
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
    gate: Option<Gate>,
    mut requests: mpsc::UnboundedReceiver<HistoryRequest>,
    mut stop: oneshot::Receiver<()>,
    log: LogSink,
    permissions: Option<PermissionHistory>,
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
            HistoryRequest::Permissions { reply } => {
                let permissions = permissions.clone();
                answer(
                    reply,
                    &log,
                    gate,
                    "permission history".to_owned(),
                    "EVY couldn't load what it has done.",
                    move || {
                        let reader = permissions
                            .ok_or_else(|| anyhow::anyhow!("permission store unavailable"))?;
                        let conn = Connection::open_with_flags(
                            &reader.path,
                            OpenFlags::SQLITE_OPEN_READ_ONLY,
                        )?;
                        conn.busy_timeout(reader.timeout)?;
                        Ok(PermissionStore::history_from(&conn, reader.limit)?)
                    },
                )
                .await;
            }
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
                .await;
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
                .await;
            }
        }
    }
}

/// Answer `reply` with `read`, run on a blocking thread, unless nobody is waiting for it. A
/// failure is logged with its details and answered with the plain `failed` message.
async fn answer<T: Send + 'static>(
    reply: Reply<T>,
    log: &LogSink,
    gate: Option<Gate>,
    what: String,
    failed: &str,
    read: impl FnOnce() -> Result<T> + Send + 'static,
) {
    if reply.is_closed() {
        return;
    }
    let gated = move || {
        if let Some(gate) = gate {
            gate.pass();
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
