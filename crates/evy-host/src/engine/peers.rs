//! The peer list's one owner.
//!
//! A peer is either **saved** (the owner added it; `computers` in `local.json`) or **pinned** (named
//! at launch by `--peer` / `--peer-addr`, in [`HostConfig::peers`]). The book is the only writer of
//! the saved list and the only caller of [`SyncService::add_peer`] and
//! [`SyncService::remove_peer`], so what is saved and what sync allows cannot drift apart.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Result, anyhow, ensure};

use super::data_folder::Folder;
use crate::api::{StartFailure, StartPart};
use crate::config::HostConfig;
use crate::sync::{SyncService, parse_id};
use evy_contracts::record::short_id;

pub(super) struct PeerBook {
    folder: Arc<Folder>,
    host_id: String,
    pinned: Vec<String>,
    addrs: BTreeMap<String, Vec<SocketAddr>>,
}

/// Why the list did not change.
pub(super) enum Unchanged {
    Refused(anyhow::Error),
    /// The list could not be saved.
    Failed(StartFailure),
}

impl From<anyhow::Error> for Unchanged {
    fn from(refusal: anyhow::Error) -> Unchanged {
        Unchanged::Refused(refusal)
    }
}

impl PeerBook {
    /// Every saved and pinned peer has to be one that sync can allow.
    pub(super) fn open(
        folder: Arc<Folder>,
        host_id: String,
        config: &HostConfig,
    ) -> Result<Self, StartFailure> {
        let book = PeerBook {
            folder,
            host_id,
            pinned: config.peers.clone(),
            addrs: config.peer_addrs.clone(),
        };
        for id in book.pinned.iter().chain(book.addrs.keys()) {
            (book.check(id)).map_err(|e| StartFailure::new(StartPart::Settings, &e))?;
        }
        for id in book.folder.local.computers() {
            book.check(&id).map_err(|e| book.unusable(&e))?;
        }
        Ok(book)
    }

    fn check(&self, id: &str) -> Result<()> {
        let peer = parse_id(id)?;
        ensure!(
            peer.to_string() != self.host_id,
            "{id} is this host's own ID"
        );
        Ok(())
    }

    /// The failure of the file the list is in.
    fn unusable(&self, error: &anyhow::Error) -> StartFailure {
        StartFailure::at(StartPart::DataFolder, self.folder.local.path(), error)
    }

    /// Allow every saved and pinned peer on a sync service that just started.
    pub(super) fn allow_all(&self, sync: &SyncService) -> Result<()> {
        for (id, addrs) in &self.addrs {
            sync.add_static_addrs(id, addrs)?;
        }
        let saved = self.folder.local.computers();
        saved
            .iter()
            .chain(&self.pinned)
            .try_for_each(|id| sync.add_peer(id))
    }

    /// Check, save, then allow: a peer that could not be saved is not added at all.
    pub(super) fn add(&self, id: &str, sync: Option<&SyncService>) -> Result<(), Unchanged> {
        self.check(id)?;
        self.save(id, true)?;
        Ok(sync.map_or(Ok(()), |sync| sync.add_peer(id))?)
    }

    /// Forget, then disconnect: a peer still saved stays connected. A pinned peer is refused,
    /// because it would be back on the next start.
    pub(super) fn remove(&self, id: &str, sync: Option<&SyncService>) -> Result<(), Unchanged> {
        if self.pinned.iter().any(|pinned| pinned == id) {
            return Err(Unchanged::Refused(anyhow!(
                "{} was set when EVY started (--peer); start EVY without it to remove it",
                short_id(id)
            )));
        }
        self.save(id, false)?;
        if let Some(sync) = sync {
            sync.remove_peer(id);
        }
        Ok(())
    }

    fn save(&self, id: &str, listed: bool) -> Result<(), Unchanged> {
        (self.folder.local.list_computer(id, listed))
            .map_err(|e| Unchanged::Failed(self.unusable(&e.context("saving my computers"))))
    }
}
