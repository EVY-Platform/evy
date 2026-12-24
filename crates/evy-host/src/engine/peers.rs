//! The peer list's one owner.
//!
//! A peer is either **saved** (the owner added it; the `peers` table) or **pinned** (named at
//! launch by `--peer` / `--peer-addr`, in [`HostConfig::peers`]). The book is the only writer of
//! the table and the only caller of [`SyncService::add_peer`] and [`SyncService::remove_peer`],
//! so what is saved and what sync allows cannot drift apart.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Result, anyhow, bail};

use crate::config::{Component, HostConfig};
use crate::log::LogSink;
use crate::store::Store;
use crate::sync::SyncService;
use evy_contracts::record::short_id;

pub(super) struct PeerBook {
    store: Arc<Store>,
    host_id: String,
    pinned: Vec<String>,
    addrs: BTreeMap<String, Vec<SocketAddr>>,
}

impl PeerBook {
    pub(super) fn new(store: Arc<Store>, host_id: String, config: &HostConfig) -> Self {
        PeerBook {
            store,
            host_id,
            pinned: config.peers.clone(),
            addrs: config.peer_addrs.clone(),
        }
    }

    /// Allow every saved and pinned peer on a sync service that just started. A bad pinned ID or
    /// address is logged and skipped, so it never stops the host from starting.
    pub(super) fn open(&self, sync: &SyncService, log: &LogSink) {
        for (id, addrs) in &self.addrs {
            if let Err(e) = sync.add_static_addrs(id, addrs) {
                log.warn(Component::Engine, format!("ignoring peer address: {e:#}"));
            }
        }
        let saved = self.store.peers().unwrap_or_else(|e| {
            log.warn(Component::Engine, format!("reading saved peers: {e:#}"));
            Vec::new()
        });
        for id in saved.iter().chain(&self.pinned) {
            if let Err(e) = sync.add_peer(id) {
                log.warn(Component::Engine, format!("ignoring peer: {e:#}"));
            }
        }
    }

    /// Check, save, then allow: a peer that could not be saved is not added at all. With sync
    /// not running the peer is saved and connects on the next start.
    pub(super) fn add(&self, id: &str, sync: Option<&SyncService>) -> Result<()> {
        match id.parse::<iroh::EndpointId>() {
            Ok(peer) if peer.to_string() == self.host_id => bail!("{id} is this host's own ID"),
            Ok(_) => {}
            Err(e) => bail!("{id:?} is not a host ID: {e}"),
        }
        self.store.add_peer(id)?;
        sync.map_or(Ok(()), |sync| sync.add_peer(id))
    }

    /// Forget, then disconnect: a peer still saved stays connected. A pinned peer is refused,
    /// because it would be back on the next start.
    pub(super) fn remove(&self, id: &str, sync: Option<&SyncService>) -> Result<()> {
        if self.pinned.iter().any(|pinned| pinned == id) {
            return Err(anyhow!(
                "{} was set when EVY started (--peer); start EVY without it to remove it",
                short_id(id)
            ));
        }
        self.store.remove_peer(id)?;
        if let Some(sync) = sync {
            sync.remove_peer(id);
        }
        Ok(())
    }
}
