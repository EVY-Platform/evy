//! Every tool of `config/dependencies.json` on one computer: looks at each, asks for its latest
//! version, and installs, updates or removes one. A tool comes after those it needs. What the owner's
//! hosts share is only touched while the lock of the installs is held.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use evy_contracts::installs::Source;
use evy_contracts::runtime_names::RuntimeKind;
use evy_contracts::{fill, version};
use futures::future::join_all;

use super::elevate::Refused;
use super::environment::HostEnvironment;
use super::installs::{InstallLock, MESSAGES};
use super::progress::ProgressSink;
use super::provider::{AfterFailure, FailedUpdate, Provider, Resolved, UpdateProgress, UpdateWay};
use super::{Purpose, Registry};
use crate::config::HostConfig;

/// The tools of one host. The default manages none.
#[derive(Debug, Default)]
pub struct ToolManager {
    lock: Option<InstallLock>,
    /// Each after those it needs.
    tools: Vec<ManagedTool>,
}

#[derive(Debug)]
pub struct ManagedTool {
    pub name: String,
    /// The name messages use.
    pub label: String,
    /// What it is an option for.
    pub purposes: Vec<Purpose>,
    /// `config/dependencies.json` chooses it for one of them.
    chosen: bool,
    needs: Vec<String>,
    provider: Arc<dyn Provider>,
}

/// What a look at a tool found.
#[derive(Clone, Debug)]
pub struct Looked {
    pub tool: String,
    /// `None`: it is not there.
    pub program: Option<Resolved>,
    /// Whether and how the program can be updated.
    pub way: Option<UpdateWay>,
    /// Why it could not be looked at, to tell me.
    pub failure: Option<String>,
}

/// What is known of the newer versions of a tool, kept between starts.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ToolUpdate {
    /// Its name in `config/dependencies.json`.
    pub tool: String,
    /// The latest version, as last looked up at `checked_at_ms`.
    pub latest: Option<String>,
    pub checked_at_ms: Option<i64>,
    /// The version to which the last update failed, and what I was told of it.
    pub failed_version: Option<String>,
    pub failure: Option<String>,
}

/// A change of a tool that failed.
#[derive(Debug)]
pub struct FailedChange {
    /// What to log.
    pub error: anyhow::Error,
    /// What to tell me.
    pub message: String,
    /// I closed the password prompt.
    pub closed: bool,
}

/// How a change of a tool ended.
#[derive(Debug)]
pub struct Changed {
    pub result: Result<(), FailedChange>,
    /// The tool, and what it needs where that was installed too, as they are now.
    pub now: Vec<Looked>,
}

/// An update that is asked for.
#[derive(Clone, Debug)]
pub struct WantedUpdate {
    /// The copy that is there, with its version also when only its running server says it.
    pub current: Resolved,
    pub latest: String,
}

impl ToolManager {
    /// The tools of the host `config` is for. `server_values` are what the spec of the model server's
    /// tool may name; `None` when the server is not on this computer, and then its tool is not there.
    pub fn for_host(
        registry: &Registry,
        config: &HostConfig,
        owner: &HostEnvironment,
        server_values: Option<&[(String, String)]>,
    ) -> Result<ToolManager> {
        let server = registry.chosen(Purpose::ModelServer);
        let lock = registry.install_lock(config, owner)?;
        ToolManager::new(registry, lock, |tool| {
            let values = match server_values {
                Some(values) if Some(tool) == server => values.to_vec(),
                None if Some(tool) == server => return Ok(None),
                _ => Vec::new(),
            };
            let tool = registry.system_tool(tool, config, owner, values)?;
            Ok(Some(Arc::new(tool)))
        })
    }

    /// The tools for which `provider` has one.
    pub(super) fn new(
        registry: &Registry,
        lock: InstallLock,
        provider: impl Fn(&str) -> Result<Option<Arc<dyn Provider>>>,
    ) -> Result<ToolManager> {
        let mut tools: Vec<ManagedTool> = Vec::new();
        for name in registry.all_needed_first()? {
            let Some(provider) = provider(name)? else {
                continue;
            };
            let for_it = |purpose: &Purpose| registry.options(*purpose).iter().any(|o| o == name);
            tools.push(ManagedTool {
                name: name.to_owned(),
                label: registry.label(name)?.to_owned(),
                purposes: Purpose::ALL.into_iter().filter(for_it).collect(),
                chosen: (Purpose::ALL.into_iter()).any(|p| registry.chosen(p) == Some(name)),
                needs: registry.tool(name)?.needs.clone(),
                provider,
            });
        }
        Ok(ToolManager {
            lock: Some(lock),
            tools,
        })
    }

    pub fn tools(&self) -> &[ManagedTool] {
        &self.tools
    }

    /// Whether `tool` is one of `users`, or something one of them needs.
    fn serves(&self, tool: &str, users: &[&str]) -> bool {
        users.iter().any(|user| {
            let needs = self.tool(user).map_or_default(|user| &user.needs[..]);
            let needs: Vec<&str> = needs.iter().map(String::as_str).collect();
            *user == tool || self.serves(tool, &needs)
        })
    }

    /// Whether the runtime `kind` runs from `tool`.
    pub fn runs(&self, kind: RuntimeKind, tool: &str) -> bool {
        let browser = self.chosen(Purpose::BrowserTools).into_iter();
        let agent = [kind.as_str(), kind.features_program()];
        self.serves(tool, &browser.chain(agent).collect::<Vec<_>>())
    }

    /// Whether the model server runs from `tool`.
    pub fn serves_model(&self, tool: &str) -> bool {
        let server = self.chosen(Purpose::ModelServer);
        self.serves(tool, server.as_slice())
    }

    fn chosen(&self, purpose: Purpose) -> Option<&str> {
        (self.tools.iter())
            .find(|tool| tool.chosen && tool.purposes.contains(&purpose))
            .map(|tool| tool.name.as_str())
    }

    /// The name messages use for `name`.
    pub fn label<'a>(&'a self, name: &'a str) -> &'a str {
        self.tool(name).map_or(name, |tool| &tool.label)
    }

    fn tool(&self, name: &str) -> Option<&ManagedTool> {
        self.tools.iter().find(|tool| tool.name == name)
    }

    /// The provider of `name`, once no other host changes a tool.
    async fn begin(&self, name: &str, progress: &ProgressSink) -> Result<Held<'_>> {
        let tool = self.tool(name);
        let tool = tool.with_context(|| format!("no tool is named {name}"))?;
        let lock = self.lock.as_ref().context("there is no lock")?;
        Ok(Held {
            tool,
            _lock: lock.hold(progress).await?,
        })
    }

    /// Where every tool is now. Installs nothing.
    pub async fn look(&self) -> Result<Vec<Looked>> {
        let Some(lock) = &self.lock else {
            return Ok(Vec::new());
        };
        let _held = lock.hold(&ProgressSink::discard()).await?;
        let mut all: Vec<Looked> = Vec::new();
        for tool in &self.tools {
            let looked = tool.look(&folders(tool, &all)).await;
            all.push(looked);
        }
        Ok(all)
    }

    /// The latest version of each tool, or what to tell me when it could not be looked up.
    pub async fn newest(&self) -> Vec<(String, Result<String, String>)> {
        join_all(self.tools.iter().map(async |tool| {
            let newest = tool.provider.newest().await;
            let newest = newest.map_err(|e| tool.says(&MESSAGES.not_checked, &e));
            (tool.name.clone(), newest)
        }))
        .await
    }

    /// Installs `name` and what it needs, where they are missing.
    pub async fn install(&self, name: &str, progress: &ProgressSink) -> Changed {
        let held = match self.begin(name, progress).await {
            Ok(held) => held,
            Err(error) => return Changed::not_begun(error),
        };
        let mut now = Vec::new();
        for tool in &self.tools {
            if !self.serves(&tool.name, &[name]) {
                continue;
            }
            let needs = folders(tool, &now);
            let looked = tool.look(&needs).await;
            if looked.program.is_some() {
                now.push(looked);
                continue;
            }
            let installed = if let Some(failure) = looked.failure {
                Err(anyhow!(failure))
            } else {
                let progress = tool.installing(progress, tool.name != name);
                tool.provider.install(&needs, &progress).await.map(drop)
            };
            now.push(tool.look(&needs).await);
            if let Err(error) = installed {
                let message = held.tool.says(&MESSAGES.not_installed, &error);
                return Changed {
                    result: Err(FailedChange::new(error, message)),
                    now,
                };
            }
        }
        Changed {
            result: Ok(()),
            now,
        }
    }

    /// Brings `wanted` up to date, unless another host did meanwhile.
    pub async fn update(&self, wanted: &WantedUpdate, progress: &UpdateProgress) -> Changed {
        let name = &wanted.current.tool;
        let held = match self.begin(name, &progress.updating).await {
            Ok(held) => held,
            Err(error) => return Changed::not_begun(error),
        };
        let mut needed = Vec::new();
        for other in self.tools.iter().filter(|other| other.name != *name) {
            if self.serves(&other.name, &[name]) {
                let looked = other.look(&folders(other, &needed)).await;
                needed.push(looked);
            }
        }
        let tool = held.tool;
        let needs = folders(tool, &needed);
        let before = tool.look(&needs).await;
        if before.is_at_least(&wanted.latest) {
            return Changed {
                result: Ok(()),
                now: vec![before],
            };
        }
        let updated = (tool.provider)
            .update(&wanted.current, &needs, progress)
            .await;
        let mut now = tool.look(&needs).await;
        let result = match updated {
            Ok(updated) => {
                now.know(updated);
                Ok(())
            }
            Err(failed) => {
                let message = failed.message(&tool.label);
                let FailedUpdate { error, after } = failed;
                let error = match after {
                    AfterFailure::Unchanged | AfterFailure::WentBack => {
                        now.know(wanted.current.clone());
                        error
                    }
                    AfterFailure::Lost(why) => error.context(format!("{why:#}")),
                };
                Err(FailedChange::new(error, message))
            }
        };
        Changed {
            result,
            now: vec![now],
        }
    }

    /// Removes `name`, which EVY installed.
    pub async fn remove(&self, name: &str) -> Changed {
        let held = match self.begin(name, &ProgressSink::discard()).await {
            Ok(held) => held,
            Err(error) => return Changed::not_begun(error),
        };
        let mut all: Vec<Looked> = Vec::new();
        for tool in self.tools.iter().filter(|t| self.serves(&t.name, &[name])) {
            let looked = tool.look(&folders(tool, &all)).await;
            all.push(looked);
        }
        let tool = held.tool;
        let program = all.pop().and_then(|looked| looked.program);
        let removed = match &program {
            Some(program) => tool.provider.remove(program).await,
            None => Ok(()),
        };
        let result = removed.map_err(|error| {
            let message = tool.says(&MESSAGES.not_taken_away, &error);
            FailedChange::new(error, message)
        });
        Changed {
            result,
            now: vec![tool.look(&folders(tool, &all)).await],
        }
    }
}

/// A tool while no other host changes one.
struct Held<'a> {
    tool: &'a ManagedTool,
    _lock: super::installs::Held,
}

/// The folders of the programs `tool` needs that are in `looked`.
fn folders(tool: &ManagedTool, looked: &[Looked]) -> Vec<PathBuf> {
    let programs = (tool.needs.iter()).filter_map(|need| {
        let looked = looked.iter().find(|looked| looked.tool == *need)?;
        looked.program.as_ref()
    });
    programs
        .filter_map(|found| Some(found.program.parent()?.to_owned()))
        .collect()
}

impl ManagedTool {
    async fn look(&self, needs: &[PathBuf]) -> Looked {
        let looked = async {
            let program = self.provider.locate(needs).await?;
            let way = (program.as_ref()).map(|program| self.provider.update_way(program));
            anyhow::Ok((program, way.transpose()?))
        };
        let (program, way, failure) = match looked.await {
            Ok((program, way)) => (program, way, None),
            Err(error) => (None, None, Some(format!("{error:#}"))),
        };
        Looked {
            tool: self.name.clone(),
            program,
            way,
            failure,
        }
    }

    /// `message` about it, for the reason `error`.
    fn says(&self, message: &str, error: &anyhow::Error) -> String {
        let reason = error.to_string();
        fill(message, &[("tool", &self.label), ("reason", &reason)])
    }

    /// Shows the steps of its install in `progress`, with its `named` label when another tool's
    /// install shows there.
    fn installing(&self, progress: &ProgressSink, named: bool) -> ProgressSink {
        if !named {
            return progress.clone();
        }
        let (shown, label) = (progress.clone(), self.label.clone());
        ProgressSink::new(move |step| {
            let values = [("tool", label.as_str()), ("step", step.as_str())];
            shown.report(fill(&MESSAGES.installing, &values));
        })
    }
}

impl Looked {
    /// A server that was found says no version, and what just ended knows it.
    fn know(&mut self, known: Resolved) {
        if let Some(program) = &mut self.program
            && program.program == known.program
            && program.version.is_none()
        {
            program.version = known.version;
        }
    }

    fn is_at_least(&self, latest: &str) -> bool {
        let found = self.program.as_ref().and_then(|p| p.version.as_deref());
        found.is_some_and(|found| version::at_least(found, latest).unwrap_or(false))
    }

    /// Whether EVY installed the program.
    pub fn is_evys(&self) -> bool {
        (self.program.as_ref()).is_some_and(|found| found.source == Source::InstalledByEvy)
    }
}

impl Changed {
    fn not_begun(error: anyhow::Error) -> Changed {
        let message = format!("{error:#}");
        Changed {
            result: Err(FailedChange::new(error, message)),
            now: Vec::new(),
        }
    }
}

impl FailedChange {
    /// What to tell me of an update that `error` kept from beginning.
    pub fn not_updated(label: &str, error: &anyhow::Error) -> String {
        fill(
            &MESSAGES.not_updated.unchanged,
            &[("tool", label), ("reason", &format!("{error:#}"))],
        )
    }

    pub fn new(error: anyhow::Error, message: String) -> FailedChange {
        FailedChange {
            closed: matches!(error.downcast_ref(), Some(Refused::Closed)),
            error,
            message,
        }
    }
}
