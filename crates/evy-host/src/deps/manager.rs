//! Every tool of `config/dependencies.json` on one computer: looks at each, asks for its latest
//! version, and installs, updates or removes one. A tool comes after those it needs. What the owner's
//! hosts share is only touched while the lock of the installs is held.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use evy_contracts::messages::HoldReason;
use evy_contracts::runtime_names::RuntimeKind;
use evy_contracts::{fill, version};
use futures::future::join_all;

use super::environment::HostEnvironment;
use super::installs::{InstallLock, MESSAGES, held_by, labelled};
use super::progress::ProgressSink;
use super::provider::{
    AfterFailure, FailedUpdate, Maintained, Pending, Resolved, UpdateProgress, UpdateWay, WentBack,
};
use super::toolset::Programs;
use super::{Purpose, Registry};
use crate::config::HostConfig;

/// The tools of one host.
#[derive(Debug)]
pub struct ToolManager {
    lock: InstallLock,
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
    /// The runtimes that run from it.
    pub runtimes: Vec<RuntimeKind>,
    /// Those of them whose full check judges its updates: their agent itself runs from it.
    pub judges: Vec<RuntimeKind>,
    /// The model server runs from it.
    pub serves_model: bool,
    needs: Vec<String>,
    /// It and all that it needs, each after those it needs itself.
    chain: Vec<String>,
    provider: Arc<dyn Maintained>,
}

/// How a tool is looked for.
#[derive(Clone, Copy)]
enum LookBy {
    /// [`Provider::locate`](super::provider::Provider::locate), under the lock of the installs.
    Recovering,
    /// [`Provider::observe`](super::provider::Provider::observe).
    Reading,
}

/// What a look at a tool found.
#[derive(Clone, Debug)]
pub struct Looked {
    pub tool: String,
    /// `None`: it is not there.
    pub program: Option<Resolved>,
    /// Whether and how the program can be updated.
    pub way: Option<UpdateWay>,
    /// Its update that is not judged yet.
    pub pending: Option<Pending>,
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
    /// Why it is not to be tried again by itself. `None`: it is an ordinary failure.
    pub held: Option<HoldReason>,
}

/// How a change of a tool ended, and what came of it.
#[derive(Debug)]
pub struct Changed<T = ()> {
    pub result: Result<T, FailedChange>,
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
        provider: impl Fn(&str) -> Result<Option<Arc<dyn Maintained>>>,
    ) -> Result<ToolManager> {
        let (mut runs, mut agents) = (Vec::new(), Vec::new());
        for kind in RuntimeKind::ALL {
            runs.push((kind, registry.run_by(kind)?));
            agents.push((kind, registry.agent_tools(kind)?));
        }
        let server = registry.chosen(Purpose::ModelServer);
        let server = server.map(|server| registry.needed_first(server));
        let server = server.transpose()?.unwrap_or_default();
        let mut tools: Vec<ManagedTool> = Vec::new();
        for name in registry.all_needed_first()? {
            let Some(provider) = provider(name)? else {
                continue;
            };
            let for_it = |purpose: &Purpose| registry.options(*purpose).iter().any(|o| o == name);
            let from_it = |of: &[(RuntimeKind, Vec<&str>)]| -> Vec<RuntimeKind> {
                let of = of.iter().filter(|(_, tools)| tools.contains(&name));
                of.map(|(kind, _)| *kind).collect()
            };
            let chain = registry.needed_first(name)?;
            tools.push(ManagedTool {
                name: name.to_owned(),
                label: registry.label(name)?.to_owned(),
                purposes: Purpose::ALL.into_iter().filter(for_it).collect(),
                runtimes: from_it(&runs),
                judges: from_it(&agents),
                serves_model: server.contains(&name),
                needs: registry.tool(name)?.needs.clone(),
                chain: chain.into_iter().map(str::to_owned).collect(),
                provider,
            });
        }
        Ok(ToolManager { lock, tools })
    }

    pub fn tools(&self) -> &[ManagedTool] {
        &self.tools
    }

    /// `tool` after all that it needs.
    fn chain(&self, tool: &ManagedTool) -> impl Iterator<Item = &ManagedTool> {
        (self.tools.iter()).filter(|other| tool.chain.contains(&other.name))
    }

    /// The tool named `name`, once no other host changes a tool.
    async fn begin(&self, name: &str, progress: &ProgressSink) -> Result<Held<'_>> {
        let tool = self.tools.iter().find(|tool| tool.name == name);
        let tool = tool.with_context(|| format!("no tool is named {name}"))?;
        Ok(Held {
            tool,
            _lock: self.lock.hold(progress).await?,
        })
    }

    /// Where every tool is now. Installs nothing.
    pub async fn look(&self) -> Result<Vec<Looked>> {
        let _held = self.lock.hold(&ProgressSink::discard()).await?;
        Ok(look_at(self.tools.iter()).await)
    }

    /// Where every tool is now, from reading alone and without waiting for another host. While one
    /// changes the tools, those that are not found are left out: they may be there in a moment.
    pub async fn observe(&self) -> Result<Vec<Looked>> {
        self.observe_those(|_| true).await
    }

    /// [`Self::observe`], of the tools whose name is `wanted` alone. What one of them needs is `wanted` too.
    pub(crate) async fn observe_those(&self, wanted: impl Fn(&str) -> bool) -> Result<Vec<Looked>> {
        let mut all = Vec::new();
        for tool in self.tools.iter().filter(|tool| wanted(&tool.name)) {
            let looked = tool.looked(LookBy::Reading, &all).await;
            all.push(looked);
        }
        if all.iter().any(|looked| looked.program.is_none()) && self.lock.is_held()? {
            all.retain(|looked| looked.program.is_some());
        }
        Ok(all)
    }

    /// The latest version of each of [`Self::tools`], or what to tell me when it could not be looked
    /// up.
    pub async fn newest(&self) -> Vec<Result<String, String>> {
        join_all(self.tools.iter().map(async |tool| {
            let newest = tool.provider.newest().await;
            newest.map_err(|e| tool.says(&MESSAGES.not_checked, &e))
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
        for tool in self.chain(held.tool) {
            let looked = tool.look(&now).await;
            if looked.program.is_some() {
                now.push(looked);
                continue;
            }
            let installed = match looked.failure {
                Some(failure) => Err(anyhow!(failure)),
                None if tool.name == name => tool.install(&now, progress).await,
                None => tool.install(&now, &labelled(progress, &tool.label)).await,
            };
            let looked = tool.look(&now).await;
            now.push(looked);
            if let Err(error) = installed {
                let message = held.tool.says(&MESSAGES.not_installed, &error);
                return Changed {
                    now,
                    ..Changed::failed(error, message)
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
        let tool = held.tool;
        let mut there = look_at(self.chain(tool)).await;
        let Some(mut before) = there.pop() else {
            return Changed::not_begun(anyhow!("{name} was not looked at"));
        };
        if before.is_at_least(&wanted.latest) {
            return Changed {
                result: Ok(()),
                now: vec![before],
            };
        }
        if before.pending.is_some() {
            let error = anyhow!(MESSAGES.unjudged.clone());
            return Changed {
                now: vec![before],
                ..Changed::not_updated(&tool.label, error)
            };
        }
        before.know(&wanted.current);
        let current = match before.wanted(&wanted.current) {
            Ok(current) => current,
            Err(error) => {
                return Changed {
                    now: vec![before],
                    ..Changed::not_updated(&tool.label, error)
                };
            }
        };
        let updated = tool.update(current, &there, progress).await;
        let failed = match updated {
            Ok(updated) => {
                let mut now = tool.look(&there).await;
                now.know(&updated);
                return Changed {
                    result: Ok(()),
                    now: vec![now],
                };
            }
            Err(failed) => failed,
        };
        let mut now = tool.look(&there).await;
        let message = failed.message(&tool.label);
        let FailedUpdate { error, after } = failed;
        let error = match after {
            AfterFailure::Unchanged | AfterFailure::WentBack => {
                now.know(current);
                error
            }
            AfterFailure::Lost(why) => error.context(format!("{why:#}")),
        };
        Changed {
            now: vec![now],
            ..Changed::failed(error, message)
        }
    }

    /// Drops the version of `name` before its pending update `id`, which works. Another update, or
    /// one that is settled, stays as it is.
    pub async fn accept(&self, name: &str, id: &str) -> Changed {
        let held = match self.begin(name, &ProgressSink::discard()).await {
            Ok(held) => held,
            Err(error) => return Changed::not_begun(error),
        };
        let tool = held.tool;
        let accepted = tool.provider.accept(id).await;
        let mut there = look_at(self.chain(tool)).await;
        let result = accepted.map_err(|error| {
            let message = format!("{error:#}");
            FailedChange::new(error, message)
        });
        Changed {
            result,
            now: there.pop().into_iter().collect(),
        }
    }

    /// Puts back the version of `name` before its pending update `id`, which does not work. `None`:
    /// that one is settled, and nothing was done.
    pub async fn put_back(
        &self,
        name: &str,
        id: &str,
        progress: &ProgressSink,
    ) -> Changed<Option<WentBack>> {
        let held = match self.begin(name, progress).await {
            Ok(held) => held,
            Err(error) => return Changed::not_begun(error),
        };
        let tool = held.tool;
        let needs = self.chain(tool).filter(|other| other.name != tool.name);
        let there = look_at(needs).await;
        let back = match tool.folders(&there) {
            Ok(needs) => tool.provider.put_back(id, &needs, progress).await,
            Err(error) => Err(error),
        };
        let result = back.map_err(|error| {
            let message = tool.says(&MESSAGES.not_put_back, &error);
            FailedChange::new(error, message)
        });
        Changed {
            result,
            now: vec![tool.look(&there).await],
        }
    }

    /// Removes `name`, which EVY installed.
    pub async fn remove(&self, name: &str) -> Changed {
        let held = match self.begin(name, &ProgressSink::discard()).await {
            Ok(held) => held,
            Err(error) => return Changed::not_begun(error),
        };
        let tool = held.tool;
        let mut there = look_at(self.chain(tool)).await;
        let program = there.pop().and_then(|looked| looked.program);
        let removed = match &program {
            Some(program) => tool.provider.remove(program).await,
            None => Ok(()),
        };
        let now = vec![tool.look(&there).await];
        match removed {
            Ok(()) => Changed {
                result: Ok(()),
                now,
            },
            Err(error) => {
                let message = tool.says(&MESSAGES.not_taken_away, &error);
                Changed {
                    now,
                    ..Changed::failed(error, message)
                }
            }
        }
    }
}

/// Looks at `tools`, each after those it needs.
async fn look_at(tools: impl Iterator<Item = &ManagedTool>) -> Vec<Looked> {
    let mut all = Vec::new();
    for tool in tools {
        let looked = tool.look(&all).await;
        all.push(looked);
    }
    all
}

/// A tool while no other host changes one.
struct Held<'a> {
    tool: &'a ManagedTool,
    _lock: super::installs::Held,
}

impl ManagedTool {
    /// The folders of the programs it needs, of those in `there`. One that is not there is left out:
    /// the tool is then looked at as it runs without it.
    fn folders(&self, there: &[Looked]) -> Result<Vec<PathBuf>> {
        let there: Programs = (there.iter())
            .filter_map(|looked| looked.program.clone())
            .collect();
        (self.needs.iter())
            .filter(|need| there.get(need).is_ok())
            .map(|need| there.folder(need).map(Path::to_owned))
            .collect()
    }

    async fn look(&self, there: &[Looked]) -> Looked {
        self.looked(LookBy::Recovering, there).await
    }

    async fn looked(&self, by: LookBy, there: &[Looked]) -> Looked {
        let looked = async {
            let needs = self.folders(there)?;
            let program = match by {
                LookBy::Recovering => self.provider.locate(&needs).await?,
                LookBy::Reading => self.provider.observe(&needs).await?,
            };
            let way = (program.as_ref()).map(|program| self.provider.update_way(program));
            let pending = self.provider.pending(program.as_ref())?;
            anyhow::Ok((program, way.transpose()?, pending))
        };
        let tool = self.name.clone();
        match looked.await {
            Ok((program, way, pending)) => Looked {
                tool,
                program,
                way,
                pending,
                failure: None,
            },
            Err(error) => Looked {
                tool,
                program: None,
                way: None,
                pending: None,
                failure: Some(format!("{error:#}")),
            },
        }
    }

    async fn install(&self, there: &[Looked], progress: &ProgressSink) -> Result<()> {
        let needs = self.folders(there)?;
        self.provider.install(&needs, progress).await.map(drop)
    }

    async fn update(
        &self,
        current: &Resolved,
        there: &[Looked],
        progress: &UpdateProgress,
    ) -> Result<Resolved, FailedUpdate> {
        let needs = self.folders(there).map_err(|error| FailedUpdate {
            error,
            after: AfterFailure::Unchanged,
        })?;
        self.provider.update(current, &needs, progress).await
    }

    /// `message` about it, for the reason `error`.
    fn says(&self, message: &str, error: &anyhow::Error) -> String {
        let reason = error.to_string();
        fill(message, &[("tool", &self.label), ("reason", &reason)])
    }
}

impl Looked {
    /// A server that was found says no version, and `known` may have it.
    fn know(&mut self, known: &Resolved) {
        if let Some(program) = &mut self.program {
            program.retain_known_version(known);
        }
    }

    /// The program that was found, which has to be the one at the place of `current`.
    fn wanted(&self, current: &Resolved) -> Result<&Resolved> {
        if let Some(failure) = &self.failure {
            bail!(failure.clone());
        }
        let found = self.program.as_ref();
        let found = found.filter(|found| found.program == current.program);
        let program = current.program.display().to_string();
        found.with_context(|| fill(&MESSAGES.not_in_use, &[("program", &program)]))
    }

    fn is_at_least(&self, latest: &str) -> bool {
        let found = self.program.as_ref().and_then(|p| p.version.as_deref());
        found.is_some_and(|found| version::at_least(found, latest).unwrap_or(false))
    }
}

impl<T> Changed<T> {
    /// It failed before any tool was looked at.
    pub fn failed(error: anyhow::Error, message: String) -> Changed<T> {
        Changed {
            result: Err(FailedChange::new(error, message)),
            now: Vec::new(),
        }
    }

    fn not_begun(error: anyhow::Error) -> Changed<T> {
        let message = format!("{error:#}");
        Changed::failed(error, message)
    }

    /// `error` kept an update of the tool that messages name `label` from beginning.
    pub fn not_updated(label: &str, error: anyhow::Error) -> Changed<T> {
        let reason = format!("{error:#}");
        let values = [("tool", label), ("reason", &reason)];
        let message = fill(&MESSAGES.not_updated.unchanged, &values);
        Changed::failed(error, message)
    }
}

impl FailedChange {
    pub fn new(error: anyhow::Error, message: String) -> FailedChange {
        FailedChange {
            held: held_by(&error),
            error,
            message,
        }
    }
}
