//! The environment as EVY sees it: only the variables `config/env.json` allowlists, captured once
//! at the application boundary into an [`Environment`] and parsed by [`super::Settings::resolve`].
//! Nothing below reads the process environment, so tests inject maps instead of mutating it.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use super::defaults::{ENV, EnvTarget, EnvVariable};

/// Every variable of this process: the host's one read of them.
#[expect(
    clippy::disallowed_methods,
    reason = "the product reads its environment here, for the settings and for its children"
)]
pub(crate) fn process_vars() -> impl Iterator<Item = (OsString, OsString)> {
    std::env::vars_os()
}

/// A captured environment: allowlisted names only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    values: BTreeMap<String, OsString>,
}

impl Environment {
    pub fn empty() -> Self {
        Environment::default()
    }

    /// The allowlisted variables of this process. Live entry points only.
    pub fn from_process() -> Self {
        Environment::from_pairs(
            process_vars().filter_map(|(name, value)| Some((name.into_string().ok()?, value))),
        )
    }

    /// An injected environment; names outside the allowlist are ignored, as in the process.
    pub fn from_pairs<K, V>(pairs: impl IntoIterator<Item = (K, V)>) -> Self
    where
        K: AsRef<str>,
        V: Into<OsString>,
    {
        let mut env = Environment::empty();
        for (name, value) in pairs {
            env = env.with(name, value);
        }
        env
    }

    #[must_use]
    pub fn with(mut self, name: impl AsRef<str>, value: impl Into<OsString>) -> Self {
        let name = name.as_ref();
        if ENV.variables.iter().any(|v| v.name == name) {
            self.values.insert(name.to_owned(), value.into());
        }
        self
    }

    #[must_use]
    pub fn without(mut self, name: impl AsRef<str>) -> Self {
        self.values.remove(name.as_ref());
        self
    }

    fn raw(&self, target: EnvTarget) -> (&'static EnvVariable, Option<&OsStr>) {
        let variable = variable(target);
        (
            variable,
            self.values.get(&variable.name).map(OsString::as_os_str),
        )
    }

    pub(crate) fn text(&self, target: EnvTarget) -> Result<Option<(&'static str, String)>> {
        let (variable, value) = self.raw(target);
        let Some(value) = value else {
            return Ok(None);
        };
        let Some(text) = value.to_str() else {
            bail!("{} must be valid UTF-8", variable.name);
        };
        if text.trim().is_empty() {
            bail!(
                "{} is set but empty; unset it to use the default",
                variable.name
            );
        }
        Ok(Some((variable.name.as_str(), text.trim().to_owned())))
    }

    pub(crate) fn path(&self, target: EnvTarget) -> Result<Option<PathBuf>> {
        let (variable, value) = self.raw(target);
        match value {
            None => Ok(None),
            Some(v) if v.is_empty() => bail!(
                "{} is set but empty; unset it to use the default",
                variable.name
            ),
            Some(v) => Ok(Some(PathBuf::from(v))),
        }
    }

    pub(crate) fn system_path(&self, target: EnvTarget) -> Option<PathBuf> {
        self.raw(target)
            .1
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    /// A `PATH`-style list, in order; empty entries are skipped (they would mean the cwd).
    pub(crate) fn search_path(&self, target: EnvTarget) -> Vec<PathBuf> {
        self.raw(target).1.map_or_default(|v| {
            std::env::split_paths(v)
                .filter(|dir| !dir.as_os_str().is_empty())
                .collect()
        })
    }
}

/// The variables that name a program.
const PROGRAMS: [EnvTarget; 5] = [
    EnvTarget::OllamaBinary,
    EnvTarget::PiBinary,
    EnvTarget::PiAcpBinary,
    EnvTarget::HermesBinary,
    EnvTarget::ClaudeBinary,
];

/// Where EVY looks for the programs it uses, before their usual places.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ProgramSettings {
    /// By variable (`EVY_OLLAMA`): the program itself.
    named: BTreeMap<&'static str, PathBuf>,
    /// The folders of `PATH`.
    pub search_path: Vec<PathBuf>,
}

impl ProgramSettings {
    pub(super) fn resolve(env: &Environment) -> Result<ProgramSettings> {
        let mut named = BTreeMap::new();
        for target in PROGRAMS {
            if let Some(program) = env.path(target)? {
                named.insert(name(target), program);
            }
        }
        Ok(ProgramSettings {
            named,
            search_path: env.search_path(EnvTarget::SearchPath),
        })
    }

    pub(crate) fn named(&self, variable: &str) -> Option<&Path> {
        self.named.get(variable).map(PathBuf::as_path)
    }
}

/// Whether `variable` is one that names a program.
pub(crate) fn names_a_program(variable: &str) -> bool {
    PROGRAMS.into_iter().any(|target| name(target) == variable)
}

/// The allowlisted variable for a target. `config/env.json` maps each target exactly once
/// (checked by [`check_mapping`] and its test).
pub(crate) fn variable(target: EnvTarget) -> &'static EnvVariable {
    ENV.variables
        .iter()
        .find(|v| v.target == target)
        .unwrap_or_else(|| panic!("config/env.json maps no variable to {target:?}"))
}

pub(crate) fn name(target: EnvTarget) -> &'static str {
    &variable(target).name
}

pub(crate) fn check_mapping() -> Result<()> {
    let mut seen = BTreeMap::new();
    let mut names = std::collections::BTreeSet::new();
    for v in &ENV.variables {
        let shell_safe = v
            .name
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase() || c == '_')
            && v.name
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
        if !shell_safe {
            bail!("config/env.json: {:?} is not a valid variable name", v.name);
        }
        if v.summary.trim().is_empty() {
            bail!("config/env.json: {} has no summary", v.name);
        }
        if let Some(other) = seen.insert(v.target, &v.name) {
            bail!(
                "config/env.json: {other} and {} both map to {:?}",
                v.name,
                v.target
            );
        }
        if !names.insert(&v.name) {
            bail!("config/env.json declares a variable twice");
        }
    }
    Ok(())
}

pub(crate) fn tokens(env: &Environment, target: EnvTarget) -> Result<Option<u64>> {
    let Some((name, text)) = env.text(target)? else {
        return Ok(None);
    };
    match text.parse::<u64>() {
        Ok(n) if n > 0 => Ok(Some(n)),
        _ => bail!("{name} must be a positive whole number of tokens"),
    }
}

/// Parse a TCP port (zero is refused: these inputs name a fixed port).
pub(crate) fn port(env: &Environment, target: EnvTarget) -> Result<Option<u16>> {
    let Some((name, text)) = env.text(target)? else {
        return Ok(None);
    };
    match text.parse::<u16>() {
        Ok(port) if port > 0 => Ok(Some(port)),
        _ => bail!("{name} must be a port number from 1 to 65535"),
    }
}

pub(crate) fn model(env: &Environment, target: EnvTarget) -> Result<Option<String>> {
    let Some((name, text)) = env.text(target)? else {
        return Ok(None);
    };
    if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("{name} must be a model name, without spaces");
    }
    Ok(Some(text))
}
