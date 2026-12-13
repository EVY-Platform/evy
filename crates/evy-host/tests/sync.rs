//! Two `SyncService`s in one process, no relays, `static_addrs` on loopback (owner: Task 4).
//!
//! Every host has its own temp `Store` and secret key; addresses come from `bound_addrs()` and
//! are handed to the other side with `add_static_addrs`. Waits poll with timeouts.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use evy_host::api::{LogSink, PeerPathKind, PeerState, PeerStatus};
use evy_host::config::host_id;
use evy_host::record::{ConversationBody, Record, RecordKind, TurnBody, new_id, now_ms};
use evy_host::runtime::RuntimeKind;
use evy_host::store::Store;
use evy_host::sync::{SchedulerOffer, SchedulerRank, SyncConfig, SyncService};
use iroh::SecretKey;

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
        let db = dir.path().join("evy.db");
        let store = Arc::new(
            Store::open(&db, &evy_host::config::Settings::defaults().engine().store).unwrap(),
        );
        Host {
            name: name.into(),
            id: host_id(&key),
            key,
            _dir: dir,
            db,
            store,
            sync: None,
            settings: evy_host::config::Settings::defaults().sync().clone(),
        }
    }

    /// Start sync with `peers` allowlisted (no addresses yet; see [`introduce`]).
    async fn start(&mut self, peers: &[&str]) {
        assert!(self.sync.is_none(), "{} already started", self.name);
        let mut config = SyncConfig::local_test(self.name.clone());
        config.peers = peers.iter().map(|p| p.to_string()).collect();
        config.settings = self.settings.clone();
        let log = if std::env::var_os("EVY_SYNC_TEST_LOG").is_some() {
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
        assert!(addrs.iter().all(|a| a.ip().is_loopback()), "{addrs:?}");
        self.sync = Some(svc);
    }

    /// Shut sync down, then reopen the store from disk (a process restart).
    async fn stop(&mut self) {
        let svc = self.sync.take().expect("not started");
        let t0 = Instant::now();
        svc.shutdown().await;
        assert!(
            t0.elapsed() < Duration::from_secs(5),
            "shutdown took {:?}",
            t0.elapsed()
        );
        self.store = Arc::new(
            Store::open(
                &self.db,
                &evy_host::config::Settings::defaults().engine().store,
            )
            .unwrap(),
        );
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
        model: "qwen3.5:2b-mlx".into(),
        user_text: format!("question {id}"),
        assistant_text: "x".repeat(len),
        tool_activity: Vec::new(),
        scheduled: None,
        started_at_ms: now - 5,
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
    wait_until("A and B connect", Duration::from_secs(15), || {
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

async fn wait_until(what: &str, timeout: Duration, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + timeout;
    loop {
        if done() {
            return;
        }
        if Instant::now() > deadline {
            panic!("timed out after {timeout:?} waiting for: {what}");
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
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
    a.settings.page = 1;
    b.settings.page = 1;
    let c = a.new_conversation("paged");
    for _ in 0..5 {
        a.append_turn(&c.id, 100);
    }
    start_pair(&mut a, &mut b).await;
    converge(&a, &b, 6, Duration::from_secs(10)).await;
    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn records_from_a_reach_b_backlog_then_live() {
    let mut a = Host::new("A");
    let mut b = Host::new("B");
    let c = a.new_conversation("hello");
    for _ in 0..3 {
        a.append_turn(&c.id, 100);
    }

    let first_connect = start_pair(&mut a, &mut b).await;
    eprintln!("first connect (loopback, static addrs): {first_connect:?}");
    converge(&a, &b, 4, Duration::from_secs(10)).await;

    // Live: a commit after the session is up.
    let t = a.append_turn(&c.id, 100);
    converge(&a, &b, 5, Duration::from_secs(10)).await;
    assert_eq!(b.store.turns(&c.id).unwrap().last().unwrap(), &t);
    assert_eq!(b.store.conversation(&c.id).unwrap().unwrap().title, "hello");

    let aid = a.id.clone();
    wait_until("B reports a path to A", Duration::from_secs(5), || {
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
    assert!(path.addr.starts_with("127.0.0.1:"), "{path:?}");

    let on_a = a.peer(&b.id).unwrap();
    assert_eq!(on_a.name.as_deref(), Some("B"));
    assert_eq!(on_a.records_sent, 5);
    assert_eq!(on_a.records_received, 0);

    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn both_directions_without_echo() {
    let mut a = Host::new("A");
    let mut b = Host::new("B");
    let ca = a.new_conversation("from A");
    a.append_turn(&ca.id, 10);
    let cb = b.new_conversation("from B");
    b.append_turn(&cb.id, 10);
    b.append_turn(&cb.id, 10);

    start_pair(&mut a, &mut b).await;
    converge(&a, &b, 5, Duration::from_secs(10)).await;

    // Live in both directions, interleaved.
    for _ in 0..5 {
        a.append_turn(&cb.id, 10);
        b.append_turn(&ca.id, 10);
    }
    converge(&a, &b, 15, Duration::from_secs(10)).await;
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
        converge(&dialer, &acceptor, 1, Duration::from_secs(10)).await;

        let (stays, restarts) = if restart_dialer {
            (&mut acceptor, &mut dialer)
        } else {
            (&mut dialer, &mut acceptor)
        };
        restarts.stop().await;
        let rid = restarts.id.clone();
        wait_until(
            "the survivor sees the peer go",
            Duration::from_secs(10),
            || !stays.connected_to(&rid),
        )
        .await;

        // Appended while the peer is down.
        for _ in 0..10 {
            stays.append_turn(&c.id, 200);
        }
        assert_eq!(restarts.count(), 1);

        // Restart on a new ephemeral port with the same key and data.
        restarts.start(&[&stays.id]).await;
        introduce(stays, restarts);
        converge(stays, restarts, 11, Duration::from_secs(20)).await;
        assert_eq!(
            restarts.store.turns(&c.id).unwrap(),
            stays.store.turns(&c.id).unwrap()
        );

        // And the restarted host's own new records flow back.
        restarts.append_turn(&c.id, 10);
        converge(stays, restarts, 12, Duration::from_secs(10)).await;

        dialer.stop().await;
        acceptor.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn large_offline_backlogs_on_both_sides_converge() {
    const N: usize = 2000;
    const BODY: usize = 4 * 1024;
    let mut a = Host::new("A");
    let mut b = Host::new("B");

    let t0 = Instant::now();
    let (sa, sb, aid, bid) = (a.store.clone(), b.store.clone(), a.id.clone(), b.id.clone());
    let ca = a.new_conversation("A backlog");
    let cb = b.new_conversation("B backlog");
    let (ca_id, cb_id) = (ca.id.clone(), cb.id.clone());
    let fill_a = tokio::task::spawn_blocking(move || {
        for _ in 1..N {
            append_turn(&sa, &aid, &ca_id, BODY);
        }
    });
    let fill_b = tokio::task::spawn_blocking(move || {
        for _ in 1..N {
            append_turn(&sb, &bid, &cb_id, BODY);
        }
    });
    fill_a.await.unwrap();
    fill_b.await.unwrap();
    eprintln!("offline append of 2 × {N} records: {:?}", t0.elapsed());
    assert_eq!((a.count(), b.count()), (N as u64, N as u64));

    let t0 = Instant::now();
    start_pair(&mut a, &mut b).await;
    converge(&a, &b, 2 * N as u64, Duration::from_secs(30)).await;
    eprintln!(
        "2 × {N} × {BODY} B backlogs converged in {:?} (from start)",
        t0.elapsed()
    );
    assert_eq!(a.store.turns(&ca.id).unwrap().len(), N - 1);
    assert_eq!(b.store.turns(&ca.id).unwrap().len(), N - 1);
    assert_eq!(
        a.store.turns(&cb.id).unwrap(),
        b.store.turns(&cb.id).unwrap()
    );

    let (on_a, on_b) = (a.peer(&b.id).unwrap(), b.peer(&a.id).unwrap());
    assert_eq!(on_a.records_sent, N as u64);
    assert_eq!(on_b.records_sent, N as u64);

    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_not_on_the_allowlist_is_refused() {
    // The stranger has the lowest ID so it is the one that dials.
    let keys = sorted_keys(2);
    let mut stranger = Host::with_key("S", keys[0].clone());
    let mut a = Host::with_key("A", keys[1].clone());
    let c = a.new_conversation("private");
    a.append_turn(&c.id, 10);
    let cs = stranger.new_conversation("pushy");
    stranger.append_turn(&cs.id, 10);

    a.start(&[]).await; // allowlists nobody
    stranger.start(&[&a.id]).await;
    introduce(&a, &stranger);

    let aid = a.id.clone();
    wait_until(
        "the stranger's dial is refused",
        Duration::from_secs(10),
        || {
            stranger
                .peer(&aid)
                .and_then(|p| p.last_error)
                .is_some_and(|e| e.contains("not allowlisted"))
        },
    )
    .await;
    // Give it a few more attempts; nothing may ever flow either way.
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let p = stranger.peer(&a.id).unwrap();
    assert_ne!(p.state, PeerState::Connected);
    assert_eq!((p.records_sent, p.records_received), (0, 0));
    assert_eq!(a.count(), 2);
    assert_eq!(stranger.count(), 2);
    assert!(a.sync().peers().borrow().is_empty());

    a.stop().await;
    stranger.stop().await;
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
        converge(&dialer, &acceptor, 1, Duration::from_secs(10)).await;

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
            Duration::from_secs(5),
            || !other.connected_to(&rid),
        )
        .await;

        // Nothing flows any more, in either direction.
        remover.append_turn(&c.id, 10);
        other.append_turn(&c.id, 10);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!other.connected_to(&rid));
        assert_eq!((remover.count(), other.count()), (2, 2));

        // Allowlisting again resumes from the cursors.
        remover.sync().add_peer(&other.id).unwrap();
        converge(remover, other, 3, Duration::from_secs(15)).await;

        dialer.stop().await;
        acceptor.stop().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_appends_to_the_same_conversation_converge() {
    const PER_HOST: usize = 60;
    let mut a = Host::new("A");
    let mut b = Host::new("B");
    let c = a.new_conversation("shared");
    start_pair(&mut a, &mut b).await;
    converge(&a, &b, 1, Duration::from_secs(10)).await;

    // Both hosts append to the same conversation at the same time, while receiving live.
    let writer = |store: Arc<Store>, origin: String, conv: String| {
        tokio::task::spawn_blocking(move || {
            for i in 0..PER_HOST {
                append_turn(&store, &origin, &conv, 50 + i);
                if i % 3 == 0 {
                    std::thread::sleep(Duration::from_millis(2));
                }
            }
        })
    };
    let wa = writer(a.store.clone(), a.id.clone(), c.id.clone());
    let wb = writer(b.store.clone(), b.id.clone(), c.id.clone());
    wa.await.unwrap();
    wb.await.unwrap();

    let total = 1 + 2 * PER_HOST as u64;
    converge(&a, &b, total, Duration::from_secs(20)).await;
    let (ta, tb) = (a.store.turns(&c.id).unwrap(), b.store.turns(&c.id).unwrap());
    assert_eq!(ta.len(), 2 * PER_HOST);
    assert_eq!(ta, tb);
    assert_eq!(
        a.store.turn_ids(&c.id).unwrap(),
        b.store.turn_ids(&c.id).unwrap()
    );
    let rows_a = a.store.conversations().unwrap();
    assert_eq!(rows_a, b.store.conversations().unwrap());
    assert_eq!(rows_a[0].turn_count, 2 * PER_HOST as u64);

    // No echo.
    let (on_a, on_b) = (a.peer(&b.id).unwrap(), b.peer(&a.id).unwrap());
    assert_eq!(on_a.records_sent, 1 + PER_HOST as u64);
    assert_eq!(on_b.records_sent, PER_HOST as u64);

    a.stop().await;
    b.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn dropped_connection_mid_backlog_resumes_without_duplicates() {
    const N: usize = 3000;
    const BODY: usize = 4 * 1024;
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
            for _ in 1..N {
                append_turn(&store, &sid, &cid, BODY);
            }
        })
        .await
        .unwrap();

        start_pair(&mut sender, &mut receiver).await;
        wait_until(
            "part of the backlog arrives",
            Duration::from_secs(20),
            || receiver.count() >= 100,
        )
        .await;

        // Drop the connection from the receiving side mid-backlog.
        receiver.sync().remove_peer(&sender.id);
        let rid = receiver.id.clone();
        wait_until("the sender's session ends", Duration::from_secs(5), || {
            !sender.connected_to(&rid)
        })
        .await;
        let at_drop = receiver.count();
        assert!(
            at_drop < N as u64,
            "the backlog finished before the drop ({at_drop})"
        );

        receiver.sync().add_peer(&sender.id).unwrap();
        converge(&sender, &receiver, N as u64, Duration::from_secs(30)).await;
        assert_eq!(receiver.store.turns(&c.id).unwrap().len(), N - 1);
        // The new session started from the receiver's durable cursor: it inserted exactly the rest.
        let after = receiver.peer(&sender.id).unwrap();
        assert!(after.records_received <= N as u64 - at_drop);

        sender.stop().await;
        receiver.stop().await;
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
    config.peers = vec![a.id.clone()];
    config.static_addrs = BTreeMap::from([(a.id.clone(), a.sync().bound_addrs())]);
    let svc_b = SyncService::start(b.key.clone(), b.store.clone(), config, LogSink::discard())
        .await
        .unwrap();
    a.sync()
        .add_static_addrs(&b.id, &svc_b.bound_addrs())
        .unwrap();
    wait_until("B receives A's record", Duration::from_secs(10), || {
        b.count() == 1
    })
    .await;
    svc_b.shutdown().await;
    a.stop().await;
}

/// The engine elects a scheduler only after each peer echoes its offer, and trusts that echo to
/// mean the peer has also sent everything it had written, including a dispatch it started.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_scheduler_offer_arrives_after_the_records_written_before_it() {
    let mut a = Host::new("A");
    let mut b = Host::new("B");
    start_pair(&mut a, &mut b).await;
    let (aid, bid) = (a.id.clone(), b.id.clone());
    let offer = |generation: String, seen: &[(&str, &str)]| SchedulerOffer {
        open_since_ms: 1,
        rank: Some(SchedulerRank {
            plugged_in: true,
            enough_memory: true,
        }),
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
    for round in 0..20 {
        for _ in 0..25 {
            a.append_turn(&chat.id, 64);
        }
        let written = a.origin_count(&aid);
        let generation = format!("a{round}");
        a.sync().advertise_scheduler(offer(generation.clone(), &[]));
        wait_until("B sees A's offer", Duration::from_secs(10), || {
            generation_seen(&b).as_ref() == Some(&generation)
        })
        .await;
        assert!(
            b.origin_count(&aid) >= written,
            "round {round}: the offer overtook {} records",
            written - b.origin_count(&aid)
        );
    }

    let echo = offer("b0".into(), &[(&aid, "a19")]);
    b.sync().advertise_scheduler(echo.clone());
    wait_until("A sees B's echo", Duration::from_secs(10), || {
        a.sync().scheduler_peers() == [(bid.clone(), Some(echo.clone()))]
    })
    .await;

    // A peer that goes away takes its vote with it, and a returning one must offer again.
    b.stop().await;
    wait_until("A drops B's offer", Duration::from_secs(10), || {
        a.sync().scheduler_peers().is_empty()
    })
    .await;
    b.start(&[&aid]).await;
    introduce(&a, &b);
    wait_until("A and B reconnect", Duration::from_secs(15), || {
        a.connected_to(&bid) && b.connected_to(&aid)
    })
    .await;
    assert_eq!(a.sync().scheduler_peers(), [(bid.clone(), None)]);
}
