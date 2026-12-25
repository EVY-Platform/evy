//! What `config/install/<tool>.json` says: where a program is looked for, how its makers install it,
//! and how EVY sees that a program is the tool.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result, ensure};
use evy_contracts::os::{Os, PerOs};
use serde::Deserialize;

use super::latest::Latest;
use crate::text::version_parts;

/// The scripts a step may write.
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
    pub(super) systems: PerOs<Steps>,
    pub(super) check: Check,
    /// What makes room for EVY's own copy to be installed again.
    #[serde(default)]
    pub(super) reinstall: Reinstall,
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
    pub(super) steps: Vec<Step>,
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
    /// Writes one of [`SCRIPTS`] as a program.
    Write { script: String, to: String },
    Run {
        command: Vec<String>,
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
    /// The `version` of a `package.json`, at `path` from the folder of the program's own file, which
    /// is where the links to it lead.
    Package { path: String },
}

impl SystemSpec {
    /// A packaged spec: [`SystemSpec::parse`], and everything it downloads comes over https.
    pub(crate) fn load(text: &str) -> Result<SystemSpec> {
        let spec = SystemSpec::parse(text)?;
        for os in Os::ALL {
            for step in &spec.systems.get(os).steps {
                for source in step.action.sources() {
                    ensure!(
                        source.starts_with("https://"),
                        "{source} is not an https address"
                    );
                }
            }
        }
        Ok(spec)
    }

    pub(crate) fn parse(text: &str) -> Result<SystemSpec> {
        let spec: SystemSpec = serde_json::from_str(text)?;
        if let Some(minimum) = &spec.minimum {
            version_parts(minimum).context("the minimum")?;
        }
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
            Action::Write { .. } => Vec::new(),
        }
    }
}

pub(super) fn packaged_script(path: &str) -> Result<&'static str> {
    (SCRIPTS.iter())
        .find_map(|(name, text)| (*name == path).then_some(*text))
        .with_context(|| format!("{path} is not a packaged script"))
}
