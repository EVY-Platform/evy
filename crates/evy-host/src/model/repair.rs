//! What brings a server or a model of this computer back. The engine has each done once, when a check
//! failed, and checks again after it. Dropping one ends it where it is.

use std::path::Path;

use anyhow::{Context as _, Result, anyhow};
use async_trait::async_trait;

use super::install::{installing, with};
use super::manager::{ModelRepairs, Program, lock};
use super::{OllamaManager, Worker};
use crate::config::Component;
use crate::deps::manager::FailedChange;
use crate::deps::progress::ProgressSink;
use crate::deps::provider::Resolved;
use crate::log::LogSink;

/// Has the server managed again once a repair ended, however it did. The manager does not start it: that
/// is another repair.
struct Again<'a>(&'a OllamaManager);

impl Drop for Again<'_> {
    fn drop(&mut self) {
        self.0.manage(false);
    }
}

impl OllamaManager {
    /// The worker of a repair, while the manager's own does nothing.
    async fn take_over(&self) -> (Worker, Again<'_>) {
        let again = Again(self);
        self.stop_work().await;
        let log = lock(&self.log).clone();
        (self.worker(log.unwrap_or_else(LogSink::discard)), again)
    }
}

/// `error`, for me and for the log.
fn failed(error: anyhow::Error) -> FailedChange {
    FailedChange {
        message: format!("{error:#}"),
        error,
        held: None,
    }
}

#[async_trait]
impl ModelRepairs for OllamaManager {
    fn program(&self) -> Program {
        lock(&self.program).clone()
    }

    async fn install_server(&self, progress: &ProgressSink) -> Result<(), FailedChange> {
        let (mut worker, _again) = self.take_over().await;
        worker.install(progress).await
    }

    async fn start_server(&self, progress: &ProgressSink) -> Result<(), FailedChange> {
        let (mut worker, _again) = self.take_over().await;
        let shown = with(&installing(&worker.tx), progress);
        let Err(silent) = worker.version().await else {
            return Ok(());
        };
        let started = worker.start_server(&shown, &silent).await;
        started.map(drop).map_err(failed)
    }

    async fn download(&self, progress: &ProgressSink) -> Result<(), FailedChange> {
        let (mut worker, _again) = self.take_over().await;
        worker.download(progress).await.map_err(failed)
    }
}

impl Worker {
    /// Installs the server's program, unless it is there by now, and has the server answer.
    async fn install(&mut self, progress: &ProgressSink) -> Result<(), FailedChange> {
        let shown = with(&installing(&self.tx), progress);
        let program = {
            let held = self.tool.lock.hold(&shown).await.map_err(failed)?;
            if held.waited && self.version().await.is_ok() {
                return Ok(());
            }
            self.tool.program(&shown, &self.log).await?
        };
        let endpoint = self.config.endpoint();
        let version = match &program.version {
            Some(version) => {
                let line = format!("installed Ollama {version}, which answers at {endpoint}");
                self.log.info(Component::Model, line);
                version.clone()
            }
            None => (self.answering(&program.program).await).map_err(failed)?,
        };
        let version = Some(version);
        let saved = self.tool.remember(Resolved { version, ..program });
        saved.map_err(failed)
    }

    /// The version of the server that answers, from `program` when none does yet.
    async fn answering(&mut self, program: &Path) -> Result<String> {
        match self.version().await {
            Ok(version) => Ok(version),
            Err(silent) => self.serve(program, &silent).await,
        }
    }

    /// Downloads the model when it is missing, or when EVY can prove that it downloaded the one that is
    /// there. EVY's copy is made again after it.
    async fn download(&mut self, progress: &ProgressSink) -> Result<()> {
        let model = self.config.model.clone();
        let tags = self.tags().await?;
        let there = tags.find(&model).is_some();
        if !there || self.downloaded(&tags)? {
            let line = format!("downloading {model}");
            self.log.info(Component::Model, line);
            self.pull(progress)
                .await
                .with_context(|| format!("downloading {model}"))?;
            let tags = self.tags().await?;
            if tags.find(&model).is_none() {
                return Err(anyhow!("{model} is not there after its download"));
            }
            self.remember_download(&tags)?;
            self.log
                .info(Component::Model, format!("{model} downloaded"));
        }
        self.ensure_copy(true).await.map(drop)
    }
}
