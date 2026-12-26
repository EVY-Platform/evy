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

impl Resolved {
    /// Takes the version `known` has of the program at the same place when this look says none, as
    /// of a server that was found. Who installed it stays what this look says.
    pub(crate) fn retain_known_version(&mut self, known: &Self) {
        if self.program == known.program && self.version.is_none() {
            self.version.clone_from(&known.version);
        }
    }
}

/// When the servers that run from a tool end for its update.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Servers {
    /// What updates it needs them gone, and starts the new version.
    EndBefore,
    /// It leaves the ones of the version before it running.
    EndAfter,
}

/// How a copy that is on this computer can be updated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateWay {
    /// With the official installer, in whose place it is. `None`: no server runs from the tool.
    Official(Option<Servers>),
    Homebrew(Servers),
    /// Not by EVY, for this reason.
    NotByEvy(String),
}

impl UpdateWay {
    pub fn servers(&self) -> Option<Servers> {
        match self {
            UpdateWay::Official(servers) => *servers,
            UpdateWay::Homebrew(servers) => Some(*servers),
            UpdateWay::NotByEvy(_) => None,
        }
    }
}

/// What an update shows while it runs.
#[derive(Clone, Debug)]
pub struct UpdateProgress {
    pub updating: ProgressSink,
    /// Once the update failed: the steps back to the version before it.
    pub going_back: ProgressSink,
}

#[cfg(test)]
impl UpdateProgress {
    pub fn discard() -> UpdateProgress {
        UpdateProgress {
            updating: ProgressSink::discard(),
            going_back: ProgressSink::discard(),
        }
    }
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

/// An update that ended and is not judged yet: the version before it is kept until then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    /// Of this update alone.
    pub id: String,
    /// The version it brought.
    pub version: String,
}

/// The versions of an update that was put back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WentBack {
    pub new: String,
    pub old: String,
}

/// Brings one tool to this computer. `needs` are the folders of the programs the tool needs: they
/// lead the `PATH` of its commands.
#[async_trait]
pub trait Provider: fmt::Debug + Send + Sync {
    /// Where the tool is now, if it is there. Changes nothing, except that it puts back the version
    /// before an update that never ended: one that is pending stays. The error says that this failed,
    /// or that the program I named is not the tool.
    async fn locate(&self, needs: &[PathBuf]) -> Result<Option<Resolved>>;

    /// Where the tool is now, as [`Provider::locate`] says it, from reading alone. An update that
    /// never ended stays as it is.
    async fn observe(&self, needs: &[PathBuf]) -> Result<Option<Resolved>>;

    /// Installs the tool, which [`Provider::locate`] did not find, and checks that it works. The error
    /// is what to tell me, and its chain what to log.
    async fn install(&self, needs: &[PathBuf], progress: &ProgressSink) -> Result<Resolved>;

    /// Makes [`Provider::locate`] miss the tool's `program`, which EVY installed and cannot use, until
    /// [`Provider::install`] installed it again. The error says that I named that program, since EVY
    /// then installs none.
    async fn condemn(&self, program: &Resolved) -> Result<()>;
}

/// Also keeps a tool that is there up to date, and removes it.
#[async_trait]
pub trait Maintained: Provider {
    /// The latest version its makers published. Asks them, and changes nothing.
    async fn newest(&self) -> Result<String>;

    /// Whether and how the copy `current`, which [`Provider::locate`] found, can be updated. Changes
    /// nothing.
    fn update_way(&self, current: &Resolved) -> Result<UpdateWay>;

    /// Installs the latest version over the copy `current`, which [`Provider::locate`] just found, and
    /// checks that it works, else puts `current` back. The update is [`Self::pending`] then, and no
    /// other may begin before it is accepted or put back. The caller adds the version of a server, which
    /// the look does not say, when it knows it. Nothing may run from the copy meanwhile, except a
    /// server the tool's own spec restarts. Whoever installed the copy stays its [`Source`].
    async fn update(
        &self,
        current: &Resolved,
        needs: &[PathBuf],
        progress: &UpdateProgress,
    ) -> Result<Resolved, FailedUpdate>;

    /// The update of `current` that is not judged yet, whichever of my hosts made it. `None` for
    /// `current` stands for a copy that no look finds. Changes nothing.
    fn pending(&self, current: Option<&Resolved>) -> Result<Option<Pending>>;

    /// Drops the version before the pending update `id`. Does nothing when that one is settled.
    async fn accept(&self, id: &str) -> Result<()>;

    /// Puts back the version before the pending update `id`, and checks that it is there. `None`: that
    /// one is settled, and nothing was done.
    async fn put_back(
        &self,
        id: &str,
        needs: &[PathBuf],
        progress: &ProgressSink,
    ) -> Result<Option<WentBack>>;

    /// Removes `program`, which EVY installed, with all its installer put there. The error says that
    /// EVY did not install it.
    async fn remove(&self, program: &Resolved) -> Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_without_a_version_takes_the_one_known_of_its_place_and_nothing_else() {
        let at = |program: &str, version: Option<&str>, source| Resolved {
            tool: "ollama".to_owned(),
            program: PathBuf::from(program),
            version: version.map(str::to_owned),
            source,
        };
        let known = at("/a/ollama", Some("1.0.0"), Source::InstalledByEvy);
        let mut same_place = at("/a/ollama", None, Source::Found);
        same_place.retain_known_version(&known);
        assert_eq!(same_place, at("/a/ollama", Some("1.0.0"), Source::Found));
        // A version that was measured stays, and so does none at another place.
        for now in [
            at("/a/ollama", Some("2.0.0"), Source::Found),
            at("/b/ollama", None, Source::Found),
        ] {
            let mut kept = now.clone();
            kept.retain_known_version(&known);
            assert_eq!(kept, now);
        }
    }
}
