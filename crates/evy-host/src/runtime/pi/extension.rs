//! The Pi extensions EVY installs from npm (`config/runtimes/pi/extensions.json`), each in a folder of
//! its own in `runtimes/pi/` and exactly as its lock file has it.
//!
//! - `pi-mcp-adapter`, Pi's client for MCP servers. Every Pi needs it, in place of the one Pi has.
//! - `pi-claude-bridge`, only for a Pi that chats with Claude, on the login of the owner's Claude Code.
//!   Pi stays the agent: the bridge hands Claude the tools Pi has and gives Pi the calls, which so go
//!   through EVY's hook.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context as _, Result};
use evy_contracts::{embedded, fill};
use serde::Deserialize;

use crate::deps::command;
use crate::deps::progress::ProgressSink;
use crate::digest::sha256_hex;
use crate::disk::{path_text, write_atomic};
use crate::runtime::programs::ToolPrograms;

const EXTENSIONS_JSON: &str = include_str!("../../../../../config/runtimes/pi/extensions.json");

static EXTENSIONS: LazyLock<Extensions> =
    LazyLock::new(|| embedded("config/runtimes/pi/extensions.json", EXTENSIONS_JSON));

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Extensions {
    install: Install,
    mcp_adapter: Rules,
    claude_bridge: Rules,
}

/// How each is installed.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Install {
    /// Installs exactly what the lock file in the folder names, with the npm in `{node_bin}`.
    command: Vec<String>,
    /// Keeps the owner's own npm setup out: `{folder}` and `{cache}`.
    env: BTreeMap<String, String>,
    /// In the folder, while it installs.
    cache: String,
    /// In the folder: the digest of the lock file that is installed.
    record: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Rules {
    /// In `runtimes/pi/`: where it is installed.
    folder: String,
    /// Below it: what Pi loads.
    loads: String,
    /// What the status line says meanwhile.
    step: String,
    /// What the owner is told when it fails.
    failure: String,
}

/// One of them, of the Pi whose folder is given.
#[derive(Debug)]
pub(super) struct Extension {
    rules: &'static Rules,
    package: &'static str,
    lock: &'static str,
    folder: PathBuf,
}

impl Extension {
    pub(super) fn mcp_adapter(runtime: &Path) -> Extension {
        let rules = &EXTENSIONS.mcp_adapter;
        Extension {
            rules,
            package: include_str!("../../../../../runtimes/pi/mcp-adapter/package.json"),
            lock: include_str!("../../../../../runtimes/pi/mcp-adapter/package-lock.json"),
            folder: runtime.join(&rules.folder),
        }
    }

    pub(super) fn claude_bridge(runtime: &Path) -> Extension {
        let rules = &EXTENSIONS.claude_bridge;
        Extension {
            rules,
            package: include_str!("../../../../../runtimes/pi/claude-bridge/package.json"),
            lock: include_str!("../../../../../runtimes/pi/claude-bridge/package-lock.json"),
            folder: runtime.join(&rules.folder),
        }
    }

    /// What Pi loads.
    pub(super) fn path(&self) -> PathBuf {
        self.folder.join(&self.rules.loads)
    }

    fn record(&self) -> PathBuf {
        self.folder.join(&EXTENSIONS.install.record)
    }

    /// Whether what this EVY's lock file names was installed to the end, and is there.
    pub(super) fn is_installed(&self) -> Result<bool> {
        let record = self.record();
        let installed = match std::fs::read_to_string(&record) {
            Ok(installed) => installed,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).with_context(|| format!("reading {}", record.display())),
        };
        Ok(installed == sha256_hex(self.lock.as_bytes()) && self.path().is_dir())
    }

    /// Installs it with the npm in `node_bin`, unless it is installed.
    pub(super) async fn ensure(
        &self,
        node_bin: &Path,
        programs: &ToolPrograms,
        progress: &ProgressSink,
    ) -> Result<()> {
        if self.is_installed()? {
            return Ok(());
        }
        progress.report(&self.rules.step);
        (self.install(node_bin, programs).await).with_context(|| self.rules.failure.clone())
    }

    async fn install(&self, node_bin: &Path, programs: &ToolPrograms) -> Result<()> {
        let install = &EXTENSIONS.install;
        let cache = self.folder.join(&install.cache);
        std::fs::create_dir_all(&self.folder)
            .with_context(|| format!("creating {}", self.folder.display()))?;
        // First, so that an install that stops halfway does not count as done.
        let record = self.record();
        if record.exists() {
            std::fs::remove_file(&record)
                .with_context(|| format!("removing {}", record.display()))?;
        }
        write_atomic(&self.folder.join("package.json"), self.package.as_bytes())?;
        write_atomic(&self.folder.join("package-lock.json"), self.lock.as_bytes())?;
        let values = [
            ("node_bin", path_text(node_bin)?),
            ("folder", path_text(&self.folder)?),
            ("cache", path_text(&cache)?),
        ];
        let argv: Vec<String> = (install.command.iter())
            .map(|arg| fill(arg, &values))
            .collect();
        let set: Vec<(String, String)> = (install.env.iter())
            .map(|(name, value)| (name.clone(), fill(value, &values)))
            .collect();
        let env = (programs.owner()).child(&[], &[node_bin.to_owned()], &set)?;
        command::run(programs.install_settings(), &argv, &self.folder, &env).await?;
        // As large as what it installed, and of no use after it.
        if cache.exists() {
            std::fs::remove_dir_all(&cache)
                .with_context(|| format!("removing {}", cache.display()))?;
        }
        write_atomic(&record, sha256_hex(self.lock.as_bytes()).as_bytes())
    }

    /// Has it count as installed.
    #[cfg(test)]
    pub(super) fn pretend_installed(&self) {
        std::fs::create_dir_all(self.path()).unwrap();
        write_atomic(&self.record(), sha256_hex(self.lock.as_bytes()).as_bytes()).unwrap();
    }

    /// Has another lock file than this EVY's count as the one that was installed.
    #[cfg(test)]
    pub(super) fn pretend_another_was_installed(&self) {
        write_atomic(&self.record(), b"another").unwrap();
    }
}
