//! The commands EVY gives the Hermes found besides those a launch keeps running: they install what a
//! data folder needs, and say where Hermes' own Python and source are.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::Deserialize;

use crate::config::InstallSettings;
use crate::deps::command;
use crate::deps::progress::ProgressSink;
use crate::disk::{path_text, write_atomic};

/// `dependencies` in `config/runtimes/hermes/launch.json`. Hermes runs only on a `HERMES_HOME` that
/// has a dependency environment of its own, and EVY turns off that it installs one by itself.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Dependencies {
    /// Fails in a `HERMES_HOME` without a dependency environment Hermes can run on.
    check: Vec<String>,
    /// Begins the line `check` prints when Hermes runs.
    check_prefix: String,
    install: Vec<String>,
    /// In `runtimes/hermes/`: the version of Hermes that EVY last ran `install` for.
    pub(super) record: String,
    /// What the status line says meanwhile.
    step: String,
    /// What I am told when it fails.
    failure: String,
}

/// `import` in `config/runtimes/hermes/launch.json`: what the import script runs on.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ImportSources {
    /// Prints a command as a JSON array, of which the first word is Hermes' own Python.
    python: Vec<String>,
    /// Prints the folder of Hermes' source on a line of its own, after `source_prefix`.
    source: Vec<String>,
    source_prefix: String,
}

/// The Hermes found, with everything its commands run with.
#[derive(Debug)]
pub(super) struct Cli<'a> {
    pub(super) program: &'a Path,
    pub(super) cwd: PathBuf,
    pub(super) env: Vec<(OsString, OsString)>,
    pub(super) settings: &'a InstallSettings,
}

impl Cli<'_> {
    fn argv(&self, args: &[String]) -> Result<Vec<String>> {
        let program = path_text(self.program)?.to_owned();
        Ok(std::iter::once(program)
            .chain(args.iter().cloned())
            .collect())
    }

    /// What follows `prefix` in the first line `argv` prints that begins with it.
    async fn line(&self, argv: &[String], prefix: &str) -> Result<String> {
        command::printed_line(self.settings, argv, &self.cwd, &self.env, |line| {
            line.strip_prefix(prefix)
        })
        .await
    }

    /// What `args` prints, once it ended well.
    async fn printed(&self, args: &[String]) -> Result<String> {
        let argv = self.argv(args)?;
        let limit = self.settings.check_timeout;
        let ended = command::output(self.settings, &argv, &self.cwd, &self.env, limit).await?;
        command::succeeded(self.settings, &argv, &ended)?;
        Ok(String::from_utf8_lossy(&ended.stdout).into_owned())
    }

    /// Installs the dependencies of this `HERMES_HOME` when Hermes cannot run on those it has, or
    /// when EVY installed them for another version than `version`: Hermes starts on the old ones
    /// after an update, and only then fails. `record` is where EVY keeps the version.
    pub(super) async fn ensure_dependencies(
        &self,
        dependencies: &Dependencies,
        version: &str,
        record: &Path,
        progress: &ProgressSink,
    ) -> Result<()> {
        let check = self.argv(&dependencies.check)?;
        let runs = async || self.line(&check, &dependencies.check_prefix).await;
        let usable = runs().await;
        if usable.is_ok() && recorded(record)?.is_none_or(|installed| installed == version) {
            return Ok(());
        }
        progress.report(&dependencies.step);
        let install = async {
            let argv = self.argv(&dependencies.install)?;
            command::run(self.settings, &argv, &self.cwd, &self.env).await?;
            runs().await.map(drop)
        };
        install
            .await
            .with_context(|| dependencies.failure.clone())?;
        write_atomic(record, version.as_bytes())
    }

    /// Hermes' own Python, and the source it has to find.
    pub(super) async fn import_sources(
        &self,
        sources: &ImportSources,
    ) -> Result<(PathBuf, PathBuf)> {
        let command = self.printed(&sources.python).await?;
        let command: Vec<String> = serde_json::from_str(command.trim())
            .with_context(|| format!("Hermes named no Python but {command:?}"))?;
        let python = command.into_iter().next();
        let source = self.argv(&sources.source)?;
        let source = (self.line(&source, &sources.source_prefix).await)
            .context("Hermes named no source folder")?;
        Ok((
            python.context("Hermes named no Python")?.into(),
            source.into(),
        ))
    }
}

fn recorded(record: &Path) -> Result<Option<String>> {
    match std::fs::read_to_string(record) {
        Ok(version) => Ok(Some(version)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", record.display())),
    }
}
