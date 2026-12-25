//! The environment of the programs EVY starts: the host's own, cut down to the allow-list in
//! `config/runtimes/environment.json`, and what the caller adds.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::sync::LazyLock;

use anyhow::{Context as _, Result};
use evy_contracts::embedded;
use serde::Deserialize;

const ENVIRONMENT_JSON: &str = include_str!("../../../../config/runtimes/environment.json");

static PASSED: LazyLock<Passed> =
    LazyLock::new(|| embedded("config/runtimes/environment.json", ENVIRONMENT_JSON));

/// The host variables a child may inherit.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Passed {
    pass: Vec<String>,
    pass_prefixes: Vec<String>,
    /// The search path variable: a child's own folders go in front of the host's.
    path: String,
}

/// The host's whole environment. [`HostEnvironment::child`] passes on only what the allow-list
/// or its caller names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostEnvironment {
    vars: Vec<(OsString, OsString)>,
}

impl HostEnvironment {
    pub fn from_process() -> HostEnvironment {
        HostEnvironment {
            vars: crate::config::environment::process_vars().collect(),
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
        let rules = &*PASSED;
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
