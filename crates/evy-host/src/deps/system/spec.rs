//! What `config/install/<tool>.json` says: where a program is looked for, how its makers install it,
//! and how EVY sees that a program is the tool.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Context as _, Result, ensure};
use evy_contracts::embedded;
use evy_contracts::os::{Os, PerOs};
use evy_contracts::version;
use serde::Deserialize;

use super::latest::Latest;
use super::published::Published;
use crate::deps::download::Transport;

/// The word of a command that stands for the whole text of its `script`.
pub(super) const SCRIPT: &str = "{script}";

/// How the strings of an [`Update`] name the version that was there.
const VERSION: &str = "{version}";

/// The scripts a command may hold.
pub(super) const SCRIPTS: [(&str, &str); 3] = [
    (
        "config/install/evy-install-ollama.sh",
        include_str!("../../../../../config/install/evy-install-ollama.sh"),
    ),
    (
        "config/install/evy-replace-app.sh",
        include_str!("../../../../../config/install/evy-replace-app.sh"),
    ),
    (
        "config/install/evy-stop-app.sh",
        include_str!("../../../../../config/install/evy-stop-app.sh"),
    ),
];

const HOMEBREW_JSON: &str = include_str!("../../../../../config/install/homebrew.json");

pub(super) static HOMEBREW: LazyLock<Homebrew> =
    LazyLock::new(|| embedded("config/install/homebrew.json", HOMEBREW_JSON));

/// How Homebrew updates one of its formulas, and what puts the version before it back. Its commands
/// name `{brew}`, the program, and `{formula}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Homebrew {
    /// The folder that holds a folder for each formula, with one for each version in it. It is in the
    /// same folder as `program` is.
    pub(super) cellar: String,
    pub(super) program: String,
    /// Variables of its commands. An update may not delete the version before it.
    pub(super) set: BTreeMap<String, String>,
    pub(super) update: Vec<Step>,
    /// Before the new version is deleted.
    pub(super) unlink: Vec<Step>,
    /// After it.
    pub(super) link: Vec<Step>,
}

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
    pub(super) update: Update,
    /// What the installer leaves besides its destinations, which goes with them. EVY cannot remove a
    /// tool without it.
    pub(super) remove: Option<Vec<String>>,
}

/// How a copy that is there is brought up to date, whoever installed it. Its strings may also name
/// `{version}`, the version that was there, and `{kept}`, under which each path of `keep` is.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    /// Where the official installer puts the program's own file, or folders it is in. EVY updates with
    /// it only a copy whose file is there.
    pub(super) inside: Vec<String>,
    /// What has to be there too.
    #[serde(default)]
    pub(super) with: Vec<String>,
    /// All that the update changes and that the version before it needs. When not given, it is the
    /// destinations.
    keep: Option<Vec<String>>,
    /// When not given, they are those of the install.
    steps: Option<Vec<Step>>,
    /// What brings the version before the update back. Without them EVY puts back what it kept.
    #[serde(default)]
    pub(super) back: Vec<Step>,
    /// The formula with which Homebrew installs the tool.
    pub(super) homebrew: Option<String>,
}

impl Update {
    /// Whether the way back needs to know which version was there.
    pub(super) fn goes_back_by_version(&self) -> bool {
        self.back.iter().any(|step| match &step.action {
            Action::Run { command, .. } => command.iter().any(|word| word.contains(VERSION)),
            _ => false,
        })
    }
}

impl Steps {
    pub(super) fn update_steps(&self) -> &[Step] {
        self.update.steps.as_deref().unwrap_or(&self.steps)
    }

    pub(super) fn keep(&self) -> &[String] {
        self.update.keep.as_deref().unwrap_or(&self.destinations)
    }

    /// Those of an install, of an update and of the way back.
    fn all(&self) -> impl Iterator<Item = &Step> {
        let update = self.update.steps.iter().flatten();
        self.steps.iter().chain(update).chain(&self.update.back)
    }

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
    /// It changes nothing of a copy that is there: an update keeps that copy aside only after it.
    #[serde(default)]
    pub(super) prepares: bool,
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
    /// Unless this account may change all of these that are there.
    UnlessWritable(Vec<String>),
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
            .flat_map(|os| spec.systems.get(os).all());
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
            let system = spec.systems.get(os);
            let Steps {
                lookup,
                destinations,
                ..
            } = system;
            ensure!(!lookup.is_empty(), "{} has no lookup", os.as_str());
            ensure!(
                !destinations.is_empty(),
                "{} has no destinations",
                os.as_str()
            );
            for step in system.all() {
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
