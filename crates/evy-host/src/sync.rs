//! Host-to-host sync over Iroh (owner: Task 4).
//!
//! Port of `$S/acp-iroh-spike/iroh_sync/src/main.rs` onto [`Store`]:
//! - ALPN [`ALPN`]. Endpoint: `presets::N0` plus `MdnsAddressLookup` with service name
//!   [`MDNS_SERVICE`]; `relay: false` uses `presets::Minimal` with `RelayMode::Disabled`.
//!   [`SyncConfig::static_addrs`] go into a `MemoryLookup`. Never await `endpoint.online()`
//!   (it never returns with relays disabled).
//! - Allowlist = [`SyncConfig::peers`] (the engine passes `settings.peers` ∪ `--peer`), changed at
//!   runtime by [`SyncService::add_peer`] / [`SyncService::remove_peer`]. Inbound connections from
//!   other IDs are closed. For each allowlisted peer the host with the **lower ID dials**; 2 s per
//!   attempt; backoff 250 ms → 5 s.
//! - Session (same code both sides): subscribe to `Store::subscribe()` first → exchange
//!   `Hello { host, name, cursors }` → then run a **reader task and a writer task concurrently**.
//!   The writer pages the backlog from the store (records above the peer's cursor, per origin, 200
//!   at a time) and then forwards live commits, skipping anything at or below what the peer is
//!   known to hold. Do not port the spike's write-whole-backlog-before-reading (it can deadlock).
//! - Frames are `u32` big-endian length + JSON, max [`MAX_FRAME`].
//! - The reader calls `Store::insert_remote`. `Inserted` needs nothing more (the commit feed tells
//!   the engine and the other sessions). On `Gap`, or when the commit feed reports lag, the session
//!   ends and the dialer reconnects from durable cursors.
//! - Records from any origin are forwarded (more than two hosts would converge).
//!
//! The type is `SyncService`, not `Sync`, so it never shadows the `Sync` marker trait.

#![allow(unused_variables, dead_code)] // stub: remove when implemented

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::Result;
use iroh::SecretKey;
use tokio::sync::watch;

use crate::api::{LogSink, PeerStatus};
use crate::config::HostConfig;
use crate::store::Store;

use iroh_mdns_address_lookup as _; // stub: remove when implemented

pub const ALPN: &[u8] = b"evy-sync/0";
pub const MDNS_SERVICE: &str = "evy-host";
/// Largest frame accepted (a record body is at most 4 MiB, see `record::MAX_BODY_BYTES`).
pub const MAX_FRAME: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncConfig {
    /// `false`: no endpoint at all; [`SyncService::start`] returns a service with no peers
    /// (engine tests that do not sync).
    pub enabled: bool,
    /// This host's display name, sent in `Hello` (shown by the peer as `PeerStatus::name`).
    pub name: String,
    /// Initial allowlist of peer host IDs.
    pub peers: Vec<String>,
    /// Peer host ID → known socket addresses (`MemoryLookup`), for tests and same-machine runs.
    pub static_addrs: BTreeMap<String, Vec<SocketAddr>>,
    /// `true`: `presets::N0` (relays + n0 DNS). `false`: `presets::Minimal`, relays disabled.
    pub relay: bool,
    /// Add `MdnsAddressLookup` (service [`MDNS_SERVICE`]).
    pub mdns: bool,
    /// Local socket to bind; `None` binds an ephemeral port on all interfaces.
    pub bind_addr: Option<SocketAddr>,
}

impl SyncConfig {
    /// Production settings from the CLI config: relays unless `--no-relay`, mDNS on.
    pub fn from_host_config(config: &HostConfig) -> Self {
        SyncConfig {
            enabled: true,
            name: config.name.clone(),
            peers: config.peers.clone(),
            static_addrs: config.peer_addrs.clone(),
            relay: !config.no_relay,
            mdns: true,
            bind_addr: None,
        }
    }

    /// Sync off.
    pub fn disabled() -> Self {
        SyncConfig {
            enabled: false,
            name: String::new(),
            peers: Vec::new(),
            static_addrs: BTreeMap::new(),
            relay: false,
            mdns: false,
            bind_addr: None,
        }
    }

    /// In-process tests: no relays, no mDNS, loopback with an ephemeral port. Fill in `peers`,
    /// `static_addrs` (and a fixed `bind_addr` when the peer must know the port in advance).
    pub fn local_test(name: impl Into<String>) -> Self {
        SyncConfig {
            enabled: true,
            name: name.into(),
            peers: Vec::new(),
            static_addrs: BTreeMap::new(),
            relay: false,
            mdns: false,
            bind_addr: Some(SocketAddr::from(([127, 0, 0, 1], 0))),
        }
    }
}

/// A running sync endpoint with one task per allowlisted peer.
pub struct SyncService {
    // stub: endpoint, router, peer tasks, status sender.
    _private: (),
}

impl SyncService {
    /// Bind the endpoint (identity = `secret_key`), start accepting, and start a peer task for
    /// every ID in `config.peers`. With `config.enabled == false`, bind nothing.
    pub async fn start(
        secret_key: SecretKey,
        store: Arc<Store>,
        config: SyncConfig,
        log: LogSink,
    ) -> Result<SyncService> {
        todo!("Task 4")
    }

    /// This host's ID (hex public key).
    pub fn host_id(&self) -> String {
        todo!("Task 4")
    }

    /// Bound local socket addresses (the engine writes them to `<data-dir>/sync.addr`). Empty when
    /// disabled.
    pub fn bound_addrs(&self) -> Vec<SocketAddr> {
        todo!("Task 4")
    }

    /// Allowlist `peer_id` and start its peer task immediately (no-op if already allowlisted).
    /// Errors if the id is not a valid host ID or is this host's own ID. Does not touch settings
    /// (the engine persists `settings.peers`).
    pub fn add_peer(&self, peer_id: &str) -> Result<()> {
        todo!("Task 4")
    }

    /// Add known socket addresses for a peer (`MemoryLookup`), e.g. after the peer restarted on a
    /// new port in a test, or from a `sync.addr` file. Does not allowlist it.
    pub fn add_static_addrs(&self, peer_id: &str, addrs: &[SocketAddr]) -> Result<()> {
        todo!("Task 4")
    }

    /// Remove `peer_id` from the allowlist, stop its task and close its connection.
    pub fn remove_peer(&self, peer_id: &str) {
        todo!("Task 4")
    }

    /// Per-peer status (one entry per allowlisted peer), updated on every change.
    pub fn peers(&self) -> watch::Receiver<Vec<PeerStatus>> {
        todo!("Task 4")
    }

    /// Close every connection and the endpoint.
    pub async fn shutdown(self) {
        todo!("Task 4")
    }
}
