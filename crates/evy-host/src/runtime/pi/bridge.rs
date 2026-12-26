//! `pi-claude-bridge`, the Pi extension through which Pi chats with Claude on the login of the owner's
//! Claude Code. Pi stays the agent: the extension hands Claude the tools Pi has and gives Pi the calls,
//! which so go through EVY's hook.
//!
//! EVY installs it, only for a Pi that chats with Claude, in a folder of its own and exactly as the lock
//! file in `runtimes/pi/claude-bridge/` has it.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use evy_contracts::fill;

use crate::config::claude::CLAUDE;
use crate::deps::command;
use crate::deps::progress::ProgressSink;
use crate::digest::sha256_hex;
use crate::disk::{path_text, write_atomic};
use crate::runtime::programs::ToolPrograms;

const PACKAGE_JSON: &str = include_str!("../../../../../runtimes/pi/claude-bridge/package.json");
const LOCK_JSON: &str = include_str!("../../../../../runtimes/pi/claude-bridge/package-lock.json");

#[derive(Debug)]
pub(super) struct Bridge {
    folder: PathBuf,
}

impl Bridge {
    /// The one of the Pi whose folder is `runtime`.
    pub(super) fn in_folder(runtime: &Path) -> Bridge {
        Bridge {
            folder: runtime.join(&CLAUDE.pi.bridge.folder),
        }
    }

    /// What Pi loads.
    pub(super) fn extension(&self) -> PathBuf {
        self.folder.join(&CLAUDE.pi.bridge.extension)
    }

    fn record(&self) -> PathBuf {
        self.folder.join(&CLAUDE.pi.bridge.record)
    }

    /// Whether what this EVY's lock file names was installed to the end, and is there.
    pub(super) fn is_installed(&self) -> Result<bool> {
        let record = self.record();
        let installed = match std::fs::read_to_string(&record) {
            Ok(installed) => installed,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e).with_context(|| format!("reading {}", record.display())),
        };
        Ok(installed == sha256_hex(LOCK_JSON.as_bytes()) && self.extension().is_dir())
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
        progress.report(&CLAUDE.pi.bridge.step);
        (self.install(node_bin, programs).await).with_context(|| CLAUDE.pi.bridge.failure.clone())
    }

    async fn install(&self, node_bin: &Path, programs: &ToolPrograms) -> Result<()> {
        let bridge = &CLAUDE.pi.bridge;
        let cache = self.folder.join(&bridge.cache);
        std::fs::create_dir_all(&self.folder)
            .with_context(|| format!("creating {}", self.folder.display()))?;
        // First, so that an install that stops halfway does not count as done.
        let record = self.record();
        if record.exists() {
            std::fs::remove_file(&record)
                .with_context(|| format!("removing {}", record.display()))?;
        }
        write_atomic(&self.folder.join("package.json"), PACKAGE_JSON.as_bytes())?;
        write_atomic(&self.folder.join("package-lock.json"), LOCK_JSON.as_bytes())?;
        let values = [
            ("node_bin", path_text(node_bin)?),
            ("folder", path_text(&self.folder)?),
            ("cache", path_text(&cache)?),
        ];
        let argv: Vec<String> = (bridge.install.iter())
            .map(|arg| fill(arg, &values))
            .collect();
        let set: Vec<(String, String)> = (bridge.env.iter())
            .map(|(name, value)| (name.clone(), fill(value, &values)))
            .collect();
        let env = (programs.owner()).child(&[], &[node_bin.to_owned()], &set)?;
        command::run(programs.install_settings(), &argv, &self.folder, &env).await?;
        // As large as what it installed, and of no use after it.
        if cache.exists() {
            std::fs::remove_dir_all(&cache)
                .with_context(|| format!("removing {}", cache.display()))?;
        }
        write_atomic(&record, sha256_hex(LOCK_JSON.as_bytes()).as_bytes())
    }
}
