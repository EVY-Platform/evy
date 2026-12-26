//! The history worker: answers the UI's [`HistoryRequest`]s from the chat store and the permission
//! store, off both the engine loop and the UI thread.
//!
//! - Requests are served one at a time, each read on a blocking thread. A request nobody waits
//!   for is skipped. A failed read is answered with a plain message and reported to the engine, which
//!   stops: the store is not usable.
//! - Stop wins over waiting requests, which are refused by the closed reply channel. A read
//!   already running is awaited: the engine must not release its lock while one uses the
//!   database. If every history sender is dropped first, only the worker ends.

use super::grants::PermissionStore;
use rusqlite::{Connection, OpenFlags};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::api::{HistoryRequest, Reply, StartFailure, StoreName};
use crate::channel;
use crate::config::Component;
use crate::log::LogSink;
use crate::store::Store;

/// Where [`super::EngineHooks`] holds a history read or a dispatch: each says it arrived, then
/// waits to be let through.
#[derive(Clone, Debug)]
pub struct Gate {
    /// Told once per arrival at the gate.
    pub arrived: mpsc::UnboundedSender<()>,
    /// One message lets one through; a dropped sender lets every one through.
    pub release: Arc<Mutex<std::sync::mpsc::Receiver<()>>>,
}

impl Gate {
    /// Says it arrived, then blocks until let through.
    pub(super) fn pass(&self) {
        channel::tell(&self.arrived, ());
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a dropped sender lets it through too, as `release` says"
        )]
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
    /// Dropping it stops the worker.
    stop: Option<DropGuard>,
    task: Option<JoinHandle<()>>,
    log: LogSink,
}

impl HistoryWorker {
    pub(super) fn start(
        store: Arc<Store>,
        permissions: &PermissionStore,
        gate: Option<Gate>,
        requests: mpsc::UnboundedReceiver<HistoryRequest>,
        failures: mpsc::UnboundedSender<StartFailure>,
        log: LogSink,
    ) -> Self {
        let stop = CancellationToken::new();
        let permissions = PermissionHistory {
            path: permissions.path().to_owned(),
            timeout: permissions.settings().busy_timeout,
            limit: permissions.settings().limits.history_rows,
        };
        let reader = Reader {
            store,
            permissions,
            gate,
            failures,
        };
        let task = tokio::spawn(reader.run(requests, stop.clone()));
        HistoryWorker {
            stop: Some(stop.drop_guard()),
            task: Some(task),
            log,
        }
    }

    /// Stop taking requests. Queued ones are dropped; a read already running finishes.
    pub(super) fn signal_stop(&mut self) {
        self.stop = None;
    }

    /// [`Self::signal_stop`], then wait for the worker (and any read it is running) to end.
    pub(super) async fn join(&mut self) {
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

/// What the worker's task reads with.
struct Reader {
    store: Arc<Store>,
    permissions: PermissionHistory,
    gate: Option<Gate>,
    failures: mpsc::UnboundedSender<StartFailure>,
}

impl Reader {
    async fn run(
        self,
        mut requests: mpsc::UnboundedReceiver<HistoryRequest>,
        stop: CancellationToken,
    ) {
        loop {
            let request = tokio::select! {
                biased;
                () = stop.cancelled() => return,
                request = requests.recv() => match request {
                    Some(request) => request,
                    None => return,
                },
            };
            let store = self.store.clone();
            match request {
                HistoryRequest::Permissions { reply } => {
                    let reader = self.permissions.clone();
                    let failed = "EVY couldn't load what it has done.";
                    let read = move || {
                        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY;
                        let conn = Connection::open_with_flags(&reader.path, flags)?;
                        conn.busy_timeout(reader.timeout)?;
                        Ok(PermissionStore::history_from(&conn, reader.limit)?)
                    };
                    self.answer(reply, StoreName::Permissions, failed, read)
                        .await;
                }
                HistoryRequest::List { reply } => {
                    let failed = "EVY couldn't load the chat list.";
                    let read = move || store.history_summaries();
                    self.answer(reply, StoreName::Chat, failed, read).await;
                }
                HistoryRequest::Open {
                    conversation_id,
                    reply,
                } => {
                    let failed = "EVY couldn't load this chat.";
                    let read = move || store.history(&conversation_id);
                    self.answer(reply, StoreName::Chat, failed, read).await;
                }
            }
        }
    }

    /// Answer `reply` with `read`, run on a blocking thread, unless nobody is waiting for it. A
    /// failure is answered with the plain `failed` message, and the engine is told which store it was.
    async fn answer<T: Send + 'static>(
        &self,
        reply: Reply<T>,
        name: StoreName,
        failed: &str,
        read: impl FnOnce() -> Result<T> + Send + 'static,
    ) {
        if reply.is_closed() {
            return;
        }
        let gate = self.gate.clone();
        let gated = move || {
            if let Some(gate) = gate {
                gate.pass();
            }
            read()
        };
        let read = tokio::task::spawn_blocking(gated).await;
        let read = read.map_err(anyhow::Error::from).flatten();
        let result = read.map_err(|error| {
            let path = match name {
                StoreName::Chat => self.store.path(),
                StoreName::Permissions => &self.permissions.path,
            };
            let error = error.context("reading the history");
            channel::tell(&self.failures, StartFailure::at(name.part(), path, &error));
            failed.to_owned()
        });
        channel::answer(reply, result);
    }
}
