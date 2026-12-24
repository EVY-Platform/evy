//! What a tool is once it is on this computer, and who brings it there.

use std::fmt;
use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;
use evy_contracts::installs::Source;

use super::progress::ProgressSink;

/// A tool that is on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved {
    /// Its name in `config/dependencies.json`.
    pub tool: String,
    pub program: PathBuf,
    /// `None` for a program that was found: a server says its version once it runs.
    pub version: Option<String>,
    pub source: Source,
}

/// Brings one tool to this computer.
#[async_trait]
pub trait Provider: fmt::Debug + Send + Sync {
    /// Read-only: where the tool is now, if it is there.
    fn locate(&self) -> Option<Resolved>;

    /// Installs the tool, which [`Provider::locate`] did not find, and checks that it works. The error
    /// is what to tell me, and its chain what to log.
    async fn install(&self, progress: &ProgressSink) -> Result<Resolved>;
}
