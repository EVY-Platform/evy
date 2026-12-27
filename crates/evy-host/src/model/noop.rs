//! A model manager that manages nothing: a test says what it reports, and reads what it was asked.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::Result;
use async_trait::async_trait;
use evy_contracts::model_failure::ModelFailure;
use tokio::sync::{Notify, mpsc, watch};

use super::manager::{ModelManager, ModelRepairs, lock};
use crate::api::StartFailure;
use crate::api::model::{ModelState, ModelStatus};
use crate::config::{HostConfig, ModelSettings, Settings};
use crate::deps::InstallHolds;
use crate::log::LogSink;

/// What a [`NoopModelManager`] was asked, in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModelStep {
    Pause,
    EndServers,
    Resume,
    /// It is to manage another server or model.
    Rebind,
}

#[derive(Debug)]
pub struct NoopModelManager {
    tx: Mutex<watch::Sender<ModelStatus>>,
    starts: AtomicUsize,
    steps: Mutex<Vec<ModelStep>>,
    failures: OnceLock<mpsc::UnboundedSender<StartFailure>>,
    holds: InstallHolds,
    pause_gate: Mutex<Option<Arc<Notify>>>,
    repairs: Mutex<Option<Arc<dyn ModelRepairs>>>,
}

/// A server that has `model` loaded.
fn ready(model: &ModelSettings) -> ModelStatus {
    ModelStatus {
        state: ModelState::Ready,
        loaded: true,
        ..ModelStatus::new(model.ollama(), model.id().to_owned())
    }
}

impl NoopModelManager {
    pub fn new() -> Self {
        NoopModelManager::for_settings(&Settings::defaults())
    }

    pub fn for_settings(settings: &Settings) -> Self {
        NoopModelManager {
            tx: Mutex::new(watch::Sender::new(ready(settings.model()))),
            starts: AtomicUsize::new(0),
            steps: Mutex::default(),
            failures: OnceLock::new(),
            holds: InstallHolds::default(),
            pause_gate: Mutex::default(),
            repairs: Mutex::default(),
        }
    }

    /// An engine that starts from now on repairs its model with `repairs`.
    pub fn repaired_by(&self, repairs: Arc<dyn ModelRepairs>) {
        *lock(&self.repairs) = Some(repairs);
    }

    /// The next `pause` ends once this is notified.
    pub fn hold_next_pause(&self) -> Arc<Notify> {
        lock(&self.pause_gate).insert(Arc::default()).clone()
    }

    /// Its server says it is of `version`.
    pub fn say_version(&self, version: &str) {
        self.say(|s| s.version = Some(version.to_owned()));
    }

    /// It reports its status as `change` leaves it.
    pub fn say(&self, change: impl FnOnce(&mut ModelStatus)) {
        lock(&self.tx).send_modify(change);
    }

    /// It meets `failure` of the chat store.
    pub fn meet(&self, failure: StartFailure) {
        let failures = self.failures.get().expect("nobody is told");
        crate::channel::tell(failures, failure);
    }

    pub fn steps(&self) -> Vec<ModelStep> {
        lock(&self.steps).clone()
    }

    pub fn starts(&self) -> usize {
        self.starts.load(Ordering::SeqCst)
    }
}

impl Default for NoopModelManager {
    fn default() -> Self {
        NoopModelManager::new()
    }
}

#[async_trait]
impl ModelManager for NoopModelManager {
    fn start(&self, _log: LogSink) {
        self.starts.fetch_add(1, Ordering::SeqCst);
    }

    fn report_to(&self, failures: mpsc::UnboundedSender<StartFailure>) {
        self.failures.get_or_init(|| failures);
    }

    fn repairs(self: Arc<Self>) -> Option<Arc<dyn ModelRepairs>> {
        lock(&self.repairs).clone()
    }

    fn status(&self) -> watch::Receiver<ModelStatus> {
        lock(&self.tx).subscribe()
    }

    fn install_holds(&self) -> InstallHolds {
        self.holds.clone()
    }

    async fn shutdown(&self) {}

    async fn pause(&self, step: String) {
        lock(&self.steps).push(ModelStep::Pause);
        self.show_update(step);
        let gate = lock(&self.pause_gate).take();
        if let Some(gate) = gate {
            gate.notified().await;
        }
    }

    fn show_update(&self, step: String) {
        self.say(|s| s.state = ModelState::Updating { step });
    }

    async fn end_servers(&self, _program: &Path) -> Result<()> {
        lock(&self.steps).push(ModelStep::EndServers);
        Ok(())
    }

    fn resume(&self) {
        lock(&self.steps).push(ModelStep::Resume);
        self.say(|s| s.state = ModelState::Ready);
    }

    fn rebind(&self, config: &HostConfig) -> Result<()> {
        lock(&self.steps).push(ModelStep::Rebind);
        *lock(&self.tx) = watch::Sender::new(ready(config.settings.model()));
        Ok(())
    }

    async fn callable(&self, model: &ModelSettings) -> Result<String, ModelFailure> {
        Ok(model.id().to_owned())
    }
}
