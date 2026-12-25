//! What a tool is once it is on this computer, and who brings it there.

use std::fmt;
use std::path::PathBuf;

use anyhow::Result;
use async_trait::async_trait;
use evy_contracts::installs::Source;
use serde::{Deserialize, Serialize};

use super::progress::ProgressSink;

/// A tool that is on this computer.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
pub struct Resolved {
    /// Its name in `config/dependencies.json`.
    pub tool: String,
    pub program: PathBuf,
    /// `None` for a server that was found: it says its version once it runs.
    pub version: Option<String>,
    pub source: Source,
}

/// How a copy that is on this computer can be updated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateWay {
    /// With the official installer, in whose place it is.
    Official,
    Homebrew,
    /// Not by EVY, for this reason.
    NotByEvy(String),
}

/// What an update shows while it runs.
#[derive(Clone, Debug)]
pub struct UpdateProgress {
    pub updating: ProgressSink,
    /// Once the update failed: the steps back to the version before it.
    pub going_back: ProgressSink,
}

/// An update that failed, for which [`FailedUpdate::message`] is what to tell me.
#[derive(Debug)]
pub struct FailedUpdate {
    /// Why. It holds a refusal when I closed the password prompt.
    pub error: anyhow::Error,
    pub after: AfterFailure,
}

/// What is there after an update that failed.
#[derive(Debug)]
pub enum AfterFailure {
    /// What was there all along.
    Unchanged,
    /// The version before the update, put back.
    WentBack,
    /// Not the version before the update, for this reason. [`Provider::locate`] tries again to put it
    /// back, unless what it finds works.
    Lost(anyhow::Error),
}

/// Brings one tool to this computer. `needs` are the folders of the programs the tool needs: they
/// lead the `PATH` of its commands.
#[async_trait]
pub trait Provider: fmt::Debug + Send + Sync {
    /// Where the tool is now, if it is there. Changes nothing, except that it puts back the version
    /// before an update that never ended. The error says that this failed, or that the program I named
    /// is not the tool.
    async fn locate(&self, needs: &[PathBuf]) -> Result<Option<Resolved>>;

    /// The latest version its makers published. Asks them, and changes nothing.
    async fn newest(&self) -> Result<String>;

    /// Installs the tool, which [`Provider::locate`] did not find, and checks that it works. The error
    /// is what to tell me, and its chain what to log.
    async fn install(&self, needs: &[PathBuf], progress: &ProgressSink) -> Result<Resolved>;

    /// Whether and how the copy `current`, which [`Provider::locate`] found, can be updated. Changes
    /// nothing.
    fn update_way(&self, current: &Resolved) -> Result<UpdateWay>;

    /// Installs the latest version over the copy `current` and checks that it works, else puts
    /// `current` back. Nothing may run from it meanwhile, except a server the tool's own spec
    /// restarts. Whoever installed the copy stays its [`Source`].
    async fn update(
        &self,
        current: &Resolved,
        needs: &[PathBuf],
        progress: &UpdateProgress,
    ) -> Result<Resolved, FailedUpdate>;

    /// Removes `program`, which EVY installed, with all its installer put there. The error says that
    /// EVY did not install it.
    async fn remove(&self, program: &Resolved) -> Result<()>;

    /// Makes [`Provider::locate`] miss the tool's `program`, which EVY installed and cannot use, until
    /// [`Provider::install`] installed it again. The error says that I named that program, since EVY
    /// then installs none.
    async fn condemn(&self, program: &Resolved) -> Result<()>;
}
