//! The `system` provider: a program in its official place on this computer. One that is already
//! there is used as it is and never updated. A missing one is installed the way its makers do it,
//! by the steps of its spec (`config/install/<tool>.json`), and then has to pass the spec's check.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, ensure};
use async_trait::async_trait;
use evy_contracts::fill;
use evy_contracts::os::{Os, PerOs};
use serde::Deserialize;
use serde_json::Value;
use tokio::time::Instant;

use super::elevate::{self, Refused};
use super::progress::ProgressSink;
use super::provider::{Provider, Resolved, Source};
use super::recipe::{HostEnvironment, remove_path};
use super::{command, download};
use crate::config::InstallSettings;
use crate::disk::{path_text, write_atomic_executable};

/// The scripts a step may write.
const SCRIPTS: [(&str, &str); 1] = [(
    "config/install/evy-install-ollama.sh",
    include_str!("../../../../config/install/evy-install-ollama.sh"),
)];

/// A tool's spec. Its strings name values as `{name}`: `{root}` is the folder that stands for this
/// computer (empty for the computer itself), `{work}` the folder of the running install, and the rest
/// are the owner's of the tool ([`Place::values`]).
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SystemSpec {
    /// The host's variables a step may read, besides those every install command gets.
    pass: Vec<String>,
    systems: PerOs<Steps>,
    check: Check,
    pub(crate) messages: Messages,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Steps {
    /// Where the program can be, tried after the places the settings name.
    lookup: Vec<String>,
    steps: Vec<Step>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    /// What the status line says meanwhile.
    name: String,
    /// What I am told when it fails.
    failure: String,
    #[serde(rename = "do")]
    action: Action,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
enum Action {
    Download {
        url: String,
        to: String,
    },
    /// Writes one of [`SCRIPTS`] as a program.
    Write {
        script: String,
        to: String,
    },
    Run {
        command: Vec<String>,
        admin: Option<Admin>,
    },
}

/// When a command needs an administrator's password.
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Admin {
    Always,
    UnlessWritable(String),
}

/// The installed server has to answer at `url` with its version in the field `version`.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Check {
    name: String,
    failure: String,
    url: String,
    version: String,
}

/// What I am told about a failed install.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Messages {
    /// `{reason}`, and `{next}`: one of the two below.
    pub failed: String,
    /// `{minutes}` until the next attempt.
    pub retried: String,
    pub stopped: String,
}

impl SystemSpec {
    pub(super) fn parse(text: &str) -> Result<SystemSpec> {
        let spec: SystemSpec = serde_json::from_str(text)?;
        for os in Os::ALL {
            let Steps { lookup, steps } = spec.systems.get(os);
            ensure!(!lookup.is_empty(), "{} has no lookup", os.as_str());
            for step in steps {
                match &step.action {
                    Action::Write { script, .. } => {
                        packaged_script(script)?;
                    }
                    Action::Run { command, .. } => {
                        ensure!(!command.is_empty(), "{:?} runs nothing", step.name);
                    }
                    Action::Download { .. } => {}
                }
            }
        }
        Ok(spec)
    }
}

fn packaged_script(path: &str) -> Result<&'static str> {
    (SCRIPTS.iter())
        .find_map(|(name, text)| (*name == path).then_some(*text))
        .with_context(|| format!("{path} is not a packaged script"))
}

/// The computer a tool is installed on, and what EVY wants of the tool there.
#[derive(Clone, Debug)]
pub(crate) struct Place {
    pub os: Os,
    /// [`HostConfig::install_home`](crate::config::HostConfig::install_home).
    pub root: Option<PathBuf>,
    /// Holds the downloads. Exists only while the installer runs.
    pub work: PathBuf,
    /// Where the settings say the program is: its `EVY_*` variable, then `PATH`.
    pub candidates: Vec<PathBuf>,
    /// What the spec's strings may name.
    pub values: Vec<(String, String)>,
    pub settings: InstallSettings,
    pub host: HostEnvironment,
}

#[derive(Debug)]
pub(crate) struct SystemTool {
    tool: String,
    spec: SystemSpec,
    place: Place,
    /// `{root}`: empty for the computer itself, as the spec's paths go on with a slash.
    root: String,
}

impl SystemTool {
    pub(crate) fn new(tool: &str, spec: SystemSpec, place: Place) -> SystemTool {
        SystemTool {
            tool: tool.to_owned(),
            spec,
            root: (place.root.as_ref()).map_or_default(|root| root.display().to_string()),
            place,
        }
    }

    fn steps(&self) -> &Steps {
        self.spec.systems.get(self.place.os)
    }

    fn lookup(&self) -> impl Iterator<Item = PathBuf> {
        let listed = (self.steps().lookup.iter())
            .map(|path| PathBuf::from(fill(path, &[("root", &self.root)])));
        self.place.candidates.iter().cloned().chain(listed)
    }

    fn fill(&self, template: &str) -> Result<String> {
        let mut values = vec![
            ("root", self.root.as_str()),
            ("work", path_text(&self.place.work)?),
        ];
        values.extend((self.place.values.iter()).map(|(k, v)| (k.as_str(), v.as_str())));
        Ok(fill(template, &values))
    }

    /// The commands' environment. In a folder that stands for this computer, it is the home too.
    fn environment(&self) -> Result<Vec<(OsString, OsString)>> {
        let home: Vec<(String, String)> = (self.place.root.iter())
            .map(|_| ("HOME".to_owned(), self.root.clone()))
            .collect();
        self.place.host.child(&self.spec.pass, &[], &home)
    }

    async fn install(&self, progress: &ProgressSink) -> Result<Resolved> {
        let env = self.environment()?;
        for step in &self.steps().steps {
            progress.report(&step.name);
            self.perform(&step.action, &env)
                .await
                .map_err(|error| explained(error, &step.failure))?;
        }
        let check = &self.spec.check;
        progress.report(&check.name);
        let version = (self.server_version().await).context(check.failure.clone())?;
        let installed = (self.locate())
            .context("its installer ended, and the program is in none of its places")?;
        Ok(Resolved {
            version: Some(version),
            source: Source::InstalledByEvy,
            ..installed
        })
    }

    async fn perform(&self, action: &Action, env: &[(OsString, OsString)]) -> Result<()> {
        let Place { settings, work, .. } = &self.place;
        match action {
            Action::Download { url, to } => {
                let to = PathBuf::from(self.fill(to)?);
                download::fetch(settings, &self.tool, &self.fill(url)?, &to, None)
                    .await
                    .map(drop)
            }
            Action::Write { script, to } => {
                let to = PathBuf::from(self.fill(to)?);
                write_atomic_executable(&to, packaged_script(script)?.as_bytes())
            }
            Action::Run { command, admin } => {
                let argv = (command.iter())
                    .map(|word| self.fill(word))
                    .collect::<Result<Vec<_>>>()?;
                let elevated = match admin {
                    None => false,
                    Some(Admin::Always) => true,
                    Some(Admin::UnlessWritable(folder)) => {
                        !writable(Path::new(&self.fill(folder)?))
                    }
                };
                if elevated {
                    elevate::run(self.place.os, &self.root, settings, &argv, work, env).await
                } else {
                    command::run(settings, &argv, work, env).await
                }
            }
        }
    }

    /// Asks the installed server for its version until it has kept answering for a while. It asks the
    /// address and never the tool's own command, which may start another server.
    async fn server_version(&self) -> Result<String> {
        let settings = &self.place.settings;
        let url = self.fill(&self.spec.check.url)?;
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
                match self.ask_version(&client, &url).await {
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

    async fn ask_version(&self, client: &reqwest::Client, url: &str) -> Result<String> {
        let answer: Value = (client.get(url).send().await?.error_for_status()?)
            .json()
            .await?;
        let version = answer[self.spec.check.version.as_str()].as_str();
        Ok(version.context("it gave no version")?.to_owned())
    }
}

#[async_trait]
impl Provider for SystemTool {
    fn locate(&self) -> Option<Resolved> {
        let program = self.lookup().find(|path| path.is_file())?;
        Some(Resolved {
            tool: self.tool.clone(),
            program,
            version: None,
            source: Source::Found,
        })
    }

    async fn ensure(&self, progress: &ProgressSink) -> Result<Resolved> {
        if let Some(found) = self.locate() {
            return Ok(found);
        }
        let work = &self.place.work;
        remove_path(work)?;
        crate::config::create_private_dir(work)?;
        let installed = self.install(progress).await;
        // The command I am asked to run is in there.
        if let Err(error) = &installed
            && let Some(Refused::Unavailable { .. }) = error.downcast_ref()
        {
            return installed;
        }
        let cleared = remove_path(work);
        let installed = installed?;
        cleared?;
        Ok(installed)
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

/// `wait` in whole minutes, as a sentence says it.
pub(crate) fn minutes(wait: Duration) -> String {
    match wait.as_secs().div_ceil(60) {
        0 | 1 => "1 minute".to_owned(),
        n => format!("{n} minutes"),
    }
}

#[cfg(test)]
pub(crate) mod computer;
#[cfg(test)]
mod tests;
