//! Hermes adapter: the Hermes found on this computer, or installed there (see `programs.rs`), as a
//! long-lived `hermes gateway run` child plus a disposable `hermes -p evy acp` process per ACP
//! connection, all in one process group. Its commands come from
//! `config/runtimes/hermes/launch.json`, timings from `config/timing.json`.
//!
//! The gateway (not `hermes acp`) owns `state.db` and runs turns, so closing the ACP process's
//! stdin does **not** cancel a turn. Never write `state.db` directly, and never hard-kill mid-turn
//! (the session blocks for minutes behind a stale lock): `session/cancel` and wait, close stdin,
//! then stop the group.
//!
//! Every tool call goes through EVY's hook plugin, `runtimes/hermes/evy/` (see [`native_tools`]).
//! Its hooks fire in the gateway, which runs the tools; each `hermes acp` process imports the
//! plugin too and gets the same environment. The owner's edits of the profile are kept.

mod cli;
mod import;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{LazyLock, PoisonError, RwLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_contracts::{HERMES_SESSION, embedded, fill};
use serde::Deserialize;
use tokio::time::Instant;

use crate::acp::{AcpConnection, AgentInfo};
use crate::config::claude::CLAUDE;
use crate::config::{
    AcpSettings, DataLayout, HermesLifecycle, HostConfig, ModelSettings, ToolSettings,
};
use crate::deps::InstallHolds;
use crate::deps::environment::HostEnvironment;
use crate::deps::progress::ProgressSink;
use crate::deps::provider::Resolved;
use crate::deps::toolset::Programs;
use crate::disk::path_text;
use crate::log::LogSink;
use crate::runtime::browser::{BrowserTools, LaunchGroups, NativeLaunch, ServerInstall};
use crate::runtime::endpoints::{HookEndpoint, LaunchEndpoints, ToolEndpoint};
use crate::runtime::features::FoundFeatures;
use crate::runtime::marks::CommandMark;
use crate::runtime::process::{self, LaunchSpec, StartedGroup};
use crate::runtime::profile_files::{FileRules, Format, ProfileFile, ProfileSet, read_tree};
use crate::runtime::programs::ToolPrograms;
use crate::runtime::{
    HistoryTurn, PutBack, RuntimeAdapter, RuntimeDescription, StartedRuntime, native_tools,
    profiles, valid_session_id,
};
use crate::text::shell_word;
use cli::{Cli, Dependencies, ImportSources, LostTurn};

const LAUNCH_JSON: &str = include_str!("../../../../config/runtimes/hermes/launch.json");

/// Hermes, by its name in `config/dependencies.json`.
const HERMES: &str = "hermes";

/// `config/runtimes/hermes/launch.json`. Its templates name the program found, `{hermes}`, `{home}`
/// (the home of the computer it is on, where it may put its launchers), `{data}` (`HERMES_HOME`) and
/// `{locks}` (the gateway's lock folder).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct HermesLaunch {
    program: String,
    env: BTreeMap<String, String>,
    gateway: Vec<String>,
    /// What the running gateway's command line still names once Hermes' launcher has replaced itself
    /// with its Python, which it does with the program found.
    marker: String,
    /// Exits 0 only when the running gateway takes a client for `{profile}`; starts nothing. It
    /// prints a single-use ticket on stdout, a credential.
    attach: Vec<String>,
    /// The profile EVY manages, below `<data>/profiles/`.
    profile: String,
    /// Below `<data>`: where import files are dropped.
    import_dir: String,
    /// In `runtimes/hermes/`: the gateway's lock folder.
    locks: String,
    /// In `logs/`: the gateway's output.
    log: String,
    /// In `runtimes/hermes/`: the running gateway, for cleanup after a crash.
    record: String,
    dependencies: Dependencies,
    lost_turn: LostTurn,
    import: ImportSources,
}

static LAUNCH: LazyLock<HermesLaunch> =
    LazyLock::new(|| embedded("config/runtimes/hermes/launch.json", LAUNCH_JSON));

#[derive(Clone, Debug, PartialEq, Eq)]
struct HermesLaunchSpecs {
    gateway: LaunchSpec,
    attach: LaunchSpec,
    acp: LaunchSpec,
}

/// What one start runs, and what the engine learns of it.
struct Launch {
    specs: HermesLaunchSpecs,
    browser: BrowserTools,
    model: ModelBinding,
}

#[derive(Debug)]
struct Gateway {
    child: tokio::process::Child,
    /// Its process group, which every ACP process joins.
    group: u32,
}

#[expect(
    missing_debug_implementations,
    reason = "holds the owner's environment, which must not be printed"
)]
pub struct HermesAdapter {
    layout: DataLayout,
    model: RwLock<ModelSettings>,
    lifecycle: HermesLifecycle,
    acp: AcpSettings,
    programs: ToolPrograms,
    features: FoundFeatures,
    native: NativeLaunch,
    timing: ToolSettings,
    gateway: tokio::sync::Mutex<Option<Gateway>>,
    /// The sink handed to the last `start` or `cleanup`, for `stop` log lines.
    log: std::sync::Mutex<LogSink>,
    /// Held while the profile is read and written.
    profile: std::sync::Mutex<()>,
}

impl HermesAdapter {
    /// Never fails: a missing or broken install shows up as a `prepare`/`start` error.
    pub fn new(config: &HostConfig) -> Self {
        Self::for_owner(config, HostEnvironment::from_process())
    }

    pub fn for_owner(config: &HostConfig, host: HostEnvironment) -> Self {
        let layout = config.layout();
        let holds = InstallHolds::default();
        HermesAdapter {
            programs: ToolPrograms::new(HERMES, config, host.clone(), holds.clone()),
            features: FoundFeatures::new(RuntimeKind::Hermes),
            native: NativeLaunch::new(RuntimeKind::Hermes, config, host, holds),
            layout,
            model: RwLock::new(config.settings.model().clone()),
            acp: config.settings.engine().acp.clone(),
            lifecycle: config.settings.hermes().clone(),
            timing: config.settings.tools(),
            gateway: tokio::sync::Mutex::new(None),
            log: std::sync::Mutex::new(LogSink::discard()),
            profile: std::sync::Mutex::new(()),
        }
    }

    /// EVY's model, which a new profile names.
    fn model(&self) -> ModelSettings {
        (self.model.read())
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn launch_from(
        &self,
        programs: &Programs,
        endpoints: &LaunchEndpoints,
        groups: &LaunchGroups,
    ) -> Result<Launch> {
        let mark = (native_tools::command_marks(&self.layout, RuntimeKind::Hermes).create())
            .context("preparing EVY's command mark")?;
        let model = self.write_files(groups, endpoints.tools.as_ref())?;
        Ok(Launch {
            specs: self.specs(programs, Some((&endpoints.hook, &mark)))?,
            browser: groups.browser.clone(),
            model,
        })
    }

    /// `launch` is `None` only to describe them.
    fn specs(
        &self,
        programs: &Programs,
        launch: Option<(&HookEndpoint, &CommandMark)>,
    ) -> Result<HermesLaunchSpecs> {
        let hermes = path_text(&programs.get(HERMES)?.program)?;
        let program = PathBuf::from(fill(&LAUNCH.program, &[("hermes", hermes)]));
        let mut env = self.environment()?;
        env.extend(HookEndpoint::launch_env(launch.map(|(hook, _)| hook)));
        env.extend(launch.map(|(_, mark)| ((&mark.variable).into(), (&mark.value).into())));
        let spec = |args: Vec<String>| LaunchSpec {
            program: program.clone(),
            args,
            cwd: self.workspace(),
            env: env.clone(),
        };
        Ok(HermesLaunchSpecs {
            gateway: spec(LAUNCH.gateway.clone()),
            attach: spec(for_profile(&LAUNCH.attach)),
            acp: spec(for_profile(&HERMES_SESSION.acp_command[1..])),
        })
    }

    /// The environment of everything Hermes runs for EVY: the allow-list plus that of
    /// `config/runtimes/hermes/launch.json`. Nothing from the owner's own Hermes setup (`HERMES_*`,
    /// `PYTHONPATH`) reaches it, and the gateway never takes the per-user lock in
    /// `~/.local/state/hermes`.
    fn environment(&self) -> Result<Vec<(OsString, OsString)>> {
        let data = self.layout.hermes_data();
        let locks = self.locks_dir();
        let home = self.programs.computer_home()?;
        let values = [
            ("home", home.as_str()),
            ("data", path_text(&data)?),
            ("locks", path_text(&locks)?),
        ];
        let set: Vec<(String, String)> = (LAUNCH.env.iter())
            .map(|(name, value)| (name.clone(), fill(value, &values)))
            .collect();
        self.programs.owner().child(&[], &[], &set)
    }

    /// The Hermes of `programs`, for the commands that end by themselves.
    fn cli<'a>(&'a self, programs: &'a Programs) -> Result<Cli<'a>> {
        Ok(Cli {
            program: &programs.get(HERMES)?.program,
            cwd: self.workspace(),
            env: self.environment()?,
            settings: self.programs.install_settings(),
        })
    }

    /// A start has only the ready timeout, in which nothing can be downloaded.
    async fn ensure_dependencies(
        &self,
        programs: &Programs,
        progress: &ProgressSink,
    ) -> Result<()> {
        self.create_folders()?;
        let version = programs.get(HERMES)?.version.as_deref();
        let dependencies = &LAUNCH.dependencies;
        let record = self.layout.hermes_data().join(&dependencies.record);
        self.cli(programs)?
            .ensure_dependencies(
                dependencies,
                version.context("the Hermes found has no version")?,
                &record,
                progress,
            )
            .await
    }

    /// Fails with what I have to run when `chosen` has the chat with Claude, the profile names Claude
    /// (`named`) and Hermes has no login of its own for it, in its folder. EVY never reads a login. A Claude I set in the profile myself, with
    /// a key or a login I gave it there, is mine to sign in.
    async fn check_signed_in(
        &self,
        programs: &Programs,
        chosen: &ModelSettings,
        named: &ModelBinding,
    ) -> Result<()> {
        let claude = &CLAUDE.hermes;
        if !profiles::chats_with_claude(chosen) || named.provider != claude.provider {
            return Ok(());
        }
        let data = self.layout.hermes_data();
        let values = [
            ("provider", claude.provider.as_str()),
            ("profile", &LAUNCH.profile),
            ("data", &shell_word(path_text(&data)?)),
            (
                "hermes",
                &shell_word(path_text(&programs.get(HERMES)?.program)?),
            ),
        ];
        let status: Vec<String> = (claude.status.iter())
            .map(|arg| fill(arg, &values))
            .collect();
        // It ends well either way.
        let said = (self.cli(programs)?.printed(&status).await)
            .context("asking Hermes whether it is signed in to Claude")?;
        let signed_in = fill(&claude.signed_in, &values);
        ensure!(
            said.lines().any(|line| line.trim() == signed_in),
            "Hermes is not signed in to Claude, which I chose for the chat. I can run this in a \
             terminal, then try again: {}",
            fill(&claude.sign_in, &values)
        );
        Ok(())
    }

    /// `<hermes-data>/profiles/evy/config.yaml`.
    pub fn config_path(&self) -> PathBuf {
        profile_dir(&self.layout.hermes_data()).join(&HERMES_SESSION.layout.config)
    }

    /// The `.env` beside it.
    fn env_path(&self) -> PathBuf {
        self.config_path()
            .with_file_name(&HERMES_SESSION.layout.env)
    }

    fn workspace(&self) -> PathBuf {
        self.layout.hermes_workspace()
    }

    fn locks_dir(&self) -> PathBuf {
        self.layout
            .runtime_dir(RuntimeKind::Hermes)
            .join(&LAUNCH.locks)
    }

    fn record_path(&self) -> PathBuf {
        self.layout
            .runtime_dir(RuntimeKind::Hermes)
            .join(&LAUNCH.record)
    }

    fn log(&self) -> LogSink {
        self.log
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn create_folders(&self) -> Result<()> {
        for dir in [self.workspace(), self.locks_dir()] {
            std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        Ok(())
    }

    /// Creates Hermes' folders, and writes EVY's hook plugin and what EVY owns of the profile
    /// ([`ProfileSet`]). The groups are `launch`'s.
    ///
    /// The profile enables EVY's plugin (`plugins.enabled`) and adds the toolsets of the
    /// enabled groups. Hermes skips a plugin that fails to import, so such a plugin never attaches
    /// a session. The plugin's folder is private, and so is the profile's when this creates it.
    ///
    /// Returns the model the profile names.
    fn write_files(
        &self,
        launch: &LaunchGroups,
        tools: Option<&ToolEndpoint>,
    ) -> Result<ModelBinding> {
        let _writing = (self.profile.lock()).unwrap_or_else(PoisonError::into_inner);
        self.create_folders()?;
        let config = profiles::render_hermes(&self.model(), tools, launch, &self.timing)?;
        let rules = &profiles::PROFILE_RULES.hermes;
        let env = ProfileFile {
            path: self.env_path(),
            rules: &rules.env,
            evys: profiles::hermes_env(tools),
        };
        self.settle(&self.profile_set(&rules.config, config, Some(env)), || {
            let profile = profile_dir(&self.layout.hermes_data());
            native_tools::write_hermes_plugin(&profile, launch.os).map(drop)
        })
    }

    /// `config.yaml`, of which `evys` is EVY's copy, together with `env`.
    fn profile_set<'a>(
        &self,
        rules: &'a FileRules,
        evys: String,
        env: Option<ProfileFile<'a>>,
    ) -> ProfileSet<'a> {
        let config = ProfileFile {
            path: self.config_path(),
            rules,
            evys,
        };
        ProfileSet {
            agent: RuntimeKind::Hermes.display_name(),
            files: [config].into_iter().chain(env).collect(),
        }
    }

    /// Applies the rules of a [`Self::profile_set`]. `accepted` runs once the profile passed every
    /// check, before its files are written.
    fn settle(
        &self,
        set: &ProfileSet<'_>,
        accepted: impl Fn() -> Result<()>,
    ) -> Result<ModelBinding> {
        let path = &set.files[0].path;
        set.settle(|trees| {
            let model = profiles::check_hermes_profile(path, &trees[0], &self.timing)?;
            accepted()?;
            Ok(model)
        })
    }

    /// One readiness attempt: whether the gateway takes a client. The answer holds a ticket, so
    /// stdout is never read; a refusal says why on stderr.
    async fn attach(&self, spec: &LaunchSpec, group: u32) -> Result<()> {
        let mut command = spec.command();
        let output = command
            .process_group(i32::try_from(group).context("a process group out of range")?)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .output()
            .await
            .with_context(|| format!("starting {}", spec.describe()))?;
        ensure!(
            output.status.success(),
            "the gateway takes no client yet ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        );
        Ok(())
    }

    /// Starts `hermes -p evy acp` in the gateway's group.
    async fn connect(
        &self,
        spec: &LaunchSpec,
        group: u32,
        log: &LogSink,
    ) -> Result<(AcpConnection, AgentInfo)> {
        let mut command = spec.command();
        command.process_group(i32::try_from(group).context("a process group out of range")?);
        AcpConnection::spawn(command, log.clone(), &self.acp, self.features.get()).await
    }

    /// Starts the gateway in its own process group. It opens no TCP port; its control socket is
    /// `$HERMES_HOME/gateway.sock`, or, when that path is too long for a socket,
    /// `hermes-gw-<hash>/control.sock` in a temporary folder, which it reuses and leaves behind
    /// when it stops.
    fn run_gateway(&self, spec: &LaunchSpec) -> Result<Gateway> {
        let log_path = self.gateway_log();
        std::fs::create_dir_all(self.layout.logs_dir())
            .with_context(|| format!("creating {}", self.layout.logs_dir().display()))?;
        let out = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .with_context(|| format!("opening {}", log_path.display()))?;
        let err = out
            .try_clone()
            .with_context(|| format!("opening {}", log_path.display()))?;
        let child = spec
            .command()
            .stdin(Stdio::null())
            .stdout(out)
            .stderr(err)
            .spawn()
            .with_context(|| format!("starting {}", spec.describe()))?;
        let group = child.id().context("the Hermes gateway exited at once")?;
        Ok(Gateway { child, group })
    }

    fn gateway_log(&self) -> PathBuf {
        self.layout.logs_dir().join(&LAUNCH.log)
    }

    /// Why the running gateway will never be ready: it stopped.
    async fn gateway_stopped(&self) -> Option<anyhow::Error> {
        let status = (self.gateway.lock().await.as_mut()?.child.try_wait())
            .ok()
            .flatten()?;
        Some(anyhow!(
            "the Hermes gateway stopped ({status}) before it was ready; its output is in {}",
            self.gateway_log().display()
        ))
    }

    /// Waits until the gateway `group` takes clients and, meanwhile, starts ACP once, then requires
    /// `session/list` to answer; all of it has until the ready timeout. The first failure drops the
    /// other.
    ///
    /// They may run side by side because ACP's `initialize` does not contact the gateway. An early
    /// `session/new` would make Hermes start a gateway of its own. An early `session/list` fails
    /// until the gateway has built the tables of `state.db`: the stop after that failure would leave
    /// them unbuilt, and every later start would fail the same way.
    async fn bring_up(
        &self,
        specs: &HermesLaunchSpecs,
        group: u32,
        started: Instant,
        log: &LogSink,
    ) -> Result<(AcpConnection, AgentInfo)> {
        let ((), (conn, info)) = tokio::try_join!(
            // At the deadline, a gateway that takes no client is the error to report.
            biased;
            until_ready(
                started,
                self.lifecycle.ready_timeout,
                self.lifecycle.ready_retry,
                log,
                || self.attach(&specs.attach, group),
                || self.gateway_stopped(),
            ),
            self.acp_answer(started, Box::pin(self.connect(&specs.acp, group, log))),
        )?;
        if let Err(e) = self.acp_answer(started, conn.list_sessions()).await {
            conn.shutdown(self.lifecycle.probe_shutdown_grace).await;
            return Err(e);
        }
        Ok((conn, info))
    }

    /// The result of `work`, which asks the ACP process and has until the ready timeout after `started`.
    /// A gateway that stopped is the error to report.
    async fn acp_answer<T>(
        &self,
        started: Instant,
        work: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        let timeout = self.lifecycle.ready_timeout;
        let answer = tokio::time::timeout_at(started + timeout, work).await;
        let too_late = |_| {
            anyhow!(
                "Hermes' ACP process did not answer within {}s of the start",
                timeout.as_secs()
            )
        };
        match answer.map_err(too_late).flatten() {
            Ok(answer) => Ok(answer),
            Err(e) => Err(self.gateway_stopped().await.unwrap_or(e)),
        }
    }

    /// Stops the gateway this adapter started (SIGTERM to its group, the stop timeout, then
    /// SIGKILL), then one a crashed host recorded, if it is still that process, then what their
    /// commands left running. On SIGTERM the gateway exits after about two seconds with status 1,
    /// by design.
    async fn stop_gateway(&self) -> Result<process::LeftRunning> {
        let gateway = self.gateway.lock().await.take();
        let poll = self.lifecycle.ready_retry;
        if let Some(mut gateway) = gateway {
            let stop_timeout = self.lifecycle.stop_timeout;
            let stop = process::stop_group(gateway.group, stop_timeout, poll);
            tokio::pin!(stop);
            // An exited child can keep its process group visible until we reap it.
            tokio::select! {
                biased;
                _ = &mut stop => {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "this only reaps the leader: end_recorded below ends what is left"
                    )]
                    let _ = tokio::time::timeout(stop_timeout, gateway.child.wait()).await;
                }
                _ = gateway.child.wait() => {
                    stop.await;
                }
            }
        }
        process::end_recorded(
            &self.record_path(),
            self.lifecycle.stop_timeout,
            self.lifecycle.exec_settle,
            poll,
        )
        .await?;
        // What the commands of that launch left running (a background command).
        native_tools::command_marks(&self.layout, RuntimeKind::Hermes)
            .end_logged(
                self.lifecycle.stop_timeout,
                poll,
                &self.log(),
                RuntimeKind::Hermes.as_str(),
            )
            .await
    }
}

/// `args` with the profile EVY manages.
fn for_profile(args: &[String]) -> Vec<String> {
    (args.iter())
        .map(|arg| fill(arg, &[("profile", &LAUNCH.profile)]))
        .collect()
}

/// `start`'s readiness loop: runs `probe` until it succeeds, one attempt at a time and `retry`
/// after the last one ended, until `timeout` after `started`. The attempt still running at
/// that deadline is cut short, and no attempt starts that could not get `retry` before it.
/// After each failed attempt `stopped` says why waiting longer is pointless (the gateway
/// exited), if it is. On tokio's clock.
async fn until_ready<Probe, Stopped>(
    started: Instant,
    timeout: Duration,
    retry: Duration,
    log: &LogSink,
    mut probe: impl FnMut() -> Probe,
    mut stopped: impl FnMut() -> Stopped,
) -> Result<()>
where
    Probe: Future<Output = Result<()>>,
    Stopped: Future<Output = Option<anyhow::Error>>,
{
    let deadline = started + timeout;
    let mut attempts = 0u32;
    loop {
        attempts += 1;
        let error = match tokio::time::timeout_at(deadline, probe()).await {
            Ok(Ok(())) => {
                log.info(
                    RuntimeKind::Hermes.as_str(),
                    format!(
                        "Hermes gateway ready in {} ms ({attempts} attempt{})",
                        started.elapsed().as_millis(),
                        if attempts == 1 { "" } else { "s" }
                    ),
                );
                return Ok(());
            }
            Ok(Err(e)) => e,
            Err(_) => anyhow!("timed out"),
        };
        if let Some(why) = stopped().await {
            return Err(why);
        }
        if Instant::now() + retry >= deadline {
            bail!(
                "Hermes did not become ready within {}s ({attempts} attempts): {error:#}",
                timeout.as_secs()
            );
        }
        log.debug(
            RuntimeKind::Hermes.as_str(),
            format!("Hermes gateway not ready yet (attempt {attempts}): {error:#}"),
        );
        #[expect(
            clippy::disallowed_methods,
            reason = "the pause between two readiness probes of a gateway that announces nothing"
        )]
        tokio::time::sleep(retry).await;
    }
}

#[async_trait]
impl RuntimeAdapter for HermesAdapter {
    fn kind(&self) -> RuntimeKind {
        RuntimeKind::Hermes
    }

    /// EVY takes only absolute paths from Hermes (`files.rules` in the tool facts).
    fn file_home(&self) -> Option<PathBuf> {
        None
    }

    fn check_settings(&self) -> Result<()> {
        profiles::check_hermes_settings(&self.model(), &self.timing)
    }

    fn describe(&self) -> RuntimeDescription {
        let found = self.programs.found();
        // What the next start runs, from what was found (nothing is looked for or written).
        let command = (self.specs(&found, None)).map_or_default(|specs| specs.gateway.describe());
        let (install, versions) = self.programs.described(&found);
        RuntimeDescription {
            kind: RuntimeKind::Hermes,
            install,
            command,
            session_cwd: self.workspace().display().to_string(),
            versions,
            features: self.features.get(),
        }
    }

    async fn prepare(&self, progress: &ProgressSink) -> Result<()> {
        progress.report("checking the Hermes install…");
        self.features.forget();
        let programs = self.programs.ensure(progress).await?;
        self.features.read(programs.get(HERMES)?)?;
        self.ensure_dependencies(&programs, progress).await?;
        let groups = self.native.ensure(progress).await?;
        progress.report("writing Hermes config…");
        self.write_files(&groups, Some(&ToolEndpoint::unissued()))
            .map(drop)
    }

    fn use_model(&self, model: &ModelSettings) {
        *(self.model.write()).unwrap_or_else(PoisonError::into_inner) = model.clone();
    }

    fn named_model(&self) -> Result<Option<ModelBinding>> {
        let path = self.config_path();
        let config = read_tree(&path, Format::Yaml)?;
        (config.map(|config| profiles::check_hermes_profile(&path, &config, &self.timing)))
            .transpose()
    }

    fn write_model(&self, model: &ModelSettings) -> Result<PutBack> {
        let _writing = (self.profile.lock()).unwrap_or_else(PoisonError::into_inner);
        if !self.config_path().exists() {
            return Ok(Box::new(|| Ok(())));
        }
        let rules = profiles::PROFILE_RULES.hermes.config.of_a_model_change();
        let evys = serde_saphyr::to_string(&profiles::hermes_config(model))?;
        let set = self.profile_set(&rules, evys, None);
        set.undoable(|| self.settle(&set, || Ok(())).map(drop))
    }

    fn use_google(&self, connected: bool) {
        self.native.use_google(connected);
    }

    fn write_google(&self, connected: bool) -> Result<()> {
        self.use_google(connected);
        let _writing = (self.profile.lock()).unwrap_or_else(PoisonError::into_inner);
        if !self.config_path().exists() {
            return Ok(());
        }
        let rules = (profiles::PROFILE_RULES.hermes.config).of_entries(&profiles::google::NAMES);
        let evys = serde_saphyr::to_string(&profiles::hermes_google(connected, &self.timing))?;
        (self.profile_set(&rules, evys, None)).settle(|_| Ok(()))
    }

    async fn ensure_reach(&self, model: &ModelSettings, _progress: &ProgressSink) -> Result<()> {
        let named = profiles::binding(RuntimeKind::Hermes, model);
        (self.check_signed_in(&self.programs.found(), model, &named)).await
    }

    fn install_holds(&self) -> InstallHolds {
        self.programs.holds().clone()
    }

    fn programs(&self) -> Vec<Resolved> {
        let (own, browser) = (self.programs.found(), self.native.programs());
        own.all().iter().chain(browser.all()).cloned().collect()
    }

    fn browser_install(&self) -> Option<ServerInstall> {
        self.native.install()
    }

    async fn condemn_install(&self) -> Result<()> {
        self.programs.condemn().await
    }

    async fn start(&self, log: LogSink, endpoints: LaunchEndpoints) -> Result<StartedRuntime> {
        *self.log.lock().unwrap_or_else(PoisonError::into_inner) = log.clone();
        // A supervised restart can find the gateway still running a turn (only the ACP process
        // died): stop it gracefully so it releases its session locks.
        self.stop_gateway().await?;
        let programs = self.programs.for_start().await?;
        self.features.read(programs.get(HERMES)?)?;
        let groups = self.native.for_start().await?;
        // `prepare` normally wrote these already. Writing them again takes out what the last run
        // saved of EVY's values (such as a command exception) and restores EVY's copy of the
        // plugin.
        let launch = self.launch_from(&programs, &endpoints, &groups)?;
        (self.check_signed_in(&programs, &self.model(), &launch.model)).await?;
        let started = Instant::now();
        let gateway = self.run_gateway(&launch.specs.gateway)?;
        let group = gateway.group;
        *self.gateway.lock().await = Some(gateway);
        let gateway = StartedGroup {
            kind: RuntimeKind::Hermes,
            name: "the Hermes gateway",
            group,
            marker: &LAUNCH.marker,
            record: &self.record_path(),
            log: &log,
        };
        let ready = gateway
            .finish(
                self.bring_up(&launch.specs, group, started, &log),
                self.stop_gateway(),
            )
            .await;
        let (conn, info) = ready?;
        Ok(StartedRuntime {
            conn,
            info,
            model: launch.model,
            browser: launch.browser,
        })
    }

    /// Hands the turns to the import script (`import`), run with Hermes' own Python. Importing an
    /// existing session id again fails with `revision_conflict`. Titles stay in EVY.
    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        self.import_with(&self.programs.in_use().await?, session_id, turns)
            .await
    }

    async fn give_up_lost_turn(&self, session_id: &str) -> Result<()> {
        ensure!(
            valid_session_id(session_id, self.lifecycle.session_id_bytes),
            "unsupported Hermes session id {session_id:?}"
        );
        let programs = self.programs.in_use().await?;
        let version = programs.get(HERMES)?.version.as_deref();
        let version = version.context("the Hermes found has no version")?;
        self.cli(&programs)?
            .discard_lost_turn(&LAUNCH.lost_turn, version, &LAUNCH.profile, session_id)
            .await
            .context("discarding the turn Hermes lost")
    }

    /// Old imports stay in the profile; Hermes has no cheap per-session delete over ACP.
    async fn discard_session(&self, conn: &AcpConnection, session_id: &str) {
        let (kind, features) = (RuntimeKind::Hermes, self.features.get());
        super::close_session(kind, features, conn, session_id, &self.log()).await;
    }

    async fn stop(&self) -> Result<process::LeftRunning> {
        self.stop_gateway().await
    }

    async fn cleanup(&self, log: LogSink) -> Result<process::LeftRunning> {
        *self.log.lock().unwrap_or_else(PoisonError::into_inner) = log;
        self.stop_gateway().await
    }
}

impl HermesAdapter {
    /// `import_history` with the Hermes of `programs`. The staging file (a full copy of the chat) is
    /// removed when this returns or is dropped, e.g. when quitting aborts a slow import.
    async fn import_with(
        &self,
        programs: &Programs,
        session_id: &str,
        turns: &[HistoryTurn],
    ) -> Result<()> {
        ensure!(
            valid_session_id(session_id, self.lifecycle.session_id_bytes),
            "unsupported Hermes session id {session_id:?}"
        );
        let file = self.import_file(session_id);
        let staged = import::stage(&file, session_id, path_text(&self.workspace())?, turns)?;
        let launch = self.import_launch(programs, &file).await?;
        let ran = import::run(&launch, session_id, self.lifecycle.import_timeout).await;
        match (ran, staged.remove()) {
            (Err(failed), Err(left)) => Err(failed.context(format!("{left:#}"))),
            (ran, removed) => ran.and(removed),
        }
    }

    /// `<python> - <import file>` with the profile's `HERMES_HOME` and the Hermes source on
    /// `PYTHONPATH`; the script comes on stdin.
    async fn import_launch(&self, programs: &Programs, file: &Path) -> Result<LaunchSpec> {
        let cli = self.cli(programs)?;
        let (python, source) = (cli.import_sources(&LAUNCH.import).await)
            .context("asking Hermes what an import runs on")?;
        let Cli { cwd, mut env, .. } = cli;
        let env_names = &HERMES_SESSION.environment;
        env.retain(|(k, _)| *k != *env_names.home && *k != *env_names.python_path);
        env.push((
            env_names.home.clone().into(),
            profile_dir(&self.layout.hermes_data()).into(),
        ));
        env.push((env_names.python_path.clone().into(), source.into()));
        Ok(LaunchSpec {
            program: python,
            args: vec![
                HERMES_SESSION.stdin_script.clone(),
                file.display().to_string(),
            ],
            cwd,
            env,
        })
    }

    /// `<hermes-data>/evy-import/<session_id>.json`.
    fn import_file(&self, session_id: &str) -> PathBuf {
        self.layout
            .hermes_data()
            .join(&LAUNCH.import_dir)
            .join(import::file_name(session_id))
    }
}

fn profile_dir(hermes_data: &Path) -> PathBuf {
    hermes_data
        .join(&HERMES_SESSION.layout.profiles_dir)
        .join(&LAUNCH.profile)
}

#[cfg(test)]
mod tests;
