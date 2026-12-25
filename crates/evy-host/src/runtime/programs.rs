//! The programs a runtime runs from, wherever they are on this computer: a tool of
//! `config/dependencies.json` and what it needs, as the last look found them.

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result};

use crate::config::{HostConfig, InstallSettings};
use crate::deps;
use crate::deps::environment::HostEnvironment;
use crate::deps::progress::ProgressSink;
use crate::deps::system::home;
use crate::deps::toolset::{Programs, Toolset};

/// Node.js, on which Pi, its adapter and the browser server run.
pub(super) const NODE: &str = "node";

/// One tool's programs, for one host.
#[derive(Debug)]
pub(super) struct ToolPrograms {
    /// Its name in `config/dependencies.json`.
    tool: &'static str,
    config: HostConfig,
    owner: HostEnvironment,
    /// Made at the first use, whose error then says why there is none. Kept from then on, since it
    /// remembers how long to wait after a failed install.
    toolset: tokio::sync::Mutex<Option<Toolset>>,
    found: Mutex<Programs>,
}

impl ToolPrograms {
    pub(super) fn new(
        tool: &'static str,
        config: &HostConfig,
        owner: HostEnvironment,
    ) -> ToolPrograms {
        ToolPrograms {
            tool,
            config: config.clone(),
            owner,
            toolset: tokio::sync::Mutex::new(None),
            found: Mutex::default(),
        }
    }

    pub(super) fn owner(&self) -> &HostEnvironment {
        &self.owner
    }

    /// What the last look found. Empty before the first; without the tool itself after one that
    /// failed.
    pub(super) fn found(&self) -> Programs {
        self.kept().clone()
    }

    /// The tool's own program, as the last look found it.
    pub(super) fn program(&self) -> Option<PathBuf> {
        let found = self.kept();
        found.get(self.tool).ok().map(|found| found.program.clone())
    }

    /// Finds the programs, and installs the missing ones.
    pub(super) async fn ensure(&self, progress: &ProgressSink) -> Result<Programs> {
        let mut toolset = self.toolset.lock().await;
        match self.made(&mut toolset)?.ensure(progress).await {
            Ok(programs) => Ok(self.keep(programs)),
            Err(mut failed) => {
                self.keep(std::mem::take(&mut failed.programs));
                Err(failed.into_error())
            }
        }
    }

    /// The programs a start runs: those of the last look while all of them are there, else those
    /// that are there now. Installs nothing, so a missing one is an error.
    pub(super) async fn for_start(&self) -> Result<Programs> {
        let found = self.found();
        if found.get(self.tool).is_ok() && found.all().iter().all(|found| found.program.is_file()) {
            return Ok(found);
        }
        let mut toolset = self.toolset.lock().await;
        Ok(self.keep(self.made(&mut toolset)?.locate().await?))
    }

    /// Has the next [`Self::ensure`] install the tool's own program again, which EVY installed.
    pub(super) async fn condemn(&self) -> Result<()> {
        let found = self.found();
        let mut toolset = self.toolset.lock().await;
        self.made(&mut toolset)?
            .condemn(found.get(self.tool)?)
            .await
    }

    /// The home of the computer the programs are on: the folder that stands for it, else the owner's.
    pub(super) fn computer_home(&self) -> Result<String> {
        home(self.config.install_home.as_deref(), &self.owner)
    }

    pub(super) fn install_settings(&self) -> &InstallSettings {
        self.config.settings.install()
    }

    fn made<'a>(&self, toolset: &'a mut Option<Toolset>) -> Result<&'a mut Toolset> {
        if toolset.is_none() {
            let registry = deps::registry()?;
            let made = Toolset::for_host(registry, self.tool, &self.config, &self.owner)?;
            *toolset = Some(made);
        }
        toolset.as_mut().context("the toolset was just made")
    }

    fn keep(&self, programs: Programs) -> Programs {
        self.kept().clone_from(&programs);
        programs
    }

    fn kept(&self) -> MutexGuard<'_, Programs> {
        self.found.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The folder that stands for this computer in a test.
    #[cfg(test)]
    pub(super) fn home(&self) -> &std::path::Path {
        (self.config.install_home.as_deref()).expect("a test names its own home")
    }
}
