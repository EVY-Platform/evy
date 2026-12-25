//! Where the manager gets a program to start when no server answers at a local address, and what the
//! host remembers of it.

use std::sync::Arc;

use evy_contracts::installs::Source;
use tokio::sync::watch;

use crate::api::{ModelState, ModelStatus};
use crate::config::Component;
use crate::deps::installs::{InstallLock, Installs, Look};
use crate::deps::progress::ProgressSink;
use crate::deps::provider::Resolved;
use crate::log::LogSink;
use crate::store::Store;

/// Shows each step of an install in `status`.
pub(super) fn installing(status: &watch::Sender<ModelStatus>) -> ProgressSink {
    let shown = status.clone();
    ProgressSink::new(move |step| {
        shown.send_modify(|s| s.state = ModelState::Installing { step });
    })
}

/// The tool that is the model server, and what EVY remembers of it.
#[derive(Clone, Debug)]
pub(super) struct ServerTool {
    /// Its name in `config/dependencies.json`.
    pub(super) name: &'static str,
    pub(super) installs: Installs,
    /// Held while the program is looked for and installed.
    pub(super) lock: InstallLock,
    pub(super) store: Arc<Store>,
}

impl ServerTool {
    /// The program to use. One with a version was just installed, and its server answers. The error
    /// is the `ModelState::Failed` text.
    pub(super) async fn program(
        &mut self,
        progress: &ProgressSink,
        log: &LogSink,
    ) -> Result<Resolved, String> {
        let looked = self.installs.look(&[]).await;
        match looked.map_err(|e| format!("{e:#}"))? {
            Look::Found(found) => return Ok(found),
            Look::Held(message) => return Err(message),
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
                    self.remember(placed)?;
                }
                Err(failed.message)
            }
        }
    }

    /// Saves which program is used, and says who installed it.
    pub(super) fn remember(&self, program: Resolved) -> Result<Source, String> {
        let saved = self.store.remember_program(program);
        saved.map(|p| p.source).map_err(|e| format!("{e:#}"))
    }

    /// Who installed the server that already runs here. EVY looks for no program then, so one it did
    /// not install itself was found.
    pub(super) fn running(&self) -> Result<Source, String> {
        let saved = self.store.installed_program(self.name);
        let saved = saved.map_err(|e| format!("{e:#}"))?;
        Ok(saved.map_or(Source::Found, |program| program.source))
    }
}
