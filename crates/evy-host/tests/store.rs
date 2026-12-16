//! Store: record log, projections, settings, runtime sessions, commit feed. Origins, synthetic
//! turn contents and fault-injection SQL are test data in `config/fixtures/host/store.json`.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use evy_host::config::{DataLayout, Settings};
use evy_host::contracts::fill;
use evy_host::record::{ConversationBody, Record, RecordKind, TurnBody, max_body_bytes};
use evy_host::runtime::RuntimeKind;
use evy_host::store::{
    ConversationRow, InsertOutcome, RuntimeSession, Store, StoreCounts, settings_keys,
};
use proptest::prelude::*;
use proptest::sample::Index;
use proptest::test_runner::FileFailurePersistence;
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast::error::TryRecvError;

#[path = "support/integrity.rs"]
mod integrity;

/// `config/fixtures/host/store.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    identity: Identity,
    origins: Origins,
    turn: TurnFixture,
    /// Hex digits of a history hash.
    history_hash_hex_len: usize,
    subscribe_capacity: usize,
    merge: Merge,
    faults: Faults,
}

/// Generated logs for the merge property.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Merge {
    cases: u32,
    /// Fewest and most records in each origin's log.
    records: [usize; 2],
    /// Most extra deliveries of records already in the list.
    duplicates: usize,
    /// Creation and completion times are below this, so turns often tie on time.
    times: i64,
    /// A record's id from its `{origin}` and `{seq}`.
    record_id: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    key: String,
    legacy: String,
    current: String,
}

/// Two record origins (host ids).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Origins {
    a: String,
    b: String,
}

/// Synthetic record contents; `{id}` is the record id.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct TurnFixture {
    model: String,
    /// `started_at_ms` is this long before `completed_at_ms`.
    duration_ms: i64,
    title: String,
    user_text: String,
    assistant_text: String,
}

/// SQL run through a second connection to inject write failures.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Faults {
    fail_turns: String,
    clear_fail_turns: String,
    /// `{key}` is the settings key whose writes fail.
    fail_setting: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../config/fixtures/host/store.json")).unwrap()
});

/// The two origins.
fn a() -> &'static str {
    &FX.origins.a
}

fn b() -> &'static str {
    &FX.origins.b
}

fn open(dir: &Path) -> Store {
    Store::open(&db_path(dir), &Settings::defaults().engine().store).unwrap()
}

fn db_path(dir: &Path) -> std::path::PathBuf {
    DataLayout::new(dir).db()
}

fn text(template: &str, id: &str) -> String {
    fill(template, &[("id", id)])
}

fn conv(id: &str, created: i64) -> ConversationBody {
    ConversationBody {
        id: id.into(),
        title: text(&FX.turn.title, id),
        created_at_ms: created,
    }
}

fn turn(id: &str, conversation: &str, completed: i64) -> TurnBody {
    TurnBody {
        id: id.into(),
        conversation_id: conversation.into(),
        parent_turn_id: None,
        runtime: RuntimeKind::Pi,
        model: FX.turn.model.clone(),
        user_text: text(&FX.turn.user_text, id),
        assistant_text: text(&FX.turn.assistant_text, id),
        tool_activity: Vec::new(),
        scheduled: None,
        started_at_ms: completed - FX.turn.duration_ms,
        completed_at_ms: completed,
    }
}

fn conv_record(origin: &str, seq: u64, c: &ConversationBody) -> Record {
    Record {
        id: c.id.clone(),
        origin: origin.into(),
        seq,
        kind: RecordKind::Conversation,
        body: serde_json::to_value(c).unwrap(),
    }
}

fn turn_record(origin: &str, seq: u64, t: &TurnBody) -> Record {
    Record {
        id: t.id.clone(),
        origin: origin.into(),
        seq,
        kind: RecordKind::Turn,
        body: serde_json::to_value(t).unwrap(),
    }
}

fn append_conv(s: &Store, origin: &str, c: &ConversationBody) -> Record {
    s.append_local(
        origin,
        RecordKind::Conversation,
        &c.id,
        serde_json::to_value(c).unwrap(),
    )
    .unwrap()
}

fn append_turn(s: &Store, origin: &str, t: &TurnBody) -> Record {
    s.append_local(
        origin,
        RecordKind::Turn,
        &t.id,
        serde_json::to_value(t).unwrap(),
    )
    .unwrap()
}

fn session(conversation: &str, runtime: RuntimeKind, session_id: &str) -> RuntimeSession {
    RuntimeSession {
        conversation_id: conversation.into(),
        runtime,
        session_id: session_id.into(),
        seen_hash: Store::history_hash(&[]),
        dirty: true,
    }
}

fn ids(v: &[&str]) -> Vec<String> {
    v.iter().map(ToString::to_string).collect()
}

#[test]
fn append_assigns_contiguous_seqs_per_origin() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    let r1 = append_conv(&s, a(), &conv("c1", 1));
    let r2 = append_turn(&s, a(), &turn("t1", "c1", 10));
    let r3 = append_conv(&s, b(), &conv("c2", 2));
    let r4 = append_turn(&s, a(), &turn("t2", "c1", 20));
    assert_eq!(
        [r1.seq, r2.seq, r3.seq, r4.seq],
        [1, 2, 1, 3],
        "seq is per origin, contiguous from 1"
    );
    assert_eq!(
        (r1.origin.as_str(), r1.kind),
        (a(), RecordKind::Conversation)
    );
    assert_eq!(r2.id, "t1");
    assert_eq!(r2.turn().unwrap(), turn("t1", "c1", 10));
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn append_rejects_mismatched_bodies() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    // Body id differs from the record id.
    assert!(
        s.append_local(
            a(),
            RecordKind::Conversation,
            "other",
            serde_json::to_value(conv("c1", 1)).unwrap()
        )
        .is_err()
    );
    // Body does not match the kind.
    assert!(
        s.append_local(
            a(),
            RecordKind::Turn,
            "c1",
            serde_json::to_value(conv("c1", 1)).unwrap()
        )
        .is_err()
    );
    // Same record id twice.
    append_conv(&s, a(), &conv("c1", 1));
    assert!(
        s.append_local(
            a(),
            RecordKind::Conversation,
            "c1",
            serde_json::to_value(conv("c1", 1)).unwrap()
        )
        .is_err()
    );
    assert_eq!(
        s.cursors().unwrap().get(a()),
        Some(&1),
        "failed appends use no seq"
    );
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn projections_match_records() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    append_conv(&s, a(), &conv("c1", 100));
    append_turn(&s, a(), &turn("t1", "c1", 110));
    // Remote records project the same way.
    assert_eq!(
        s.insert_remote(&conv_record(b(), 1, &conv("c2", 200)))
            .unwrap(),
        InsertOutcome::Inserted
    );
    let mut t2 = turn("t2", "c2", 210);
    t2.runtime = RuntimeKind::Hermes;
    assert_eq!(
        s.insert_remote(&turn_record(b(), 2, &t2)).unwrap(),
        InsertOutcome::Inserted
    );

    assert_eq!(
        s.conversations().unwrap(),
        vec![
            ConversationRow {
                id: "c2".into(),
                title: text(&FX.turn.title, "c2"),
                created_at_ms: 200,
                updated_at_ms: 210,
                turn_count: 1,
            },
            ConversationRow {
                id: "c1".into(),
                title: text(&FX.turn.title, "c1"),
                created_at_ms: 100,
                updated_at_ms: 110,
                turn_count: 1,
            },
        ]
    );
    assert_eq!(s.turns("c1").unwrap(), vec![turn("t1", "c1", 110)]);
    assert_eq!(s.turns("c2").unwrap(), vec![t2.clone()]);
    let rows = s.turn_rows("c2").unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!((rows[0].origin.as_str(), &rows[0].turn), (b(), &t2));
    assert_eq!(
        s.conversation("c1").unwrap().unwrap().title,
        text(&FX.turn.title, "c1")
    );
    assert_eq!(s.conversation("nope").unwrap(), None);
    assert_eq!(
        s.counts().unwrap(),
        StoreCounts {
            conversations: 2,
            turns: 2,
            records: 4,
            runtime_sessions: 0,
        }
    );
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn insert_remote_outcomes() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    let c = conv("c1", 1);
    let t1 = turn("t1", "c1", 10);
    let t2 = turn("t2", "c1", 20);

    assert_eq!(
        s.insert_remote(&turn_record(b(), 2, &t1)).unwrap(),
        InsertOutcome::Gap { expected: 1 }
    );
    assert_eq!(
        s.insert_remote(&conv_record(b(), 1, &c)).unwrap(),
        InsertOutcome::Inserted
    );
    assert_eq!(
        s.insert_remote(&conv_record(b(), 1, &c)).unwrap(),
        InsertOutcome::Duplicate
    );
    assert_eq!(
        s.insert_remote(&turn_record(b(), 3, &t2)).unwrap(),
        InsertOutcome::Gap { expected: 2 }
    );
    assert_eq!(
        s.insert_remote(&turn_record(b(), 2, &t1)).unwrap(),
        InsertOutcome::Inserted
    );
    assert_eq!(
        s.insert_remote(&turn_record(b(), 3, &t2)).unwrap(),
        InsertOutcome::Inserted
    );
    assert_eq!(
        s.insert_remote(&turn_record(b(), 2, &t1)).unwrap(),
        InsertOutcome::Duplicate
    );
    assert_eq!(s.cursors().unwrap().get(b()), Some(&3));
    assert_eq!(s.turn_ids("c1").unwrap(), ids(&["t1", "t2"]));

    // A malformed remote record is an error and stores nothing.
    let mut bad = turn_record(b(), 4, &turn("t3", "c1", 30));
    bad.id = "not-t3".into();
    assert!(s.insert_remote(&bad).is_err());
    assert_eq!(s.cursors().unwrap().get(b()), Some(&3));
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn cursors_track_last_seq_per_origin() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    assert!(s.cursors().unwrap().is_empty());
    append_conv(&s, a(), &conv("c1", 1));
    append_turn(&s, a(), &turn("t1", "c1", 2));
    s.insert_remote(&conv_record(b(), 1, &conv("c2", 3)))
        .unwrap();
    let cursors = s.cursors().unwrap();
    assert_eq!(cursors.len(), 2);
    assert_eq!(cursors[a()], 2);
    assert_eq!(cursors[b()], 1);
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn records_after_pages_by_seq() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    append_conv(&s, a(), &conv("c1", 1));
    for i in 0..9 {
        append_turn(&s, a(), &turn(&format!("t{i}"), "c1", 10 + i));
    }
    append_conv(&s, b(), &conv("c2", 1));

    let page1 = s.records_after(a(), 0, 4).unwrap();
    assert_eq!(
        page1.iter().map(|r| r.seq).collect::<Vec<_>>(),
        [1, 2, 3, 4]
    );
    let page2 = s.records_after(a(), 4, 4).unwrap();
    assert_eq!(
        page2.iter().map(|r| r.seq).collect::<Vec<_>>(),
        [5, 6, 7, 8]
    );
    let page3 = s.records_after(a(), 8, 4).unwrap();
    assert_eq!(page3.iter().map(|r| r.seq).collect::<Vec<_>>(), [9, 10]);
    assert!(s.records_after(a(), 10, 4).unwrap().is_empty());
    assert!(page1.iter().all(|r| r.origin == a()));
    assert_eq!(s.records_after(a(), 0, usize::MAX).unwrap().len(), 10);
    assert_eq!(s.records_after(b(), 0, 100).unwrap().len(), 1);
    assert!(s.records_after("unknown", 0, 100).unwrap().is_empty());
    // Pages carry the exact stored records.
    assert_eq!(page2[0].turn().unwrap(), turn("t3", "c1", 13));
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn turns_are_ordered_by_completion_then_id() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    append_conv(&s, a(), &conv("c1", 1));
    append_turn(&s, a(), &turn("t-late", "c1", 300));
    append_turn(&s, a(), &turn("t-b", "c1", 200));
    s.insert_remote(&turn_record(b(), 1, &turn("t-a", "c1", 200)))
        .unwrap();
    append_turn(&s, a(), &turn("t-early", "c1", 100));
    append_turn(&s, a(), &turn("other", "c2", 150));

    let expected = ids(&["t-early", "t-a", "t-b", "t-late"]);
    assert_eq!(s.turn_ids("c1").unwrap(), expected);
    assert_eq!(
        s.turns("c1")
            .unwrap()
            .into_iter()
            .map(|t| t.id)
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(s.turn_ids("c2").unwrap(), ids(&["other"]));
    assert!(s.turn_ids("none").unwrap().is_empty());
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn history_hash_is_deterministic_and_order_sensitive() {
    let h1 = Store::history_hash(&ids(&["a", "b"]));
    assert_eq!(h1, Store::history_hash(&ids(&["a", "b"])));
    assert_ne!(h1, Store::history_hash(&ids(&["b", "a"])));
    assert_ne!(h1, Store::history_hash(&ids(&["ab"])));
    assert_ne!(Store::history_hash(&[]), Store::history_hash(&ids(&[""])));
    assert_eq!(h1.len(), FX.history_hash_hex_len);
}

#[test]
fn settings_round_trip() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    assert_eq!(
        s.get_setting(settings_keys::selected_runtime()).unwrap(),
        None
    );
    s.set_setting(
        settings_keys::selected_runtime(),
        RuntimeKind::Hermes.as_str(),
    )
    .unwrap();
    s.set_setting(settings_keys::peers(), r#"["x","y"]"#)
        .unwrap();
    assert_eq!(
        s.get_setting(settings_keys::selected_runtime())
            .unwrap()
            .as_deref(),
        Some(RuntimeKind::Hermes.as_str())
    );
    s.set_setting(settings_keys::selected_runtime(), RuntimeKind::Pi.as_str())
        .unwrap();
    assert_eq!(
        s.get_setting(settings_keys::selected_runtime())
            .unwrap()
            .as_deref(),
        Some(RuntimeKind::Pi.as_str())
    );
    assert_eq!(
        s.get_setting(settings_keys::peers()).unwrap().as_deref(),
        Some(r#"["x","y"]"#)
    );
}

#[test]
fn runtime_session_put_dirty_read() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    assert_eq!(s.runtime_session("c1", RuntimeKind::Pi).unwrap(), None);

    let clean = RuntimeSession {
        dirty: false,
        seen_hash: Store::history_hash(&ids(&["t1"])),
        ..session("c1", RuntimeKind::Pi, "evy-1")
    };
    s.put_runtime_session(&clean).unwrap();
    assert_eq!(
        s.runtime_session("c1", RuntimeKind::Pi).unwrap(),
        Some(clean.clone())
    );
    assert_eq!(
        s.runtime_session("c1", RuntimeKind::Hermes).unwrap(),
        None,
        "one row per (conversation, runtime)"
    );

    s.mark_runtime_session_dirty("c1", RuntimeKind::Pi).unwrap();
    let dirty = s.runtime_session("c1", RuntimeKind::Pi).unwrap().unwrap();
    assert!(dirty.dirty);
    assert_eq!(dirty.session_id, "evy-1");
    assert_eq!(dirty.seen_hash, clean.seen_hash);

    // Marking a missing row is a no-op.
    s.mark_runtime_session_dirty("c9", RuntimeKind::Hermes)
        .unwrap();
    assert_eq!(s.runtime_session("c9", RuntimeKind::Hermes).unwrap(), None);

    // Put replaces the row.
    let replaced = RuntimeSession {
        dirty: false,
        ..session("c1", RuntimeKind::Pi, "evy-2")
    };
    s.put_runtime_session(&replaced).unwrap();
    assert_eq!(
        s.runtime_session("c1", RuntimeKind::Pi).unwrap(),
        Some(replaced)
    );
    assert_eq!(s.counts().unwrap().runtime_sessions, 1);
}

#[test]
fn reopening_keeps_everything() {
    let tmp = tempfile::tempdir().unwrap();
    {
        let s = open(tmp.path());
        append_conv(&s, a(), &conv("c1", 1));
        append_turn(&s, a(), &turn("t1", "c1", 10));
        s.insert_remote(&turn_record(b(), 1, &turn("t2", "c1", 20)))
            .unwrap();
        s.set_setting(settings_keys::name(), "A").unwrap();
        s.put_runtime_session(&session("c1", RuntimeKind::Hermes, "evy-h"))
            .unwrap();
    }
    let s = open(tmp.path());
    assert_eq!(s.turn_ids("c1").unwrap(), ids(&["t1", "t2"]));
    assert_eq!(s.conversations().unwrap().len(), 1);
    assert_eq!(s.conversations().unwrap()[0].updated_at_ms, 20);
    assert_eq!(s.cursors().unwrap()[a()], 2);
    assert_eq!(s.cursors().unwrap()[b()], 1);
    assert_eq!(
        s.get_setting(settings_keys::name()).unwrap().as_deref(),
        Some("A")
    );
    assert_eq!(
        s.runtime_session("c1", RuntimeKind::Hermes)
            .unwrap()
            .unwrap()
            .session_id,
        "evy-h"
    );
    // Appends continue the sequence.
    assert_eq!(append_turn(&s, a(), &turn("t3", "c1", 30)).seq, 3);
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn conversation_updated_at_follows_latest_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    append_conv(&s, a(), &conv("c1", 100));
    append_conv(&s, a(), &conv("c2", 200));
    assert_eq!(s.conversations().unwrap()[0].id, "c2");

    append_turn(&s, a(), &turn("t1", "c1", 300));
    let rows = s.conversations().unwrap();
    assert_eq!((rows[0].id.as_str(), rows[0].updated_at_ms), ("c1", 300));

    // An older turn (synced late) does not move updated_at backwards.
    s.insert_remote(&turn_record(b(), 1, &turn("t0", "c1", 150)))
        .unwrap();
    assert_eq!(s.conversation("c1").unwrap().unwrap().updated_at_ms, 300);

    // Turns that arrive before their conversation record are counted once it arrives.
    s.insert_remote(&turn_record(b(), 2, &turn("t9", "c3", 900)))
        .unwrap();
    assert_eq!(s.conversation("c3").unwrap(), None);
    s.insert_remote(&conv_record(b(), 3, &conv("c3", 800)))
        .unwrap();
    let c3 = s.conversation("c3").unwrap().unwrap();
    assert_eq!((c3.updated_at_ms, c3.turn_count), (900, 1));
    assert_eq!(s.conversations().unwrap()[0].id, "c3");
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn subscribe_fires_for_local_and_remote_commits() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    let mut rx = s.subscribe();
    let local = append_conv(&s, a(), &conv("c1", 1));
    let remote = turn_record(b(), 1, &turn("t1", "c1", 10));
    s.insert_remote(&remote).unwrap();
    s.insert_remote(&remote).unwrap(); // duplicate: no event
    s.insert_remote(&turn_record(b(), 5, &turn("t5", "c1", 50)))
        .unwrap(); // gap: no event

    let got = rx.try_recv().unwrap();
    assert_eq!(got, local);
    // Already committed when it fires.
    assert_eq!(s.records_after(a(), 0, 10).unwrap(), vec![got]);
    assert_eq!(rx.try_recv().unwrap(), remote);
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));

    let (conv_rec, turn_rec) = {
        let records = s
            .commit_turn(
                a(),
                Some(&conv("c2", 2)),
                &turn("t2", "c2", 20),
                &[],
                "evy-x",
                None,
            )
            .unwrap();
        (records[0].clone(), records[1].clone())
    };
    assert_eq!(rx.try_recv().unwrap(), conv_rec);
    assert_eq!(rx.try_recv().unwrap(), turn_rec);
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn subscribe_fires_across_threads_after_commit() {
    let tmp = tempfile::tempdir().unwrap();
    let s = std::sync::Arc::new(open(tmp.path()));
    let mut rx = s.subscribe();
    let reader = {
        let s = s.clone();
        std::thread::spawn(move || {
            let mut seen = 0;
            while seen < 50 {
                let r = rx.blocking_recv().unwrap();
                // Every announced record is already readable.
                assert_eq!(s.records_after(&r.origin, r.seq - 1, 1).unwrap(), vec![r]);
                seen += 1;
            }
        })
    };
    append_conv(&s, a(), &conv("c1", 1));
    for i in 0..49 {
        append_turn(&s, a(), &turn(&format!("t{i}"), "c1", 10 + i));
    }
    reader.join().unwrap();
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn oversized_body_is_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    append_conv(&s, a(), &conv("c1", 1));
    let mut big = turn("t1", "c1", 10);
    big.assistant_text = "x".repeat(max_body_bytes());
    let mut rx = s.subscribe();

    let err = s
        .append_local(
            a(),
            RecordKind::Turn,
            "t1",
            serde_json::to_value(&big).unwrap(),
        )
        .unwrap_err();
    assert!(err.to_string().contains("too large"), "{err:#}");
    assert!(s.commit_turn(a(), None, &big, &[], "s", None).is_err());
    assert!(s.insert_remote(&turn_record(b(), 1, &big)).is_err());

    assert!(s.turn_ids("c1").unwrap().is_empty());
    assert_eq!(s.cursors().unwrap().get(a()), Some(&1));
    assert_eq!(s.cursors().unwrap().get(b()), None);
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));

    // Just under the limit is fine.
    let mut ok = turn("t2", "c1", 20);
    let overhead = serde_json::to_vec(&ok).unwrap().len();
    ok.assistant_text = "y".repeat(max_body_bytes() - overhead + ok.assistant_text.len());
    assert_eq!(serde_json::to_vec(&ok).unwrap().len(), max_body_bytes());
    append_turn(&s, a(), &ok);
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn commit_turn_writes_conversation_turn_and_clean_session_atomically() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    let c = conv("c1", 100);
    let t1 = turn("t1", "c1", 110);
    let records = s
        .commit_turn(a(), Some(&c), &t1, &[], "evy-1", None)
        .unwrap();
    assert_eq!(records.len(), 2);
    assert_eq!(records[0], conv_record(a(), 1, &c));
    assert_eq!(records[1], turn_record(a(), 2, &t1));
    assert_eq!(s.conversation("c1").unwrap().unwrap().updated_at_ms, 110);
    assert_eq!(s.turns("c1").unwrap(), vec![t1]);
    let row = s.runtime_session("c1", RuntimeKind::Pi).unwrap().unwrap();
    assert_eq!(
        row,
        RuntimeSession {
            conversation_id: "c1".into(),
            runtime: RuntimeKind::Pi,
            session_id: "evy-1".into(),
            seen_hash: Store::history_hash(&ids(&["t1"])),
            dirty: false,
        }
    );

    // Second turn in the same conversation, no conversation record.
    let mut t2 = turn("t2", "c1", 120);
    t2.parent_turn_id = Some("t1".into());
    let records = s
        .commit_turn(a(), None, &t2, &ids(&["t1"]), &row.session_id, None)
        .unwrap();
    assert_eq!(records, vec![turn_record(a(), 3, &t2)]);
    let row = s.runtime_session("c1", RuntimeKind::Pi).unwrap().unwrap();
    assert!(!row.dirty);
    assert_eq!(row.seen_hash, Store::history_hash(&ids(&["t1", "t2"])));
    // The other runtime's row is untouched (it has none).
    assert_eq!(s.runtime_session("c1", RuntimeKind::Hermes).unwrap(), None);
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn commit_turn_stays_dirty_when_a_remote_turn_was_appended_after_base() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    append_conv(&s, a(), &conv("c1", 1));
    append_turn(&s, a(), &turn("t1", "c1", 10));
    let base = s.turn_ids("c1").unwrap();
    let sess = session("c1", RuntimeKind::Pi, "evy-1");
    s.put_runtime_session(&sess).unwrap();
    s.mark_runtime_session_dirty("c1", RuntimeKind::Pi).unwrap();

    // While A generates, B's turn arrives and completes first.
    s.insert_remote(&turn_record(b(), 1, &turn("tb", "c1", 15)))
        .unwrap();
    s.commit_turn(
        a(),
        None,
        &turn("ta", "c1", 20),
        &base,
        &sess.session_id,
        None,
    )
    .unwrap();

    assert_eq!(s.turn_ids("c1").unwrap(), ids(&["t1", "tb", "ta"]));
    let row = s.runtime_session("c1", RuntimeKind::Pi).unwrap().unwrap();
    assert!(row.dirty, "the native session lacks tb");
    assert_eq!(row.session_id, "evy-1");
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn commit_turn_stays_dirty_when_a_remote_turn_sorts_before_it() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    append_conv(&s, a(), &conv("c1", 1));
    append_turn(&s, a(), &turn("t1", "c1", 10));
    let base = s.turn_ids("c1").unwrap();

    // A remote turn that completed later than A's arrives before A commits...
    s.insert_remote(&turn_record(b(), 1, &turn("tb", "c1", 30)))
        .unwrap();
    // ...and one that sorts before A's (same timestamp, smaller id).
    s.insert_remote(&turn_record(b(), 2, &turn("t0", "c1", 20)))
        .unwrap();
    let mut tz = turn("tz", "c1", 20);
    tz.runtime = RuntimeKind::Hermes;
    s.commit_turn(a(), None, &tz, &base, "evy-h", None).unwrap();

    assert_eq!(s.turn_ids("c1").unwrap(), ids(&["t1", "t0", "tz", "tb"]));
    let row = s
        .runtime_session("c1", RuntimeKind::Hermes)
        .unwrap()
        .unwrap();
    assert!(row.dirty);
    assert_eq!(row.session_id, "evy-h");
    // The mapping follows the turn's runtime.
    assert_eq!(s.runtime_session("c1", RuntimeKind::Pi).unwrap(), None);
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn commit_turn_rejects_inconsistent_arguments() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    // New conversation that is not the turn's.
    assert!(
        s.commit_turn(
            a(),
            Some(&conv("c2", 1)),
            &turn("t1", "c1", 10),
            &[],
            "s",
            None
        )
        .is_err()
    );
    assert_eq!(s.counts().unwrap(), StoreCounts::default());
    integrity::assert_intact(&db_path(tmp.path()));
}

#[test]
fn commit_turn_failure_leaves_no_partial_rows() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    let mut rx = s.subscribe();
    // Inject a failure after the conversation record is written: the turn insert aborts.
    let db = rusqlite_conn(tmp.path());
    db.execute_batch(&FX.faults.fail_turns).unwrap();

    let err = s
        .commit_turn(
            a(),
            Some(&conv("c1", 1)),
            &turn("t1", "c1", 10),
            &[],
            "evy-1",
            None,
        )
        .unwrap_err();
    assert!(format!("{err:#}").contains("injected failure"), "{err:#}");

    assert_eq!(s.counts().unwrap(), StoreCounts::default());
    assert!(s.cursors().unwrap().is_empty());
    assert_eq!(s.conversation("c1").unwrap(), None);
    assert_eq!(s.runtime_session("c1", RuntimeKind::Pi).unwrap(), None);
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Empty)));

    // Once the fault is gone, the same commit succeeds with seq 1.
    db.execute_batch(&FX.faults.clear_fail_turns).unwrap();
    let records = s
        .commit_turn(
            a(),
            Some(&conv("c1", 1)),
            &turn("t1", "c1", 10),
            &[],
            "evy-1",
            None,
        )
        .unwrap();
    assert_eq!(records[0].seq, 1);
    integrity::assert_intact(&db_path(tmp.path()));
}

/// The engine tests inject a failing `selected_runtime` write the same way: a trigger installed
/// through a second connection to the same database file.
#[test]
fn a_failing_setting_write_is_reported() {
    let tmp = tempfile::tempdir().unwrap();
    let s = open(tmp.path());
    s.set_setting(settings_keys::selected_runtime(), RuntimeKind::Pi.as_str())
        .unwrap();
    let db = rusqlite_conn(tmp.path());
    db.execute_batch(&fill(
        &FX.faults.fail_setting,
        &[("key", settings_keys::selected_runtime())],
    ))
    .unwrap();
    assert!(
        s.set_setting(
            settings_keys::selected_runtime(),
            RuntimeKind::Hermes.as_str()
        )
        .is_err()
    );
    assert_eq!(
        s.get_setting(settings_keys::selected_runtime())
            .unwrap()
            .as_deref(),
        Some(RuntimeKind::Pi.as_str())
    );
    s.set_setting(settings_keys::name(), "still fine").unwrap();
}

/// A second raw connection to the store's file, for fault injection (integration tests can use
/// the package's normal dependencies, so `rusqlite` is available here and in `tests/engine.rs`).
fn rusqlite_conn(dir: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(db_path(dir)).unwrap()
}

#[test]
fn records_round_trip_json() {
    // Sync sends records as JSON frames.
    let r = conv_record(a(), 1, &conv("c1", 1));
    let text = serde_json::to_string(&r).unwrap();
    let back: Record = serde_json::from_str(&text).unwrap();
    assert_eq!(back, r);
    assert_eq!(
        serde_json::to_value(&r).unwrap()["kind"],
        json!("conversation")
    );
}

/// A missing identity is the legacy one: recording it keeps cached sessions; any other identity
/// marks only that runtime's sessions dirty, once, in the same write that records it.
#[test]
fn a_new_runtime_identity_invalidates_only_that_runtimes_sessions() {
    let f = &FX.identity;
    let (key, legacy, current) = (f.key.as_str(), f.legacy.as_str(), f.current.as_str());
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    store
        .put_runtime_session(&RuntimeSession {
            dirty: false,
            ..session("c1", RuntimeKind::Pi, "s1")
        })
        .unwrap();
    store
        .put_runtime_session(&RuntimeSession {
            dirty: false,
            ..session("c1", RuntimeKind::Hermes, "h1")
        })
        .unwrap();
    let dirty = |kind| store.runtime_session("c1", kind).unwrap().unwrap().dirty;

    // First launch on the historical identity: nothing to invalidate.
    assert!(
        !store
            .reconcile_runtime_identity(RuntimeKind::Pi, key, legacy, legacy)
            .unwrap()
    );
    assert!(!dirty(RuntimeKind::Pi));
    assert_eq!(store.get_setting(key).unwrap().as_deref(), Some(legacy));

    // A different model: Pi's sessions are stale, Hermes' untouched.
    assert!(
        store
            .reconcile_runtime_identity(RuntimeKind::Pi, key, current, legacy)
            .unwrap()
    );
    assert!(dirty(RuntimeKind::Pi));
    assert!(!dirty(RuntimeKind::Hermes));
    assert_eq!(store.get_setting(key).unwrap().as_deref(), Some(current));
    // Unchanged on the next start.
    assert!(
        !store
            .reconcile_runtime_identity(RuntimeKind::Pi, key, current, legacy)
            .unwrap()
    );
}

/// A first launch with an override invalidates sessions cached before identities were recorded.
#[test]
fn a_first_launch_with_an_override_invalidates_legacy_sessions() {
    let f = &FX.identity;
    let dir = tempfile::tempdir().unwrap();
    let store = open(dir.path());
    store
        .put_runtime_session(&RuntimeSession {
            dirty: false,
            ..session("c1", RuntimeKind::Pi, "s1")
        })
        .unwrap();
    assert!(
        store
            .reconcile_runtime_identity(RuntimeKind::Pi, &f.key, &f.current, &f.legacy,)
            .unwrap()
    );
    assert!(
        store
            .runtime_session("c1", RuntimeKind::Pi)
            .unwrap()
            .unwrap()
            .dirty
    );
}

/// A configured feed capacity of one makes a slow subscriber lag instead of buffering.
#[test]
fn configured_subscribe_capacity_bounds_the_feed() {
    let tmp = tempfile::tempdir().unwrap();
    let settings =
        Settings::defaults_with(|o| o.limits.store.subscribe_capacity = FX.subscribe_capacity)
            .unwrap();
    let s = Store::open(&db_path(tmp.path()), &settings.engine().store).unwrap();
    let mut rx = s.subscribe();
    append_conv(&s, a(), &conv("c1", 1));
    append_turn(&s, a(), &turn("t1", "c1", 10));
    append_turn(&s, a(), &turn("t2", "c1", 20));
    assert!(matches!(rx.try_recv(), Err(TryRecvError::Lagged(2))));
    assert_eq!(rx.try_recv().unwrap().seq, 3);
    integrity::assert_intact(&db_path(tmp.path()));
}

/// One generated record before it has an id: a conversation, or a turn in the conversation the
/// index picks.
#[derive(Clone, Debug)]
enum Planned {
    Conversation { created: i64 },
    Turn { completed: i64, conversation: Index },
}

fn planned() -> impl Strategy<Value = Planned> {
    let times = 0..FX.merge.times;
    prop_oneof![
        times
            .clone()
            .prop_map(|created| Planned::Conversation { created }),
        (times, any::<Index>()).prop_map(|(completed, conversation)| Planned::Turn {
            completed,
            conversation
        }),
    ]
}

fn record_id(origin: &str, seq: u64) -> String {
    fill(
        &FX.merge.record_id,
        &[("origin", origin), ("seq", &seq.to_string())],
    )
}

/// Both origins' logs (seqs from 1), and every conversation id a turn may name: each generated
/// conversation, and one that no record creates.
fn logs(plans: &[(&str, Vec<Planned>); 2]) -> (Vec<Record>, Vec<String>) {
    let mut targets: Vec<String> = plans
        .iter()
        .flat_map(|(origin, plan)| {
            (1..)
                .zip(plan)
                .filter(|(_, planned)| matches!(planned, Planned::Conversation { .. }))
                .map(|(seq, _)| record_id(origin, seq))
        })
        .collect();
    targets.push(record_id(a(), 0));
    let records = plans
        .iter()
        .flat_map(|(origin, plan)| {
            (1..).zip(plan).map(|(seq, planned)| {
                let id = record_id(origin, seq);
                match planned {
                    Planned::Conversation { created } => {
                        conv_record(origin, seq, &conv(&id, *created))
                    }
                    Planned::Turn {
                        completed,
                        conversation,
                    } => turn_record(
                        origin,
                        seq,
                        &turn(&id, conversation.get(&targets), *completed),
                    ),
                }
            })
        })
        .collect();
    (records, targets)
}

/// How a store receives the records: a sort key for each record (keys past the last record go
/// unused), and extra deliveries, each picking a record and giving it a key. Independent of the
/// logs, so a failing case shrinks its logs and its orders separately.
type Delivery = (Vec<u32>, Vec<(Index, u32)>);

fn delivery() -> impl Strategy<Value = Delivery> {
    let [_, most] = FX.merge.records;
    (
        prop::collection::vec(any::<u32>(), 2 * most),
        prop::collection::vec((any::<Index>(), any::<u32>()), 0..=FX.merge.duplicates),
    )
}

/// Record indices in delivery order: every record once and the extra ones, by key (ties in
/// record order, so keys shrunk to zero deliver the logs as written).
fn order(len: usize, (keys, again): &Delivery) -> Vec<usize> {
    let mut keyed: Vec<(u32, usize)> = keys
        .iter()
        .copied()
        .zip(0..len)
        .chain(again.iter().map(|(record, key)| (*key, record.index(len))))
        .collect();
    keyed.sort_unstable();
    keyed.into_iter().map(|(_, record)| record).collect()
}

/// Two logs, the conversation ids turns may name, and a delivery order for each of two stores.
fn merge() -> impl Strategy<Value = (Vec<Record>, Vec<String>, Vec<usize>, Vec<usize>)> {
    let [fewest, most] = FX.merge.records;
    let log = || prop::collection::vec(planned(), fewest..=most);
    (log(), log(), delivery(), delivery()).prop_map(|(from_a, from_b, to_x, to_y)| {
        let (records, targets) = logs(&[(a(), from_a), (b(), from_b)]);
        let x = order(records.len(), &to_x);
        let y = order(records.len(), &to_y);
        (records, targets, x, y)
    })
}

/// Offers the records in `order` again and again until every origin's cursor is at the end of
/// its log, checking each outcome against the cursor before it. Each pass inserts at least the
/// next record of every origin not yet complete, so the longest log bounds the passes.
fn deliver(store: &Store, records: &[Record], order: &[usize]) -> Result<(), TestCaseError> {
    let mut ends: BTreeMap<String, u64> = BTreeMap::new();
    for r in records {
        let end = ends.entry(r.origin.clone()).or_default();
        *end = (*end).max(r.seq);
    }
    let passes = ends.values().copied().max().unwrap_or_default();
    let mut cursors: BTreeMap<String, u64> = BTreeMap::new();
    for _ in 0..passes {
        for &i in order {
            let record = &records[i];
            let cursor = cursors.get(&record.origin).copied().unwrap_or_default();
            let expected = match record.seq.cmp(&(cursor + 1)) {
                std::cmp::Ordering::Less => InsertOutcome::Duplicate,
                std::cmp::Ordering::Equal => InsertOutcome::Inserted,
                std::cmp::Ordering::Greater => InsertOutcome::Gap {
                    expected: cursor + 1,
                },
            };
            let outcome = store.insert_remote(record).unwrap();
            prop_assert_eq!(
                outcome,
                expected,
                "{}#{} at cursor {}",
                record.origin,
                record.seq,
                cursor
            );
            if outcome == InsertOutcome::Inserted {
                cursors.insert(record.origin.clone(), record.seq);
            }
        }
        if cursors == ends {
            break;
        }
    }
    prop_assert_eq!(&cursors, &ends);
    prop_assert_eq!(store.cursors().unwrap(), ends);
    Ok(())
}

/// Failure seeds go to `crates/evy-host/proptest-regressions/tests/store.txt`, beside the ones
/// proptest keeps for the library's own properties.
fn merge_config() -> ProptestConfig {
    let mut config = ProptestConfig::with_cases(FX.merge.cases);
    config.failure_persistence = Some(Box::new(FileFailurePersistence::Direct(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/proptest-regressions/tests/store.txt"
    ))));
    config
}

proptest! {
    #![proptest_config(merge_config())]

    /// Two origins' logs delivered to two stores in different orders, with duplicates and
    /// re-offers: `insert_remote` accepts exactly the next seq of each origin, and both stores
    /// end with the same cursors, conversations, turns, history hashes and counts.
    #[test]
    fn stores_converge_whatever_the_delivery_order(
        (records, targets, x_order, y_order) in merge(),
    ) {
        let tmp = tempfile::tempdir().unwrap();
        let (x_dir, y_dir) = (tmp.path().join("x"), tmp.path().join("y"));
        let (x, y) = (open(&x_dir), open(&y_dir));
        deliver(&x, &records, &x_order)?;
        deliver(&y, &records, &y_order)?;
        prop_assert_eq!(x.cursors().unwrap(), y.cursors().unwrap());
        prop_assert_eq!(x.conversations().unwrap(), y.conversations().unwrap());
        for id in &targets {
            let turns = x.turn_ids(id).unwrap();
            prop_assert_eq!(&turns, &y.turn_ids(id).unwrap());
            prop_assert_eq!(
                Store::history_hash(&turns),
                Store::history_hash(&y.turn_ids(id).unwrap())
            );
        }
        let counts = x.counts().unwrap();
        prop_assert_eq!(counts, y.counts().unwrap());
        prop_assert_eq!(counts.records, records.len() as u64);
        integrity::assert_intact(&db_path(&x_dir));
        integrity::assert_intact(&db_path(&y_dir));
    }
}
