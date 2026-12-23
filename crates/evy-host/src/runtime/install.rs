//! Native runtime installs: pinned downloads unpacked and built inside EVY's data folder.
//!
//! Two resources say what to install: `config/runtimes/toolchain.json`, the shared tools and the
//! environment a runtime child may inherit, and `config/runtimes/<kind>/install.json`, one
//! runtime's `Recipe`. [`Installer::ensure`] installs and `Installer::locate` verifies before a
//! launch.
//!
//! Commands run with an environment built from the toolchain's allow-list plus the recipe's own
//! variables, never the host process's whole environment ([`HostEnvironment::child`]).

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use data_encoding::HEXLOWER;
use evy_contracts::load;
use evy_contracts::os::Os;
use evy_contracts::runtime_names::RuntimeKind;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::io::AsyncWriteExt as _;

pub(crate) mod app;

use crate::config::{InstallSettings, Settings};
use crate::digest::sha256_hex;
use crate::runtime::files::{path_text, write_atomic};
use std::fmt;

const TOOLCHAIN_JSON: &str = include_str!("../../../../config/runtimes/toolchain.json");
const PI_RECIPE: &str = include_str!("../../../../config/runtimes/pi/install.json");
const HERMES_RECIPE: &str = include_str!("../../../../config/runtimes/hermes/install.json");

pub(crate) fn recipe(kind: RuntimeKind) -> &'static str {
    match kind {
        RuntimeKind::Pi => PI_RECIPE,
        RuntimeKind::Hermes => HERMES_RECIPE,
    }
}

static PACKAGED: LazyLock<BTreeMap<RuntimeKind, std::result::Result<Plan, String>>> =
    LazyLock::new(|| {
        RuntimeKind::ALL
            .iter()
            .map(|kind| {
                let plan = platform().and_then(|platform| {
                    Plan::new(
                        kind.as_str(),
                        kind.display_name(),
                        recipe(*kind),
                        &TOOLCHAIN,
                        &platform,
                    )
                });
                (*kind, plan.map_err(|e| format!("{e:#}")))
            })
            .collect()
    });

pub fn packaged(kind: RuntimeKind) -> Result<&'static Plan> {
    PACKAGED[&kind].as_ref().map_err(|e| anyhow!("{e}"))
}

/// An install that belongs to no runtime (the browser tools'), for this machine. `name` is its
/// folder prefix, `label` the name messages use.
pub(crate) fn other_plan(name: &str, label: &str, recipe: &str) -> Result<Plan> {
    Plan::new(name, label, recipe, &TOOLCHAIN, &platform()?)
}

/// The `launch` section of an install recipe (the same on every platform).
pub(crate) fn launch_section<L: DeserializeOwned>(recipe: &str) -> Result<L> {
    let recipe: Value = serde_json::from_str(recipe).context("the install recipe")?;
    serde_json::from_value(recipe["launch"].clone()).context("the install recipe's launch section")
}

pub(crate) static TOOLCHAIN: LazyLock<Toolchain> = LazyLock::new(|| {
    load(
        ("config/runtimes/toolchain.json", TOOLCHAIN_JSON),
        Toolchain::validate,
    )
});

/// `config/runtimes/toolchain.json`: the tools the runtimes share and what a child may inherit.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Toolchain {
    /// For each `<os>-<arch>`, the name each archive uses for that platform (`{platform}`).
    platforms: BTreeMap<String, BTreeMap<String, String>>,
    /// Shared archives, unpacked by a recipe step that names them.
    archives: BTreeMap<String, Archive>,
    /// Shared values a recipe refers to as `{NAME}`.
    values: BTreeMap<String, String>,
    /// The system `tar`; the first that exists is used.
    tar: Vec<PathBuf>,
    environment: Passthrough,
    layout: InstallLayout,
    /// Characters kept by `{NAME|short}`.
    short_chars: usize,
}

/// The host variables a runtime child or install command may inherit.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Passthrough {
    pass: Vec<String>,
    pass_prefixes: Vec<String>,
    /// The search path variable: a recipe's `path` entries go in front of the host's.
    path: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct InstallLayout {
    /// Written last into a finished install.
    marker: String,
    /// In the installs folder: held while an install is checked or built.
    lock: String,
    /// Below an install while it is being built.
    downloads: String,
    /// Hex characters of the identity in an install's folder name.
    identity_chars: usize,
}

/// A pinned `.tar.gz`.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Archive {
    /// May name `{platform}` (toolchain archives) or recipe inputs.
    url: String,
    strip_components: u32,
    sha256: Pinned,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(untagged)]
enum Pinned {
    One(String),
    /// By the archive's platform name.
    PerPlatform(BTreeMap<String, String>),
}

impl Toolchain {
    fn validate(&self) -> Result<()> {
        for (platform, names) in &self.platforms {
            for (archive, name) in names {
                let pinned = self
                    .archives
                    .get(archive)
                    .with_context(|| format!("{platform} names an unknown archive {archive}"))?;
                if let Pinned::PerPlatform(hashes) = &pinned.sha256 {
                    ensure!(
                        hashes.contains_key(name),
                        "{archive} has no SHA-256 for {name}"
                    );
                }
            }
        }
        ensure!(!self.tar.is_empty(), "no tar is listed");
        ensure!(
            self.short_chars > 0 && self.layout.identity_chars > 0,
            "lengths must be positive"
        );
        Ok(())
    }

    fn tar(&self) -> Result<&Path> {
        self.tar
            .iter()
            .find(|path| path.is_file())
            .map(PathBuf::as_path)
            .with_context(|| format!("no tar found at {:?}", self.tar))
    }
}

pub(crate) fn platform() -> Result<String> {
    Ok(format!(
        "{}-{}",
        Os::current()?.as_str(),
        std::env::consts::ARCH
    ))
}

/// One runtime's `install.json`. Its strings name inputs and toolchain values as `{NAME}`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Recipe {
    /// Pins and paths; one may name another.
    inputs: BTreeMap<String, String>,
    #[serde(default)]
    archives: BTreeMap<String, Archive>,
    environment: StepEnvironment,
    steps: Vec<Step>,
    /// Run what was installed, after building it and each time a runtime prepares.
    install_checks: Vec<MinimumCheck>,
    checks: Vec<Check>,
    /// What the debug panel shows; `{NAME|short}` keeps the first `short_chars` characters.
    versions: BTreeMap<String, String>,
    /// Read by the adapter ([`launch_section`]).
    #[serde(rename = "launch")]
    _launch: serde::de::IgnoredAny,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct StepEnvironment {
    /// Put in front of the host's search path.
    path: Vec<String>,
    set: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Step {
    /// Download a named archive, check its SHA-256, unpack it into `into`.
    Unpack {
        unpack: String,
        into: String,
    },
    Run {
        run: Vec<String>,
        cwd: String,
    },
    /// Remove files or folders (missing ones are fine).
    Remove {
        remove: Vec<String>,
    },
    /// Remove everything in `in` except these entries.
    Keep {
        keep: Vec<String>,
        #[serde(rename = "in")]
        dir: String,
    },
    Write {
        write: String,
        text: String,
    },
    /// Write `value`, its strings filled, as one line of compact JSON. `why` says why it holds
    /// what it holds.
    WriteJson {
        write_json: String,
        #[serde(default, rename = "why")]
        _why: Option<String>,
        value: Value,
    },
}

impl Step {
    /// One or two words for progress messages (`unpack node`, `npm install`).
    fn name(&self, values: &Values) -> Result<String> {
        let last = |path: &str| -> Result<String> {
            let filled = values.fill(path)?;
            let name = Path::new(&filled).file_name().and_then(|n| n.to_str());
            Ok(name.unwrap_or(&filled).to_owned())
        };
        Ok(match self {
            Self::Unpack { unpack, .. } => format!("unpack {unpack}"),
            Self::Run { run, .. } => {
                let program = run.first().map(|p| last(p)).transpose()?;
                let action = run.iter().skip(1).find(|a| !a.starts_with('-'));
                match (program, action) {
                    (Some(program), Some(action)) => format!("{program} {action}"),
                    (Some(program), None) => program,
                    (None, _) => "run".to_owned(),
                }
            }
            Self::Remove { remove } => match remove.first() {
                Some(path) => format!("remove {}", last(path)?),
                None => "remove".to_owned(),
            },
            Self::Keep { dir, .. } => format!("trim {}", last(dir)?),
            Self::Write { write, .. } => format!("write {}", last(write)?),
            Self::WriteJson { write_json, .. } => format!("write {}", last(write_json)?),
        })
    }
}

/// A file check, made before every activation and after an install.
#[derive(Debug, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
enum Check {
    /// A JSON file's top-level `field` is the string `equals`.
    Json {
        json: String,
        field: String,
        equals: String,
    },
    /// A text file, trimmed, is `equals`.
    Text {
        text: String,
        equals: String,
    },
    File {
        file: String,
    },
    Program {
        program: String,
    },
}

/// A command prints a dotted version of at least `at_least`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct MinimumCheck {
    minimum: Vec<String>,
    at_least: String,
    what: String,
}

#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Marker {
    identity: String,
    root: PathBuf,
    versions: BTreeMap<String, String>,
}

#[derive(Debug)]
pub struct Plan {
    /// Folder prefix (`pi`, `hermes`).
    name: String,
    /// Shown in messages (`Pi`, `Hermes`).
    label: String,
    /// SHA-256 over the recipe (without `launch` and `versions`), the archives it uses, every
    /// toolchain value and the platform. Its first characters name the install's folder.
    identity: String,
    recipe: Recipe,
    /// Every archive a step may unpack, URL and hash resolved for this platform (URLs may still
    /// name recipe inputs).
    archives: BTreeMap<String, (String, String, u32)>,
    toolchain_values: BTreeMap<String, String>,
    short_chars: usize,
    identity_chars: usize,
}

impl Plan {
    fn new(
        name: &str,
        label: &str,
        text: &str,
        toolchain: &Toolchain,
        platform: &str,
    ) -> Result<Plan> {
        let recipe: Recipe =
            serde_json::from_str(text).with_context(|| format!("{name}'s install recipe"))?;
        let names = toolchain
            .platforms
            .get(platform)
            .with_context(|| format!("EVY cannot install {label} on {platform}"))?;
        let mut archives = BTreeMap::new();
        let mut used = BTreeMap::new();
        for step in &recipe.steps {
            let Step::Unpack { unpack: wanted, .. } = step else {
                continue;
            };
            let (archive, platform_name) = if let Some(archive) = recipe.archives.get(wanted) {
                (archive, None)
            } else {
                let archive = toolchain
                    .archives
                    .get(wanted)
                    .with_context(|| format!("{name} unpacks an unknown archive {wanted}"))?;
                let platform_name = names
                    .get(wanted)
                    .with_context(|| format!("{wanted} is not available for {platform}"))?;
                (archive, Some(platform_name.as_str()))
            };
            let sha256 = match (&archive.sha256, platform_name) {
                (Pinned::One(hash), _) => hash.clone(),
                (Pinned::PerPlatform(hashes), Some(platform_name)) => hashes
                    .get(platform_name)
                    .with_context(|| format!("{wanted} has no SHA-256 for {platform_name}"))?
                    .clone(),
                (Pinned::PerPlatform(_), None) => {
                    bail!("{name}'s own archive {wanted} must have one SHA-256")
                }
            };
            let url = match platform_name {
                Some(platform_name) => {
                    evy_contracts::fill(&archive.url, &[("platform", platform_name)])
                }
                None => archive.url.clone(),
            };
            used.insert(wanted.clone(), (url.clone(), sha256.clone()));
            archives.insert(wanted.clone(), (url, sha256, archive.strip_components));
        }
        // Everything that determines the install, launch and display aside.
        let mut identity_input: Value =
            serde_json::from_str(text).context("re-reading the recipe")?;
        if let Value::Object(map) = &mut identity_input {
            map.remove("launch");
            map.remove("versions");
        }
        let identity_input = serde_json::json!({
            "platform": platform,
            "recipe": identity_input,
            "archives": used,
            "values": toolchain.values,
        });
        let identity = sha256_hex(
            &serde_json::to_vec(&identity_input).context("encoding the install identity")?,
        );
        Ok(Plan {
            name: name.to_owned(),
            label: label.to_owned(),
            identity,
            recipe,
            archives,
            toolchain_values: toolchain.values.clone(),
            short_chars: toolchain.short_chars,
            identity_chars: toolchain.layout.identity_chars,
        })
    }

    pub fn versions(&self) -> Result<BTreeMap<String, String>> {
        versions(self, &self.values(Path::new(""))?)
    }

    /// Hex SHA-256 of everything that determines the install.
    #[cfg(test)]
    pub(crate) fn identity(&self) -> &str {
        &self.identity
    }

    pub(crate) fn dir(&self, installs: &Path) -> PathBuf {
        let short = self
            .identity
            .get(..self.identity_chars)
            .unwrap_or(&self.identity);
        installs.join(format!("{}-{short}", self.name))
    }

    fn values(&self, root: &Path) -> Result<Values> {
        let mut known: BTreeMap<String, String> = self.toolchain_values.clone();
        known.insert("root".to_owned(), path_text(root)?.to_owned());
        known.extend(self.recipe.inputs.clone());
        // Inputs may name each other; each pass resolves one more level.
        for _ in 0..=self.recipe.inputs.len() {
            let snapshot: Vec<(String, String)> =
                known.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
            for value in known.values_mut() {
                *value = fill_pairs(value, &snapshot);
            }
        }
        let shorts: Vec<(String, String)> = known
            .iter()
            .map(|(k, v)| {
                (
                    format!("{k}|short"),
                    v.chars().take(self.short_chars).collect(),
                )
            })
            .collect();
        let mut pairs: Vec<(String, String)> = known.into_iter().collect();
        pairs.extend(shorts);
        let values = Values { pairs };
        for value in &values.pairs {
            values.check_filled(&value.1)?;
        }
        Ok(values)
    }
}

fn fill_pairs(template: &str, pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .fold(template.to_owned(), |text, (name, value)| {
            text.replace(&format!("{{{name}}}"), value)
        })
}

#[derive(Clone, Debug)]
struct Values {
    pairs: Vec<(String, String)>,
}

impl Values {
    fn fill(&self, template: &str) -> Result<String> {
        let text = fill_pairs(template, &self.pairs);
        self.check_filled(&text)?;
        Ok(text)
    }

    fn check_filled(&self, text: &str) -> Result<()> {
        for (name, _) in &self.pairs {
            ensure!(
                !text.contains(&format!("{{{name}}}")),
                "{text:?} still names {{{name}}}"
            );
        }
        Ok(())
    }

    fn fill_json(&self, value: &Value) -> Result<Value> {
        Ok(match value {
            Value::String(text) => Value::String(self.fill(text)?),
            Value::Array(items) => Value::Array(
                items
                    .iter()
                    .map(|v| self.fill_json(v))
                    .collect::<Result<_>>()?,
            ),
            Value::Object(map) => Value::Object(
                map.iter()
                    .map(|(k, v)| Ok((k.clone(), self.fill_json(v)?)))
                    .collect::<Result<_>>()?,
            ),
            other => other.clone(),
        })
    }
}

#[derive(Clone, Debug)]
pub struct Installed {
    dir: PathBuf,
    values: Values,
}

impl Installed {
    /// `plan` as it would be installed in `dir`, unchecked: for showing paths, and for tests that
    /// need no real install. Never launch from it.
    pub(crate) fn unchecked(plan: &Plan, dir: &Path) -> Option<Installed> {
        let values = plan.values(dir).ok()?;
        Some(Installed {
            dir: dir.to_path_buf(),
            values,
        })
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.dir
    }

    /// Fills a launch template: the install's values, then `extra` (`{home}`, `{data}`, ...).
    /// Fails if a placeholder is left.
    pub(crate) fn fill(&self, template: &str, extra: &[(&str, &str)]) -> Result<String> {
        let text = self.values.fill(template)?;
        let text = evy_contracts::fill(&text, extra);
        for (name, _) in extra {
            ensure!(
                !text.contains(&format!("{{{name}}}")),
                "{text:?} still names {{{name}}}"
            );
        }
        Ok(text)
    }

    pub(crate) fn path(&self, template: &str, extra: &[(&str, &str)]) -> Result<PathBuf> {
        self.fill(template, extra).map(PathBuf::from)
    }

    /// A launch's environment ([`HostEnvironment::child`]): the host's allow-listed variables
    /// plus `pass`, the `path` templates in front of the search path, then the `set` templates,
    /// each filled as [`fill`](Self::fill) does.
    pub(crate) fn environment(
        &self,
        host: &HostEnvironment,
        pass: &[String],
        path: &[String],
        set: &BTreeMap<String, String>,
        extra: &[(&str, &str)],
    ) -> Result<Vec<(OsString, OsString)>> {
        let path: Vec<PathBuf> = (path.iter())
            .map(|t| self.path(t, extra))
            .collect::<Result<_>>()?;
        let set: Vec<(String, String)> = (set.iter())
            .map(|(name, value)| Ok((name.clone(), self.fill(value, extra)?)))
            .collect::<Result<_>>()?;
        host.child(pass, &path, &set)
    }
}

/// The host's whole environment. [`HostEnvironment::child`] passes on only what the toolchain's
/// allow-list or the recipe names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostEnvironment {
    vars: Vec<(OsString, OsString)>,
}

impl HostEnvironment {
    pub fn from_process() -> HostEnvironment {
        HostEnvironment {
            vars: std::env::vars_os().collect(),
        }
    }

    pub fn from_vars(vars: impl IntoIterator<Item = (OsString, OsString)>) -> HostEnvironment {
        HostEnvironment {
            vars: vars.into_iter().collect(),
        }
    }

    /// Every variable, as the host has it (a probe that runs as the owner).
    pub fn vars(&self) -> &[(OsString, OsString)] {
        &self.vars
    }

    /// The host's own value of `name`, if it has one that is text.
    pub fn get(&self, name: &str) -> Option<String> {
        self.vars
            .iter()
            .rev()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| value.to_str().map(str::to_owned))
    }

    /// A child's whole environment: the allow-listed host variables plus `extra_pass`, `path`
    /// in front of the host's search path, then `set`.
    pub fn child(
        &self,
        extra_pass: &[String],
        path: &[PathBuf],
        set: &[(String, String)],
    ) -> Result<Vec<(OsString, OsString)>> {
        let rules = &TOOLCHAIN.environment;
        let mut out: BTreeMap<OsString, OsString> = self
            .vars
            .iter()
            .filter(|(name, _)| {
                let name = name.to_string_lossy();
                rules.pass.iter().chain(extra_pass).any(|p| *p == name)
                    || rules.pass_prefixes.iter().any(|p| name.starts_with(p))
            })
            .cloned()
            .collect();
        if !path.is_empty() {
            let variable = OsString::from(&rules.path);
            let mut entries: Vec<PathBuf> = path.to_vec();
            if let Some(host) = out.get(&variable) {
                entries.extend(std::env::split_paths(host));
            }
            let joined = std::env::join_paths(&entries)
                .with_context(|| format!("a runtime path contains the {} separator", rules.path))?;
            out.insert(variable, joined);
        }
        for (name, value) in set {
            out.insert(name.into(), value.into());
        }
        Ok(out.into_iter().collect())
    }
}

#[derive(Clone, Debug)]
pub struct Installer {
    installs: PathBuf,
    settings: InstallSettings,
    host: HostEnvironment,
}

impl Installer {
    pub fn new(
        installs: impl Into<PathBuf>,
        settings: &Settings,
        host: HostEnvironment,
    ) -> Installer {
        Installer {
            installs: installs.into(),
            settings: *settings.install(),
            host,
        }
    }

    pub(crate) fn host(&self) -> &HostEnvironment {
        &self.host
    }

    pub(crate) fn installs(&self) -> &Path {
        &self.installs
    }

    /// Writes what `plan`'s marker and checks look for in its folder, so that [`Installer::locate`]
    /// accepts it with nothing installed (tests of what runs from an install).
    #[cfg(test)]
    pub(crate) fn seed(&self, plan: &Plan) -> Installed {
        let dir = plan.dir(&self.installs);
        let values = plan.values(&dir).unwrap();
        for check in &plan.recipe.checks {
            let (path, text) = match check {
                Check::Json {
                    json,
                    field,
                    equals,
                } => (
                    values.fill(json).unwrap(),
                    serde_json::json!({ field.clone(): values.fill(equals).unwrap() }).to_string(),
                ),
                Check::Text { text, equals } => {
                    (values.fill(text).unwrap(), values.fill(equals).unwrap())
                }
                Check::File { file } => (values.fill(file).unwrap(), String::new()),
                Check::Program { program } => (values.fill(program).unwrap(), String::new()),
            };
            write_atomic(Path::new(&path), text.as_bytes()).unwrap();
            if matches!(check, Check::Program { .. }) {
                use std::os::unix::fs::PermissionsExt as _;
                let mode = evy_contracts::FILES.private_dir_mode;
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
            }
        }
        let marker = Marker {
            identity: plan.identity.clone(),
            root: dir.clone(),
            versions: versions(plan, &values).unwrap(),
        };
        write_atomic(
            &dir.join(&TOOLCHAIN.layout.marker),
            &serde_json::to_vec(&marker).unwrap(),
        )
        .unwrap();
        self.locate(plan).unwrap()
    }

    /// The verified install of `plan`, before a launch. Fails, saying why, if it is missing,
    /// interrupted, built for other inputs or another folder, or fails a check.
    pub(crate) fn locate(&self, plan: &Plan) -> Result<Installed> {
        let dir = plan.dir(&self.installs);
        let marker_path = dir.join(&TOOLCHAIN.layout.marker);
        let text = match std::fs::read_to_string(&marker_path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                if dir.exists() {
                    bail!(
                        "{}'s install at {} is incomplete",
                        plan.label,
                        dir.display()
                    );
                }
                bail!("{} is not installed yet", plan.label);
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", marker_path.display())),
        };
        let marker: Marker = serde_json::from_str(&text)
            .with_context(|| format!("{} is not an install marker", marker_path.display()))?;
        ensure!(
            marker.identity == plan.identity && marker.root == dir,
            "{}'s install at {} was made for other pins or another folder",
            plan.label,
            dir.display()
        );
        let values = plan.values(&dir)?;
        for check in &plan.recipe.checks {
            run_check(plan, &values, check)?;
        }
        Ok(Installed { dir, values })
    }

    fn absolute(&self) -> Result<Installer> {
        std::fs::create_dir_all(&self.installs)
            .with_context(|| format!("creating {}", self.installs.display()))?;
        let installs = std::path::absolute(&self.installs)
            .with_context(|| format!("resolving {}", self.installs.display()))?;
        Ok(Installer {
            installs,
            ..self.clone()
        })
    }

    /// The install of `plan`, built unless the one in its folder is whole and passes every check.
    /// The installs lock is held throughout, so two host processes never build or remove the same
    /// install at once.
    pub async fn ensure(&self, plan: &Plan, progress: &ProgressSink) -> Result<Installed> {
        let this = self.absolute()?;
        let _lock = lock(&this.installs.join(&TOOLCHAIN.layout.lock)).await?;
        if let Ok(installed) = this.locate(plan)
            && (this
                .install_checks(plan, &installed.values, &installed.dir)
                .await)
                .is_ok()
        {
            return Ok(installed);
        }
        let dir = plan.dir(&this.installs);
        remove_path(&dir)?;
        std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
        if let Err(error) = this.build(plan, &dir, progress).await {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the build error is the one to report, and the next install removes the folder first"
            )]
            let _ = remove_path(&dir);
            return Err(error.context(format!("installing {}", plan.label)));
        }
        this.locate(plan)
    }

    /// Runs the steps in place: Hermes' virtualenv records absolute paths, so nothing is built
    /// elsewhere and moved. The marker is written last, after every check: a folder without it is
    /// an interrupted install and is rebuilt.
    async fn build(&self, plan: &Plan, dir: &Path, progress: &ProgressSink) -> Result<()> {
        let values = plan.values(dir)?;
        let env = self.step_environment(plan, &values)?;
        let total = plan.recipe.steps.len();
        for (index, step) in plan.recipe.steps.iter().enumerate() {
            progress.report(format!(
                "installing {}: step {} of {total} ({})",
                plan.label,
                index + 1,
                step.name(&values)?
            ));
            match step {
                Step::Unpack { unpack, into } => {
                    let (url, sha256, strip) = &plan.archives[unpack];
                    let url = values.fill(url)?;
                    let into = PathBuf::from(values.fill(into)?);
                    let file = dir
                        .join(&TOOLCHAIN.layout.downloads)
                        .join(format!("{unpack}.tar.gz"));
                    self.download(unpack, &url, sha256, &file).await?;
                    self.unpack(&file, &into, *strip).await?;
                    remove_path(&file)?;
                }
                Step::Run { run, cwd } => {
                    let argv = run
                        .iter()
                        .map(|a| values.fill(a))
                        .collect::<Result<Vec<_>>>()?;
                    let cwd = PathBuf::from(values.fill(cwd)?);
                    std::fs::create_dir_all(&cwd)
                        .with_context(|| format!("creating {}", cwd.display()))?;
                    self.run(&argv, &cwd, &env).await?;
                }
                Step::Remove { remove } => {
                    for path in remove {
                        remove_path(Path::new(&values.fill(path)?))?;
                    }
                }
                Step::Keep { keep, dir: folder } => {
                    let folder = PathBuf::from(values.fill(folder)?);
                    for entry in std::fs::read_dir(&folder)
                        .with_context(|| format!("reading {}", folder.display()))?
                    {
                        let entry = entry?;
                        let name = entry.file_name();
                        if !keep.iter().any(|k| name == k.as_str()) {
                            remove_path(&entry.path())?;
                        }
                    }
                }
                Step::Write { write, text } => {
                    let path = PathBuf::from(values.fill(write)?);
                    write_atomic(&path, values.fill(text)?.as_bytes())?;
                }
                Step::WriteJson {
                    write_json, value, ..
                } => {
                    let path = PathBuf::from(values.fill(write_json)?);
                    let mut text = serde_json::to_string(&values.fill_json(value)?)
                        .context("encoding JSON")?;
                    text.push('\n');
                    write_atomic(&path, text.as_bytes())?;
                }
            }
        }
        remove_path(&dir.join(&TOOLCHAIN.layout.downloads))?;
        self.install_checks(plan, &values, dir).await?;
        for check in &plan.recipe.checks {
            run_check(plan, &values, check)?;
        }
        let marker = Marker {
            identity: plan.identity.clone(),
            root: dir.to_path_buf(),
            versions: versions(plan, &values)?,
        };
        let text = serde_json::to_vec_pretty(&marker).context("encoding the install marker")?;
        write_atomic(&dir.join(&TOOLCHAIN.layout.marker), &text)
    }

    fn step_environment(&self, plan: &Plan, values: &Values) -> Result<Vec<(OsString, OsString)>> {
        let path = plan
            .recipe
            .environment
            .path
            .iter()
            .map(|p| values.fill(p).map(PathBuf::from))
            .collect::<Result<Vec<_>>>()?;
        let set = plan
            .recipe
            .environment
            .set
            .iter()
            .map(|(k, v)| Ok((k.clone(), values.fill(v)?)))
            .collect::<Result<Vec<_>>>()?;
        self.host.child(&[], &path, &set)
    }

    /// Checked against the pinned SHA-256 before `tar` unpacks it; a mismatch stops the install.
    async fn download(&self, name: &str, url: &str, sha256: &str, file: &Path) -> Result<()> {
        let actual = self.fetch(name, url, file, None).await?;
        if !actual.eq_ignore_ascii_case(sha256) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the mismatch is the error to report, and the failed install removes its folder"
            )]
            let _ = std::fs::remove_file(file);
            bail!(
                "the download of {name} does not match its pinned SHA-256 (expected {sha256}, got {actual}); nothing was installed"
            );
        }
        Ok(())
    }

    /// Returns the SHA-256 of what arrived.
    async fn fetch(
        &self,
        name: &str,
        url: &str,
        file: &Path,
        max_bytes: Option<u64>,
    ) -> Result<String> {
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)
                .with_context(|| format!("creating {}", parent.display()))?;
        }
        let client = reqwest::Client::builder()
            .connect_timeout(self.settings.connect_timeout)
            .read_timeout(self.settings.read_timeout)
            .build()
            .context("building the download client")?;
        let fetch = async {
            let mut response = client
                .get(url)
                .send()
                .await
                .and_then(reqwest::Response::error_for_status)
                .with_context(|| format!("downloading {name} from {url}"))?;
            let mut out = tokio::fs::File::create(file)
                .await
                .with_context(|| format!("creating {}", file.display()))?;
            let mut hasher = Sha256::new();
            let mut left = max_bytes;
            while let Some(chunk) = response
                .chunk()
                .await
                .with_context(|| format!("downloading {name} from {url}"))?
            {
                if let Some(left) = &mut left {
                    *left = left
                        .checked_sub(u64::try_from(chunk.len())?)
                        .with_context(|| {
                            format!("the download of {name} is larger than allowed")
                        })?;
                }
                hasher.update(&chunk);
                out.write_all(&chunk)
                    .await
                    .with_context(|| format!("writing {}", file.display()))?;
            }
            out.flush().await?;
            anyhow::Ok(HEXLOWER.encode(&hasher.finalize()))
        };
        tokio::time::timeout(self.settings.step_timeout, fetch)
            .await
            .map_err(|_elapsed| {
                anyhow!(
                    "downloading {name} took longer than {:?}",
                    self.settings.step_timeout
                )
            })?
    }

    async fn unpack(&self, file: &Path, into: &Path, strip: u32) -> Result<()> {
        std::fs::create_dir_all(into).with_context(|| format!("creating {}", into.display()))?;
        let tar = TOOLCHAIN.tar()?;
        let argv = vec![
            tar.to_string_lossy().into_owned(),
            "-xzf".to_owned(),
            file.to_string_lossy().into_owned(),
            "-C".to_owned(),
            into.to_string_lossy().into_owned(),
            format!("--strip-components={strip}"),
        ];
        let env = self.host.child(&[], &[], &[])?;
        self.run(&argv, into, &env).await
    }

    /// `argv` gets the owner's whole environment, not the allow-list.
    pub(crate) async fn default_browser(
        &self,
        argv: &[String],
        cwd: &Path,
    ) -> Result<std::process::Output> {
        let limit = self.settings.default_browser_timeout;
        command_output(argv, cwd, self.host.vars(), limit).await
    }

    async fn run(&self, argv: &[String], cwd: &Path, env: &[(OsString, OsString)]) -> Result<()> {
        let output = command_output(argv, cwd, env, self.settings.step_timeout).await?;
        if !output.status.success() {
            let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
            text.push_str(&String::from_utf8_lossy(&output.stderr));
            let lines: Vec<&str> = text.lines().collect();
            let tail =
                lines[lines.len().saturating_sub(self.settings.output_tail_lines)..].join("\n");
            bail!("{} failed ({}):\n{tail}", argv.join(" "), output.status);
        }
        Ok(())
    }
}

/// Runs `argv` with exactly `env` and returns its output. The command runs in its own process
/// group, which is killed if it takes longer than `timeout`.
async fn command_output(
    argv: &[String],
    cwd: &Path,
    env: &[(OsString, OsString)],
    timeout: Duration,
) -> Result<std::process::Output> {
    let (program, args) = argv.split_first().context("an empty command")?;
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .current_dir(cwd)
        .env_clear()
        .envs(env.iter().map(|(k, v)| (k, v)))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true);
    let child = command
        .spawn()
        .with_context(|| format!("starting {program}"))?;
    let group = child.id();
    if let Ok(output) = tokio::time::timeout(timeout, child.wait_with_output()).await {
        output.with_context(|| format!("running {program}"))
    } else {
        if let Some(group) = group {
            super::process::signal_group(group, rustix::process::Signal::KILL);
        }
        bail!("{} took longer than {timeout:?}", argv.join(" "))
    }
}

fn versions(plan: &Plan, values: &Values) -> Result<BTreeMap<String, String>> {
    plan.recipe
        .versions
        .iter()
        .map(|(k, v)| Ok((k.clone(), values.fill(v)?)))
        .collect()
}

fn run_check(plan: &Plan, values: &Values, check: &Check) -> Result<()> {
    let label = &plan.label;
    match check {
        Check::Json {
            json,
            field,
            equals,
        } => {
            let path = values.fill(json)?;
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("{label}: reading {path}"))?;
            let value: Value =
                serde_json::from_str(&text).with_context(|| format!("{label}: parsing {path}"))?;
            let expected = values.fill(equals)?;
            let found = value.get(field).and_then(Value::as_str);
            ensure!(
                found == Some(expected.as_str()),
                "{label}: {path} has {field} {found:?}, EVY pins {expected:?}"
            );
        }
        Check::Text { text, equals } => {
            let path = values.fill(text)?;
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("{label}: reading {path}"))?;
            let expected = values.fill(equals)?;
            ensure!(
                text.trim() == expected,
                "{label}: {path} has {:?}, EVY pins {expected:?}",
                text.trim()
            );
        }
        Check::File { file } => {
            let path = values.fill(file)?;
            ensure!(Path::new(&path).is_file(), "{label}: {path} is missing");
        }
        Check::Program { program } => {
            use std::os::unix::fs::PermissionsExt as _;
            let path = values.fill(program)?;
            let mode = std::fs::metadata(&path)
                .with_context(|| format!("{label}: reading {path}"))?
                .permissions()
                .mode();
            ensure!(
                Path::new(&path).is_file() && mode & evy_contracts::FILES.executable_bits != 0,
                "{label}: {path} cannot be executed"
            );
        }
    }
    Ok(())
}

impl Installer {
    async fn install_checks(&self, plan: &Plan, values: &Values, dir: &Path) -> Result<()> {
        let env = self.step_environment(plan, values)?;
        for check in &plan.recipe.install_checks {
            self.install_check(plan, values, check, &env, dir).await?;
        }
        Ok(())
    }

    async fn install_check(
        &self,
        plan: &Plan,
        values: &Values,
        check: &MinimumCheck,
        env: &[(OsString, OsString)],
        cwd: &Path,
    ) -> Result<()> {
        let label = &plan.label;
        let argv = check
            .minimum
            .iter()
            .map(|a| values.fill(a))
            .collect::<Result<Vec<_>>>()?;
        let output = command_output(&argv, cwd, env, self.settings.check_timeout).await?;
        ensure!(
            output.status.success(),
            "{label}: checking {} failed ({})",
            check.what,
            output.status
        );
        let found = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let at_least = values.fill(&check.at_least)?;
        ensure!(
            version_at_least(&found, &at_least)?,
            "{label}: {} is {found}, EVY needs at least {at_least}",
            check.what
        );
        Ok(())
    }
}

fn version_at_least(found: &str, minimum: &str) -> Result<bool> {
    let parse = |text: &str| -> Result<Vec<u64>> {
        text.split('.')
            .map(|part| {
                part.parse::<u64>()
                    .with_context(|| format!("{text:?} is not a dotted version"))
            })
            .collect()
    };
    Ok(parse(found)? >= parse(minimum)?)
}

/// Removes a file or a folder tree; a missing one is fine. Read-only folders inside are made
/// writable first (npm and uv leave some).
fn remove_path(path: &Path) -> Result<()> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
    };
    if !meta.is_dir() {
        return std::fs::remove_file(path).with_context(|| format!("removing {}", path.display()));
    }
    if std::fs::remove_dir_all(path).is_ok() {
        return Ok(());
    }
    make_writable(path);
    std::fs::remove_dir_all(path).with_context(|| format!("removing {}", path.display()))
}

#[cfg(unix)]
fn make_writable(dir: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    if let Ok(meta) = dir.symlink_metadata()
        && meta.is_dir()
    {
        let mode = meta.permissions().mode() | evy_contracts::FILES.private_dir_mode;
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the removal that follows reports a folder that stayed read-only"
        )]
        let _ = std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode));
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                make_writable(&entry.path());
            }
        }
    }
}

/// Holds the installs lock until dropped; waits for another holder.
async fn lock(path: &Path) -> Result<std::fs::File> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&path)
            .with_context(|| format!("opening {}", path.display()))?;
        file.lock()
            .with_context(|| format!("locking {}", path.display()))?;
        Ok(file)
    })
    .await
    .context("waiting for the installs lock")?
}

/// Reports human-readable progress steps while an adapter prepares ("checking the Pi install…").
/// The engine turns each step into `RuntimeState::Preparing { step }`. Cheap to clone.
#[derive(Clone)]
pub struct ProgressSink {
    f: Option<Arc<dyn Fn(String) + Send + Sync>>,
}

impl ProgressSink {
    pub fn new(f: impl Fn(String) + Send + Sync + 'static) -> Self {
        ProgressSink {
            f: Some(Arc::new(f)),
        }
    }

    pub fn discard() -> Self {
        ProgressSink { f: None }
    }

    pub fn channel() -> (Self, tokio::sync::mpsc::UnboundedReceiver<String>) {
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (
            ProgressSink::new(move |s| {
                crate::channel::tell(&tx, s);
            }),
            rx,
        )
    }

    pub fn report(&self, step: impl Into<String>) {
        if let Some(f) = &self.f {
            f(step.into());
        }
    }
}

impl fmt::Debug for ProgressSink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ProgressSink")
    }
}

#[cfg(test)]
mod tests;
