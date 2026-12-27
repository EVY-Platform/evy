//! What `config/install/<tool>.json` says: where a program is looked for, how its makers install it,
//! and how EVY sees that a program is the tool.

use std::collections::BTreeMap;
use std::sync::LazyLock;

use anyhow::{Context as _, Result, anyhow, ensure};
use evy_contracts::embedded;
use evy_contracts::os::{Os, PerOs};
use evy_contracts::version;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};

use super::latest::Latest;
use super::published::Published;
use crate::deps::download::Transport;
use crate::deps::provider::Servers;

/// The word of a command that stands for the whole text of its `script`.
pub(super) const SCRIPT: &str = "{script}";

/// How the strings of a step name the version that was there.
const VERSION: &str = "{version}";

/// Where a tool's [`Build`] is published.
const SOURCE: &str = "{source}";

/// The scripts a command may hold.
pub(super) const SCRIPTS: [(&str, &str); 4] = [
    (
        "config/install/evy-install-ollama.sh",
        include_str!("../../../../../config/install/evy-install-ollama.sh"),
    ),
    (
        "config/install/evy-replace-app.sh",
        include_str!("../../../../../config/install/evy-replace-app.sh"),
    ),
    (
        "config/install/evy-start-server.sh",
        include_str!("../../../../../config/install/evy-start-server.sh"),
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
    pub(super) servers: Servers,
    pub(super) update: Vec<Step>,
    /// Before the new version is deleted.
    pub(super) unlink: Vec<Step>,
    /// After it.
    pub(super) link: Vec<Step>,
}

/// A tool's spec. Its strings name values as `{name}`: `{root}` is the folder that stands for this
/// computer (empty for the computer itself), `{home}` the home in it, `{data}` EVY's data folder,
/// `{work}` the folder of the running install, `{needs}` the folders of the programs it needs as `PATH`
/// lists them, `{file}`, `{source}` and `{sha256}` those of its [`Build`] for this computer, and the rest
/// are the owner's of the tool ([`Place::values`](super::Place::values)).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SystemSpec {
    /// The name of its file, in every folder it is looked for.
    pub(super) program: String,
    /// The files its makers publish of the one version EVY can use.
    #[serde(default)]
    pub(super) builds: Vec<Build>,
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

/// The file for some processors of a system. EVY uses no other: it is known by its digest.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Build {
    os: Os,
    /// Rust's names for the processors it runs on (`std::env::consts::ARCH`).
    arch: Vec<String>,
    /// The same platform as `uname` names it, for a shell script that reads the spec.
    uname: Uname,
    pub(crate) file: String,
    pub(crate) source: String,
    pub(crate) sha256: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Uname {
    system: String,
    machines: Vec<String>,
}

impl Build {
    fn validate(&self) -> Result<()> {
        let Build { file, source, .. } = self;
        ensure!(
            self.sha256.len() == Sha256::output_size() * 2
                && self.sha256.chars().all(|c| c.is_ascii_hexdigit()),
            "{file} needs a sha256 digest"
        );
        ensure!(
            !self.uname.system.is_empty()
                && !self.uname.machines.is_empty()
                && !file.contains('/')
                && source.ends_with(&format!("/{file}")),
            "{file} needs its platform and where it is published"
        );
        Ok(())
    }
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
    /// Those of every [`Change`], in order.
    steps: Vec<Step>,
    pub(super) update: Update,
    /// EVY can remove what it installed.
    #[serde(default)]
    pub(super) removable: bool,
    /// What the installer leaves besides its destinations, which goes with them.
    #[serde(default)]
    pub(super) remove: Vec<String>,
}

/// How a copy that is there is brought up to date, whoever installed it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Update {
    /// Where the official installer puts the program's own file, or folders it is in. EVY updates with
    /// it only a copy whose file is there. When not given, it is the destinations.
    inside: Option<Vec<String>>,
    /// What has to be there too.
    #[serde(default)]
    pub(super) with: Vec<String>,
    /// What the update changes and the version before it needs, besides what the installer writes and
    /// leaves.
    #[serde(default)]
    keep: Vec<String>,
    /// What of that an update leaves as it is, or can go back without.
    #[serde(default)]
    not_kept: Vec<String>,
    /// The formula with which Homebrew installs the tool.
    pub(super) homebrew: Option<String>,
    /// For a tool whose program is a server.
    pub(super) servers: Option<Servers>,
}

impl Steps {
    pub(super) fn steps_of(&self, change: Change) -> Vec<&Step> {
        let steps = self.steps.iter();
        steps.filter(|step| step.on.is_part_of(change)).collect()
    }

    pub(super) fn inside(&self) -> &[String] {
        self.update.inside.as_deref().unwrap_or(&self.destinations)
    }

    /// All that the installer writes and leaves.
    fn written(&self) -> impl Iterator<Item = &String> {
        self.destinations.iter().chain(&self.remove)
    }

    /// What an update keeps aside.
    pub(super) fn keep(&self) -> impl Iterator<Item = &String> {
        let Update { keep, not_kept, .. } = &self.update;
        let written = self.written().filter(|place| !not_kept.contains(place));
        written.chain(keep)
    }

    /// Whether the way back needs to know which version was there.
    pub(super) fn goes_back_by_version(&self) -> bool {
        (self.steps_of(Change::Back).into_iter()).any(|step| {
            let command = match &step.action {
                Action::Run { command, .. } => &command[..],
                _ => &[],
            };
            let values = step.on.values(Change::Back);
            let mut words = command.iter().map(String::as_str);
            words.any(|word| word.contains(VERSION))
                || values.iter().any(|(_, value)| value.contains(VERSION))
        })
    }

    fn validate(&self) -> Result<()> {
        ensure!(!self.lookup.is_empty(), "no lookup");
        ensure!(!self.destinations.is_empty(), "no destinations");
        ensure!(
            self.removable || self.remove.is_empty(),
            "something to remove and is not removable"
        );
        for place in &self.update.not_kept {
            ensure!(
                self.written().any(|written| written == place),
                "{place} in not_kept, which the installer does not write"
            );
        }
        for place in &self.update.keep {
            ensure!(
                self.written().all(|written| written != place),
                "{place} in keep, which is kept without it"
            );
        }
        ensure!(
            (self.steps_of(Change::Update).iter()).is_sorted_by_key(|step| !step.prepares),
            "a step of its update that prepares after one that changes something"
        );
        self.steps.iter().try_for_each(Step::validate)
    }

    /// The step that installs the newest release of a release index.
    pub(super) fn index(&self) -> Option<&Latest> {
        self.steps.iter().find_map(|step| match &step.action {
            Action::Latest(latest) => Some(latest),
            _ => None,
        })
    }
}

/// What EVY does with a tool by steps.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "snake_case")]
pub(super) enum Change {
    Install,
    Update,
    /// To the version before an update. Without a step for it, EVY puts back what it kept.
    Back,
}

/// The changes a step is part of.
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum On {
    These(Vec<Change>),
    /// By change, values that only the strings of this step may name.
    With(BTreeMap<Change, BTreeMap<String, String>>),
}

impl Default for On {
    fn default() -> On {
        On::These(vec![Change::Install, Change::Update])
    }
}

impl On {
    fn is_part_of(&self, change: Change) -> bool {
        match self {
            On::These(changes) => changes.contains(&change),
            On::With(changes) => changes.contains_key(&change),
        }
    }

    fn values(&self, change: Change) -> Vec<(&str, &str)> {
        let values = match self {
            On::These(_) => None,
            On::With(changes) => changes.get(&change),
        };
        (values.into_iter().flatten())
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect()
    }
}

/// Its strings may also name `{version}`, the version before an update, and `{kept}`, under which each
/// path is that the update keeps.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Step {
    /// What the status line says meanwhile.
    pub(super) name: String,
    /// What I am told when it fails.
    pub(super) failure: String,
    /// When not given, it is part of an install and of an update.
    #[serde(default)]
    on: On,
    /// It changes nothing of a copy that is there: an update keeps that copy aside only after it.
    #[serde(default)]
    pub(super) prepares: bool,
    #[serde(rename = "do")]
    pub(super) action: Action,
}

impl Step {
    /// `template` with the values that the step has in `change`.
    pub(super) fn fill(&self, change: Change, template: &str) -> String {
        evy_contracts::fill(template, &self.on.values(change))
    }

    fn validate(&self) -> Result<()> {
        let name = &self.name;
        match &self.on {
            On::These(changes) => ensure!(!changes.is_empty(), "{name:?}, part of no change"),
            On::With(changes) => {
                let mut given = changes.values().map(|values| values.keys());
                let first = given.next();
                let first = first.with_context(|| format!("{name:?}, part of no change"))?;
                ensure!(
                    given.all(|names| names.eq(first.clone())),
                    "{name:?}, whose changes do not all have the same values"
                );
            }
        }
        match &self.action {
            Action::Run {
                command,
                script,
                tells,
                ..
            } => {
                ensure!(
                    tells.as_ref().is_none_or(|mark| !mark.trim().is_empty()),
                    "{name:?}, whose steps no mark tells"
                );
                ensure!(!command.is_empty(), "{name:?}, which runs nothing");
                script.as_deref().map(packaged_script).transpose()?;
                ensure!(
                    script.is_some() == command.iter().any(|word| word == SCRIPT),
                    "{name:?}, which needs a script and the word {SCRIPT}, or neither"
                );
            }
            Action::Latest(latest) => latest.validate()?,
            Action::Download { .. } => {}
        }
        Ok(())
    }

    /// The addresses it names.
    fn sources(&self) -> Vec<&str> {
        let mut sources = match &self.action {
            Action::Download { url, .. } => vec![url.as_str()],
            Action::Latest(latest) => latest.sources().to_vec(),
            Action::Run { command, .. } => (command.iter().map(String::as_str))
                .filter(|word| word.contains("://"))
                .collect(),
        };
        if let On::With(changes) = &self.on {
            let values = changes.values().flat_map(BTreeMap::values);
            sources.extend(values.map(String::as_str).filter(|v| v.contains("://")));
        }
        sources
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum Action {
    Download {
        url: String,
        to: String,
        /// A larger download fails, and nothing of it is run.
        max_bytes: u64,
        /// A download with another digest fails, and nothing of it gets to `to`.
        sha256: Option<String>,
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
        /// It prints each step it comes to on a line of its own after this. The status line shows them,
        /// unless the command runs as an administrator.
        #[serde(default)]
        tells: Option<String>,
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
    /// The file, which nobody runs, has this digest, so it is of the pinned version.
    Digest { sha256: String },
}

impl SystemSpec {
    /// A packaged spec: [`SystemSpec::parse`], and everything it asks and downloads comes over https.
    pub(crate) fn load(text: &str) -> Result<SystemSpec> {
        let spec = SystemSpec::parse(text)?;
        let steps = Os::ALL
            .into_iter()
            .flat_map(|os| &spec.systems.get(os).steps);
        let sources = steps.flat_map(Step::sources);
        let builds = spec.builds.iter().map(|build| build.source.as_str());
        let sources = sources.filter(|source| *source != SOURCE).chain(builds);
        for source in sources.chain(spec.newest.sources()) {
            ensure!(
                source.starts_with("https://"),
                "{source} is not an https address"
            );
        }
        Ok(spec)
    }

    /// Its build for a computer with `os` and this processor. `None` of a tool without builds.
    pub(crate) fn build(&self, os: Os) -> Result<Option<&Build>> {
        if self.builds.is_empty() {
            return Ok(None);
        }
        let arch = std::env::consts::ARCH;
        let ours = |build: &&Build| build.os == os && build.arch.iter().any(|a| a == arch);
        let build = self.builds.iter().find(ours);
        build
            .map(Some)
            .with_context(|| format!("there is none for {} on {arch}", os.as_str()))
    }

    /// [`SystemSpec::build`] with the version it is of.
    pub(crate) fn pinned(&self, os: Os) -> Result<Option<(&Build, &str)>> {
        Ok(self.build(os)?.zip(self.newest.pinned()))
    }

    pub(crate) fn parse(text: &str) -> Result<SystemSpec> {
        let spec: SystemSpec = serde_json::from_str(text)?;
        if let Some(minimum) = &spec.minimum {
            version::parts(minimum).context("the minimum")?;
        }
        let by_digest = matches!(spec.check.by, Evidence::Digest { .. });
        ensure!(
            by_digest == matches!(spec.newest, Published::Pinned { .. })
                && by_digest != spec.builds.is_empty(),
            "a pinned version needs its builds and their digests as its check, or none of them"
        );
        spec.builds.iter().try_for_each(Build::validate)?;
        for os in Os::ALL {
            let mut arches: Vec<&String> = (spec.builds.iter())
                .filter(|build| build.os == os)
                .flat_map(|build| &build.arch)
                .collect();
            let all = arches.len();
            arches.sort();
            arches.dedup();
            ensure!(
                arches.len() == all && (all > 0) == by_digest,
                "{} needs exactly one build for each processor",
                os.as_str()
            );
            ensure!(
                !matches!(spec.newest, Published::Index) || spec.systems.get(os).index().is_some(),
                "{} has no step with a release index",
                os.as_str()
            );
            let system = spec.systems.get(os);
            (system.validate()).map_err(|e| anyhow!("{} has {e:#}", os.as_str()))?;
            ensure!(
                system.update.servers.is_some() == matches!(spec.check.by, Evidence::Server { .. }),
                "{} needs a server for its check and when to end it, or neither",
                os.as_str()
            );
        }
        Ok(spec)
    }
}

pub(super) fn packaged_script(path: &str) -> Result<&'static str> {
    (SCRIPTS.iter())
        .find_map(|(name, text)| (*name == path).then_some(*text))
        .with_context(|| format!("{path} is not a packaged script"))
}
