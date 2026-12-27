//! The version of a tool an update replaces, kept until the new one works.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::{Deserialize, Serialize};

use crate::config::create_private_dir;
use crate::deps::provider::{Pending, Resolved};
use crate::disk::{copy_path, remove_path, sync_paths};

/// What any of my hosts needs to go back. It is saved once everything is kept, and removed once the
/// new version is accepted or the way back ended well.
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Kept {
    /// Made new by each update, so that what was found out of one never settles another.
    pub(super) id: String,
    /// With the version that was there, as far as it is known, and who installed it.
    pub(super) program: Resolved,
    pub(super) by: KeptBy,
    /// The data folder of the host that made the update. Only that one knows whether the copy is its
    /// own.
    pub(super) host: PathBuf,
    pub(super) state: KeptState,
}

impl Kept {
    /// The update that nothing settled yet.
    pub(super) fn pending(&self) -> Option<Pending> {
        match &self.state {
            KeptState::Pending { version } | KeptState::GoingBack { version } => Some(Pending {
                id: self.id.clone(),
                version: version.clone(),
            }),
            KeptState::Changing | KeptState::Failed { .. } => None,
        }
    }
}

/// How far an update came.
#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum KeptState {
    /// Its steps run. Once no host holds the lock, it is one that never ended.
    Changing,
    /// `version` is there and passed the check of its spec. It is not judged yet.
    Pending { version: String },
    /// It does not work, and the way back from it began. What is there may be of both versions.
    GoingBack { version: String },
    /// The way back was tried and failed. The owner may repair the tool then. `version` is the one it
    /// was to go back from, when that one was there.
    Failed { version: Option<String> },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum KeptBy {
    /// The official installer writes at these paths. What was there is in the folder of [`keep`].
    Files(Vec<PathBuf>),
    /// Homebrew had these versions, and deletes none.
    Homebrew { brew: Brew, versions: Vec<PathBuf> },
}

/// A formula of the Homebrew that installed a copy.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Brew {
    pub(super) program: PathBuf,
    pub(super) formula: String,
    /// Holds a folder for each version.
    pub(super) folder: PathBuf,
}

impl Brew {
    pub(super) fn versions(&self) -> Result<Vec<PathBuf>> {
        let reading = || format!("reading {}", self.folder.display());
        (std::fs::read_dir(&self.folder).with_context(reading)?)
            .map(|entry| Ok(entry.with_context(reading)?.path()))
            .collect()
    }

    /// The version of the formula that `file` is of. Homebrew's own revision of it does not count.
    pub(super) fn version_of(&self, file: &Path) -> Result<String> {
        let version = (file.strip_prefix(&self.folder).ok())
            .and_then(|below| below.iter().next()?.to_str())
            .with_context(|| format!("{} is of no version of Homebrew's", file.display()))?;
        let upstream = version
            .split_once('_')
            .map_or(version, |(upstream, _)| upstream);
        Ok(upstream.to_owned())
    }
}

/// Where `place` is kept in `folder`: under its whole path.
fn aside(folder: &Path, place: &Path) -> PathBuf {
    folder.join(place.strip_prefix("/").unwrap_or(place))
}

/// Copies what is at `places` into the new `folder`. The originals stay, since some installers only
/// bring what is there up to date.
pub(super) fn keep(places: &[PathBuf], folder: &Path) -> Result<()> {
    remove_path(folder)?;
    create_private_dir(folder)?;
    for place in places {
        if place.symlink_metadata().is_ok() {
            copy_into_place(place, &aside(folder, place))?;
        }
    }
    // The record that says that all of it is there may not outlive it in a power loss.
    sync_paths(&[folder.to_owned()])
}

/// Puts back at `places` what [`keep`] found there, nothing included. It may be done again.
pub(super) fn put_back(places: &[PathBuf], folder: &Path) -> Result<()> {
    let mut changed = Vec::new();
    for place in places {
        remove_path(place)?;
        // With the folders that are made for it.
        let missing = |path: &&Path| path.symlink_metadata().is_err();
        let first = place.ancestors().take_while(missing).last();
        changed.push(first.unwrap_or(place).to_owned());
        let kept = aside(folder, place);
        if kept.symlink_metadata().is_ok() {
            copy_into_place(&kept, place)?;
        }
    }
    sync_paths(&changed)
}

fn copy_into_place(from: &Path, to: &Path) -> Result<()> {
    let folder = to.parent().context("it is in no folder")?;
    std::fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
    copy_path(from, to)
}
