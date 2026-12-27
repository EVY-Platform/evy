//! What the engine asks of the part that manages the model server.

use std::fmt::Debug;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::Result;
use async_trait::async_trait;
use evy_contracts::model_failure::ModelFailure;
use tokio::sync::{mpsc, watch};

use crate::api::StartFailure;
use crate::api::model::ModelStatus;
use crate::config::{HostConfig, ModelSettings};
use crate::deps::InstallHolds;
use crate::deps::manager::FailedChange;
use crate::deps::progress::ProgressSink;
use crate::log::LogSink;

#[async_trait]
pub trait ModelManager: Send + Sync {
    /// Begin managing in the background (spawns tokio tasks, so call it inside a tokio runtime)
    /// and return immediately. Progress and state are published through [`ModelManager::status`].
    /// Called once, for the first runtime that accepts its settings.
    fn start(&self, log: LogSink);

    /// `failures` is told when the chat store fails from now on. Called before [`ModelManager::start`].
    fn report_to(&self, failures: mpsc::UnboundedSender<StartFailure>);

    /// What can bring the server and its model back. `None`: nothing of EVY's can.
    fn repairs(self: Arc<Self>) -> Option<Arc<dyn ModelRepairs>>;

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
    /// it once when it does not. Changes nothing otherwise.
    fn resume(&self);

    /// Manages the server and the model that `config` names from now on, as after a start. Whoever
    /// follows the status asks for [`ModelManager::status`] again: the one from before says nothing more.
    fn rebind(&self, config: &HostConfig) -> Result<()>;

    /// How EVY calls `model`, which it does not use yet. On this computer that is EVY's copy, which is
    /// made when there is none. Elsewhere it is the model itself, and nothing is asked there. It starts,
    /// installs and downloads nothing.
    async fn callable(&self, model: &ModelSettings) -> Result<String, ModelFailure>;
}

/// What can start a model server that does not answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Program {
    Found,
    Missing,
    /// The one I named cannot be used, for this reason, and EVY installs none over it.
    Unusable(String),
}

/// Each brings back one thing, once, and reports its steps. Dropping it ends it.
#[async_trait]
pub trait ModelRepairs: Debug + Send + Sync {
    /// As it was when no server answered last, and `Found` once one did. It does not wait.
    fn program(&self) -> Program;

    /// Installs the server, unless its program is there by now, and has it answer.
    async fn install_server(&self, progress: &ProgressSink) -> Result<(), FailedChange>;

    /// Starts the server of the program that is there.
    async fn start_server(&self, progress: &ProgressSink) -> Result<(), FailedChange>;

    /// Downloads the model when it is missing or EVY's own, and makes EVY's copy of it again.
    async fn download(&self, progress: &ProgressSink) -> Result<(), FailedChange>;
}

pub(super) fn lock<T>(of: &Mutex<T>) -> MutexGuard<'_, T> {
    of.lock().unwrap_or_else(PoisonError::into_inner)
}
