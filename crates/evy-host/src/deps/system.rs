//! The `system` provider: a program in its official place on this computer. One that is already
//! there is used as it is and never updated. A missing one is installed the way its makers do it,
//! by the steps of its spec (`config/install/<tool>.json`), and then has to pass the spec's check.

mod latest;
mod spec;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::installs::Source;
use evy_contracts::os::Os;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;

use super::elevate::{self, Refused};
use super::installs::MESSAGES;
use super::progress::ProgressSink;
use super::provider::{Provider, Resolved};
use super::recipe::{HostEnvironment, remove_path};
use super::{command, download};
use crate::config::{HostConfig, InstallSettings, create_private_dir};
use crate::disk::{blocking, path_text, remove_if_present, write_atomic, write_atomic_executable};
use crate::text::{version_at_least, version_parts};
pub(crate) use spec::SystemSpec;
use spec::{Action, Admin, Evidence, Reinstall, Steps, packaged_script};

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
    /// Holds the downloads. Exists only while the installer runs.
    pub work: PathBuf,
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
    /// Where the host `config` is for has `tool`, which I can name with the variable `named_by`. In a
    /// folder that stands for this computer, the folders of the real one's `PATH` do not count.
    pub(super) fn for_host(
        config: &HostConfig,
        owner: &HostEnvironment,
        tool: &str,
        named_by: Option<&str>,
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
            work: config.layout().system_install_dir(tool),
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

/// A program that stays where it is and is installed again. Another version in its place is another
/// program: the owner may have updated it.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Condemned {
    program: PathBuf,
    version: Option<String>,
}

impl Condemned {
    fn of(program: &Resolved) -> Condemned {
        Condemned {
            program: program.program.clone(),
            version: program.version.clone(),
        }
    }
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
        for folder in &self.steps().lookup {
            folders.push(self.fill(folder, &[])?.into());
        }
        let mut places = Vec::new();
        for folder in folders {
            // Its check runs in another folder than EVY does.
            let place = std::path::absolute(folder.join(&self.spec.program))?;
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
            ("work", path_text(&self.place.work)?),
            ("needs", needs),
        ];
        values.extend((self.place.values.iter()).map(|(k, v)| (k.as_str(), v.as_str())));
        Ok(fill(template, &values))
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
        for name in &self.spec.beside {
            let there = program.with_file_name(name).is_file();
            ensure!(there, "there is no {name} beside it");
        }
        let version = match &self.spec.check.by {
            Evidence::Server { .. } => return Ok(None),
            Evidence::Command { args, prefix } => {
                let prefix = prefix.as_deref().unwrap_or_default();
                self.printed_version(program, args, prefix, env).await?
            }
            Evidence::Package { path } => package_version(program, path)?,
        };
        // One number alone may be anything.
        let dotted = version_parts(&version).is_ok_and(|parts| parts.len() > 1);
        ensure!(dotted, "{version:?} is not a version");
        if let Some(minimum) = &self.spec.minimum {
            ensure!(
                version_at_least(&version, minimum)?,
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
        let ended = command::output(&argv, folder, env, settings.check_timeout).await?;
        command::succeeded(settings, &argv, &ended)?;
        let text = String::from_utf8_lossy(&ended.stdout);
        let line = text.lines().next().context("it printed no version")?;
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
        let path = self.condemned_path();
        if !path.exists() {
            return Ok(false);
        }
        let reading = || format!("reading {}", path.display());
        let text = std::fs::read_to_string(&path).with_context(reading)?;
        let condemned: Condemned = serde_json::from_str(&text).with_context(reading)?;
        Ok(condemned == Condemned::of(program))
    }

    async fn run_steps(&self, needs: &[PathBuf], progress: &ProgressSink) -> Result<Resolved> {
        let env = self.environment(needs)?;
        for step in &self.steps().steps {
            progress.report(&step.name);
            self.perform(&step.action, &env, needs)
                .await
                .map_err(|error| explained(error, &step.failure))?;
        }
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
        action: &Action,
        env: &[(OsString, OsString)],
        needs: &[PathBuf],
    ) -> Result<()> {
        let Place { settings, work, .. } = &self.place;
        let filled = |template: &str| self.fill(template, needs);
        match action {
            Action::Download { url, to, max_bytes } => {
                let to = PathBuf::from(filled(to)?);
                download::fetch(settings, &self.tool, &filled(url)?, &to, Some(*max_bytes))
                    .await
                    .map(drop)
            }
            Action::Latest(latest) => {
                latest
                    .install(&self.tool, settings, work, env, filled)
                    .await
            }
            Action::Write { script, to } => {
                let to = PathBuf::from(filled(to)?);
                let text = packaged_script(script)?;
                blocking("writing the installer", move || {
                    write_atomic_executable(&to, text.as_bytes())
                })
                .await
            }
            Action::Run { command, admin } => {
                let argv = (command.iter())
                    .map(|word| filled(word))
                    .collect::<Result<Vec<_>>>()?;
                let elevated = match admin {
                    None => false,
                    Some(Admin::Always) => true,
                    Some(Admin::UnlessWritable(folder)) => !writable(Path::new(&filled(folder)?)),
                };
                if elevated {
                    elevate::run(self.place.os, &self.root(), settings, &argv, work, env).await
                } else {
                    command::run(settings, &argv, work, env).await
                }
            }
        }
    }

    /// Asks the installed server for its version until it has kept answering for a while. It asks the
    /// address and never the tool's own command, which may start another server.
    async fn server_version(&self, url: &str, field: &str) -> Result<String> {
        let settings = &self.place.settings;
        let url = self.fill(url, &[])?;
        // The server is on this computer.
        let client = reqwest::Client::builder()
            .no_proxy()
            .timeout(settings.connect_timeout)
            .build()
            .context("building the client of the check")?;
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

/// The `version` of the `package.json` at `path` from the folder of the file `program` leads to.
fn package_version(program: &Path, path: &str) -> Result<String> {
    let file = std::fs::canonicalize(program)?;
    let package = file.parent().context("it is in no folder")?.join(path);
    let reading = || format!("reading {}", package.display());
    let text = std::fs::read_to_string(&package).with_context(reading)?;
    let package: Value = serde_json::from_str(&text).with_context(reading)?;
    let version = package["version"].as_str();
    Ok(version.context("it has no version")?.to_owned())
}

#[async_trait]
impl Provider for SystemTool {
    async fn locate(&self, needs: &[PathBuf]) -> Result<Option<Resolved>> {
        let found = self.search(needs).await?.found;
        match &found {
            Some(program) if self.is_condemned(program)? => Ok(None),
            _ => Ok(found),
        }
    }

    async fn install(&self, needs: &[PathBuf], progress: &ProgressSink) -> Result<Resolved> {
        let work = self.place.work.clone();
        blocking("preparing the install's folder", move || {
            remove_path(&work)?;
            create_private_dir(&work)
        })
        .await?;
        let installed = self.run_steps(needs, progress).await;
        // The command I am asked to run is in there.
        if let Err(error) = &installed
            && let Some(Refused::Unavailable { .. }) = error.downcast_ref()
        {
            return installed;
        }
        let work = self.place.work.clone();
        let cleared = blocking("clearing the install's folder", move || remove_path(&work)).await;
        let installed = installed?;
        cleared?;
        remove_if_present(&self.condemned_path())?;
        Ok(installed)
    }

    async fn condemn(&self, program: &Resolved) -> Result<()> {
        if let Some(named) = &self.place.named {
            bail!(named.unusable());
        }
        match self.spec.reinstall {
            Reinstall::Removes => {
                let program = program.program.clone();
                blocking("removing a program", move || remove_if_present(&program)).await
            }
            Reinstall::InPlace => {
                let condemned = serde_json::to_vec(&Condemned::of(program))
                    .context("encoding a condemned program")?;
                let path = self.condemned_path();
                blocking("condemning a program", move || {
                    write_atomic(&path, &condemned)
                })
                .await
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

fn writable(folder: &Path) -> bool {
    rustix::fs::access(folder, rustix::fs::Access::WRITE_OK).is_ok()
}

#[cfg(test)]
pub(crate) mod computer;
#[cfg(test)]
mod tests;
