//! A tool with everything it needs, for one host: each is looked for, and installed when it is
//! missing, before the tool that needs it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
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
#[derive(Clone, Debug, Default)]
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

impl FailedEnsure {
    /// What to tell me, and below it what only the log would say otherwise.
    pub fn into_error(self) -> anyhow::Error {
        let FailedEnsure { error, message, .. } = self;
        if format!("{error:#}") == message {
            return error;
        }
        // The message has the first of them as its reason.
        let causes: Vec<String> = error.chain().skip(1).map(ToString::to_string).collect();
        if causes.is_empty() {
            anyhow!(message)
        } else {
            anyhow!(causes.join(": ")).context(message)
        }
    }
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

#[cfg(test)]
impl FromIterator<Resolved> for Programs {
    fn from_iter<T: IntoIterator<Item = Resolved>>(programs: T) -> Programs {
        Programs(programs.into_iter().collect())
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

    /// The tool and what it needs where they are now. Installs nothing, so a missing one is an error.
    pub async fn locate(&mut self) -> Result<Programs> {
        let mut programs = Programs::default();
        for member in &mut self.members {
            let needs = member.needs(&programs)?;
            match member.installs.look(&needs).await? {
                Look::Found(found) => programs.0.push(found),
                Look::Missing => bail!(fill(&MESSAGES.missing, &[("tool", &member.label)])),
                Look::Held(message) => bail!(message),
            }
        }
        Ok(programs)
    }

    /// Removes the tool's `program`, so that the next [`Toolset::ensure`] installs it again. Only for
    /// one that EVY installed: what the tool needs stays.
    pub async fn condemn(&self, program: &Path) -> Result<()> {
        let tool = self.members.last().context("a toolset has its tool")?;
        let _held = hold(&self.lock).await?;
        tool.installs.remove(program).await
    }
}

impl Member {
    /// The folders of the programs it needs.
    fn needs(&self, programs: &Programs) -> Result<Vec<PathBuf>> {
        (self.needs.iter())
            .map(|tool| programs.folder(tool).map(Path::to_owned))
            .collect()
    }

    async fn ensure(
        &mut self,
        lock: &Path,
        programs: &Programs,
        progress: &ProgressSink,
    ) -> Result<Resolved, FailedInstall> {
        let needs = self.needs(programs).map_err(unrepaired)?;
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
