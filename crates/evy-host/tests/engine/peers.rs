//! Peers: saved, set at launch, and sharing turns between two hosts.

use evy_host::api::{StartRequest, StoreName};

use super::start::Window;
use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peers_are_saved_and_applied_live() {
    let tmp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new(tmp.path());
    let dir = tmp.path().join(&FX.layout.host);
    let me = key_id(&dir);
    let [p1, p2, _] = &FX.layout.peers;
    let peer1 = key_id(&tmp.path().join(p1));
    let peer2 = key_id(&tmp.path().join(p2));
    let opts = || Opts::synced(&FX.hosts.a);
    let mut host = Host::ready(&dir, &fakes, opts()).await;

    host.send(Command::AddPeer(peer1.clone()));
    host.send(Command::AddPeer(peer2.clone()));
    host.wait_snap("peers listed", |s| s.peers.len() == 2).await;
    host.send(Command::AddPeer(FX.invalid_peer_ids.garbage.clone()));
    host.wait_logged("peer not added").await;
    host.send(Command::AddPeer(FX.invalid_peer_ids.blank.clone()));
    host.send(Command::AddPeer(me.clone()));
    host.wait_logged("own ID").await;

    host.send(Command::RemovePeer(peer1.clone()));
    let snap = host.wait_snap("peer removed", |s| s.peers.len() == 1).await;
    assert_eq!(snap.peers[0].id, peer2);
    assert_eq!(saved_computers(&dir), [peer2.as_str()]);
    host.shutdown().await;
    drop(host);

    let mut host = Host::ready(&dir, &fakes, opts()).await;
    let snap = host.wait_snap("saved peer", |s| s.peers.len() == 1).await;
    assert_eq!(snap.peers[0].id, peer2);
    host.shutdown().await;
}

/// `computers` in the `local.json` of the host in `dir`.
fn saved_computers(dir: &Path) -> Vec<String> {
    let file = std::fs::read(DataLayout::new(dir).local_file()).unwrap();
    let local: Value = serde_json::from_slice(&file).unwrap();
    serde_json::from_value(local["computers"].clone()).unwrap()
}

/// Writes a `local.json` with `computers` for a host that never ran.
fn save_computers(dir: &Path, computers: &Value) {
    let local = json!({"stores": {}, "drafts": [], "holds": [], "computers": computers});
    std::fs::write(DataLayout::new(dir).local_file(), local.to_string()).unwrap();
}

/// The list is in `local.json`, so one that cannot be saved is a failure of the data folder.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_computer_that_cannot_be_saved_stops_evy() {
    let fixture = HostFixture::new();
    let peer = key_id(&fixture.dir.with_file_name(&FX.layout.peers[0]));
    let mut host = fixture.ready().await;
    let path = DataLayout::new(fixture.dir.canonicalize().unwrap()).local_file();
    std::fs::create_dir(path.with_extension("json.tmp")).unwrap();
    host.send(Command::AddPeer(peer));
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::DataFolder, "{failure}");
    assert_eq!(failure.path, Some(path));
    assert!(saved_computers(&fixture.dir).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_unreadable_list_of_my_computers_stops_evy() {
    for computers in [json!("none"), json!([&FX.invalid_peer_ids.garbage])] {
        let fixture = HostFixture::new();
        std::fs::create_dir_all(&fixture.dir).unwrap();
        save_computers(&fixture.dir, &computers);
        let failure = refused(&fixture, Opts::default());
        assert_eq!(failure.part, StartPart::DataFolder, "{failure}");
        let named = format!("{:?} {}", failure.path, failure.error);
        assert!(named.contains("local.json"), "{named}");
    }
}

/// The failure says which one, whether it is an id or the id of an address.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_bad_pinned_computer_fails_the_start() {
    let bad = &FX.invalid_peer_ids.garbage;
    for by_address in [false, true] {
        let fixture = HostFixture::new();
        let mut opts = Opts::default();
        if by_address {
            opts.peer_addrs = BTreeMap::from([(bad.clone(), Vec::new())]);
        } else {
            opts.peers = vec![bad.clone()];
        }
        let failure = refused(&fixture, opts);
        assert_eq!(failure.part, StartPart::Settings, "{failure}");
        assert!(failure.error.contains(bad), "{failure}");
    }
}

fn refused(fixture: &HostFixture, opts: Opts) -> StartFailure {
    let started = Host::try_start(&fixture.dir, &fixture.fakes, opts);
    started.err().expect("EVY started")
}

/// A peer named at launch stays: removing it is refused, because it would be back on the next
/// start. A peer the owner added beside it is removed as usual.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_set_at_launch_cannot_be_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new(tmp.path());
    let [p1, p2, _] = &FX.layout.peers;
    let pinned = key_id(&tmp.path().join(p1));
    let added = key_id(&tmp.path().join(p2));
    let dir = tmp.path().join(&FX.layout.host);
    let mut host = Host::ready(
        &dir,
        &fakes,
        Opts {
            peers: vec![pinned.clone()],
            ..Opts::synced(&FX.hosts.a)
        },
    )
    .await;
    host.send(Command::AddPeer(added.clone()));
    host.wait_snap("both peers listed", |s| s.peers.len() == 2)
        .await;

    host.send(Command::RemovePeer(pinned.clone()));
    host.wait_logged("was set when EVY started").await;
    host.send(Command::RemovePeer(added));
    let snap = host
        .wait_snap("the added peer is gone", |s| s.peers.len() == 1)
        .await;
    assert_eq!(snap.peers[0].id, pinned);
    assert!(saved_computers(&dir).is_empty());
    host.shutdown().await;
}

/// Its port is taken, or the file its addresses go to cannot be written.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn sync_that_cannot_start_stops_evy() {
    for part in [StartPart::Sync, StartPart::DataFolder] {
        let fixture = HostFixture::new();
        let mut opts = Opts::synced(&FX.hosts.a);
        let taken = std::net::UdpSocket::bind(opts.sync.bind_addr.unwrap()).unwrap();
        let mut path = None;
        if part == StartPart::Sync {
            opts.sync.bind_addr = Some(taken.local_addr().unwrap());
        } else {
            std::fs::create_dir_all(&fixture.dir).unwrap();
            let addresses = DataLayout::new(fixture.dir.canonicalize().unwrap()).sync_addr();
            std::fs::create_dir(&addresses).unwrap();
            path = Some(addresses);
        }
        let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
        let failure = host.failure().await;
        assert_eq!((failure.part, &failure.path), (part, &path), "{failure}");
        assert_eq!(fixture.fakes.pi.starts(), 0, "no runtime was started");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_closed_sync_status_stops_evy() {
    let fixture = HostFixture::new();
    let (status, read) = watch::channel(Vec::new());
    let hooks = EngineHooks {
        sync_status: Some(read),
        ..EngineHooks::default()
    };
    let opts = Opts {
        hooks,
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    drop(status);
    let failure = host.failure().await;
    assert_eq!(failure.part, StartPart::Sync, "{failure}");
}

/// `--peer` / `--peer-addr` merged with a peer saved earlier by `AddPeer`: each id once, and both
/// the saved peer (it dials us) and the addressed peer (we dial it) actually sync a turn.
#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn cli_peers_merge_with_a_saved_peer_once_and_both_connect() {
    let tmp = tempfile::tempdir().unwrap();
    let mut dirs: Vec<PathBuf> = (0..3)
        .map(|i| {
            tmp.path()
                .join(fill(&FX.layout.cli_host, &[("i", &i.to_string())]))
        })
        .collect();
    dirs.sort_by_key(|d| key_id(d));
    // Lowest id dials; highest is dialed. The host under test sits in the middle.
    let (dir_s, dir_a, dir_c) = (&dirs[0], &dirs[1], &dirs[2]);
    let (id_s, id_a, id_c) = (key_id(dir_s), key_id(dir_a), key_id(dir_c));
    assert!(id_s < id_a && id_a < id_c);

    let names = &FX.layout.cli_fakes;
    let fakes_a = Fakes::new(&tmp.path().join(&names.a));
    let fakes_s = Fakes::new(&tmp.path().join(&names.s));
    let fakes_c = Fakes::new(&tmp.path().join(&names.c));

    save_computers(dir_a, &json!([id_s]));

    let mut c = Host::ready(
        dir_c,
        &fakes_c,
        Opts {
            peers: vec![id_a.clone()],
            ..Opts::synced(&FX.hosts.c)
        },
    )
    .await;
    let c_addrs = read_sync_addrs(dir_c);

    // S is repeated on the command line (already saved) and must still appear once.
    let mut a = Host::ready(
        dir_a,
        &fakes_a,
        Opts {
            peers: vec![id_s.clone(), id_c.clone(), id_s.clone()],
            peer_addrs: BTreeMap::from([(id_c.clone(), c_addrs)]),
            ..Opts::synced(&FX.hosts.a)
        },
    )
    .await;
    let a_addrs = read_sync_addrs(dir_a);

    let mut s = Host::ready(
        dir_s,
        &fakes_s,
        Opts {
            peers: vec![id_a.clone()],
            peer_addrs: BTreeMap::from([(id_a.clone(), a_addrs)]),
            ..Opts::synced(&FX.hosts.s)
        },
    )
    .await;

    let snap = a
        .wait_snap("both peers connected, each once", |p| {
            p.peers.len() == 2
                && p.peers
                    .iter()
                    .all(|peer| peer.state == PeerState::Connected)
        })
        .await;
    let mut listed: Vec<&str> = snap.peers.iter().map(|p| p.id.as_str()).collect();
    listed.sort_unstable();
    let mut expect = vec![id_s.as_str(), id_c.as_str()];
    expect.sort_unstable();
    assert_eq!(listed, expect);
    s.wait_snap("saved peer's dial connected", |p| {
        p.peers
            .iter()
            .any(|peer| peer.id == id_a && peer.state == PeerState::Connected)
    })
    .await;
    c.wait_snap("addressed peer accepted our dial", |p| {
        p.peers
            .iter()
            .any(|peer| peer.id == id_a && peer.state == PeerState::Connected)
    })
    .await;

    assert_eq!(saved_computers(dir_a), [id_s.as_str()]);

    let told = a.prompt(None, &FX.prompts.greeting).await;
    let conv = told.conversation_id.clone();
    wait_until("saved peer has the turn", || {
        s.store.turns(&conv).unwrap().len() == 1
    })
    .await;
    wait_until("addressed peer has the turn", || {
        c.store.turns(&conv).unwrap().len() == 1
    })
    .await;
    assert_eq!(s.store.turns(&conv).unwrap(), a.store.turns(&conv).unwrap());
    assert_eq!(c.store.turns(&conv).unwrap(), a.store.turns(&conv).unwrap());

    a.shutdown().await;
    s.shutdown().await;
    c.shutdown().await;
    for dir in [dir_s, dir_a, dir_c] {
        assert_intact(dir);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_synced_engines_share_turns_and_continue_on_the_other_runtime() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut a, mut b, fakes_a, fakes_b, dir_a, dir_b) = synced_pair(tmp.path(), None, None).await;

    let told = a.prompt(None, &FX.recall.code.plant).await;
    assert_eq!(told.runtime, RuntimeKind::Pi);
    let conv = told.conversation_id.clone();
    b.wait_event(|e| matches!(e, Event::StoreChanged)).await;
    wait_until("B has A's turn", || {
        b.store.turns(&conv).unwrap().len() == 1
    })
    .await;
    assert_eq!(b.store.turns(&conv).unwrap(), a.store.turns(&conv).unwrap());
    assert_eq!(
        b.store.conversations().unwrap()[0].title,
        FX.recall.code.plant
    );

    let recalled = b.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(recalled.runtime, RuntimeKind::Hermes);
    assert_eq!(recalled.ok(), FX.recall.code.answer);
    assert_eq!(fakes_b.hermes.imports().len(), 1);
    wait_until("A has B's turn", || {
        a.store.turns(&conv).unwrap().len() == 2
    })
    .await;

    a.send_prompt(Some(&conv), &FX.recall.pet.plant);
    b.send_prompt(Some(&conv), &FX.recall.car.plant);
    let (ca, _) = a.wait_started().await;
    let (cb, _) = b.wait_started().await;
    a.finish(&ca).await.ok();
    b.finish(&cb).await.ok();
    wait_until("both converge", || {
        let (ta, tb) = (a.turn_ids(&conv), b.turn_ids(&conv));
        ta.len() == 4 && ta == tb
    })
    .await;
    assert_eq!(a.store.turns(&conv).unwrap(), b.store.turns(&conv).unwrap());

    // A's next prompt sees B's turns (its session missed them, so it re-imports in order).
    let reply = a.prompt(Some(&conv), &FX.recall.car.ask).await;
    assert_eq!(reply.ok(), FX.recall.car.answer);
    let last = fakes_a.pi.imports().pop().unwrap();
    assert_eq!(ids(&last.turns), b.turn_ids(&conv)[..4].to_vec());

    a.shutdown().await;
    b.shutdown().await;
    assert_eq!(fakes_a.pi.stops(), 1);
    assert_eq!(fakes_b.hermes.stops(), 1);
    lock_released(&dir_a, "A's lock released").await;
    lock_released(&dir_b, "B's lock released").await;
    assert_intact(&dir_a);
    assert_intact(&dir_b);
}

/// B sends a turn that A cannot store. A does not ask for it again and again: it stops.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_that_cannot_be_stored_stops_evy() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut a, mut b, _, _, dir_a, _) = synced_pair(tmp.path(), None, None).await;
    let db = DataLayout::new(dir_a.canonicalize().unwrap()).db();
    let fault = WriteFault::on(&db, "turns", &[Write::Insert]);
    b.plant().await;
    let failure = a.failure().await;
    assert_eq!(failure.part, StartPart::ChatStore, "{failure}");
    assert_eq!(failure.path, Some(db));
    assert!(failure.error.contains(faults::MESSAGE), "{failure}");
    drop(fault);
    b.shutdown().await;
}

/// B sends a record whose id A has already: that ends the session, and A's store works.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_record_that_is_refused_does_not_stop_evy() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut a, mut b, _, _, dir_a, dir_b) = synced_pair(tmp.path(), None, None).await;
    let taken = "taken";
    let db = rusqlite::Connection::open(DataLayout::new(&dir_a).db()).unwrap();
    db.execute(
        "INSERT INTO records(id, origin, seq, kind, body) VALUES (?1, 'elsewhere', 1, 'turn', '{}')",
        [taken],
    )
    .unwrap();
    let body = json!({"id": taken, "title": taken, "created_at_ms": 1});
    (b.store
        .append_local(&key_id(&dir_b), RecordKind::Conversation, taken, body))
    .unwrap();
    a.wait_logged(&format!("storing record {taken}")).await;
    a.plant().await;
    a.shutdown().await;
    b.shutdown().await;
}

/// Starts the host in `dir` with a new chat history, without sync, and stops it after `work`.
async fn start_fresh_offline(dir: &Path, fakes: &Fakes, work: impl AsyncFnOnce(&mut Host)) {
    let mut window = Window::offline(dir, fakes);
    window.ask(StartRequest::StartFresh(StoreName::Chat));
    let mut host = window.host().await;
    work(&mut host).await;
    host.shutdown().await;
    drop((host, window));
    lock_released(dir, "the starter's lock").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_new_chat_history_gives_this_computer_a_new_id() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let before = host.snap().host_id;
    host.shutdown().await;
    drop(host);
    let key = std::fs::read(fixture.dir.join("secret.key")).unwrap();

    let mut after = String::new();
    start_fresh_offline(&fixture.dir, &fixture.fakes, async |host| {
        after = host.snap().host_id;
    })
    .await;
    assert_ne!(after, before);
    assert_eq!(key_id(&fixture.dir), after);
    let moved = (std::fs::read_dir(&fixture.dir).unwrap())
        .map(|entry| entry.unwrap().path())
        .find(|path| path.to_str().unwrap().contains("secret.key.broken-"));
    assert_eq!(std::fs::read(moved.unwrap()).unwrap(), key);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_list_of_my_computers_survives_a_new_chat_history() {
    let fixture = HostFixture::new();
    let peer = key_id(&fixture.dir.with_file_name(&FX.layout.peers[0]));
    let mut host = fixture.ready().await;
    host.send(Command::AddPeer(peer.clone()));
    host.wait_snap("the peer is listed", |s| s.peers.len() == 1)
        .await;
    host.shutdown().await;
    drop(host);
    start_fresh_offline(&fixture.dir, &fixture.fakes, async |host| {
        let listed = host.wait_snap("the peer is still listed", |s| s.peers.len() == 1);
        assert_eq!(listed.await.peers[0].id, peer);
    })
    .await;
    assert_eq!(saved_computers(&fixture.dir), [peer]);
}

/// What this computer writes after its chat history was lost reaches a computer that holds its old
/// records, and the old conversations come back from there, once it is added under its new id.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn conversations_come_back_once_the_new_id_is_added() {
    let tmp = tempfile::tempdir().unwrap();
    let (mut a, mut b, fakes_a, _, dir_a, dir_b) = synced_pair(tmp.path(), None, None).await;
    let old_chat = a.plant().await;
    let has = |host: &Host, chat: &str| host.store.turns(chat).unwrap().len() == 1;
    wait_until("B has A's turn", || has(&b, &old_chat)).await;
    let old_id = a.snap().host_id;
    a.shutdown().await;
    b.shutdown().await;
    drop((a, b));

    let (mut new_chat, mut schedule) = (String::new(), String::new());
    start_fresh_offline(&dir_a, &fakes_a, async |host| {
        assert!(host.store.conversations().unwrap().is_empty());
        new_chat = host.plant().await;
        let now = now_ms();
        let due = now + FX.history.scheduled_due_in_ms;
        schedule = schedule_for(host, Frequency::Once, now, due).conversation_id;
    })
    .await;
    let new_id = key_id(&dir_a);

    // The pair allow each other by the ids they have now.
    let (x, y, _, _, dir_x, _) = synced_pair(tmp.path(), None, None).await;
    let (mut a, mut b) = if dir_x == dir_a { (x, y) } else { (y, x) };
    assert_eq!(a.snap().host_id, new_id);
    wait_until("B has all that A wrote since", || {
        let cursor = |host: &Host| host.store.cursors().unwrap().get(&new_id).copied();
        cursor(&b) == cursor(&a) && cursor(&b).is_some()
    })
    .await;
    assert!(has(&b, &new_chat));
    assert!(b.store.conversation(&schedule).unwrap().is_some());
    wait_until("A has its old chat again", || has(&a, &old_chat)).await;
    assert_eq!(a.store.turn_rows(&old_chat).unwrap()[0].origin, old_id);
    a.shutdown().await;
    b.shutdown().await;
    assert_intact(&dir_a);
    assert_intact(&dir_b);
}

fn read_sync_addrs(dir: &Path) -> Vec<SocketAddr> {
    let text = std::fs::read_to_string(DataLayout::new(dir).sync_addr()).expect("sync.addr");
    let addrs: Vec<SocketAddr> = text.lines().map(|l| l.parse().unwrap()).collect();
    assert!(!addrs.is_empty(), "no sync address in {}", dir.display());
    addrs
}

/// Two engines on loopback, with these ranks.
pub(super) async fn synced_pair(
    tmp: &Path,
    rank_a: Option<HostRank>,
    rank_b: Option<HostRank>,
) -> (Host, Host, Fakes, Fakes, PathBuf, PathBuf) {
    let ranked = |host_rank| Opts {
        hooks: EngineHooks {
            host_rank,
            ..EngineHooks::default()
        },
        ..Opts::default()
    };
    Box::pin(synced_pair_of(tmp, ranked(rank_a), ranked(rank_b))).await
}

/// `opts` for B, which dials the A of `dir_a` at its `sync.addr`.
pub(super) fn dialing(dir_a: &Path, opts: Opts) -> Opts {
    let id_a = key_id(dir_a);
    Opts {
        name: &FX.hosts.b,
        sync: SyncConfig::local_test(&FX.hosts.b),
        runtime: Some(RuntimeKind::Hermes),
        peers: vec![id_a.clone()],
        peer_addrs: BTreeMap::from([(id_a, read_sync_addrs(dir_a))]),
        ..opts
    }
}

/// Two engines on loopback, A on Pi and B on Hermes. B has the lower ID, so B dials A.
pub(super) async fn synced_pair_of(
    tmp: &Path,
    opts_a: Opts,
    opts_b: Opts,
) -> (Host, Host, Fakes, Fakes, PathBuf, PathBuf) {
    let [host_1, host_2] = &FX.layout.pair_hosts;
    let (mut dir_a, mut dir_b) = (tmp.join(host_1), tmp.join(host_2));
    if key_id(&dir_b) > key_id(&dir_a) {
        std::mem::swap(&mut dir_a, &mut dir_b);
    }
    let (id_a, id_b) = (key_id(&dir_a), key_id(&dir_b));
    assert!(id_b < id_a);
    let [fake_a, fake_b] = &FX.layout.pair_fakes;
    let (fakes_a, fakes_b) = (Fakes::new(&tmp.join(fake_a)), Fakes::new(&tmp.join(fake_b)));

    let a = Host::ready(
        &dir_a,
        &fakes_a,
        Opts {
            name: &FX.hosts.a,
            sync: SyncConfig::local_test(&FX.hosts.a),
            runtime: Some(RuntimeKind::Pi),
            peers: vec![id_b.clone()],
            ..opts_a
        },
    )
    .await;
    let mut b = Host::ready(&dir_b, &fakes_b, dialing(&dir_a, opts_b)).await;
    b.wait_snap("B connected to A", |s| {
        s.peers
            .iter()
            .any(|p| p.id == id_a && p.state == PeerState::Connected)
    })
    .await;
    (a, b, fakes_a, fakes_b, dir_a, dir_b)
}
