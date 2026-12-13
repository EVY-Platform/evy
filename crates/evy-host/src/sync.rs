//! Host-to-host sync over Iroh (owner: Task 4).
//!
//! - ALPN `alpn` in `config/contracts/sync.json`. Endpoint: `presets::N0` plus `MdnsAddressLookup` with service name
//!   the configured mDNS service; `relay: false` uses `presets::Minimal` with `RelayMode::Disabled`.
//!   [`SyncConfig::static_addrs`] go into a `MemoryLookup`. Never await `endpoint.online()`
//!   (it never returns with relays disabled).
//! - Allowlist = [`SyncConfig::peers`] (the engine passes `settings.peers` ∪ `--peer`), changed at
//!   runtime by [`SyncService::add_peer`] / [`SyncService::remove_peer`]. Inbound connections from
//!   other IDs are closed. For each allowlisted peer the host with the **lower ID dials** (one dial
//!   task per peer); each attempt bounded by the connect timeout; reconnect delays grow from the
//!   poll to the background refresh, reset once a session was established.
//!   The higher ID only accepts.
//! - Session (same code both sides): subscribe to `Store::subscribe()` first → exchange
//!   `Hello { host, name, cursors }` → then a **reader and a writer run concurrently** (two futures
//!   polled by the session task, so neither side ever waits for the other to stop writing).
//!   - The writer pages the backlog from the store (records above what the peer holds, per origin,
//!     a configured page at a time) and then forwards live commits from the feed. The store is the source of
//!     truth; the feed only says "something new". A live record that is not the next one the peer
//!     needs (or a lagged feed) makes the writer page from the store again, in-session.
//!   - Both tasks share the session's view of what the peer holds (`PeerCursors`): it starts at the
//!     peer's `Hello` cursors, the writer raises it as it sends, and the reader raises it **before**
//!     inserting a received record. So a record that came from the peer is never sent back to it
//!     (no echo), even though inserting it announces it on the commit feed.
//! - Frames are `u32` big-endian length + JSON, at most `max_frame_bytes` (`config/contracts/sync.json`).
//! - The reader calls `Store::insert_remote`. `Inserted` needs nothing more (the commit feed tells
//!   the engine and the other sessions). On `Gap` the session ends; the dialer reconnects and both
//!   sides restart from their durable cursors.
//! - Records from any origin are forwarded (more than two hosts would converge).
//!
//! The type is `SyncService`, not `Sync`, so it never shadows the `Sync` marker trait.

use std::collections::BTreeMap;
use std::fmt;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use iroh::address_lookup::MemoryLookup;
use iroh::endpoint::{
    Connection, ConnectionError, ReadExactError, RecvStream, SendStream, VarInt, presets,
};
use iroh::protocol::{AcceptError, ProtocolHandler, Router};
use iroh::{Endpoint, EndpointAddr, EndpointId, RelayMode, SecretKey, TransportAddr};
use iroh_mdns_address_lookup::MdnsAddressLookup;
use serde::{Deserialize, Serialize};
use tokio::sync::{broadcast, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::api::{LogSink, PeerPath, PeerPathKind, PeerState, PeerStatus};
use crate::config::{HostConfig, Settings, SyncSettings};
use crate::contracts::{CloseCode, SYNC};
use crate::record::{Record, now_ms};
use crate::store::{InsertOutcome, Store};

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
    /// Add `MdnsAddressLookup` (service [`SyncSettings::mdns_service`]).
    pub mdns: bool,
    /// Local socket to bind; `None` binds an ephemeral port on all interfaces.
    pub bind_addr: Option<SocketAddr>,
    /// Timings, paging and the mDNS service name.
    pub settings: SyncSettings,
}

impl SyncConfig {
    /// Production settings from the CLI config: relays unless `--no-relay`, mDNS on. Peers and
    /// static addresses start empty: engine startup merges `--peer`, `--peer-addr` and
    /// `settings.peers` into them (once).
    pub fn from_host_config(config: &HostConfig) -> Self {
        SyncConfig {
            enabled: true,
            name: config.name.clone(),
            peers: Vec::new(),
            static_addrs: BTreeMap::new(),
            relay: !config.no_relay,
            mdns: true,
            bind_addr: config.sync_bind,
            settings: config.settings.sync().clone(),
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
            settings: Settings::defaults().sync().clone(),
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
            settings: Settings::defaults().sync().clone(),
        }
    }
}

/// A running sync endpoint with one task per allowlisted peer.
///
/// Dropping it without [`SyncService::shutdown`] still stops every peer task and the accept loop,
/// but does not wait for connections to close.
pub struct SyncService {
    shared: Arc<Shared>,
    router: Option<Router>,
}

impl fmt::Debug for SyncService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SyncService")
            .field("host_id", &self.host_id())
            .field("enabled", &self.shared.net.is_some())
            .finish()
    }
}

impl SyncService {
    /// Bind the endpoint (identity = `secret_key`), start accepting, and start a peer task for
    /// every ID in `config.peers`. With `config.enabled == false`, bind nothing.
    ///
    /// Invalid IDs in `config.peers` / `config.static_addrs` (and this host's own ID) are logged
    /// and skipped, so a bad saved setting never stops the host from starting.
    pub async fn start(
        secret_key: SecretKey,
        store: Arc<Store>,
        config: SyncConfig,
        log: LogSink,
    ) -> Result<SyncService> {
        let me = secret_key.public();
        let net = if config.enabled {
            Some(bind(secret_key, &config).await?)
        } else {
            None
        };
        let (status, _) = watch::channel(Vec::new());
        let (scheduler, _) = watch::channel(None);
        let shared = Arc::new(Shared {
            me,
            name: config.name.clone(),
            store,
            log,
            runtime: tokio::runtime::Handle::current(),
            stop: CancellationToken::new(),
            net,
            state: Mutex::new(State::default()),
            status,
            scheduler,
            settings: config.settings.clone(),
        });

        for (id, addrs) in &config.static_addrs {
            match parse_id(id) {
                Ok(peer) => shared.add_addrs(peer, addrs),
                Err(e) => shared.log.warn(
                    &shared.settings.log_source,
                    format!("ignoring static address: {e:#}"),
                ),
            }
        }

        let router = shared.net.as_ref().map(|net| {
            Router::builder(net.endpoint.clone())
                .accept(SYNC.alpn(), Acceptor(shared.clone()))
                .spawn()
        });

        for id in &config.peers {
            match parse_id(id) {
                Ok(peer) if peer == me => shared.log.warn(
                    &shared.settings.log_source,
                    "ignoring this host's own ID in the peer list",
                ),
                Ok(peer) => shared.add_peer(peer),
                Err(e) => shared
                    .log
                    .warn(&shared.settings.log_source, format!("ignoring peer: {e:#}")),
            }
        }

        let service = SyncService { shared, router };
        match &service.shared.net {
            Some(_) => service.shared.log.info(
                &service.shared.settings.log_source,
                format!(
                    "listening on {:?} as {me} (relay {}, mDNS {})",
                    service.bound_addrs(),
                    if config.relay { "on" } else { "off" },
                    if config.mdns { "on" } else { "off" },
                ),
            ),
            None => service
                .shared
                .log
                .info(&service.shared.settings.log_source, "sync is off"),
        }
        Ok(service)
    }

    /// This host's ID (hex public key).
    pub fn host_id(&self) -> String {
        self.shared.me.to_string()
    }

    /// Bound local socket addresses (the engine writes them to `<data-dir>/sync.addr`). Empty when
    /// disabled.
    pub fn bound_addrs(&self) -> Vec<SocketAddr> {
        self.shared
            .net
            .as_ref()
            .map(|net| net.endpoint.bound_sockets())
            .unwrap_or_default()
    }

    /// Allowlist `peer_id` and start its peer task immediately (no-op if already allowlisted).
    /// Errors if the id is not a valid host ID or is this host's own ID. Does not touch settings
    /// (the engine persists `settings.peers`).
    pub fn add_peer(&self, peer_id: &str) -> Result<()> {
        let peer = parse_id(peer_id)?;
        if peer == self.shared.me {
            bail!("{peer_id} is this host's own ID");
        }
        self.shared.add_peer(peer);
        Ok(())
    }

    /// Add known socket addresses for a peer (`MemoryLookup`), e.g. after the peer restarted on a
    /// new port in a test, or from a `sync.addr` file. Does not allowlist it.
    pub fn add_static_addrs(&self, peer_id: &str, addrs: &[SocketAddr]) -> Result<()> {
        let peer = parse_id(peer_id)?;
        self.shared.add_addrs(peer, addrs);
        Ok(())
    }

    /// Remove `peer_id` from the allowlist, stop its task and close its connection.
    pub fn remove_peer(&self, peer_id: &str) {
        if let Ok(peer) = parse_id(peer_id) {
            self.shared.remove_peer(peer);
        }
    }

    /// Per-peer status (one entry per allowlisted peer, sorted by ID), updated on every change.
    pub fn peers(&self) -> watch::Receiver<Vec<PeerStatus>> {
        self.shared.status.subscribe()
    }

    /// Publish this host's scheduling offer. Each connected peer receives it after every record
    /// this host held when it was sent.
    pub fn advertise_scheduler(&self, offer: SchedulerOffer) {
        self.shared.scheduler.send_if_modified(|current| {
            if current.as_ref() == Some(&offer) {
                return false;
            }
            *current = Some(offer);
            true
        });
    }

    /// Every connected peer with its latest offer, or `None` until it makes one in this
    /// session. An offer stands until the peer replaces it or the session ends. A slow peer
    /// keeps its vote, because dropping it would let both hosts choose themselves.
    pub fn scheduler_peers(&self) -> Vec<(String, Option<SchedulerOffer>)> {
        self.shared
            .lock()
            .peers
            .iter()
            .filter(|(_, peer)| peer.status.state == PeerState::Connected)
            .map(|(id, peer)| (id.to_string(), peer.scheduler.clone()))
            .collect()
    }

    /// Close every connection and the endpoint. Bounded: each step gives up after a few seconds.
    pub async fn shutdown(mut self) {
        let shared = self.shared.clone();
        // Every peer token is a child of `stop`: dial loops return and sessions close their
        // connections with "host shutting down".
        shared.stop.cancel();
        let mut dialers = std::mem::take(&mut shared.lock().dialers);
        let drained = tokio::time::timeout(shared.settings.shutdown_grace, async {
            while dialers.join_next().await.is_some() {}
        })
        .await;
        if drained.is_err() {
            shared.log.warn(
                &shared.settings.log_source,
                "peer tasks did not stop in time",
            );
            dialers.abort_all();
        }
        if let Some(router) = self.router.take()
            && tokio::time::timeout(shared.settings.shutdown_grace, router.shutdown())
                .await
                .is_err()
        {
            shared.log.warn(
                &shared.settings.log_source,
                "the endpoint did not close in time",
            );
        }
        {
            let mut state = shared.lock();
            for p in state.peers.values_mut() {
                p.status.state = PeerState::Disconnected;
                p.status.path = None;
            }
            shared.publish(&state);
        }
        shared.log.info(&shared.settings.log_source, "stopped");
    }
}

impl Drop for SyncService {
    fn drop(&mut self) {
        // Breaks the Shared → dial task → Shared cycle if `shutdown` was never called.
        self.shared.stop.cancel();
    }
}

// ---------------------------------------------------------------------------------------------
// Shared state
// ---------------------------------------------------------------------------------------------

struct Net {
    endpoint: Endpoint,
    memory: MemoryLookup,
}

async fn bind(secret_key: SecretKey, config: &SyncConfig) -> Result<Net> {
    let memory = MemoryLookup::new();
    let mut builder = if config.relay {
        Endpoint::builder(presets::N0)
    } else {
        Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Disabled)
    };
    builder = builder
        .secret_key(secret_key)
        .alpns(vec![SYNC.alpn().to_vec()])
        .address_lookup(memory.clone());
    if config.mdns {
        builder = builder.address_lookup(
            MdnsAddressLookup::builder().service_name(&config.settings.mdns_service),
        );
    }
    if let Some(addr) = config.bind_addr {
        builder = builder
            .clear_ip_transports()
            .bind_addr(addr)
            .map_err(|e| anyhow!("bad sync bind address {addr}: {e}"))?;
    }
    let endpoint = builder
        .bind()
        .await
        .map_err(|e| anyhow!("binding the sync endpoint: {e}"))?;
    Ok(Net { endpoint, memory })
}

struct Shared {
    me: EndpointId,
    name: String,
    store: Arc<Store>,
    log: LogSink,
    /// Peer tasks are spawned here, so `add_peer` works from any thread.
    runtime: tokio::runtime::Handle,
    /// Parent of every peer token; cancelled by shutdown (or drop).
    stop: CancellationToken,
    /// `None` when sync is disabled.
    net: Option<Net>,
    state: Mutex<State>,
    status: watch::Sender<Vec<PeerStatus>>,
    scheduler: watch::Sender<Option<SchedulerOffer>>,
    settings: SyncSettings,
}

#[derive(Default)]
struct State {
    /// The allowlist.
    peers: BTreeMap<EndpointId, Peer>,
    next_epoch: u64,
    next_session: u64,
    dialers: JoinSet<()>,
}

struct Peer {
    /// Distinguishes this allowlisting from an earlier one of the same ID (remove, then add):
    /// tasks of the old one never touch the new entry.
    epoch: u64,
    /// Child of `Shared::stop`; cancelled when the peer is removed.
    cancel: CancellationToken,
    status: PeerStatus,
    /// The live session (id, token). A newer inbound session replaces (cancels) an older one.
    session: Option<(u64, CancellationToken)>,
    /// The peer's latest offer in this session.
    scheduler: Option<SchedulerOffer>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn publish(&self, state: &State) {
        self.status
            .send_replace(state.peers.values().map(|p| p.status.clone()).collect());
    }

    /// Apply `f` to the status of `peer` if it is still the same allowlisting; publish on change.
    fn update(&self, peer: EndpointId, epoch: u64, f: impl FnOnce(&mut PeerStatus)) {
        let mut state = self.lock();
        let changed = match state.peers.get_mut(&peer).filter(|p| p.epoch == epoch) {
            Some(p) => {
                let before = p.status.clone();
                f(&mut p.status);
                p.status != before
            }
            None => false,
        };
        if changed {
            self.publish(&state);
        }
    }

    fn add_addrs(&self, peer: EndpointId, addrs: &[SocketAddr]) {
        if let Some(net) = &self.net
            && !addrs.is_empty()
        {
            let addr = addrs
                .iter()
                .fold(EndpointAddr::new(peer), |a, s| a.with_ip_addr(*s));
            net.memory.add_endpoint_info(addr);
        }
    }

    fn add_peer(self: &Arc<Self>, peer: EndpointId) {
        let mut state = self.lock();
        if state.peers.contains_key(&peer) || self.stop.is_cancelled() {
            return;
        }
        while state.dialers.try_join_next().is_some() {}
        let epoch = state.next_epoch;
        state.next_epoch += 1;
        let cancel = self.stop.child_token();
        state.peers.insert(
            peer,
            Peer {
                epoch,
                cancel: cancel.clone(),
                status: PeerStatus::new(peer.to_string()),
                session: None,
                scheduler: None,
            },
        );
        let dials = self.net.is_some() && self.me < peer;
        if dials {
            let task = self.clone().dial_loop(peer, epoch, cancel);
            state.dialers.spawn_on(task, &self.runtime);
        }
        self.publish(&state);
        drop(state);
        self.log.info(
            &self.settings.log_source,
            format!(
                "allowlisted {peer} ({})",
                if dials {
                    "this host dials"
                } else {
                    "the peer dials"
                }
            ),
        );
    }

    fn remove_peer(&self, peer: EndpointId) {
        let mut state = self.lock();
        if let Some(p) = state.peers.remove(&peer) {
            p.cancel.cancel();
            self.publish(&state);
            drop(state);
            self.log.info(
                &self.settings.log_source,
                format!("removed {peer} from the allowlist"),
            );
        }
    }

    /// The allowlisting an inbound connection from `peer` belongs to, if any.
    fn allowlisted(&self, peer: EndpointId) -> Option<(u64, CancellationToken)> {
        self.lock()
            .peers
            .get(&peer)
            .map(|p| (p.epoch, p.cancel.clone()))
    }

    /// Store work runs on the blocking pool (SQLite with `synchronous=FULL`).
    async fn blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Store) -> Result<T> + Send + 'static,
    ) -> Result<T> {
        let store = self.store.clone();
        tokio::task::spawn_blocking(move || f(&store))
            .await
            .context("store task failed")?
    }

    // -----------------------------------------------------------------------------------------
    // Dialing
    // -----------------------------------------------------------------------------------------

    /// Runs only on the host with the lower ID.
    async fn dial_loop(self: Arc<Self>, peer: EndpointId, epoch: u64, cancel: CancellationToken) {
        let Some(net) = &self.net else { return };
        let settings = &self.settings;
        let mut backoff = Backoff::new(settings);
        loop {
            self.update(peer, epoch, |s| s.state = PeerState::Connecting);
            let t0 = Instant::now();
            let attempt = tokio::select! {
                _ = cancel.cancelled() => return,
                r = tokio::time::timeout(settings.dial_timeout, net.endpoint.connect(peer, SYNC.alpn())) => r,
            };
            let failure = match attempt {
                Ok(Ok(conn)) => {
                    self.log.info(
                        &self.settings.log_source,
                        format!(
                            "connected to {} in {} ms",
                            peer.fmt_short(),
                            t0.elapsed().as_millis()
                        ),
                    );
                    if self.run_session(conn, true, peer, epoch, &cancel).await {
                        backoff.reset();
                    }
                    None
                }
                Ok(Err(e)) => Some(format!("connect failed: {e}")),
                Err(_) => Some(format!(
                    "connect timed out after {} s",
                    settings.dial_timeout.as_secs()
                )),
            };
            if let Some(error) = failure {
                // An offline peer fails the same way on every retry: log only a new error.
                let mut new_error = None;
                self.update(peer, epoch, |s| {
                    s.state = PeerState::Disconnected;
                    if s.last_error.as_ref() != Some(&error) {
                        new_error = Some(error.clone());
                    }
                    s.last_error = Some(error);
                });
                if let Some(error) = new_error {
                    self.log.debug(
                        &self.settings.log_source,
                        format!("{}: {error}", peer.fmt_short()),
                    );
                }
            }
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = tokio::time::sleep(backoff.next()) => {}
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Sessions
    // -----------------------------------------------------------------------------------------

    /// Run one session over `conn` until it ends, is replaced, or the peer is removed; then close
    /// the connection and record the outcome. Returns whether the `Hello`s were exchanged.
    async fn run_session(
        self: &Arc<Self>,
        conn: Connection,
        opener: bool,
        peer: EndpointId,
        epoch: u64,
        peer_cancel: &CancellationToken,
    ) -> bool {
        let token = peer_cancel.child_token();
        let sid = {
            let mut state = self.lock();
            let sid = state.next_session;
            state.next_session += 1;
            match state.peers.get_mut(&peer).filter(|p| p.epoch == epoch) {
                Some(p) => {
                    if let Some((_, older)) = p.session.replace((sid, token.clone())) {
                        older.cancel();
                    }
                    p.scheduler = None;
                    sid
                }
                None => {
                    close(&conn, &SYNC.close.refused);
                    return false;
                }
            }
        };

        let mut established = false;
        let result = tokio::select! {
            r = self.session(&conn, opener, peer, epoch, sid, &mut established) => r,
            _ = token.cancelled() => Err(anyhow!(if self.stop.is_cancelled() {
                "host shutting down"
            } else if peer_cancel.is_cancelled() {
                "removed from the allowlist"
            } else {
                "replaced by a newer connection"
            })),
        };

        match &result {
            Ok(()) => close(&conn, &SYNC.close.normal),
            Err(e) if token.is_cancelled() => conn.close(
                VarInt::from_u32(SYNC.close.normal.code),
                e.to_string().as_bytes(),
            ),
            Err(_) => close(&conn, &SYNC.close.error),
        }
        let error = result.err().map(|e| format!("{e:#}"));
        self.log.info(
            &self.settings.log_source,
            format!(
                "session with {} ended: {}",
                peer.fmt_short(),
                error.as_deref().unwrap_or("closed")
            ),
        );

        let mut state = self.lock();
        if let Some(p) = state.peers.get_mut(&peer).filter(|p| p.epoch == epoch)
            && p.session.as_ref().is_some_and(|(s, _)| *s == sid)
        {
            p.session = None;
            p.scheduler = None;
            p.status.state = PeerState::Disconnected;
            p.status.path = None;
            if error.is_some() {
                p.status.last_error = error;
            }
            self.publish(&state);
        }
        established
    }

    async fn session(
        self: &Arc<Self>,
        conn: &Connection,
        opener: bool,
        peer: EndpointId,
        epoch: u64,
        sid: u64,
        established: &mut bool,
    ) -> Result<()> {
        // Subscribe before reading cursors, so every commit from here on is either in the backlog
        // or on the feed.
        let feed = self.store.subscribe();
        let handshake = async {
            let (mut send, mut recv) = if opener {
                conn.open_bi().await?
            } else {
                conn.accept_bi().await?
            };
            let cursors = self.blocking(|s| s.cursors()).await?;
            let hello = Frame::Hello {
                host: self.me.to_string(),
                name: self.name.clone(),
                cursors,
                scheduler: true,
            };
            write_frame(&mut send, &hello).await?;
            let theirs = read_frame(&mut recv)
                .await?
                .ok_or_else(|| anyhow!("the peer closed the stream before its hello"))?;
            anyhow::Ok((send, recv, theirs))
        };
        let (mut send, mut recv, hello) =
            tokio::time::timeout(self.settings.hello_timeout, handshake)
                .await
                .map_err(|_| {
                    anyhow!(
                        "no hello within {} s",
                        self.settings.hello_timeout.as_secs()
                    )
                })?
                .map_err(|e| closed_error(conn, e))?;
        let Frame::Hello {
            host,
            name,
            cursors,
            scheduler,
        } = hello
        else {
            bail!("the peer did not start with a hello");
        };
        if host != peer.to_string() {
            bail!("hello claims host {host}, but the connection is from {peer}");
        }
        if !scheduler {
            bail!("this peer must upgrade EVY before syncing the schedule-enabled history");
        }
        *established = true;
        self.update(peer, epoch, |s| {
            s.state = PeerState::Connected;
            s.name = Some(name.clone());
            s.path = selected_path(conn);
            s.last_sync_ms = Some(now_ms());
            s.last_error = None;
        });
        let held: u64 = cursors.values().sum();
        self.log.info(
            &self.settings.log_source,
            format!(
                "syncing with {name} ({}); it holds {held} records",
                peer.fmt_short()
            ),
        );

        let known = PeerCursors(Mutex::new(cursors));
        let writer = self.writer(&mut send, feed, &known, peer, epoch);
        let reader = self.reader(&mut recv, &known, peer, epoch, sid);
        let closed = conn.closed();
        tokio::pin!(writer, reader, closed);
        let mut refresh = tokio::time::interval(self.settings.path_refresh);
        refresh.tick().await;
        loop {
            tokio::select! {
                r = &mut writer => return r.map_err(|e| closed_error(conn, e)),
                r = &mut reader => return r.map_err(|e| closed_error(conn, e)),
                e = &mut closed => return Err(anyhow!(describe_close(&e))),
                _ = refresh.tick() => {
                    let path = selected_path(conn);
                    self.update(peer, epoch, |s| s.path = path);
                }
            }
        }
    }

    /// Backlog, then live commits. Never sends a record the peer is known to hold.
    async fn writer(
        &self,
        send: &mut SendStream,
        mut feed: broadcast::Receiver<Record>,
        known: &PeerCursors,
        peer: EndpointId,
        epoch: u64,
    ) -> Result<()> {
        self.send_missing(send, known, peer, epoch).await?;
        let mut offers = self.scheduler.subscribe();
        // A new session starts with the current offer.
        offers.mark_changed();
        loop {
            let record = tokio::select! {
                record = feed.recv() => record,
                _ = offers.changed() => {
                    let offer = offers.borrow_and_update().clone();
                    if let Some(offer) = offer {
                        // Records first: the peer reads this offer as "you now hold everything
                        // I had written", including a dispatch this host started.
                        self.send_missing(send, known, peer, epoch).await?;
                        write_frame(send, &Frame::Scheduler(offer)).await?;
                    }
                    continue;
                }
            };
            match record {
                Ok(record) => {
                    let held = known.held(&record.origin);
                    if record.seq <= held {
                        // The peer has it: it came from the peer, or the backlog already sent it.
                        continue;
                    }
                    if record.seq == held + 1 {
                        self.send_record(send, record, known, peer, epoch).await?;
                    } else {
                        self.send_missing(send, known, peer, epoch).await?;
                    }
                }
                Err(broadcast::error::RecvError::Lagged(n)) => {
                    // The feed is only a wake-up; the store is the source of truth.
                    self.log.debug(
                        &self.settings.log_source,
                        format!("commit feed lagged by {n}; catching up from the store"),
                    );
                    self.send_missing(send, known, peer, epoch).await?;
                }
                Err(broadcast::error::RecvError::Closed) => return Ok(()),
            }
        }
    }

    /// Send every stored record above what the peer holds, per origin, a page at a time.
    async fn send_missing(
        &self,
        send: &mut SendStream,
        known: &PeerCursors,
        peer: EndpointId,
        epoch: u64,
    ) -> Result<()> {
        let mine = self.blocking(|s| s.cursors()).await?;
        for (origin, top) in mine {
            loop {
                let held = known.held(&origin);
                if held >= top {
                    break;
                }
                let o = origin.clone();
                let page_size = self.settings.page;
                let page = self
                    .blocking(move |s| s.records_after(&o, held, page_size))
                    .await?;
                if page.is_empty() {
                    break;
                }
                for record in page {
                    // The reader may have learned meanwhile that the peer holds it.
                    if record.seq > known.held(&record.origin) {
                        self.send_record(send, record, known, peer, epoch).await?;
                    }
                }
            }
        }
        Ok(())
    }

    async fn send_record(
        &self,
        send: &mut SendStream,
        record: Record,
        known: &PeerCursors,
        peer: EndpointId,
        epoch: u64,
    ) -> Result<()> {
        let origin = record.origin.clone();
        let seq = record.seq;
        write_frame(send, &Frame::Record(record)).await?;
        known.advance(&origin, seq);
        self.update(peer, epoch, |s| {
            s.records_sent += 1;
            s.last_sync_ms = Some(now_ms());
        });
        Ok(())
    }

    async fn reader(
        &self,
        recv: &mut RecvStream,
        known: &PeerCursors,
        peer: EndpointId,
        epoch: u64,
        sid: u64,
    ) -> Result<()> {
        while let Some(frame) = read_frame(recv).await? {
            let record = match frame {
                Frame::Record(record) => record,
                Frame::Scheduler(offer) => {
                    if let Some(entry) = self.lock().peers.get_mut(&peer)
                        && entry.epoch == epoch
                        && entry.session.as_ref().is_some_and(|(id, _)| *id == sid)
                    {
                        entry.scheduler = Some(offer);
                    }
                    continue;
                }
                Frame::Hello { .. } => bail!("unexpected second hello"),
            };
            // The peer holds this origin up to `seq` (it only sends from its own contiguous log).
            // Record that before inserting: the insert announces the record on the commit feed,
            // and the writer must already know not to send it back.
            known.advance(&record.origin, record.seq);
            let (origin, seq) = (record.origin.clone(), record.seq);
            let outcome = self
                .blocking(move |s| s.insert_remote(&record))
                .await
                .with_context(|| format!("storing {origin}#{seq}"))?;
            match outcome {
                InsertOutcome::Inserted => self.update(peer, epoch, |s| {
                    s.records_received += 1;
                    s.last_sync_ms = Some(now_ms());
                }),
                InsertOutcome::Duplicate => {}
                InsertOutcome::Gap { expected } => bail!(
                    "gap from {}: got #{seq}, expected #{expected}; resyncing from cursors",
                    short(&origin)
                ),
            }
        }
        Ok(())
    }
}

/// Accepts inbound sessions for allowlisted peers and closes everything else.
#[derive(Clone)]
struct Acceptor(Arc<Shared>);

impl fmt::Debug for Acceptor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SyncAcceptor")
    }
}

impl ProtocolHandler for Acceptor {
    async fn accept(&self, conn: Connection) -> Result<(), AcceptError> {
        let shared = &self.0;
        let peer = conn.remote_id();
        match shared.allowlisted(peer) {
            Some((epoch, cancel)) => {
                shared.log.info(
                    &shared.settings.log_source,
                    format!("accepted a connection from {}", peer.fmt_short()),
                );
                shared.run_session(conn, false, peer, epoch, &cancel).await;
            }
            None => {
                shared.log.warn(
                    &shared.settings.log_source,
                    format!("refused a connection from {peer}: not on the allowlist"),
                );
                close(&conn, &SYNC.close.refused);
            }
        }
        Ok(())
    }
}

/// What the peer of one session is known to hold: origin → highest contiguous seq.
struct PeerCursors(Mutex<BTreeMap<String, u64>>);

impl PeerCursors {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, u64>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn held(&self, origin: &str) -> u64 {
        self.lock().get(origin).copied().unwrap_or(0)
    }

    fn advance(&self, origin: &str, seq: u64) {
        let mut map = self.lock();
        let held = map.entry(origin.to_string()).or_insert(0);
        *held = (*held).max(seq);
    }
}

// ---------------------------------------------------------------------------------------------
// Wire format
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchedulerOffer {
    pub open_since_ms: i64,
    /// Only hosts that can currently dispatch advertise a rank.
    pub rank: Option<SchedulerRank>,
    pub selected_host: Option<String>,
    /// Changes when this host's availability or choice changes. Peers echo the offer they saw.
    pub generation: String,
    pub seen: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct SchedulerRank {
    pub plugged_in: bool,
    pub enough_memory: bool,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
enum Frame {
    Hello {
        host: String,
        name: String,
        cursors: BTreeMap<String, u64>,
        #[serde(default)]
        scheduler: bool,
    },
    Record(Record),
    Scheduler(SchedulerOffer),
}

/// Close a connection with one of the contract's application codes.
fn close(conn: &Connection, close: &CloseCode) {
    conn.close(VarInt::from_u32(close.code), close.reason.as_bytes());
}

/// A frame as sent: its `u32` big-endian length, then its JSON.
fn encode_frame(frame: &Frame) -> Result<Vec<u8>> {
    let prefix = SYNC.length_prefix_bytes;
    let mut buf = vec![0u8; prefix];
    serde_json::to_writer(&mut buf, frame)?;
    let len = buf.len() - prefix;
    if len > SYNC.max_frame_bytes {
        bail!(
            "frame too large ({len} bytes; the limit is {})",
            SYNC.max_frame_bytes
        );
    }
    buf[..prefix].copy_from_slice(&(len as u32).to_be_bytes());
    Ok(buf)
}

async fn write_frame(send: &mut SendStream, frame: &Frame) -> Result<()> {
    send.write_all(&encode_frame(frame)?).await?;
    Ok(())
}

/// `None` on a clean end of stream.
async fn read_frame(recv: &mut RecvStream) -> Result<Option<Frame>> {
    let mut len = [0u8; size_of::<u32>()];
    match recv.read_exact(&mut len).await {
        Ok(()) => {}
        Err(ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    let len = u32::from_be_bytes(len) as usize;
    if len > SYNC.max_frame_bytes {
        bail!(
            "frame too large ({len} bytes; the limit is {})",
            SYNC.max_frame_bytes
        );
    }
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf).await?;
    Ok(Some(
        serde_json::from_slice(&buf).context("malformed sync frame")?,
    ))
}

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

fn parse_id(id: &str) -> Result<EndpointId> {
    id.trim()
        .parse::<EndpointId>()
        .map_err(|e| anyhow!("{id:?} is not a host ID: {e}"))
}

fn short(id: &str) -> &str {
    crate::config::short_id(id)
}

/// Prefer the connection's close reason over the stream error it caused.
fn closed_error(conn: &Connection, error: anyhow::Error) -> anyhow::Error {
    match conn.close_reason() {
        Some(reason) => anyhow!(describe_close(&reason)),
        None => error,
    }
}

fn describe_close(e: &ConnectionError) -> String {
    match e {
        ConnectionError::ApplicationClosed(close) => format!(
            "closed by the peer: {}",
            String::from_utf8_lossy(&close.reason)
        ),
        ConnectionError::LocallyClosed => "closed".to_string(),
        ConnectionError::TimedOut => "the connection timed out".to_string(),
        other => format!("connection lost: {other}"),
    }
}

fn selected_path(conn: &Connection) -> Option<PeerPath> {
    let paths = conn.paths();
    let path = paths.iter().find(|p| p.is_selected())?;
    Some(match path.remote_addr() {
        TransportAddr::Ip(addr) => PeerPath {
            kind: PeerPathKind::Direct,
            addr: addr.to_string(),
        },
        TransportAddr::Relay(url) => PeerPath {
            kind: PeerPathKind::Relay,
            addr: url.to_string(),
        },
        other => PeerPath {
            kind: PeerPathKind::Direct,
            addr: format!("{other:?}"),
        },
    })
}

/// Reconnect delays: start at the minimum, grow by the multiplier and stay at the maximum,
/// indefinitely; back to the minimum after a healthy session.
#[derive(Clone, Debug)]
struct Backoff {
    next: Duration,
    min: Duration,
    max: Duration,
    multiplier: u32,
}

impl Backoff {
    fn new(settings: &SyncSettings) -> Self {
        Self {
            next: settings.backoff_min,
            min: settings.backoff_min,
            max: settings.backoff_max,
            multiplier: settings.backoff_multiplier,
        }
    }

    /// The delay before the next attempt.
    fn next(&mut self) -> Duration {
        let delay = self.next;
        self.next = delay
            .checked_mul(self.multiplier)
            .map_or(self.max, |grown| grown.min(self.max));
        delay
    }

    fn reset(&mut self) {
        self.next = self.min;
    }
}

#[cfg(test)]
mod tests {
    /// Expected reconnect delays (`config/fixtures/host/operational.json`).
    #[derive(serde::Deserialize)]
    struct Reconnect {
        sync_reconnect_delays_ms: Vec<u64>,
        overflowing_sync_backoff: Overflowing,
    }

    #[derive(serde::Deserialize)]
    struct Overflowing {
        backoff_multiplier: u32,
        #[serde(
            rename = "background_refresh_ms",
            deserialize_with = "crate::config::operational::millis"
        )]
        background_refresh: std::time::Duration,
        attempts: usize,
        /// One restart, so the engine's own delays stay within range.
        restart_attempts: u32,
    }

    fn reconnect() -> Reconnect {
        serde_json::from_str(include_str!(
            "../../../config/fixtures/host/operational.json"
        ))
        .unwrap()
    }

    /// Delays start at the poll, grow by the multiplier, stay capped at the background refresh
    /// for as many failures as happen, and start over after a healthy session.
    #[test]
    fn reconnect_delays_grow_stay_capped_and_reset() {
        let settings = crate::config::Settings::defaults();
        let want: Vec<std::time::Duration> = reconnect()
            .sync_reconnect_delays_ms
            .into_iter()
            .map(std::time::Duration::from_millis)
            .collect();
        let mut backoff = super::Backoff::new(settings.sync());
        let got: Vec<_> = want.iter().map(|_| backoff.next()).collect();
        assert_eq!(got, want);
        assert_eq!(backoff.next(), settings.timing().background_refresh);
        backoff.reset();
        assert_eq!(backoff.next(), settings.timing().poll);
    }

    /// Growth that would overflow stays at the cap instead of panicking.
    #[test]
    fn reconnect_growth_saturates_at_the_cap() {
        let o = reconnect().overflowing_sync_backoff;
        let settings = crate::config::Settings::defaults()
            .with_operational(|op| {
                op.timing.backoff_multiplier = o.backoff_multiplier;
                op.timing.background_refresh = o.background_refresh;
                op.timing.restart_attempts = o.restart_attempts;
            })
            .unwrap();
        let mut backoff = super::Backoff::new(settings.sync());
        let last = (0..o.attempts).map(|_| backoff.next()).last();
        assert_eq!(last, Some(o.background_refresh));
        assert_eq!(backoff.next(), o.background_refresh);
    }

    use super::*;

    fn golden() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../config/fixtures/host/compat/sync.json"
        ))
        .unwrap()
    }

    /// Every frame type encodes to the bytes peers exchanged at the starting revision, so hosts
    /// on either side of this change still sync (`config/fixtures/host/compat/sync.json`).
    #[test]
    fn frames_match_the_recorded_wire_bytes() {
        let golden = golden();
        for frame in golden["frames"].as_array().unwrap() {
            let name = &frame["name"];
            let decoded: Frame = serde_json::from_str(frame["json"].as_str().unwrap()).unwrap();
            let bytes = encode_frame(&decoded).unwrap();
            assert_eq!(hex::encode(&bytes), frame["hex"], "{name}");
        }
    }

    #[test]
    fn protocol_identity_matches_the_recorded_values() {
        let golden = golden();
        assert_eq!(SYNC.alpn, golden["alpn"]);
        assert_eq!(hex::encode(SYNC.alpn()), golden["alpn_hex"]);
        assert_eq!(SYNC.max_frame_bytes, golden["max_frame"]);
        let codes = &golden["close_codes"];
        assert_eq!(SYNC.close.normal.code, codes["normal"]);
        assert_eq!(SYNC.close.refused.code, codes["refused"]);
        assert_eq!(SYNC.close.error.code, codes["error"]);
        assert_eq!(SYNC.close.refused.reason, golden["refused_reason"]);
    }

    #[test]
    fn oversized_frames_are_refused() {
        let frame = Frame::Hello {
            host: "x".repeat(SYNC.max_frame_bytes),
            name: String::new(),
            cursors: BTreeMap::new(),
            scheduler: false,
        };
        let err = encode_frame(&frame).unwrap_err().to_string();
        assert!(err.contains("frame too large"), "{err}");
    }
}
