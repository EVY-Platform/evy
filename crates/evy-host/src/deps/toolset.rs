//! A tool with everything it needs, for one host: each is looked for, and installed when it is
//! missing, before the tool that needs it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use evy_contracts::fill;

use super::Registry;
use super::environment::HostEnvironment;
use super::installs::{
    FailedInstall, InstallHolds, InstallLock, Installs, Look, MESSAGES, labelled,
};
use super::progress::ProgressSink;
use super::provider::Resolved;
use crate::config::HostConfig;

/// A tool and what it needs. Kept between starts, since it remembers how long to wait after a failed
/// install.
#[derive(Debug)]
pub struct Toolset {
    lock: InstallLock,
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

impl FromIterator<Resolved> for Programs {
    fn from_iter<T: IntoIterator<Item = Resolved>>(programs: T) -> Programs {
        Programs(programs.into_iter().collect())
    }
}

impl Toolset {
    /// `tool` as its official installer brings it, for the host `config` is for. `owner` is the
    /// environment its commands take their allowed variables from. `holds` says which are not installed.
    pub fn for_host(
        registry: &Registry,
        tool: &str,
        config: &HostConfig,
        owner: &HostEnvironment,
        holds: &InstallHolds,
    ) -> Result<Toolset> {
        let members = (registry.needed_first(tool)?.into_iter())
            .map(|name| {
                let label = registry.label(name)?.to_owned();
                let provider = Arc::new(registry.system_tool(name, config, owner, Vec::new())?);
                Ok(Member {
                    needs: registry.tool(name)?.needs.clone(),
                    installs: Installs::new(
                        (name, &label),
                        provider,
                        config.settings.install(),
                        holds,
                    ),
                    label,
                })
            })
            .collect::<Result<_>>()?;
        Ok(Toolset {
            lock: registry.install_lock(config, owner)?,
            members,
        })
    }

    /// The tool and what it needs, installed where they were missing.
    pub async fn ensure(&mut self, progress: &ProgressSink) -> Result<Programs, FailedEnsure> {
        let mut programs = Programs::default();
        let held = self.lock.hold(progress).await;
        let _held = held.map_err(|error| FailedEnsure {
            message: format!("{error:#}"),
            error,
            programs: Programs::default(),
        })?;
        // What it needs is not installed either for a tool that waits for me.
        let waits = (self.members.iter()).find_map(|member| member.installs.waits_for_me());
        for member in &mut self.members {
            match member.ensure(&programs, waits.as_ref(), progress).await {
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

    /// The tool and what it needs where they are now, once no host installs anything. Installs
    /// nothing itself, so a missing one is an error.
    pub async fn locate(&mut self) -> Result<Programs> {
        let _held = self.lock.hold(&ProgressSink::discard()).await?;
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

    /// Has the next [`Toolset::ensure`] install the tool's `program` again. Only for one that EVY
    /// installed: what the tool needs stays.
    pub async fn condemn(&self, program: &Resolved) -> Result<()> {
        let tool = self.members.last().context("a toolset has its tool")?;
        let _held = self.lock.hold(&ProgressSink::discard()).await?;
        tool.installs.condemn(program).await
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
        programs: &Programs,
        waits: Option<&String>,
        progress: &ProgressSink,
    ) -> Result<Resolved, FailedInstall> {
        let needs = self.needs(programs).map_err(unrepaired)?;
        if let Some(found) = self.look(&needs).await? {
            return Ok(found);
        }
        if let Some(message) = waits {
            return Err(unrepaired(anyhow!(message.clone())));
        }
        let progress = labelled(progress, &self.label);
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

#[cfg(test)]
mod tests;
