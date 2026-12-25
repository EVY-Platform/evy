//! What a tool is once it is on this computer, and who brings it there.

use std::fmt;
use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;
use evy_contracts::installs::Source;
use serde::Serialize;

use super::progress::ProgressSink;

/// A tool that is on this computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Resolved {
    /// Its name in `config/dependencies.json`.
    pub tool: String,
    pub program: PathBuf,
    /// `None` for a server that was found: it says its version once it runs.
    pub version: Option<String>,
    pub source: Source,
}

/// Brings one tool to this computer. `needs` are the folders of the programs the tool needs: they
/// lead the `PATH` of its commands.
#[async_trait]
pub trait Provider: fmt::Debug + Send + Sync {
    /// Where the tool is now, if it is there. Changes nothing. The error says that the program I
    /// named is not the tool.
    async fn locate(&self, needs: &[PathBuf]) -> Result<Option<Resolved>>;

    /// The latest version its makers published. Asks them, and changes nothing.
    async fn newest(&self) -> Result<String>;

    /// Installs the tool, which [`Provider::locate`] did not find, and checks that it works. The error
    /// is what to tell me, and its chain what to log.
    async fn install(&self, needs: &[PathBuf], progress: &ProgressSink) -> Result<Resolved>;

    /// Makes [`Provider::locate`] miss the tool's `program`, which EVY installed and cannot use, until
    /// [`Provider::install`] installed it again. The error says that I named that program, since EVY
    /// then installs none.
    async fn condemn(&self, program: &Resolved) -> Result<()>;
}
