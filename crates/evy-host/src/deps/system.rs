//! The `system` provider: a program on this computer. One that is already there is used, whoever
//! put it there. A missing one is installed the way its makers do it, by the steps of its
//! spec (`config/install/<tool>.json`), and then has to pass the spec's check. `update.rs` brings
//! one that is there up to date, goes back to its earlier version, and removes it.

mod kept;
mod latest;
mod ownership;
mod published;
mod spec;
mod update;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::installs::Source;
use evy_contracts::os::Os;
use evy_contracts::version;
use serde_json::Value;
use tokio::time::Instant;

use super::command::Told;
use super::elevate::{self, Refused};
use super::environment::HostEnvironment;
use super::installs::MESSAGES;
use super::progress::ProgressSink;
use super::provider::{Provider, Resolved};
use super::{command, download};
use crate::config::{HostConfig, InstallSettings, create_private_dir};
use crate::disk::{blocking, path_text, remove_if_present, remove_path};
use latest::Site;
use ownership::{Condemned, Installed};
use published::ensure_version;
use spec::{Action, Admin, Change, Evidence, Reinstall, SCRIPT, Step, Steps, packaged_script};
pub(crate) use spec::{Build, SystemSpec};

/// A program I name with an `EVY_*` variable.
#[derive(Clone, Debug)]
pub(crate) struct NamedProgram {
    pub variable: String,
    pub program: PathBuf,
}

impl NamedProgram {
    /// That it is not the tool, or not one EVY can use.
    fn unusable(&self) -> String {
        let program = self.program.display().to_string();
        let values = [("variable", self.variable.as_str()), ("program", &program)];
        fill(&MESSAGES.named, &values)
    }
}

/// The computer a tool is installed on, and what EVY wants of the tool there.
#[derive(Debug)]
pub(crate) struct Place {
    pub os: Os,
    /// [`HostConfig::install_home`].
    pub root: Option<PathBuf>,
    /// The host's data folder. What is in it is EVY's.
    pub data: PathBuf,
    /// Holds the downloads. Exists only while the installer runs.
    pub work: PathBuf,
    /// Holds the version an update replaces, until the new one is judged. Beside it, as `.json`, is
    /// what that update is.
    pub kept: PathBuf,
    /// The only program that will do, when I name one.
    pub named: Option<NamedProgram>,
    /// Folders to look in before the spec's own.
    pub search_path: Vec<PathBuf>,
    /// What the spec's strings may name.
    pub values: Vec<(String, String)>,
    pub settings: InstallSettings,
    pub host: HostEnvironment,
}

impl Place {
    /// Where the host `config` is for has `tool`, which I can name with the variable `named_by`, and
    /// where all of my hosts have the version of it that is `kept`. In a folder that stands for this
    /// computer, the folders of the real one's `PATH` do not count.
    pub(super) fn for_host(
        config: &HostConfig,
        owner: &HostEnvironment,
        (tool, named_by): (&str, Option<&str>),
        kept: PathBuf,
        values: Vec<(String, String)>,
    ) -> Result<Place> {
        let programs = config.settings.programs();
        let named = named_by.and_then(|variable| {
            Some(NamedProgram {
                variable: variable.to_owned(),
                program: programs.named(variable)?.to_owned(),
            })
        });
        let search_path = match config.install_home {
            Some(_) => Vec::new(),
            None => programs.search_path.clone(),
        };
        Ok(Place {
            os: Os::current()?,
            root: config.install_home.clone(),
            data: std::path::absolute(&config.data_dir)?,
            work: config.layout().system_install_dir(tool),
            kept,
            named,
            search_path,
            values,
            settings: *config.settings.install(),
            host: owner.clone(),
        })
    }
}

/// `{home}`: the folder that stands for this computer, else the owner's home.
pub(crate) fn home(root: Option<&Path>, host: &HostEnvironment) -> Result<String> {
    match root {
        Some(root) => Ok(path_text(root)?.to_owned()),
        None => host.get("HOME").context("HOME is not set"),
    }
}

#[derive(Debug)]
pub(crate) struct SystemTool {
    tool: String,
    spec: Arc<SystemSpec>,
    place: Place,
}

/// What the steps of a change run with.
struct Setting<'a> {
    change: Change,
    env: Vec<(OsString, OsString)>,
    /// The folders of the programs the tool needs.
    needs: &'a [PathBuf],
    /// What only these commands may name.
    values: Vec<(&'static str, String)>,
}

/// What a look at every place gave.
struct Search {
    found: Option<Resolved>,
    /// The files with the program's name that are not it, and why.
    passed_over: Vec<String>,
}

impl SystemTool {
    pub(crate) fn new(tool: impl Into<String>, spec: Arc<SystemSpec>, place: Place) -> SystemTool {
        SystemTool {
            tool: tool.into(),
            spec,
            place,
        }
    }

    /// `{root}`: empty for the computer itself, as the spec's paths go on with a slash.
    fn root(&self) -> String {
        (self.place.root.as_ref()).map_or_default(|root| root.display().to_string())
    }

    fn steps(&self) -> &Steps {
        self.spec.systems.get(self.place.os)
    }

    /// Every place the program can be in, in order.
    fn places(&self) -> Result<Vec<PathBuf>> {
        let mut folders = self.place.search_path.clone();
        folders.extend(self.filled(&self.steps().lookup)?);
        let program = self.fill(&self.spec.program, &[])?;
        let mut places = Vec::new();
        for folder in folders {
            // Its check runs in another folder than EVY does.
            let place = std::path::absolute(folder.join(&program))?;
            if !places.contains(&place) {
                places.push(place);
            }
        }
        Ok(places)
    }

    fn fill(&self, template: &str, needs: &[PathBuf]) -> Result<String> {
        let root = self.root();
        let home = if template.contains("{home}") {
            home(self.place.root.as_deref(), &self.place.host)?
        } else {
            String::new()
        };
        let needs = std::env::join_paths(needs).context("listing the needed folders")?;
        let needs = needs.to_str().context("a needed folder is not UTF-8")?;
        let mut values = vec![
            ("root", root.as_str()),
            ("home", home.as_str()),
            ("data", path_text(&self.place.data)?),
            ("work", path_text(&self.place.work)?),
            ("needs", needs),
        ];
        if let Some(build) = self.spec.build(self.place.os)? {
            values.extend([
                ("file", build.file.as_str()),
                ("source", &build.source),
                ("sha256", &build.sha256),
            ]);
        }
        values.extend((self.place.values.iter()).map(|(k, v)| (k.as_str(), v.as_str())));
        Ok(fill(template, &values))
    }

    /// The places that `templates` name.
    fn filled<'a>(&self, templates: impl IntoIterator<Item = &'a String>) -> Result<Vec<PathBuf>> {
        (templates.into_iter())
            .map(|place| Ok(self.fill(place, &[])?.into()))
            .collect()
    }

    /// The environment of the commands and of the check. In a folder that stands for this computer,
    /// it is the home too.
    fn environment(&self, needs: &[PathBuf]) -> Result<Vec<(OsString, OsString)>> {
        let mut set: Vec<(String, String)> = (self.spec.set.iter())
            .map(|(name, value)| Ok((name.clone(), self.fill(value, needs)?)))
            .collect::<Result<_>>()?;
        if self.place.root.is_some() {
            set.push(("HOME".to_owned(), self.root()));
        }
        self.place.host.child(&self.spec.pass, needs, &set)
    }

    /// The first program that is the tool. A program I name is the only one looked at, and it is an
    /// error when that one is not the tool.
    async fn search(&self, needs: &[PathBuf]) -> Result<Search> {
        let env = self.environment(needs)?;
        let mut passed_over = Vec::new();
        if let Some(named) = &self.place.named {
            let version =
                (self.version_of(&named.program, &env).await).with_context(|| named.unusable())?;
            let found = Some(self.found(std::path::absolute(&named.program)?, version));
            return Ok(Search { found, passed_over });
        }
        for program in self.places()? {
            if !program.is_file() {
                continue;
            }
            match self.version_of(&program, &env).await {
                Ok(version) => {
                    let found = Some(self.found(program, version));
                    return Ok(Search { found, passed_over });
                }
                Err(error) => passed_over.push(format!("{}: {error:#}", program.display())),
            }
        }
        Ok(Search {
            found: None,
            passed_over,
        })
    }

    fn found(&self, program: PathBuf, version: Option<String>) -> Resolved {
        Resolved {
            tool: self.tool.clone(),
            program,
            version,
            source: Source::Found,
        }
    }

    /// The version of the program at `program`; `None` for a server, which says it once it runs. The
    /// error says why it is not the tool, or not one EVY can use.
    async fn version_of(
        &self,
        program: &Path,
        env: &[(OsString, OsString)],
    ) -> Result<Option<String>> {
        ensure!(program.is_file(), "there is no such file");
        let by = &self.spec.check.by;
        if !matches!(by, Evidence::Digest { .. }) {
            ensure!(runnable(program), "it is not a program that may be run");
        }
        for name in &self.spec.beside {
            let there = runnable(&program.with_file_name(name));
            ensure!(there, "there is no {name} beside it that may be run");
        }
        let version = match by {
            Evidence::Digest { sha256 } => {
                ensure_digest(&file_digest(program).await?, &self.fill(sha256, &[])?)?;
                return Ok(self.spec.newest.pinned().map(str::to_owned));
            }
            Evidence::Server { .. } => return Ok(None),
            Evidence::Command { args, prefix } => {
                let prefix = prefix.as_deref().unwrap_or_default();
                self.printed_version(program, args, prefix, env).await?
            }
            Evidence::Package { path, name } => package_version(program, path, name)?,
        };
        ensure_version(&version)?;
        if let Some(minimum) = &self.spec.minimum {
            ensure!(
                version::at_least(&version, minimum)?,
                "it is version {version}, and EVY needs {minimum} or newer"
            );
        }
        Ok(Some(version))
    }

    async fn printed_version(
        &self,
        program: &Path,
        args: &[String],
        prefix: &str,
        env: &[(OsString, OsString)],
    ) -> Result<String> {
        let settings = &self.place.settings;
        let program = std::path::absolute(program)?;
        let folder = program.parent().context("it is in no folder")?;
        let argv: Vec<String> = std::iter::once(path_text(&program)?.to_owned())
            .chain(args.iter().cloned())
            .collect();
        let line = command::printed_line(settings, &argv, folder, env, |line| Some(line)).await?;
        let version = (line.trim().strip_prefix(prefix))
            .and_then(|rest| rest.split_whitespace().next())
            .with_context(|| format!("it printed no version but {line:?}"))?;
        Ok(version.to_owned())
    }

    /// Beside the folder of the running install: what is condemned and still in its place, so that a
    /// host that ends before the install does goes on with it when it starts again.
    fn condemned_path(&self) -> PathBuf {
        self.place.work.with_extension("condemned.json")
    }

    fn is_condemned(&self, program: &Resolved) -> Result<bool> {
        let condemned: Option<Condemned> = ownership::read(&self.condemned_path())?;
        Ok(condemned == Some(Condemned::of(program)?))
    }

    /// Beside [`Self::condemned_path`]: what EVY installed.
    fn installed_path(&self) -> PathBuf {
        self.place.work.with_extension("installed.json")
    }

    fn installed(&self) -> Result<Installed> {
        Ok(ownership::read(&self.installed_path())?.unwrap_or_default())
    }

    fn destinations(&self) -> Result<Vec<PathBuf>> {
        self.filled(&self.steps().destinations)
    }

    /// Fails when the installer would write over something EVY did not put there, outside its own data
    /// folder. It is there and EVY cannot use it, or nothing would be installed.
    async fn claim(&self, needs: &[PathBuf]) -> Result<()> {
        let installed = self.installed()?;
        for place in self.destinations()? {
            if place.starts_with(&self.place.data) || installed.may_write(&place)? {
                continue;
            }
            let why = self.search(needs).await?.passed_over;
            let why = if why.is_empty() {
                MESSAGES.incomplete.clone()
            } else {
                why.join("; ")
            };
            let place = place.display().to_string();
            bail!(fill(
                &MESSAGES.occupied,
                &[("place", &place), ("reason", &why)]
            ));
        }
        ownership::write(&self.installed_path(), &Installed::begun())
    }

    /// Saves what the install that has ended left: the installed program is of `version`, or it failed.
    fn settle(&self, version: Option<String>) -> Result<()> {
        let mut places = self.destinations()?;
        let written = |place: &PathBuf| places.iter().any(|written| place.starts_with(written));
        let programs: Vec<PathBuf> = self.places()?.into_iter().filter(written).collect();
        places.extend(programs);
        ownership::write(&self.installed_path(), &Installed::at(&places, version)?)
    }

    async fn prepare_work(&self) -> Result<()> {
        let work = self.place.work.clone();
        blocking("preparing the install's folder", move || {
            remove_path(&work)?;
            create_private_dir(&work)
        })
        .await
    }

    async fn clear_work(&self) -> Result<()> {
        let work = self.place.work.clone();
        blocking("clearing the install's folder", move || remove_path(&work)).await
    }

    async fn run_steps(&self, needs: &[PathBuf], progress: &ProgressSink) -> Result<Resolved> {
        let setting = Setting {
            change: Change::Install,
            env: self.environment(needs)?,
            needs,
            values: Vec::new(),
        };
        let steps = self.steps().steps_of(setting.change);
        self.steps_in(steps, &setting, progress).await?;
        self.checked(needs, progress).await
    }

    async fn steps_in<'a>(
        &self,
        steps: impl IntoIterator<Item = &'a Step, IntoIter: Send> + Send,
        setting: &Setting<'_>,
        progress: &ProgressSink,
    ) -> Result<()> {
        for step in steps {
            self.step(step, setting, progress).await?;
        }
        Ok(())
    }

    async fn step(
        &self,
        step: &Step,
        setting: &Setting<'_>,
        progress: &ProgressSink,
    ) -> Result<()> {
        progress.report(step.fill(setting.change, &step.name));
        let tells = match &step.action {
            Action::Run { tells, .. } => tells.as_deref(),
            Action::Download { .. } | Action::Latest(_) => None,
        };
        let mut told = tells.map(|mark| Told::new(mark, progress));
        let ended = self.perform(step, setting, told.as_mut()).await;
        ended.map_err(|error| {
            let mut failure = step.fill(setting.change, &step.failure);
            if let Some(at) = told.and_then(Told::last) {
                failure = fill(&MESSAGES.failed_at, &[("failure", &failure), ("step", &at)]);
            }
            explained(error, &failure)
        })
    }

    /// The program an installer left, once it passed the spec's check.
    async fn checked(&self, needs: &[PathBuf], progress: &ProgressSink) -> Result<Resolved> {
        let check = &self.spec.check;
        progress.report(&check.name);
        let mut answered = None;
        if let Evidence::Server { url, version } = &check.by {
            let server = self.server_version(url, version).await;
            answered = Some(server.context(check.failure.clone())?);
        }
        let Search { found, passed_over } = self.search(needs).await?;
        let Some(installed) = found else {
            let nowhere = "its installer ended, and the program is in none of its places";
            return Err(if passed_over.is_empty() {
                anyhow!(nowhere)
            } else {
                anyhow!(passed_over.join("\n")).context(check.failure.clone())
            });
        };
        Ok(Resolved {
            version: answered.or(installed.version),
            source: Source::InstalledByEvy,
            ..installed
        })
    }

    async fn perform(
        &self,
        step: &Step,
        setting: &Setting<'_>,
        told: Option<&mut Told<'_>>,
    ) -> Result<()> {
        let Place { settings, work, .. } = &self.place;
        let Setting {
            change,
            env,
            needs,
            values,
        } = setting;
        let values: Vec<(&str, &str)> = (values.iter()).map(|(k, v)| (*k, v.as_str())).collect();
        let filled =
            |template: &str| self.fill(&fill(&step.fill(*change, template), &values), needs);
        match &step.action {
            Action::Download {
                url,
                to,
                max_bytes,
                sha256,
            } => {
                let to = PathBuf::from(filled(to)?);
                let (transport, url) = (self.spec.transport, filled(url)?);
                let (file, limit) = (work.join("download"), Some(*max_bytes));
                let fetched =
                    download::fetch(transport, settings, &self.tool, &url, &file, limit).await?;
                if let Some(sha256) = sha256 {
                    ensure_digest(&fetched, &filled(sha256)?).with_context(|| url.clone())?;
                }
                blocking("putting a download in its place", move || {
                    let folder = to.parent().context("it goes in no folder")?;
                    std::fs::create_dir_all(folder)?;
                    std::fs::rename(&file, &to).with_context(|| format!("writing {}", to.display()))
                })
                .await
            }
            Action::Latest(latest) => {
                let site = Site {
                    tool: &self.tool,
                    transport: self.spec.transport,
                    settings,
                    work,
                    env,
                    fill: &filled,
                };
                let newest = latest.newest(&site).await?;
                let there = self.version_of(&newest.program, env).await;
                if there.is_ok_and(|there| there.as_ref() == Some(&newest.version)) {
                    newest.link()
                } else {
                    latest.install(&site, &newest).await
                }
            }
            Action::Run {
                command,
                script,
                admin,
                ..
            } => {
                let mut argv = (command.iter())
                    .map(|word| match script {
                        Some(script) if word == SCRIPT => Ok(packaged_script(script)?.to_owned()),
                        _ => filled(word),
                    })
                    .collect::<Result<Vec<_>>>()?;
                if let Some(program) = (needs.iter().map(|folder| folder.join(&argv[0])))
                    .find(|program| !argv[0].contains('/') && runnable(program))
                {
                    path_text(&program)?.clone_into(&mut argv[0]);
                }
                let elevated = match admin {
                    None => false,
                    Some(Admin::Always) => true,
                    Some(Admin::UnlessWritable(places)) => {
                        let places = places.iter().map(|place| filled(place));
                        let places: Vec<String> = places.collect::<Result<_>>()?;
                        (places.iter().map(Path::new)).any(|p| p.exists() && !writable(p))
                    }
                };
                if elevated {
                    elevate::run(self.place.os, &self.root(), settings, &argv, work, env).await
                } else if let Some(told) = told {
                    command::run_told(settings, &argv, work, env, told).await
                } else {
                    command::run(settings, &argv, work, env).await
                }
            }
        }
    }

    fn server_client(&self) -> Result<reqwest::Client> {
        // The server is on this computer.
        reqwest::Client::builder()
            .no_proxy()
            .timeout(self.place.settings.connect_timeout)
            .build()
            .context("building the client of the check")
    }

    /// Asks the installed server for its version until it has kept answering for a while. It asks the
    /// address and never the tool's own command, which may start another server.
    async fn server_version(&self, url: &str, field: &str) -> Result<String> {
        let settings = &self.place.settings;
        let url = self.fill(url, &[])?;
        let client = self.server_client()?;
        let mut last = anyhow!("{url} was never asked");
        let settled = async {
            let mut looks = tokio::time::interval(settings.server_poll);
            let mut since = None;
            loop {
                looks.tick().await;
                match ask_version(&client, &url, field).await {
                    Ok(version) => {
                        let since: &mut Instant = since.get_or_insert_with(Instant::now);
                        if since.elapsed() >= settings.server_settle {
                            return version;
                        }
                    }
                    Err(error) => {
                        since = None;
                        last = error;
                    }
                }
            }
        };
        let settled = tokio::time::timeout(settings.server_timeout, settled).await;
        settled.map_err(|_elapsed| {
            last.context(format!("not ready within {:?}", settings.server_timeout))
        })
    }
}

async fn ask_version(client: &reqwest::Client, url: &str, field: &str) -> Result<String> {
    let answer: Value = (client.get(url).send().await?.error_for_status()?)
        .json()
        .await?;
    let version = answer[field].as_str();
    Ok(version.context("it gave no version")?.to_owned())
}

async fn file_digest(file: &Path) -> Result<String> {
    let file = file.to_owned();
    blocking("reading a file", move || {
        let read = std::fs::File::open(&file).and_then(crate::digest::sha256_hex_read);
        let (digest, _) = read.with_context(|| format!("reading {}", file.display()))?;
        Ok(digest)
    })
    .await
}

fn ensure_digest(found: &str, wanted: &str) -> Result<()> {
    ensure!(
        found == wanted,
        "its SHA-256 is {found}, and the pinned one is {wanted}"
    );
    Ok(())
}

/// The `version` of the `package.json` at `path` from the folder of the file `program` leads to, which
/// has to be of the package `name`.
fn package_version(program: &Path, path: &str, name: &str) -> Result<String> {
    let file = std::fs::canonicalize(program)?;
    let package = file.parent().context("it is in no folder")?.join(path);
    let reading = || format!("reading {}", package.display());
    let text = std::fs::read_to_string(&package).with_context(reading)?;
    let package: Value = serde_json::from_str(&text).with_context(reading)?;
    let found = package["name"].as_str();
    ensure!(
        found == Some(name),
        "it belongs to the package {found:?} and not to {name}"
    );
    let version = package["version"].as_str();
    Ok(version.context("it has no version")?.to_owned())
}

#[async_trait]
impl Provider for SystemTool {
    async fn locate(&self, needs: &[PathBuf]) -> Result<Option<Resolved>> {
        self.recover(needs).await?;
        let found = self.observe(needs).await?;
        if found.is_some() && self.installed()?.unfinished() {
            // Whoever completed it, a later install may not take it for its own.
            remove_if_present(&self.installed_path())?;
        }
        Ok(found)
    }

    async fn observe(&self, needs: &[PathBuf]) -> Result<Option<Resolved>> {
        let Some(found) = self.search(needs).await?.found else {
            return Ok(None);
        };
        if self.is_condemned(&found)? {
            return match &self.place.named {
                Some(named) => bail!(named.unusable()),
                None => Ok(None),
            };
        }
        let installed = self.installed()?;
        if !installed.unfinished() && installed.is(&found)? {
            let source = Source::InstalledByEvy;
            return Ok(Some(Resolved { source, ..found }));
        }
        Ok(Some(found))
    }

    async fn install(&self, needs: &[PathBuf], progress: &ProgressSink) -> Result<Resolved> {
        if let Some(named) = &self.place.named {
            bail!(named.unusable());
        }
        self.recover(needs).await?;
        self.claim(needs).await?;
        self.prepare_work().await?;
        let installed = self.run_steps(needs, progress).await;
        let version = installed.as_ref().ok();
        let settled = self.settle(version.and_then(|installed| installed.version.clone()));
        let cleared = self.clear_work().await;
        let installed = installed?;
        settled?;
        cleared?;
        remove_if_present(&self.condemned_path())?;
        Ok(installed)
    }

    async fn condemn(&self, program: &Resolved) -> Result<()> {
        if let Some(named) = &self.place.named {
            bail!(named.unusable());
        }
        // The caller found it a while ago.
        let path = program.program.display().to_string();
        ensure!(
            self.installed()?.is(program)?,
            fill(&MESSAGES.replaced, &[("program", &path)])
        );
        match self.spec.reinstall {
            Reinstall::Removes => {
                let program = program.program.clone();
                blocking("removing a program", move || remove_if_present(&program)).await
            }
            Reinstall::InPlace => {
                ownership::write(&self.condemned_path(), &Condemned::of(program)?)
            }
        }
    }
}

/// `error` under the sentence that says which step failed, unless it already is one for me.
fn explained(error: anyhow::Error, failure: &str) -> anyhow::Error {
    if error.is::<Refused>() {
        error
    } else {
        error.context(failure.to_owned())
    }
}

/// Whether `program` is a file this account may run.
pub(crate) fn runnable(program: &Path) -> bool {
    program.is_file() && rustix::fs::access(program, rustix::fs::Access::EXEC_OK).is_ok()
}

fn writable(folder: &Path) -> bool {
    rustix::fs::access(folder, rustix::fs::Access::WRITE_OK).is_ok()
}

#[cfg(test)]
impl SystemTool {
    /// Has what is in its places count as installed by EVY, of `version`.
    pub(crate) fn pretend_installed(&self, version: &str) {
        self.settle(Some(version.to_owned())).unwrap();
    }
}

#[cfg(test)]
pub(crate) mod computer;
#[cfg(test)]
mod tests;
