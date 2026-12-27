//! Where the manager gets a program to start when no server answers at a local address, and what the
//! host remembers of it.

use std::sync::{Arc, OnceLock};

use anyhow::{Result, anyhow};
use tokio::sync::{mpsc, watch};

use crate::api::model::{ModelState, ModelStatus};
use crate::api::{StartFailure, StartPart};
use crate::channel;
use crate::config::Component;
use crate::deps::environment::HostEnvironment;
use crate::deps::installs::{InstallHolds, InstallLock, Installs, Look, held_by};
use crate::deps::manager::FailedChange;
use crate::deps::progress::ProgressSink;
use crate::deps::provider::Resolved;
use crate::log::LogSink;
use crate::store::{Store, database_failed};

/// Shows each step of an install in `status`.
pub(super) fn installing(status: &watch::Sender<ModelStatus>) -> ProgressSink {
    let shown = status.clone();
    ProgressSink::new(move |step| {
        shown.send_modify(|s| s.state = ModelState::Installing { step });
    })
}

/// Tells both of each step.
pub(super) fn with(one: &ProgressSink, other: &ProgressSink) -> ProgressSink {
    let (one, other) = (one.clone(), other.clone());
    ProgressSink::new(move |step| {
        one.report(&step);
        other.report(step);
    })
}

/// The tool that is the model server, and what EVY remembers of it.
#[derive(Clone, Debug)]
pub(super) struct ServerTool {
    /// Its name in `config/dependencies.json`.
    pub(super) name: &'static str,
    pub(super) installs: Installs,
    /// Those of `installs`.
    pub(super) holds: InstallHolds,
    /// Held while the program is looked for and installed.
    pub(super) lock: InstallLock,
    pub(super) store: Arc<Store>,
    /// Who is told when the database of `store` failed.
    pub(super) failures: Arc<OnceLock<mpsc::UnboundedSender<StartFailure>>>,
    /// For whom it is installed.
    pub(super) owner: HostEnvironment,
}

impl ServerTool {
    /// The program to use, installed when there is none. One with a version was just installed, and its
    /// server answers.
    pub(super) async fn program(
        &mut self,
        progress: &ProgressSink,
        log: &LogSink,
    ) -> Result<Resolved, FailedChange> {
        match self.installs.look(&[]).await.map_err(unusable)? {
            Look::Found(found) => return Ok(found),
            Look::Held(message) => {
                return Err(FailedChange {
                    error: anyhow!(message.clone()),
                    message,
                    held: self.holds.reason(self.name).flatten(),
                });
            }
            Look::Missing => {}
        }
        log.info(
            Component::Model,
            format!("{} is not on this computer; installing it", self.name),
        );
        match self.installs.install(&[], progress).await {
            Ok(installed) => Ok(installed),
            Err(failed) => {
                log.warn(
                    Component::Model,
                    format!("installing {}: {:#}", self.name, failed.error),
                );
                if let Some(placed) = failed.placed {
                    self.remember(placed).map_err(unusable)?;
                }
                Err(FailedChange {
                    held: held_by(&failed.error),
                    error: failed.error,
                    message: failed.message,
                })
            }
        }
    }

    /// Saves which program is used, and who installed it. A failure of the database is the engine's,
    /// which stops for it.
    pub(super) fn remember(&self, program: Resolved) -> Result<()> {
        let saved = self.store.remember_program(program);
        saved.map(drop).inspect_err(|e| self.store_failed(e))
    }

    /// Tells the engine about `error` of the store, when the database itself failed.
    pub(super) fn store_failed(&self, error: &anyhow::Error) {
        if database_failed(error)
            && let Some(failures) = self.failures.get()
        {
            let failure = StartFailure::at(StartPart::ChatStore, self.store.path(), error);
            channel::tell(failures, failure);
        }
    }
}

/// The program that is there cannot be used, and no install changes that.
fn unusable(error: anyhow::Error) -> FailedChange {
    FailedChange {
        message: format!("{error:#}"),
        error,
        held: None,
    }
}
