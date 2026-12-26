//! What the engine asks of the part that manages the model server.

use std::path::Path;
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::Result;
use async_trait::async_trait;
use tokio::sync::{mpsc, watch};

use crate::api::{ModelStatus, StartFailure};
use crate::deps::InstallHolds;
use crate::log::LogSink;

#[async_trait]
pub trait ModelManager: Send + Sync {
    /// Begin managing in the background (spawns tokio tasks, so call it inside a tokio runtime)
    /// and return immediately. Progress and state are published through [`ModelManager::status`].
    /// Called once, for the first runtime that accepts its settings.
    fn start(&self, log: LogSink);

    /// `failures` is told when the chat store fails from now on. Called before [`ModelManager::start`].
    fn report_to(&self, failures: mpsc::UnboundedSender<StartFailure>);

    /// Current status; changes are published on every state transition and `/api/ps` poll.
    fn status(&self) -> watch::Receiver<ModelStatus>;

    /// The tools it does not install, whatever is missing.
    fn install_holds(&self) -> InstallHolds;

    /// Stop background polling. Never stops Ollama.
    async fn shutdown(&self);

    /// Stops managing the server while its program is updated, until [`ModelManager::resume`], and
    /// shows `step`. The server runs on.
    async fn pause(&self, step: String);

    /// Shows a step of the update.
    fn show_update(&self, step: String);

    /// Ends the servers that run from `program`: those EVY started, and the one a service of the
    /// owner keeps running.
    async fn end_servers(&self, program: &Path) -> Result<()>;

    /// Manages the server again after [`ModelManager::pause`]: looks whether it answers, and starts
    /// it when it does not. Changes nothing otherwise.
    fn resume(&self);
}

pub(super) fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}
