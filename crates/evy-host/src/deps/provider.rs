//! What a tool is once it is on this computer, and who brings it there.

use std::fmt;
use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;

use super::progress::ProgressSink;

evy_contracts::wire_enum! {
    /// Who installed a tool.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Source {
        /// It was there before EVY looked.
        Found => "found",
        InstalledByEvy => "installed_by_evy",
    }
}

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

    /// Finds the tool, else installs it and checks that it works. The error is what to tell me, and
    /// its chain what to log.
    async fn ensure(&self, progress: &ProgressSink) -> Result<Resolved>;
}
