//! What `config/install/<tool>.json` says: where a program is looked for, how its makers install it,
//! and how EVY sees that a program is the tool.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, ensure};
use evy_contracts::os::{Os, PerOs};
use evy_contracts::version;
use serde::Deserialize;

use super::latest::Latest;
use super::published::Published;
use crate::deps::download::Transport;

/// The word of a command that stands for the whole text of its `script`.
pub(super) const SCRIPT: &str = "{script}";

/// The scripts a command may hold.
pub(super) const SCRIPTS: [(&str, &str); 1] = [(
    "config/install/evy-install-ollama.sh",
    include_str!("../../../../../config/install/evy-install-ollama.sh"),
)];

/// A tool's spec. Its strings name values as `{name}`: `{root}` is the folder that stands for this
/// computer (empty for the computer itself), `{home}` the home in it, `{work}` the folder of the
/// running install, `{needs}` the folders of the programs it needs as `PATH` lists them, and the
/// rest are the owner's of the tool ([`Place::values`](super::Place::values)).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SystemSpec {
    /// The name of its file, in every folder it is looked for.
    pub(super) program: String,
    /// Files that have to be in its folder too. A copy without one of them is passed over.
    #[serde(default)]
    pub(super) beside: Vec<String>,
    /// The host's variables its commands and its check may read, besides those every install
    /// command gets.
    pub(super) pass: Vec<String>,
    /// More variables of theirs. A `PATH` here replaces the host's.
    #[serde(default)]
    pub(super) set: BTreeMap<String, String>,
    /// The oldest version EVY can use. An older copy is passed over.
    pub(super) minimum: Option<String>,
    pub(super) newest: Published,
    pub(super) systems: PerOs<Steps>,
    pub(super) check: Check,
    /// What makes room for EVY's own copy to be installed again.
    #[serde(default)]
    pub(super) reinstall: Reinstall,
    #[serde(skip)]
    pub(crate) transport: Transport,
}

#[derive(Clone, Copy, Debug, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Reinstall {
    /// The program is removed first.
    #[default]
    Removes,
    /// Nothing: the installer brings the copy that is there up to date, and what is beside it may be
    /// the owner's.
    InPlace,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Steps {
    /// The folders the program can be in, tried after those of `PATH`.
    pub(super) lookup: Vec<String>,
    /// What the installer writes and replaces. It runs only when nothing is there but what EVY put
    /// there itself.
    pub(super) destinations: Vec<String>,
    pub(super) steps: Vec<Step>,
}

impl Steps {
    /// The step that installs the newest release of a release index.
    pub(super) fn index(&self) -> Option<&Latest> {
        self.steps.iter().find_map(|step| match &step.action {
            Action::Latest(latest) => Some(latest),
            _ => None,
        })
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Step {
    /// What the status line says meanwhile.
    pub(super) name: String,
    /// What I am told when it fails.
    pub(super) failure: String,
    #[serde(rename = "do")]
    pub(super) action: Action,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Action {
    Download {
        url: String,
        to: String,
        /// A larger download fails, and nothing of it is run.
        max_bytes: u64,
    },
    /// Downloads and unpacks the newest long-term release of a release index.
    Latest(Latest),
    /// A command by its name alone is that of a program the tool needs, if one has it beside it.
    Run {
        command: Vec<String>,
        /// One of [`SCRIPTS`], whose text takes the place of the word [`SCRIPT`]. No file holds it, so
        /// nothing can exchange it before an administrator's shell reads it.
        script: Option<String>,
        admin: Option<Admin>,
    },
}

/// When a command needs an administrator's password.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Admin {
    Always,
    UnlessWritable(String),
}

/// What shows that a program is the tool, and works.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Check {
    /// What the status line says while the installed tool is checked.
    pub(super) name: String,
    /// What I am told when the installed tool fails it.
    pub(super) failure: String,
    pub(super) by: Evidence,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Evidence {
    /// The installed server has to answer at `url` with its version in the field `version`. A
    /// program that is only found does not run yet, so it is taken by its name.
    Server { url: String, version: String },
    /// Run with `args`, the program prints its version on its first line, after `prefix`.
    Command {
        args: Vec<String>,
        prefix: Option<String>,
    },
    /// The `version` of the `package.json` of the package `name`, at `path` from the folder of the
    /// program's own file, which is where the links to it lead.
    Package { path: String, name: String },
}

impl SystemSpec {
    /// A packaged spec: [`SystemSpec::parse`], and everything it asks and downloads comes over https.
    pub(crate) fn load(text: &str) -> Result<SystemSpec> {
        let spec = SystemSpec::parse(text)?;
        let steps = Os::ALL
            .into_iter()
            .flat_map(|os| &spec.systems.get(os).steps);
        let sources = steps.flat_map(|step| step.action.sources());
        for source in sources.chain(spec.newest.sources()) {
            ensure!(
                source.starts_with("https://"),
                "{source} is not an https address"
            );
        }
        Ok(spec)
    }

    pub(crate) fn parse(text: &str) -> Result<SystemSpec> {
        let spec: SystemSpec = serde_json::from_str(text)?;
        if let Some(minimum) = &spec.minimum {
            version::parts(minimum).context("the minimum")?;
        }
        for os in Os::ALL {
            ensure!(
                !matches!(spec.newest, Published::Index) || spec.systems.get(os).index().is_some(),
                "{} has no step with a release index",
                os.as_str()
            );
            let Steps {
                lookup,
                destinations,
                steps,
            } = spec.systems.get(os);
            ensure!(!lookup.is_empty(), "{} has no lookup", os.as_str());
            ensure!(
                !destinations.is_empty(),
                "{} has no destinations",
                os.as_str()
            );
            for step in steps {
                match &step.action {
                    Action::Run {
                        command, script, ..
                    } => {
                        ensure!(!command.is_empty(), "{:?} runs nothing", step.name);
                        script.as_deref().map(packaged_script).transpose()?;
                        ensure!(
                            script.is_some() == command.iter().any(|word| word == SCRIPT),
                            "{:?} needs a script and the word {SCRIPT}, or neither",
                            step.name
                        );
                    }
                    Action::Latest(latest) => latest.validate()?,
                    Action::Download { .. } => {}
                }
            }
        }
        Ok(spec)
    }
}

impl Action {
    /// The addresses it names.
    fn sources(&self) -> Vec<&str> {
        match self {
            Action::Download { url, .. } => vec![url],
            Action::Latest(latest) => latest.sources().to_vec(),
            Action::Run { command, .. } => (command.iter().map(String::as_str))
                .filter(|word| word.contains("://"))
                .collect(),
        }
    }
}

pub(super) fn packaged_script(path: &str) -> Result<&'static str> {
    (SCRIPTS.iter())
        .find_map(|(name, text)| (*name == path).then_some(*text))
        .with_context(|| format!("{path} is not a packaged script"))
}
