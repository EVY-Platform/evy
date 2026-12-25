//! What EVY remembers of the files an installer put on this computer, to tell them from what the owner
//! put in their place since: only EVY's own are ever removed or installed over.

use std::collections::BTreeMap;
use std::fs::Metadata;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::deps::provider::Resolved;
use crate::disk::write_atomic;

/// What tells the file, link or folder at a path from another one there. A link is another one when
/// what it leads to is.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    itself: Stamp,
    target: Option<(PathBuf, Stamp)>,
}

/// A folder is known by its `inode` alone, since what is in it changes.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Stamp {
    inode: u64,
    size: u64,
    modified_s: i64,
    modified_ns: i64,
}

impl Stamp {
    fn of(meta: &Metadata) -> Stamp {
        let inode = meta.ino();
        if meta.is_dir() {
            return Stamp {
                inode,
                ..Stamp::default()
            };
        }
        Stamp {
            inode,
            size: meta.size(),
            modified_s: meta.mtime(),
            modified_ns: meta.mtime_nsec(),
        }
    }
}

impl Identity {
    /// `None` when nothing is at `path`. A link that leads nowhere is something.
    pub(super) fn of(path: &Path) -> Result<Option<Identity>> {
        let reading = || format!("reading {}", path.display());
        let itself = match path.symlink_metadata() {
            Ok(meta) => meta,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                return Ok(None);
            }
            Err(e) => return Err(e).with_context(reading),
        };
        let target = if itself.is_symlink() && path.exists() {
            let target = path.canonicalize().with_context(reading)?;
            let stamp = Stamp::of(&target.metadata().with_context(reading)?);
            Some((target, stamp))
        } else {
            None
        };
        Ok(Some(Identity {
            itself: Stamp::of(&itself),
            target,
        }))
    }
}

/// What the last install of a tool put on this computer.
#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Installed {
    version: Option<String>,
    /// It never ended, and began with every destination free or EVY's: what is there now is its own.
    unfinished: bool,
    placed: BTreeMap<PathBuf, Identity>,
}

impl Installed {
    pub(super) fn begun() -> Installed {
        Installed {
            unfinished: true,
            ..Installed::default()
        }
    }

    /// What an install left at `places`.
    pub(super) fn at(places: &[PathBuf], version: Option<String>) -> Result<Installed> {
        let mut placed = BTreeMap::new();
        for place in places {
            if let Some(there) = Identity::of(place)? {
                placed.insert(place.clone(), there);
            }
        }
        Ok(Installed {
            version,
            unfinished: false,
            placed,
        })
    }

    pub(super) fn unfinished(&self) -> bool {
        self.unfinished
    }

    /// Whether an installer of EVY's may write at `place`: nothing is there, or what EVY put there.
    pub(super) fn may_write(&self, place: &Path) -> Result<bool> {
        let there = Identity::of(place)?;
        Ok(there.is_none() || self.unfinished || self.placed.get(place) == there.as_ref())
    }

    /// What EVY put on this computer and is still there.
    pub(super) fn left(&self) -> Result<Vec<PathBuf>> {
        let mut left = Vec::new();
        for (place, placed) in &self.placed {
            if Identity::of(place)?.as_ref() == Some(placed) {
                left.push(place.clone());
            }
        }
        Ok(left)
    }

    /// Whether `program` is what EVY installed. One of another version is the owner's: they updated
    /// it. A server says its version only once it runs, and is known by its file.
    pub(super) fn is(&self, program: &Resolved) -> Result<bool> {
        let there = Identity::of(&program.program)?;
        let same_version = program.version.is_none() || program.version == self.version;
        Ok(there.is_some() && self.placed.get(&program.program) == there.as_ref() && same_version)
    }
}

/// A program that stays where it is and is installed again. Another one in its place is not
/// condemned: the owner may have updated it.
#[derive(Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(super) struct Condemned {
    program: PathBuf,
    version: Option<String>,
    identity: Option<Identity>,
}

impl Condemned {
    pub(super) fn of(program: &Resolved) -> Result<Condemned> {
        Ok(Condemned {
            program: program.program.clone(),
            version: program.version.clone(),
            identity: Identity::of(&program.program)?,
        })
    }
}

/// The record at `path`, and `None` when there is none.
pub(super) fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let reading = || format!("reading {}", path.display());
    match std::fs::read(path) {
        Ok(text) => (serde_json::from_slice(&text).map(Some)).with_context(reading),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(reading),
    }
}

pub(super) fn write(path: &Path, record: &impl Serialize) -> Result<()> {
    write_atomic(path, &serde_json::to_vec(record)?)
}
