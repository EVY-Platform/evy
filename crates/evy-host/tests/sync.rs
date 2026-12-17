//! Two `SyncService`s in one process, no relays, `static_addrs` on loopback (owner: Task 4).
//!
//! Every host has its own temp `Store` and secret key; addresses come from `bound_addrs()` and
//! are handed to the other side with `add_static_addrs`. Waits poll with the shared test defaults
//! ([`TIMING`]); sync's exceptions to them, sizes and synthetic record contents are test data in
//! `config/fixtures/host/sync.json`.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use evy_host::api::{LogSink, PeerPathKind, PeerState, PeerStatus};
use evy_host::config::operational::millis;
use evy_host::config::{DataLayout, Settings, host_id};
use evy_host::contracts::fill;
use evy_host::host_rank::{Compute, Connectivity, HostRank};
use evy_host::record::{ConversationBody, Record, RecordKind, TurnBody, new_id, now_ms};
use evy_host::runtime::RuntimeKind;
use evy_host::store::Store;
use evy_host::sync::{SchedulerOffer, SyncConfig, SyncService};
use iroh::SecretKey;
use serde::Deserialize;

#[path = "support/integrity.rs"]
mod integrity;
#[path = "../../test-support/timing.rs"]
mod timing;
use timing::{Exceptions, TIMING, Timing};

// ---------------------------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------------------------

/// `config/fixtures/host/sync.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    /// Set to log every service to stderr.
    log_env: String,
    /// Loopback with an OS-assigned port.
    bind: SocketAddr,
    turn: TurnFixture,
    /// Where sync's waits differ from the shared ones: `settle_ms` spans several reconnect
    /// attempts (`sync_reconnect_delays_ms`), which the shared settle does not.
    timing: Exceptions,
    /// Upper bound on a sync shutdown (asserted).
    #[serde(rename = "shutdown_max_ms", deserialize_with = "millis")]
    shutdown_max: Duration,
    /// Assistant text lengths of ordinary synthetic turns.
    bodies: Bodies,
    one_record_page: usize,
    large_backlog: Backlog,
    concurrent: Concurrent,
    dropped_backlog: DroppedBacklog,
    scheduler: SchedulerScenario,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnFixture {
    model: String,
    /// `started_at_ms` is this long before `completed_at_ms`.
    duration_ms: i64,
    /// `{id}` is the turn id.
    user_text: String,
    /// Repeated to the requested assistant text length.
    filler: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Bodies {
    small: usize,
    medium: usize,
    /// Appended while the peer is down.
    offline: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Backlog {
    /// Records per host, the conversation included.
    records: usize,
    body: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Concurrent {
    per_host: usize,
    /// The i-th turn's assistant text is `base_body + i` long.
    base_body: usize,
    /// A writer pauses after every `pause_every`-th turn.
    pause_every: usize,
    #[serde(rename = "pause_ms", deserialize_with = "millis")]
    pause: Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DroppedBacklog {
    /// Polls fast enough to see the backlog part-way: at the shared interval all of it can land
    /// between two polls.
    timing: Exceptions,
    records: usize,
    body: usize,
    /// Records the receiver holds before the connection is dropped.
    partial: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SchedulerScenario {
    open_since_ms: i64,
    compute: Compute,
    rounds: usize,
    turns_per_round: usize,
    body: usize,
    /// `{round}` is the round index.
    offer_generation: String,
    echo_generation: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../config/fixtures/host/sync.json")).unwrap()
});

/// The shared waits with sync's exceptions.
static T: LazyLock<Timing> = LazyLock::new(|| TIMING.except(&FX.timing));

fn offer_generation(round: usize) -> String {
    fill(
        &FX.scheduler.offer_generation,
        &[("round", &round.to_string())],
    )
}

// ---------------------------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------------------------

struct Host {
    name: String,
    key: SecretKey,
    id: String,
    _dir: tempfile::TempDir,
    db: PathBuf,
    store: Arc<Store>,
    sync: Option<SyncService>,
    /// Operational sync settings this host starts with (packaged defaults unless a test
    /// narrows them).
    settings: evy_host::config::SyncSettings,
}

impl Host {
    fn new(name: &str) -> Host {
        Host::with_key(name, SecretKey::generate())
    }

    fn with_key(name: &str, key: SecretKey) -> Host {
        let dir = tempfile::tempdir().unwrap();
        let db = DataLayout::new(dir.path()).db();
        let store = Arc::new(Store::open(&db, &Settings::defaults().engine().store).unwrap());
        Host {
            name: name.into(),
            id: host_id(&key),
            key,
            _dir: dir,
            db,
            store,
            sync: None,
            settings: Settings::defaults().sync().clone(),
        }
    }

    /// Narrow this host's operational settings before it starts.
    fn adjust(&mut self, adjust: impl FnOnce(&mut evy_host::config::Operational)) {
        self.settings = Settings::defaults_with(adjust).unwrap().sync().clone();
    }

    /// Start sync with `peers` allowlisted (no addresses yet; see [`introduce`]).
    async fn start(&mut self, peers: &[&str]) {
        assert!(self.sync.is_none(), "{} already started", self.name);
        let mut config = SyncConfig::local_test(self.name.clone());
        config.peers = peers.iter().map(ToString::to_string).collect();
        config.bind_addr = Some(FX.bind);
        config.settings = self.settings.clone();
        let log = if std::env::var_os(&FX.log_env).is_some() {
            LogSink::stderr()
        } else {
            LogSink::discard()
        };
        let svc = SyncService::start(self.key.clone(), self.store.clone(), config, log)
            .await
            .unwrap();
        assert_eq!(svc.host_id(), self.id);
        let addrs = svc.bound_addrs();
        assert!(!addrs.is_empty(), "{} bound nothing", self.name);
        assert!(addrs.iter().all(|a| a.ip() == FX.bind.ip()), "{addrs:?}");
        self.sync = Some(svc);
    }

    /// Shut sync down, then reopen the store from disk (a process restart).
    async fn stop(&mut self) {
        let svc = self.sync.take().expect("not started");
        let t0 = Instant::now();
        svc.shutdown().await;
        assert!(
            t0.elapsed() < FX.shutdown_max,
            "shutdown took {:?}",
            t0.elapsed()
        );
        self.store = Arc::new(Store::open(&self.db, &Settings::defaults().engine().store).unwrap());
    }

    fn sync(&self) -> &SyncService {
        self.sync.as_ref().expect("not started")
    }

    fn peer(&self, id: &str) -> Option<PeerStatus> {
        self.sync()
            .peers()
            .borrow()
            .iter()
            .find(|p| p.id == id)
            .cloned()
    }

    fn connected_to(&self, id: &str) -> bool {
        self.peer(id)
            .is_some_and(|p| p.state == PeerState::Connected)
    }

    fn count(&self) -> u64 {
        self.store.counts().unwrap().records
    }

    fn origin_count(&self, origin: &str) -> u64 {
        self.store
            .cursors()
            .unwrap()
            .get(origin)
            .copied()
            .unwrap_or(0)
    }

    fn new_conversation(&self, title: &str) -> ConversationBody {
        let c = ConversationBody {
            id: new_id(),
            title: title.into(),
            created_at_ms: now_ms(),
        };
        self.store
            .append_local(
                &self.id,
                RecordKind::Conversation,
                &c.id,
                serde_json::to_value(&c).unwrap(),
            )
            .unwrap();
        c
    }

    fn append_turn(&self, conversation_id: &str, assistant_len: usize) -> TurnBody {
        append_turn(&self.store, &self.id, conversation_id, assistant_len)
    }
}

fn append_turn(store: &Store, origin: &str, conversation_id: &str, len: usize) -> TurnBody {
    let now = now_ms();
    let id = new_id();
    let t = TurnBody {
        id: id.clone(),
        conversation_id: conversation_id.into(),
        parent_turn_id: None,
        runtime: RuntimeKind::Pi,
        model: FX.turn.model.clone(),
        user_text: fill(&FX.turn.user_text, &[("id", &id)]),
        assistant_text: FX.turn.filler.repeat(len),
        tool_activity: Vec::new(),
        scheduled: None,
        started_at_ms: now - FX.turn.duration_ms,
        completed_at_ms: now,
    };
    store
        .append_local(
            origin,
            RecordKind::Turn,
            &t.id,
            serde_json::to_value(&t).unwrap(),
        )
        .unwrap();
    t
}

/// SQLite's checks on each host's database file.
fn assert_intact(hosts: &[&Host]) {
    for host in hosts {
        integrity::assert_intact(&host.db);
    }
}

/// Tell each host where the other listens.
fn introduce(a: &Host, b: &Host) {
    a.sync()
        .add_static_addrs(&b.id, &b.sync().bound_addrs())
        .unwrap();
    b.sync()
        .add_static_addrs(&a.id, &a.sync().bound_addrs())
        .unwrap();
}

/// Start both hosts allowlisting each other and wait for the session.
async fn start_pair(a: &mut Host, b: &mut Host) -> Duration {
    let (aid, bid) = (a.id.clone(), b.id.clone());
    a.start(&[&bid]).await;
    b.start(&[&aid]).await;
    let t0 = Instant::now();
    introduce(a, b);
    wait_until("A and B connect", T.timeout(), || {
        a.connected_to(&bid) && b.connected_to(&aid)
    })
    .await;
    t0.elapsed()
}

/// Every record a store holds, by (origin, seq).
fn all_records(store: &Store) -> Vec<Record> {
    let mut out = Vec::new();
    for origin in store.cursors().unwrap().keys() {
        out.extend(store.records_after(origin, 0, usize::MAX).unwrap());
    }
    out
}

async fn wait_until(what: &str, timeout: Duration, done: impl FnMut() -> bool) {
    wait_until_every(what, timeout, T.poll(), done).await;
}

async fn wait_until_every(
    what: &str,
    timeout: Duration,
    poll: Duration,
    mut done: impl FnMut() -> bool,
) {
    let deadline = Instant::now() + timeout;
    loop {
        if done() {
            return;
        }
        assert!(
            Instant::now() <= deadline,
            "timed out after {timeout:?} waiting for: {what}"
        );
        tokio::time::sleep(poll).await;
    }
}

/// Wait until both stores hold the same records, then assert they are identical.
async fn converge(a: &Host, b: &Host, expected: u64, timeout: Duration) {
    wait_until(
        &format!("both stores hold {expected} records"),
        timeout,
        || a.count() == expected && b.count() == expected,
    )
    .await;
    assert_eq!(all_records(&a.store), all_records(&b.store));
    assert_eq!(a.store.cursors().unwrap(), b.store.cursors().unwrap());
}

/// Fresh keys sorted by host ID (the lower ID dials).
fn sorted_keys(n: usize) -> Vec<SecretKey> {
    let mut keys: Vec<SecretKey> = (0..n).map(|_| SecretKey::generate()).collect();
    keys.sort_by_key(host_id);
    keys
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

/// A catch-up page of one record still converges a backlog: the page size is a tuning knob,
/// not a correctness bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_one_record_page_still_converges() {
    let mut a = Host::new("A");
    let mut b = Host::new("B");
    a.adjust(|o| o.limits.sync.page = FX.one_record_page);
    b.adjust(|o| o.limits.sync.page = FX.one_record_page);
    let c = a.new_conversation("paged");
    for _ in 0..5 {
        a.append_turn(&c.id, FX.bodies.medium);
    }
    start_pair(&mut a, &mut b).await;
    converge(&a, &b, 6, T.timeout()).await;
    a.stop().await;
    b.stop().await;
    assert_intact(&[&a, &b]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn records_from_a_reach_b_backlog_then_live() {
    let mut a = Host::new("A");
    let mut b = Host::new("B");
    let c = a.new_conversation("hello");
    for _ in 0..3 {
        a.append_turn(&c.id, FX.bodies.medium);
    }

    let first_connect = start_pair(&mut a, &mut b).await;
    eprintln!("first connect (loopback, static addrs): {first_connect:?}");
    converge(&a, &b, 4, T.timeout()).await;

    // Live: a commit after the session is up.
    let t = a.append_turn(&c.id, FX.bodies.medium);
    converge(&a, &b, 5, T.timeout()).await;
    assert_eq!(b.store.turns(&c.id).unwrap().last().unwrap(), &t);
    assert_eq!(b.store.conversation(&c.id).unwrap().unwrap().title, "hello");

    let aid = a.id.clone();
    wait_until("B reports a path to A", T.short_timeout(), || {
        b.peer(&aid).is_some_and(|p| p.path.is_some())
    })
    .await;
    let on_b = b.peer(&a.id).unwrap();
    assert_eq!(on_b.state, PeerState::Connected);
    assert_eq!(on_b.name.as_deref(), Some("A"));
    assert_eq!(on_b.records_received, 5);
    assert!(on_b.last_sync_ms.is_some());
    let path = on_b.path.expect("a selected path while connected");
    assert_eq!(path.kind, PeerPathKind::Direct);
    let path_addr: SocketAddr = path.addr.parse().unwrap();
    assert_eq!(path_addr.ip(), FX.bind.ip(), "{path:?}");

    let on_a = a.peer(&b.id).unwrap();
    assert_eq!(on_a.name.as_deref(), Some("B"));
    assert_eq!(on_a.records_sent, 5);
    assert_eq!(on_a.records_received, 0);

    a.stop().await;
    b.stop().await;
    assert_intact(&[&a, &b]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_directions_without_echo() {
    let mut a = Host::new("A");
    let mut b = Host::new("B");
    let ca = a.new_conversation("from A");
    a.append_turn(&ca.id, FX.bodies.small);
    let cb = b.new_conversation("from B");
    b.append_turn(&cb.id, FX.bodies.small);
    b.append_turn(&cb.id, FX.bodies.small);

    start_pair(&mut a, &mut b).await;
    converge(&a, &b, 5, T.timeout()).await;

    // Live in both directions, interleaved.
    for _ in 0..5 {
        a.append_turn(&cb.id, FX.bodies.small);
        b.append_turn(&ca.id, FX.bodies.small);
    }
    converge(&a, &b, 15, T.timeout()).await;
    assert_eq!(
        a.store.turns(&ca.id).unwrap(),
        b.store.turns(&ca.id).unwrap()
    );
    assert_eq!(
        a.store.turns(&cb.id).unwrap(),
        b.store.turns(&cb.id).unwrap()
    );

    // No echo: each host sent exactly its own records and received exactly the other's.
    let (on_a, on_b) = (a.peer(&b.id).unwrap(), b.peer(&a.id).unwrap());
    assert_eq!(on_a.records_sent, a.origin_count(&a.id));
    assert_eq!(on_b.records_sent, b.origin_count(&b.id));
    assert_eq!(on_a.records_received, b.origin_count(&b.id));
    assert_eq!(on_b.records_received, a.origin_count(&a.id));

    a.stop().await;
    b.stop().await;
    assert_intact(&[&a, &b]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn restarted_host_catches_up_as_dialer_and_as_acceptor() {
    // keys[0] has the lower ID, so it dials. Restart the dialer, then the acceptor.
    for restart_dialer in [true, false] {
        let keys = sorted_keys(2);
        let mut dialer = Host::with_key("D", keys[0].clone());
        let mut acceptor = Host::with_key("E", keys[1].clone());
        let c = dialer.new_conversation("restart");
        start_pair(&mut dialer, &mut acceptor).await;
        converge(&dialer, &acceptor, 1, T.timeout()).await;

        let (stays, restarts) = if restart_dialer {
            (&mut acceptor, &mut dialer)
        } else {
            (&mut dialer, &mut acceptor)
        };
        restarts.stop().await;
        let rid = restarts.id.clone();
        wait_until("the survivor sees the peer go", T.timeout(), || {
            !stays.connected_to(&rid)
        })
        .await;

        // Appended while the peer is down.
        for _ in 0..10 {
            stays.append_turn(&c.id, FX.bodies.offline);
        }
        assert_eq!(restarts.count(), 1);

        // Restart on a new ephemeral port with the same key and data.
        restarts.start(&[&stays.id]).await;
        introduce(stays, restarts);
        converge(stays, restarts, 11, T.sync()).await;
        assert_eq!(
            restarts.store.turns(&c.id).unwrap(),
            stays.store.turns(&c.id).unwrap()
        );

        // And the restarted host's own new records flow back.
        restarts.append_turn(&c.id, FX.bodies.small);
        converge(stays, restarts, 12, T.timeout()).await;

        dialer.stop().await;
        acceptor.stop().await;
        assert_intact(&[&dialer, &acceptor]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_offline_backlogs_on_both_sides_converge() {
    let (n, body) = (FX.large_backlog.records, FX.large_backlog.body);
    let mut a = Host::new("A");
    let mut b = Host::new("B");

    let t0 = Instant::now();
    let (sa, sb, aid, bid) = (a.store.clone(), b.store.clone(), a.id.clone(), b.id.clone());
    let ca = a.new_conversation("A backlog");
    let cb = b.new_conversation("B backlog");
    let (ca_id, cb_id) = (ca.id.clone(), cb.id.clone());
    let fill_a = tokio::task::spawn_blocking(move || {
        for _ in 1..n {
            append_turn(&sa, &aid, &ca_id, body);
        }
    });
    let fill_b = tokio::task::spawn_blocking(move || {
        for _ in 1..n {
            append_turn(&sb, &bid, &cb_id, body);
        }
    });
    fill_a.await.unwrap();
    fill_b.await.unwrap();
    eprintln!("offline append of 2 × {n} records: {:?}", t0.elapsed());
    assert_eq!((a.count(), b.count()), (n as u64, n as u64));

    let t0 = Instant::now();
    start_pair(&mut a, &mut b).await;
    converge(&a, &b, 2 * n as u64, T.sync()).await;
    eprintln!(
        "2 × {n} × {body} B backlogs converged in {:?} (from start)",
        t0.elapsed()
    );
    assert_eq!(a.store.turns(&ca.id).unwrap().len(), n - 1);
    assert_eq!(b.store.turns(&ca.id).unwrap().len(), n - 1);
    assert_eq!(
        a.store.turns(&cb.id).unwrap(),
        b.store.turns(&cb.id).unwrap()
    );

    let (on_a, on_b) = (a.peer(&b.id).unwrap(), b.peer(&a.id).unwrap());
    assert_eq!(on_a.records_sent, n as u64);
    assert_eq!(on_b.records_sent, n as u64);

    a.stop().await;
    b.stop().await;
    assert_intact(&[&a, &b]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_not_on_the_allowlist_is_refused() {
    // The stranger has the lowest ID so it is the one that dials.
    let keys = sorted_keys(2);
    let mut stranger = Host::with_key("S", keys[0].clone());
    let mut a = Host::with_key("A", keys[1].clone());
    let c = a.new_conversation("private");
    a.append_turn(&c.id, FX.bodies.small);
    let cs = stranger.new_conversation("pushy");
    stranger.append_turn(&cs.id, FX.bodies.small);

    a.start(&[]).await; // allowlists nobody
    stranger.start(&[&a.id]).await;
    introduce(&a, &stranger);

    let aid = a.id.clone();
    wait_until("the stranger's dial is refused", T.timeout(), || {
        stranger
            .peer(&aid)
            .and_then(|p| p.last_error)
            .is_some_and(|e| e.contains("not allowlisted"))
    })
    .await;
    // Give it a few more attempts; nothing may ever flow either way.
    tokio::time::sleep(T.settle()).await;
    let p = stranger.peer(&a.id).unwrap();
    assert_ne!(p.state, PeerState::Connected);
    assert_eq!((p.records_sent, p.records_received), (0, 0));
    assert_eq!(a.count(), 2);
    assert_eq!(stranger.count(), 2);
    assert!(a.sync().peers().borrow().is_empty());

    a.stop().await;
    stranger.stop().await;
    assert_intact(&[&a, &stranger]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn remove_peer_closes_the_session() {
    // Remove on each side in turn: the dialer and the acceptor.
    for remove_on_dialer in [true, false] {
        let keys = sorted_keys(2);
        let mut dialer = Host::with_key("D", keys[0].clone());
        let mut acceptor = Host::with_key("E", keys[1].clone());
        let c = dialer.new_conversation("soon removed");
        start_pair(&mut dialer, &mut acceptor).await;
        converge(&dialer, &acceptor, 1, T.timeout()).await;

        let (remover, other) = if remove_on_dialer {
            (&dialer, &acceptor)
        } else {
            (&acceptor, &dialer)
        };
        remover.sync().remove_peer(&other.id);
        assert!(remover.peer(&other.id).is_none());
        assert!(remover.sync().peers().borrow().is_empty());
        let rid = remover.id.clone();
        wait_until(
            "the other side sees the connection close",
            T.short_timeout(),
            || !other.connected_to(&rid),
        )
        .await;

        // Nothing flows any more, in either direction.
        remover.append_turn(&c.id, FX.bodies.small);
        other.append_turn(&c.id, FX.bodies.small);
        tokio::time::sleep(T.settle()).await;
        assert!(!other.connected_to(&rid));
        assert_eq!((remover.count(), other.count()), (2, 2));

        // Allowlisting again resumes from the cursors.
        remover.sync().add_peer(&other.id).unwrap();
        converge(remover, other, 3, T.timeout()).await;

        dialer.stop().await;
        acceptor.stop().await;
        assert_intact(&[&dialer, &acceptor]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_appends_to_the_same_conversation_converge() {
    let scenario = &FX.concurrent;
    let per_host = scenario.per_host;
    let mut a = Host::new("A");
    let mut b = Host::new("B");
    let c = a.new_conversation("shared");
    start_pair(&mut a, &mut b).await;
    converge(&a, &b, 1, T.timeout()).await;

    // Both hosts append to the same conversation at the same time, while receiving live.
    let writer = |store: Arc<Store>, origin: String, conv: String| {
        tokio::task::spawn_blocking(move || {
            for i in 0..per_host {
                append_turn(&store, &origin, &conv, scenario.base_body + i);
                if i % scenario.pause_every == 0 {
                    std::thread::sleep(scenario.pause);
                }
            }
        })
    };
    let wa = writer(a.store.clone(), a.id.clone(), c.id.clone());
    let wb = writer(b.store.clone(), b.id.clone(), c.id.clone());
    wa.await.unwrap();
    wb.await.unwrap();

    let total = 1 + 2 * per_host as u64;
    converge(&a, &b, total, T.sync()).await;
    let (ta, tb) = (a.store.turns(&c.id).unwrap(), b.store.turns(&c.id).unwrap());
    assert_eq!(ta.len(), 2 * per_host);
    assert_eq!(ta, tb);
    assert_eq!(
        a.store.turn_ids(&c.id).unwrap(),
        b.store.turn_ids(&c.id).unwrap()
    );
    let rows_a = a.store.conversations().unwrap();
    assert_eq!(rows_a, b.store.conversations().unwrap());
    assert_eq!(rows_a[0].turn_count, 2 * per_host as u64);

    // No echo.
    let (on_a, on_b) = (a.peer(&b.id).unwrap(), b.peer(&a.id).unwrap());
    assert_eq!(on_a.records_sent, 1 + per_host as u64);
    assert_eq!(on_b.records_sent, per_host as u64);

    a.stop().await;
    b.stop().await;
    assert_intact(&[&a, &b]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_connection_mid_backlog_resumes_without_duplicates() {
    let scenario = &FX.dropped_backlog;
    let (n, body) = (scenario.records, scenario.body);
    // Drop on each side in turn: the receiving host is the dialer, then the acceptor.
    for receiver_dials in [true, false] {
        let keys = sorted_keys(2);
        let (rk, sk) = if receiver_dials {
            (keys[0].clone(), keys[1].clone())
        } else {
            (keys[1].clone(), keys[0].clone())
        };
        let mut sender = Host::with_key("S", sk);
        let mut receiver = Host::with_key("R", rk);
        let c = sender.new_conversation("big");
        let (store, sid, cid) = (sender.store.clone(), sender.id.clone(), c.id.clone());
        tokio::task::spawn_blocking(move || {
            for _ in 1..n {
                append_turn(&store, &sid, &cid, body);
            }
        })
        .await
        .unwrap();

        start_pair(&mut sender, &mut receiver).await;
        wait_until_every(
            "part of the backlog arrives",
            T.sync(),
            T.except(&scenario.timing).poll(),
            || receiver.count() >= scenario.partial,
        )
        .await;

        // Drop the connection from the receiving side mid-backlog.
        receiver.sync().remove_peer(&sender.id);
        let rid = receiver.id.clone();
        wait_until("the sender's session ends", T.short_timeout(), || {
            !sender.connected_to(&rid)
        })
        .await;
        let at_drop = receiver.count();
        assert!(
            at_drop < n as u64,
            "the backlog finished before the drop ({at_drop})"
        );

        receiver.sync().add_peer(&sender.id).unwrap();
        converge(&sender, &receiver, n as u64, T.sync()).await;
        assert_eq!(receiver.store.turns(&c.id).unwrap().len(), n - 1);
        // The new session started from the receiver's durable cursor: it inserted exactly the rest.
        let after = receiver.peer(&sender.id).unwrap();
        assert!(after.records_received <= n as u64 - at_drop);

        sender.stop().await;
        receiver.stop().await;
        assert_intact(&[&sender, &receiver]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn add_peer_validates_ids_and_status_lists_every_allowlisted_peer() {
    let mut a = Host::new("A");
    a.start(&[]).await;
    assert!(a.sync().add_peer("not a host id").is_err());
    assert!(a.sync().add_peer(&a.id).is_err(), "own id");
    assert!(a.sync().add_static_addrs("nope", &[]).is_err());

    let other = host_id(&SecretKey::generate());
    a.sync().add_peer(&other).unwrap();
    a.sync().add_peer(&other).unwrap(); // no-op
    let peers = a.sync().peers().borrow().clone();
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].id, other);
    assert_ne!(peers[0].state, PeerState::Connected);
    a.sync().remove_peer(&other);
    a.sync().remove_peer(&other); // no-op
    assert!(a.sync().peers().borrow().is_empty());
    a.stop().await;

    // Disabled: no endpoint, nothing bound, still answers.
    let key = SecretKey::generate();
    let disabled = SyncService::start(
        key.clone(),
        a.store.clone(),
        SyncConfig::disabled(),
        LogSink::discard(),
    )
    .await
    .unwrap();
    assert_eq!(disabled.host_id(), host_id(&key));
    assert!(disabled.bound_addrs().is_empty());
    disabled.shutdown().await;
}

/// `start` with initial `static_addrs` (the `--peer-addr` path) needs no `add_static_addrs`.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn static_addrs_from_config_are_used() {
    let mut a = Host::new("A");
    let b = Host::new("B");
    a.new_conversation("hi");
    a.start(&[&b.id]).await;

    let mut config = SyncConfig::local_test("B");
    config.bind_addr = Some(FX.bind);
    config.peers = vec![a.id.clone()];
    config.static_addrs = BTreeMap::from([(a.id.clone(), a.sync().bound_addrs())]);
    let svc_b = SyncService::start(b.key.clone(), b.store.clone(), config, LogSink::discard())
        .await
        .unwrap();
    a.sync()
        .add_static_addrs(&b.id, &svc_b.bound_addrs())
        .unwrap();
    wait_until("B receives A's record", T.timeout(), || b.count() == 1).await;
    svc_b.shutdown().await;
    a.stop().await;
    assert_intact(&[&a, &b]);
}

/// The engine elects a scheduler only after each peer echoes its offer, and trusts that echo to
/// mean the peer has also sent everything it had written, including a dispatch it started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scheduler_offer_arrives_after_the_records_written_before_it() {
    let mut a = Host::new("A");
    let mut b = Host::new("B");
    start_pair(&mut a, &mut b).await;
    let (aid, bid) = (a.id.clone(), b.id.clone());
    let scenario = &FX.scheduler;
    let offer = |generation: String, seen: &[(&str, &str)]| SchedulerOffer {
        open_since_ms: scenario.open_since_ms,
        rank: Some(HostRank {
            plugged_in: true,
            enough_memory: true,
            connectivity: Connectivity::Ethernet,
            compute: scenario.compute,
        }),
        extended_rank: true,
        selected_host: Some(aid.clone()),
        generation,
        seen: seen
            .iter()
            .map(|(host, generation)| (host.to_string(), generation.to_string()))
            .collect(),
    };
    let generation_seen = |by: &Host| {
        let peers = by.sync().scheduler_peers();
        peers
            .first()
            .and_then(|(_, offer)| Some(offer.as_ref()?.generation.clone()))
    };
    // A connected peer that has not made an offer is listed without one, which holds an
    // election back.
    assert_eq!(b.sync().scheduler_peers(), [(aid.clone(), None)]);

    let chat = a.new_conversation("backlog");
    for round in 0..scenario.rounds {
        for _ in 0..scenario.turns_per_round {
            a.append_turn(&chat.id, scenario.body);
        }
        let written = a.origin_count(&aid);
        let generation = offer_generation(round);
        a.sync().advertise_scheduler(offer(generation.clone(), &[]));
        wait_until("B sees A's offer", T.timeout(), || {
            generation_seen(&b).as_ref() == Some(&generation)
        })
        .await;
        assert!(
            b.origin_count(&aid) >= written,
            "round {round}: the offer overtook {} records",
            written - b.origin_count(&aid)
        );
    }

    let last = offer_generation(scenario.rounds - 1);
    let echo = offer(scenario.echo_generation.clone(), &[(&aid, &last)]);
    b.sync().advertise_scheduler(echo.clone());
    wait_until("A sees B's echo", T.timeout(), || {
        a.sync().scheduler_peers() == [(bid.clone(), Some(echo.clone()))]
    })
    .await;

    // A peer that goes away takes its vote with it, and a returning one must offer again.
    b.stop().await;
    wait_until("A drops B's offer", T.timeout(), || {
        a.sync().scheduler_peers().is_empty()
    })
    .await;
    b.start(&[&aid]).await;
    introduce(&a, &b);
    wait_until("A and B reconnect", T.timeout(), || {
        a.connected_to(&bid) && b.connected_to(&aid)
    })
    .await;
    assert_eq!(a.sync().scheduler_peers(), [(bid.clone(), None)]);
    assert_intact(&[&a, &b]);
}
