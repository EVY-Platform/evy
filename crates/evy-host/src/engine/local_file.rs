//! `local.json`: what EVY keeps on this computer outside its stores, so that it can be read before
//! they open and outlives them. It is written whole, all or nothing, under the data folder's lock.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Context as _, Result};
use evy_contracts::messages::HoldReason;
use serde::{Deserialize, Serialize};

use crate::api::{Draft, StartFailure, StartPart, StoreName};
use crate::disk::write_atomic_private;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Content {
    stores: Stores,
    drafts: Vec<Draft>,
    holds: Vec<Hold>,
    /// The ids of my other computers that I added.
    computers: Vec<String>,
}

/// The stores that were set up. One that is not here may be created; one that is here never again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stores {
    #[serde(skip_serializing_if = "Option::is_none")]
    chat: Option<SetUp>,
    #[serde(skip_serializing_if = "Option::is_none")]
    permissions: Option<SetUp>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct SetUp {
    /// When this record was made. The store itself is older when the record was lost.
    created_at_ms: i64,
}

impl Stores {
    fn get_mut(&mut self, store: StoreName) -> &mut Option<SetUp> {
        match store {
            StoreName::Chat => &mut self.chat,
            StoreName::Permissions => &mut self.permissions,
        }
    }
}

/// A decision of mine that is still in force: EVY does nothing for this by itself until I say so.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Hold {
    /// A tool of `config/dependencies.json`, or a part.
    pub(super) tool: String,
    pub(super) why: HoldReason,
    /// Only its update waits. The version that is there works.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(super) update: bool,
}

#[derive(Debug)]
pub(super) struct LocalFile {
    path: PathBuf,
    /// As the file has it.
    content: Mutex<Content>,
}

impl LocalFile {
    /// Reads the file at `path`. A missing one is new, and is written with the first change.
    pub(super) fn open(path: &Path) -> Result<LocalFile> {
        let content = match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes)
                .with_context(|| format!("reading {}", path.display()))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Content::default(),
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        Ok(LocalFile {
            path: path.to_owned(),
            content: Mutex::new(content),
        })
    }

    /// What stops EVY when this file cannot be used: it is the data folder that failed.
    pub(super) fn failed(&self, error: &anyhow::Error) -> StartFailure {
        StartFailure::at(StartPart::DataFolder, &self.path, error)
    }

    fn lock(&self) -> MutexGuard<'_, Content> {
        self.content.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Makes `change` and writes the file. What could not be written has not changed.
    fn change(&self, change: impl FnOnce(&mut Content)) -> Result<()> {
        let mut content = self.lock();
        let mut next = content.clone();
        change(&mut next);
        if next == *content {
            return Ok(());
        }
        write_atomic_private(&self.path, &serde_json::to_vec_pretty(&next)?)?;
        *content = next;
        Ok(())
    }

    pub(super) fn is_set_up(&self, store: StoreName) -> bool {
        self.lock().stores.get_mut(store).is_some()
    }

    pub(super) fn record_set_up(&self, store: StoreName, now_ms: i64) -> Result<()> {
        let made = SetUp {
            created_at_ms: now_ms,
        };
        self.change(|content| *content.stores.get_mut(store) = Some(made))
    }

    pub(super) fn forget_set_up(&self, store: StoreName) -> Result<()> {
        self.change(|content| *content.stores.get_mut(store) = None)
    }

    pub(super) fn drafts(&self) -> Vec<Draft> {
        self.lock().drafts.clone()
    }

    /// Each of `drafts` replaces the one in its place. One without a text only removes it.
    pub(super) fn save_drafts(&self, drafts: &[Draft]) -> Result<()> {
        self.change(|content| {
            for draft in drafts {
                let place = (content.drafts.iter()).position(|saved| saved.same_place(draft));
                match (place, draft.text.is_empty()) {
                    (Some(at), true) => drop(content.drafts.remove(at)),
                    (Some(at), false) => content.drafts[at] = draft.clone(),
                    (None, true) => {}
                    (None, false) => content.drafts.push(draft.clone()),
                }
            }
        })
    }

    pub(super) fn computers(&self) -> Vec<String> {
        self.lock().computers.clone()
    }

    /// Lists the computer `id` once, or not at all.
    pub(super) fn list_computer(&self, id: &str, listed: bool) -> Result<()> {
        self.change(|content| {
            content.computers.retain(|saved| saved != id);
            if listed {
                content.computers.push(id.to_owned());
            }
        })
    }

    pub(super) fn holds(&self) -> Vec<Hold> {
        self.lock().holds.clone()
    }

    /// `hold` replaces the one of the same tool.
    pub(super) fn add_hold(&self, hold: Hold) -> Result<()> {
        self.change(|content| {
            (content.holds).retain(|h| (&h.tool, h.update) != (&hold.tool, hold.update));
            content.holds.push(hold);
        })
    }

    pub(super) fn remove_hold(&self, tool: &str, update: bool) -> Result<()> {
        self.change(|content| {
            (content.holds).retain(|h| (h.tool.as_str(), h.update) != (tool, update));
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/local-file.json"
        ))
        .unwrap()
    }

    fn draft(text: &str) -> Draft {
        Draft {
            conversation: None,
            id: None,
            text: text.to_owned(),
        }
    }

    #[test]
    fn it_reads_and_writes_the_documented_shape() {
        let written = fixture()["file"].clone();
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("local.json");
        std::fs::write(&path, written.to_string()).unwrap();
        let file = LocalFile::open(&path).unwrap();
        assert_eq!(file.holds()[0].tool, written["holds"][0]["tool"]);
        file.save_drafts(&[draft("other"), draft("")]).unwrap();

        let mut left = written;
        left["drafts"].as_array_mut().unwrap().remove(0);
        let read: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        assert_eq!(read, left);
    }

    #[test]
    fn computers_are_saved_once_and_forgotten() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("local.json");
        let file = LocalFile::open(&path).unwrap();
        assert!(file.computers().is_empty());
        for id in ["y", "x", "y"] {
            file.list_computer(id, true).unwrap();
        }
        assert_eq!(file.computers(), ["x", "y"]);
        file.list_computer("x", false).unwrap();
        file.list_computer("never saved", false).unwrap();
        assert_eq!(LocalFile::open(&path).unwrap().computers(), ["y"]);
    }

    #[test]
    fn a_hold_stays_until_it_is_removed_and_the_one_of_an_update_is_apart() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("local.json");
        let file = LocalFile::open(&path).unwrap();
        let hold = |why, update| Hold {
            tool: "pi".to_owned(),
            why,
            update,
        };
        let command = "sudo it".to_owned();
        let refused = hold(HoldReason::NoAdministrator { command }, false);
        let update = hold(HoldReason::ClosedPrompt, true);
        for added in [
            hold(HoldReason::Stopped, false),
            update.clone(),
            refused.clone(),
        ] {
            file.add_hold(added).unwrap();
        }
        let read = || LocalFile::open(&path).unwrap().holds();
        assert_eq!(read(), [update, refused.clone()]);
        file.remove_hold("pi", true).unwrap();
        assert_eq!(read(), [refused]);
        file.remove_hold("pi", false).unwrap();
        assert!(read().is_empty());
    }

    #[test]
    fn another_shape_is_refused_and_left_as_it_is() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("local.json");
        for wrong in fixture()["wrong"].as_array().unwrap() {
            let text = wrong.as_str().unwrap();
            std::fs::write(&path, text).unwrap();
            let error = LocalFile::open(&path).unwrap_err();
            assert!(format!("{error:#}").contains("local.json"), "{error:#}");
            assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        }
    }

    #[test]
    fn a_change_that_cannot_be_written_is_not_made() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("local.json");
        let file = LocalFile::open(&path).unwrap();
        file.save_drafts(&[draft("kept")]).unwrap();
        crate::disk::block_atomic_write(&path);
        assert!(file.save_drafts(&[draft("lost")]).is_err());
        assert_eq!(file.drafts(), [draft("kept")]);
    }
}
