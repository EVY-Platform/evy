//! The programs a runtime runs from, wherever they are on this computer: a tool of
//! `config/dependencies.json` and what it needs, as the last look found them.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result, ensure};

use crate::config::{HostConfig, InstallSettings};
use crate::deps;
use crate::deps::InstallHolds;
use crate::deps::environment::HostEnvironment;
use crate::deps::progress::ProgressSink;
use crate::deps::system::home;
use crate::deps::toolset::{Programs, Toolset};

/// The start found other programs than the last [`ToolPrograms::ensure`] did, for which the runtime
/// has to be prepared again.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ProgramsChanged;

impl std::fmt::Display for ProgramsChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the installed programs changed")
    }
}

impl std::error::Error for ProgramsChanged {}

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
    /// The tools that are not installed, for all that the runtime runs from. Read and set while it
    /// installs, too.
    holds: InstallHolds,
    found: Mutex<Programs>,
    /// The next start runs what [`Self::ensure`] just found.
    ensured: AtomicBool,
}

impl ToolPrograms {
    pub(super) fn new(
        tool: &'static str,
        config: &HostConfig,
        owner: HostEnvironment,
        holds: InstallHolds,
    ) -> ToolPrograms {
        ToolPrograms {
            tool,
            config: config.clone(),
            owner,
            toolset: tokio::sync::Mutex::new(None),
            holds,
            found: Mutex::default(),
            ensured: AtomicBool::new(false),
        }
    }

    pub(super) fn owner(&self) -> &HostEnvironment {
        &self.owner
    }

    pub(super) fn holds(&self) -> &InstallHolds {
        &self.holds
    }

    /// What the last look found. Empty before the first; without the tool itself after one that
    /// failed.
    pub(super) fn found(&self) -> Programs {
        self.kept().clone()
    }

    /// Where the tool's own program is in `found` (empty without it), and the version of each
    /// program that says one.
    pub(super) fn described(&self, found: &Programs) -> (String, BTreeMap<String, String>) {
        let install =
            (found.get(self.tool).ok()).map_or_default(|found| found.program.display().to_string());
        let versions = (found.all().iter())
            .filter_map(|found| Some((found.tool.clone(), found.version.clone()?)))
            .collect();
        (install, versions)
    }

    /// Finds the programs, and installs the missing ones.
    pub(super) async fn ensure(&self, progress: &ProgressSink) -> Result<Programs> {
        let mut toolset = self.toolset.lock().await;
        match self.made(&mut toolset)?.ensure(progress).await {
            Ok(programs) => {
                self.ensured.store(true, Ordering::SeqCst);
                Ok(self.keep(programs))
            }
            Err(mut failed) => {
                self.keep(std::mem::take(&mut failed.programs));
                Err(failed.into_error())
            }
        }
    }

    /// The programs a start runs. The one after [`Self::ensure`] runs what that found. The owner may
    /// have replaced a program before a later one (a restart), which then looks again: the error is
    /// [`ProgramsChanged`] when what the last look found is gone or another version. Installs nothing.
    pub(super) async fn for_start(&self) -> Result<Programs> {
        if self.ensured.swap(false, Ordering::SeqCst) {
            return self.in_use().await;
        }
        let before = self.found();
        let now = self.look().await;
        if before.get(self.tool).is_err() {
            return now;
        }
        let now = now.context(ProgramsChanged)?;
        let known = |programs: &Programs| -> Vec<(PathBuf, Option<String>)> {
            (programs.all().iter())
                .map(|found| (found.program.clone(), found.version.clone()))
                .collect()
        };
        ensure!(known(&before) == known(&now), ProgramsChanged);
        Ok(now)
    }

    /// The programs a start runs, whatever the last one ran: those [`Self::ensure`] just found, else
    /// those that are there now. Installs nothing.
    pub(super) async fn now(&self) -> Result<Programs> {
        if self.ensured.swap(false, Ordering::SeqCst) {
            self.in_use().await
        } else {
            self.look().await
        }
    }

    /// The programs of the last look while all of them are there, else those that are there now.
    pub(super) async fn in_use(&self) -> Result<Programs> {
        let found = self.found();
        if found.get(self.tool).is_ok() && found.all().iter().all(|found| found.program.is_file()) {
            return Ok(found);
        }
        self.look().await
    }

    async fn look(&self) -> Result<Programs> {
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
            let made =
                Toolset::for_host(registry, self.tool, &self.config, &self.owner, &self.holds)?;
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
