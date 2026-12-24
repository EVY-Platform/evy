//! A tool with everything it needs, for one host: each is looked for, and installed when it is
//! missing, before the tool that needs it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use evy_contracts::fill;

use super::Registry;
use super::installs::{FailedInstall, Installs, Look, MESSAGES};
use super::progress::ProgressSink;
use super::provider::Resolved;
use super::recipe::{self, HostEnvironment};
use super::system::home;
use crate::config::HostConfig;

/// A tool and what it needs. Kept between starts, since it remembers how long to wait after a failed
/// install.
#[derive(Debug)]
pub struct Toolset {
    /// Held during an install. All of the owner's hosts share it, as they share the programs.
    lock: PathBuf,
    /// Every tool after those it needs, so the tool itself is the last.
    members: Vec<Member>,
}

#[derive(Debug)]
struct Member {
    label: String,
    needs: Vec<String>,
    installs: Installs,
}

/// The programs of a [`Toolset`] that are on this computer, in the order they were ensured.
#[derive(Debug, Default)]
pub struct Programs(Vec<Resolved>);

/// Why a tool cannot be used.
#[derive(Debug)]
pub struct FailedEnsure {
    /// What to log.
    pub error: anyhow::Error,
    /// What to tell me.
    pub message: String,
    /// What is on this computer all the same, for the host to remember who installed it.
    pub programs: Programs,
}

impl Programs {
    pub fn all(&self) -> &[Resolved] {
        &self.0
    }

    /// The program of `tool`, by its name in `config/dependencies.json`.
    pub fn get(&self, tool: &str) -> Result<&Resolved> {
        (self.0.iter().find(|program| program.tool == tool))
            .with_context(|| format!("{tool} was not ensured"))
    }

    /// The folder of `tool`'s program, for a `PATH`.
    pub fn folder(&self, tool: &str) -> Result<&Path> {
        let program = &self.get(tool)?.program;
        (program.parent()).with_context(|| format!("{} is in no folder", program.display()))
    }
}

impl Toolset {
    /// `tool` as its official installer brings it, for the host `config` is for. `owner` is the
    /// environment its commands take their allowed variables from.
    pub fn for_host(
        registry: &Registry,
        tool: &str,
        config: &HostConfig,
        owner: &HostEnvironment,
    ) -> Result<Toolset> {
        let members = (registry.needed_first(tool)?.into_iter())
            .map(|name| {
                let label = registry.label(name)?.to_owned();
                let provider = Arc::new(registry.system_tool(name, config, owner, Vec::new())?);
                Ok(Member {
                    needs: registry.official(name)?.needs.clone(),
                    installs: Installs::new(&label, provider, config.settings.install()),
                    label,
                })
            })
            .collect::<Result<_>>()?;
        let home = home(config.install_home.as_deref(), owner)?;
        Ok(Toolset {
            lock: fill(registry.lock()?, &[("home", &home)]).into(),
            members,
        })
    }

    /// The tool and what it needs, installed where they were missing.
    pub async fn ensure(&mut self, progress: &ProgressSink) -> Result<Programs, FailedEnsure> {
        let mut programs = Programs::default();
        for member in &mut self.members {
            match member.ensure(&self.lock, &programs, progress).await {
                Ok(program) => programs.0.push(program),
                Err(FailedInstall {
                    error,
                    message,
                    placed,
                }) => {
                    programs.0.extend(placed);
                    return Err(FailedEnsure {
                        error,
                        message,
                        programs,
                    });
                }
            }
        }
        Ok(programs)
    }
}

impl Member {
    async fn ensure(
        &mut self,
        lock: &Path,
        programs: &Programs,
        progress: &ProgressSink,
    ) -> Result<Resolved, FailedInstall> {
        let needs = (self.needs.iter())
            .map(|tool| programs.folder(tool).map(Path::to_owned))
            .collect::<Result<Vec<_>>>()
            .map_err(unrepaired)?;
        if let Some(found) = self.look(&needs).await? {
            return Ok(found);
        }
        let _held = hold(lock).await.map_err(unrepaired)?;
        // Another host may have installed it while this one waited.
        if let Some(found) = self.look(&needs).await? {
            return Ok(found);
        }
        let (shown, label) = (progress.clone(), self.label.clone());
        let progress = ProgressSink::new(move |step| {
            let values = [("tool", label.as_str()), ("step", step.as_str())];
            shown.report(fill(&MESSAGES.installing, &values));
        });
        self.installs.install(&needs, &progress).await
    }

    /// `None`: it is missing, and may be installed now.
    async fn look(&mut self, needs: &[PathBuf]) -> Result<Option<Resolved>, FailedInstall> {
        match self.installs.look(needs).await.map_err(unrepaired)? {
            Look::Found(found) => Ok(Some(found)),
            Look::Missing => Ok(None),
            Look::Held(message) => Err(FailedInstall {
                error: anyhow!(message.clone()),
                message,
                placed: None,
            }),
        }
    }
}

/// A failure before any installer ran.
fn unrepaired(error: anyhow::Error) -> FailedInstall {
    FailedInstall {
        message: format!("{error:#}"),
        error,
        placed: None,
    }
}

async fn hold(lock: &Path) -> Result<std::fs::File> {
    let folder = lock.parent().context("the lock is in no folder")?;
    (tokio::fs::create_dir_all(folder).await)
        .with_context(|| format!("creating {}", folder.display()))?;
    recipe::lock(lock).await
}

#[cfg(test)]
mod tests;
