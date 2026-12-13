//! The environment as EVY sees it: only the variables `config/env.json` allowlists, captured once
//! at the application boundary into an [`Environment`] and parsed by [`super::Settings::resolve`].
//! Nothing below reads the process environment, so tests inject maps instead of mutating it.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fmt::Write as _;
use std::path::PathBuf;

use anyhow::{Result, bail};

use super::defaults::{ENV, EnvTarget, EnvVariable};

/// A captured environment: allowlisted names only.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Environment {
    values: BTreeMap<String, OsString>,
}

impl Environment {
    /// No variables: packaged defaults only.
    pub fn empty() -> Self {
        Environment::default()
    }

    /// The allowlisted variables of this process. Live entry points only.
    pub fn from_process() -> Self {
        Environment {
            values: ENV
                .variables
                .iter()
                .filter_map(|v| std::env::var_os(&v.name).map(|value| (v.name.clone(), value)))
                .collect(),
        }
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

    /// This environment plus one more variable (ignored unless allowlisted).
    pub fn with(mut self, name: impl AsRef<str>, value: impl Into<OsString>) -> Self {
        let name = name.as_ref();
        if ENV.variables.iter().any(|v| v.name == name) {
            self.values.insert(name.to_owned(), value.into());
        }
        self
    }

    /// This environment without one variable.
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

    /// A Unicode override: `None` when unset; an error when empty or not Unicode.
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

    /// An EVY path override: any bytes except empty.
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

    /// A system path: unset and empty both mean unavailable.
    pub(crate) fn system_path(&self, target: EnvTarget) -> Option<PathBuf> {
        self.raw(target)
            .1
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    }

    /// A `PATH`-style list, in order; empty entries are skipped (they would mean the cwd).
    pub(crate) fn search_path(&self, target: EnvTarget) -> Vec<PathBuf> {
        self.raw(target)
            .1
            .map(|v| {
                std::env::split_paths(v)
                    .filter(|dir| !dir.as_os_str().is_empty())
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// The allowlisted variable for a target. `config/env.json` maps each target exactly once
/// (checked by [`check_mapping`] and its test).
pub(crate) fn variable(target: EnvTarget) -> &'static EnvVariable {
    ENV.variables
        .iter()
        .find(|v| v.target == target)
        .unwrap_or_else(|| panic!("config/env.json maps no variable to {target:?}"))
}

/// The variable name for a target, for messages.
pub(crate) fn name(target: EnvTarget) -> &'static str {
    &variable(target).name
}

/// Check unique targets, unique shell-safe names and nonempty summaries.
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

/// Parse a flag: `1`/`true`/`yes`/`on` or `0`/`false`/`no`/`off`, case-insensitive.
pub(crate) fn flag(env: &Environment, target: EnvTarget) -> Result<Option<bool>> {
    let Some((name, text)) = env.text(target)? else {
        return Ok(None);
    };
    match text.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(Some(true)),
        "0" | "false" | "no" | "off" => Ok(Some(false)),
        _ => bail!("{name} must be 1 or 0 (or true or false)"),
    }
}

/// Parse a positive token count.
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

/// Parse a model name as Ollama spells it (`name[:tag]`, optionally with a namespace).
pub(crate) fn model(env: &Environment, target: EnvTarget) -> Result<Option<String>> {
    let Some((name, text)) = env.text(target)? else {
        return Ok(None);
    };
    if text.chars().any(|c| c.is_whitespace() || c.is_control()) {
        bail!("{name} must be an Ollama model name such as name:tag, without spaces");
    }
    Ok(Some(text))
}

/// `.env.example`: one commented line per variable with its packaged default, generated from
/// `config/env.json` and the resolved defaults (a test keeps the checked-in copy in step).
///
/// A default that is the same on every OS stays one line. A default that differs is one line per
/// OS, labelled from `os_labels`, so the file can show both without naming an OS in code.
pub fn env_example() -> String {
    let resolved = super::Os::ALL.map(|os| (os, super::Settings::defaults_for(os)));
    let mut out = String::new();
    out.push_str(
        "# EVY environment overrides. Generated from config/env.json: do not edit by hand.\n\
         # EVY never loads this file. Export a variable in the shell that starts EVY, then restart.\n\
         # Unset a variable to return to the packaged default shown here.\n",
    );
    for v in &ENV.variables {
        out.push('\n');
        let _ = writeln!(out, "# {}", v.summary);
        let values: Vec<_> = resolved
            .iter()
            .map(|(os, settings)| (*os, settings.example_default(v.target)))
            .collect();
        let first = &values[0].1;
        if values.iter().all(|(_, value)| value == first) {
            match first {
                Some(value) => {
                    let _ = writeln!(out, "# {}={value}", v.name);
                }
                None => {
                    let _ = writeln!(out, "# {}=", v.name);
                }
            }
        } else {
            for (os, value) in &values {
                let label = ENV.os_labels.get(*os);
                match value {
                    Some(value) => {
                        let _ = writeln!(out, "# {}={value}  ({label})", v.name);
                    }
                    None => {
                        let _ = writeln!(out, "# {}=  ({label})", v.name);
                    }
                }
            }
        }
    }
    out
}
