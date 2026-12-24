//! Where the manager gets a program to start when no server answers at a local address: the one that
//! is there, else a fresh install, which it tries again only after a wait.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use evy_contracts::fill;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::api::{ModelState, ModelStatus};
use crate::config::{Component, InstallSettings};
use crate::deps::elevate::Refused;
use crate::deps::progress::ProgressSink;
use crate::deps::provider::{Provider, Resolved, Source};
use crate::deps::system::{Messages, minutes};
use crate::log::LogSink;
use crate::store::Store;

/// The tool that is the model server, and what EVY remembers of it.
#[derive(Clone, Debug)]
pub(super) struct ServerTool {
    /// Its name in `config/dependencies.json`.
    pub(super) name: String,
    pub(super) provider: Arc<dyn Provider>,
    pub(super) store: Arc<Store>,
    pub(super) messages: Messages,
    pub(super) settings: InstallSettings,
}

pub(super) struct Installs {
    tool: ServerTool,
    /// Failed installs in a row.
    failures: u32,
    held: Option<Held>,
}

/// After a failed install, until when no other is tried (`None`: until EVY starts again), and what
/// the status says meanwhile.
struct Held {
    until: Option<Instant>,
    message: String,
}

impl Installs {
    pub(super) fn new(tool: ServerTool) -> Installs {
        Installs {
            tool,
            failures: 0,
            held: None,
        }
    }

    /// The program to use. One with a version was just installed, and its server answers. The error
    /// is the `ModelState::Failed` text.
    pub(super) async fn program(
        &mut self,
        status: &watch::Sender<ModelStatus>,
        log: &LogSink,
    ) -> Result<Resolved, String> {
        // Looked for during a wait too: I may have installed it myself.
        if let Some(found) = self.tool.provider.locate() {
            self.held = None;
            self.failures = 0;
            return Ok(found);
        }
        if let Some(held) = &self.held
            && held.until.is_none_or(|until| Instant::now() < until)
        {
            return Err(held.message.clone());
        }
        let shown = status.clone();
        let progress = ProgressSink::new(move |step| {
            shown.send_modify(|s| s.state = ModelState::Installing { step });
        });
        log.info(
            Component::Model,
            format!("{} is not on this computer; installing it", self.tool.name),
        );
        match self.tool.provider.ensure(&progress).await {
            Ok(installed) => {
                self.held = None;
                self.failures = 0;
                Ok(installed)
            }
            Err(error) => {
                log.warn(
                    Component::Model,
                    format!("installing {}: {error:#}", self.tool.name),
                );
                // It is there all the same when only its server did not start.
                if let Some(placed) = self.tool.provider.locate() {
                    self.remember(Resolved {
                        source: Source::InstalledByEvy,
                        ..placed
                    })?;
                }
                Err(self.hold(&error))
            }
        }
    }

    fn hold(&mut self, error: &anyhow::Error) -> String {
        let messages = &self.tool.messages;
        let closed = matches!(error.downcast_ref(), Some(Refused::Closed));
        let (until, next) = if closed {
            (None, messages.stopped.clone())
        } else {
            let wait = wait_after(&self.tool.settings, self.failures);
            let next = fill(&messages.retried, &[("minutes", &minutes(wait))]);
            (Some(Instant::now() + wait), next)
        };
        self.failures = self.failures.saturating_add(1);
        let reason = error.to_string();
        let message = fill(&messages.failed, &[("reason", &reason), ("next", &next)]);
        self.held = Some(Held {
            until,
            message: message.clone(),
        });
        message
    }

    /// Saves which program is used, and says who installed it.
    pub(super) fn remember(&self, program: Resolved) -> Result<Source, String> {
        let saved = self.tool.store.remember_program(program);
        saved.map(|p| p.source).map_err(|e| format!("{e:#}"))
    }

    /// Who installed the server that already runs here. EVY looks for no program then, so one it did
    /// not install itself was found.
    pub(super) fn running(&self) -> Result<Source, String> {
        let saved = self.tool.store.installed_program(&self.tool.name);
        let saved = saved.map_err(|e| format!("{e:#}"))?;
        Ok(saved.map_or(Source::Found, |program| program.source))
    }
}

/// How long to wait after another failure when `before` came before it.
pub(super) fn wait_after(settings: &InstallSettings, before: u32) -> Duration {
    (settings.retry_multiplier.checked_pow(before))
        .and_then(|factor| settings.retry_min.checked_mul(factor))
        .map_or(settings.retry_max, |wait| wait.min(settings.retry_max))
}
