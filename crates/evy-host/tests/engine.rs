//! The engine with two fake adapters via `Engine::start_with`.
//!
//! Every test gets its own temp data dir and its own fake-agent state dirs (one per runtime kind),
//! so tests run in parallel. Waits poll events and the snapshot with timeouts; the only sleeps are
//! the few that give an unwanted action time to happen before asserting it did not.
//!
//! Fault injection into the store (a failing `selected_runtime` write) uses a trigger installed
//! through `evy_test_support::faults`.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use evy_host::HookDenial;
use evy_host::api::{
    ApprovalKind, ApprovalRisk, ApprovalView, AuditOutcome, AuditView, ClassifierStatus, Command,
    ConversationHistory, ConversationSummary, ConversationTurn, Event, HistoryRequest,
    HostSnapshot, LogSink, ModelState, ModelStatus, OwnerDecision, PeerState, PromptSelection,
    RevokeOutcome, RuntimeState, ScheduleRank, SwitchStep, ToolActivity,
};
use evy_host::config::operational::{Operational, millis};
use evy_host::config::{DataLayout, HostConfig, host_id};
use evy_host::contracts::{MCP, PREFLIGHT, RPC, fill};
use evy_host::engine::{
    ClassifierScript, Clock, ClockHand, Engine, EngineHooks, EngineParts, IntentScript, Observed,
    PageScript, PermissionRecords, fetched_library_dir,
};
use evy_host::host_rank::{Connectivity, HostRank};
use evy_host::model::{ModelManager, NoopModelManager};
use evy_host::record::{
    ConversationBody, Record, RecordBody, RecordKind, TurnBody, format_utc_ms, new_id, now_ms,
};
use evy_host::runtime::fake::{FAKE, FakeOpen};
use evy_host::runtime::native_tools::{self, HookEndpoint, ToolGroup};
use evy_host::runtime::{FakeAdapter, RuntimeAdapter, RuntimeKind};
use evy_host::schedule::{Frequency, Recurrence, RunState, Schedule, ScheduleStatus};
use evy_host::store::{Store, settings_keys};
use evy_host::sync::SyncConfig;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;

#[allow(dead_code, reason = "each test binary uses a different part")]
mod support;
use evy_test_support::faults::{self, Write, WriteFault};
use support::engine_events::{
    TurnReply, is_admission, is_message_chunk, is_thought_chunk, is_turn_end,
};
use support::integrity;
use support::live::{APPROVAL_TEXT, own_stop_error};
use support::timing::TIMING;

const AGENT: &str = env!("CARGO_BIN_EXE_evy-fake-agent");

/// `config/fixtures/host/engine.json`: this file's timing stimuli, layout, prompts and
/// expectations. Generic waits are the shared test defaults ([`TIMING`]).
static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../../../config/fixtures/host/engine.json")).unwrap()
});

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    model_change: ModelChange,
    /// Recent non-chunk events shown when a wait times out.
    diagnostic_events: usize,
    chunk_delays: ChunkDelays,
    restart_backoff: Backoff,
    layout: Layout,
    hosts: Hosts,
    agent_names: PerRuntime,
    session_prefixes: SessionPrefixes,
    recall: RecallCases,
    prompts: Prompts,
    remote_turn: RemoteTurn,
    schedule: ScheduleData,
    scheduling: Scheduling,
    short_context_tokens: u64,
    invalid_peer_ids: InvalidPeerIds,
    tool_request_id: u64,
    tools: Tools,
    schedule_tools: ScheduleTools,
    history: HistoryData,
    per_host_settings: PerHostSettings,
    approvals: ApprovalData,
    /// Process ids a fake stop says it left running.
    left_running: Vec<u32>,
    write_verification: WriteVerificationFixture,
    rollback: Rollback,
}

#[derive(Deserialize)]
struct WriteVerificationFixture {
    prompt: String,
    fallback: String,
    denied: String,
    done: String,
    split: String,
    fabricated: String,
    clarification: String,
    ambiguous: String,
    wrong_target: String,
}

/// A normal end without a verified write must send neither message chunks nor a canonical reply.
#[tokio::test]
async fn write_verification_no_call_leaves_no_reply() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let reply = host.prompt(None, &FX.write_verification.prompt).await;
    assert_eq!(
        reply.error.as_deref(),
        Some(FX.write_verification.fallback.as_str()),
        "message delivered: {:?}; canonical turn ids: {:?}",
        reply.text,
        host.turn_ids(&reply.conversation_id),
    );
    assert!(reply.text.is_empty());
    assert!(host.turn_ids(&reply.conversation_id).is_empty());
    host.shutdown().await;
}

async fn held_write_turn(
    host: &mut Host,
    conversation: Option<&str>,
    prompt: &str,
) -> (String, Hook) {
    let chat = host.begin(conversation, prompt).await;
    host.wait_event(|e| {
        matches!(e, Event::Chunk { conversation_id, kind: evy_host::api::ChunkKind::Thought, .. } if conversation_id == &chat)
    })
    .await;
    let hook = host.hook(host.snap().runtime.session_id.expect("live session"));
    (chat, hook)
}

fn assert_unverified(host: &Host, reply: &TurnReply, cause: &str) {
    assert!(!reply.cancelled, "{reply:?}");
    assert!(reply.turn_id.is_none(), "{reply:?}");
    assert!(reply.text.is_empty(), "{reply:?}");
    assert_eq!(reply.error.as_deref(), Some(cause), "{reply:?}");
    assert!(host.snap().pending_approvals.is_empty());
}

fn publish_fake_write(adapter: &FakeAdapter, write: &Value) -> PathBuf {
    let workspace = PathBuf::from(adapter.describe().session_cwd);
    let path = workspace.join(write["arguments"]["path"].as_str().unwrap());
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, write["arguments"]["content"].as_str().unwrap()).unwrap();
    path
}

#[tokio::test]
async fn write_verification_blocks_text_only_success_and_preexisting_bytes() {
    let fx = &FX.write_verification;
    for text in [&fx.done, &fx.split, &fx.fabricated] {
        let fixture = HostFixture::new();
        let pi = &fixture.fakes.pi;
        pi.hold_replies(text);
        publish_fake_write(pi, call("workspace_write"));
        let mut host = fixture.ready().await;
        let (chat, hook) = held_write_turn(&mut host, None, &fx.prompt).await;
        pi.release_reply(&hook.session).unwrap();
        let reply = host.finish(&chat).await;
        assert_unverified(&host, &reply, &fx.fallback);
        assert!(host.turn_ids(&chat).is_empty());
        host.shutdown().await;
    }
}

#[tokio::test]
async fn write_verification_requires_a_completed_whole_file_write_at_the_requested_target() {
    let fx = &FX.write_verification;
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_replies(&fx.split);
    let mut host = fixture.ready().await;
    let write = call("workspace_write");
    let mut wrong = write.clone();
    wrong["arguments"]["path"] = json!(fx.wrong_target);
    for scenario in [
        "read",
        "wrong target",
        "failed",
        "unreported",
        "completed with nothing written",
    ] {
        let (chat, hook) = held_write_turn(&mut host, None, &fx.prompt).await;
        match scenario {
            "read" => {
                hook.run(scenario, call("workspace_read")).await;
            }
            "wrong target" => {
                hook.run(scenario, &wrong).await;
            }
            _ => {
                let allow = hook.check(scenario, write).await;
                assert!(allowed(&allow), "{allow}");
                match scenario {
                    "failed" => {
                        let failed = json!(PREFLIGHT.outcomes()[1]);
                        assert!(hook.report_with(&allow, &failed, None).await.is_some());
                    }
                    // The hook's report is lost: the write stays unverified.
                    "unreported" => {}
                    // A completed report is evidence only when the file holds the content.
                    _ => assert!(hook.report(&allow).await.is_some()),
                }
            }
        }
        pi.release_reply(&hook.session).unwrap();
        let reply = host.finish(&chat).await;
        assert_unverified(&host, &reply, &fx.fallback);
        assert!(host.turn_ids(&chat).is_empty());
    }
    host.shutdown().await;
}

/// The latest whole-file write of the requested file decides, so a later
/// write that did not write its content, or failed, undoes an earlier verified one.
#[tokio::test]
async fn write_verification_follows_the_latest_write_of_the_file() {
    let fx = &FX.write_verification;
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_replies(&fx.split);
    let mut host = fixture.ready().await;
    let write = call("workspace_write");
    let mut changed = write.clone();
    changed["arguments"]["content"] = json!(fx.wrong_target);
    let failed = json!(PREFLIGHT.outcomes()[1]);
    for (later, call, outcome) in [
        ("changed", &changed, &WIRE["report"]["outcome"]),
        ("failed", write, &failed),
    ] {
        let (chat, hook) = held_write_turn(&mut host, None, &fx.prompt).await;
        let first = hook.check("first", write).await;
        assert!(allowed(&first), "{first}");
        publish_fake_write(pi, write);
        assert!(hook.report(&first).await.is_some());
        // The file exists now: writing it again is the owner's choice.
        let second = host.approve(&hook, later, call).await;
        assert!(allowed(&second), "{second}");
        assert!(hook.report_with(&second, outcome, None).await.is_some());
        pi.release_reply(&hook.session).unwrap();
        let reply = host.finish(&chat).await;
        assert_unverified(&host, &reply, &fx.fallback);
        std::fs::remove_file(publish_fake_write(pi, write)).unwrap();
    }
    host.shutdown().await;
}

/// Allowing a whole-file write of the requested file sets the one write that
/// can verify it, by its own report only. A later write whose report is lost leaves the file
/// unverified, even when it was allowed before the earlier write's hash came back.
#[tokio::test]
async fn write_verification_a_later_write_whose_report_is_lost_leaves_it_unverified() {
    let fx = &FX.write_verification;
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_replies(&fx.split);
    let held = Gate::new();
    let opts = Opts {
        hooks: EngineHooks {
            write_hash_gate: Some(held.gate.clone()),
            ..EngineHooks::default()
        },
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let write = call("workspace_write");
    let (chat, hook) = held_write_turn(&mut host, None, &fx.prompt).await;
    let first = hook.check("first", write).await;
    assert!(allowed(&first), "{first}");
    publish_fake_write(pi, write);
    let reported = tokio::spawn({
        let hook = hook.clone();
        async move { hook.report(&first).await }
    });
    held.wait_held().await;
    // The file exists now: writing it again is the owner's choice.
    let second = host.approve(&hook, "second", write).await;
    assert!(allowed(&second), "{second}");
    held.release_one();
    assert!(reported.await.unwrap().is_some());
    pi.release_reply(&hook.session).unwrap();
    let reply = host.finish(&chat).await;
    assert_unverified(&host, &reply, &fx.fallback);
    host.shutdown().await;
}

/// A write's report is answered at once, and a turn the runtime ended waits for the hash of
/// the write. A hash that cannot finish within `tools.observe_wait` leaves the write
/// unverified; one that finishes lets the turn commit.
#[tokio::test]
async fn write_verification_waits_for_the_hash_of_a_reported_write() {
    let fx = &FX.write_verification;
    let wait = FX.approvals.short.observe_wait_ms;
    for released in [false, true] {
        let fixture = HostFixture::new();
        let pi = &fixture.fakes.pi;
        pi.hold_replies(&fx.split);
        let held = Gate::new();
        let opts = Opts {
            hooks: EngineHooks {
                write_hash_gate: Some(held.gate.clone()),
                ..EngineHooks::default()
            },
            ..Opts::tuned(|o| {
                o.timing.tools.observe_wait = wait;
            })
        };
        let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
        let (chat, hook) = held_write_turn(&mut host, None, &fx.prompt).await;
        let write = call("workspace_write");
        let allow = hook.check("write", write).await;
        assert!(allowed(&allow), "{allow}");
        publish_fake_write(pi, write);
        let sent = std::time::Instant::now();
        let report = tokio::spawn({
            let hook = hook.clone();
            async move { hook.report(&allow).await }
        });
        held.wait_held().await;
        assert!(report.await.unwrap().is_some(), "the report was answered");
        pi.release_reply(&hook.session).unwrap();
        if released {
            held.release.send(()).unwrap();
            assert_eq!(host.finish(&chat).await.ok(), fx.split);
        } else {
            let reply = host.finish(&chat).await;
            assert!(
                sent.elapsed() >= wait,
                "the turn ended before the hash ran out"
            );
            assert_unverified(&host, &reply, &fx.fallback);
        }
        host.shutdown().await;
    }
}

/// A check whose file EVY could not look at within `tools.observe_wait` is refused as
/// unavailable, and still counts for its call: the same call is not checked twice.
#[tokio::test]
async fn a_check_whose_file_could_not_be_looked_at_in_time_is_refused_and_counted() {
    let fx = &FX.write_verification;
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_replies(&fx.split);
    let write = call("workspace_write");
    let path = publish_fake_write(pi, write);
    let max = LIMITS["tools"]["max_observed_bytes"].as_u64().unwrap();
    std::fs::write(&path, vec![0; usize::try_from(max).unwrap()]).unwrap();
    let opts = Opts::tuned(|o| {
        o.timing.tools.observe_wait = FX.approvals.short.look_wait_ms;
    });
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let (chat, hook) = held_write_turn(&mut host, None, &fx.prompt).await;
    let late = hook.check("late", write).await;
    assert!(denied(&late, HookDenial::Unavailable.as_str()), "{late}");
    let again = hook.check("late", write).await;
    assert!(denied(&again, reason("repeated_call")), "{again}");
    pi.release_reply(&hook.session).unwrap();
    host.finish(&chat).await;
    host.shutdown().await;
}

#[tokio::test]
async fn write_verification_keeps_approval_live_without_treating_it_as_completion() {
    let fx = &FX.write_verification;
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_replies(&fx.split);
    let mut host = fixture.ready().await;
    let overwrite = call("workspace_write");
    // An existing file with other content: writing it replaces something.
    let existing = publish_fake_write(pi, overwrite);
    std::fs::write(&existing, fx.wrong_target.as_bytes()).unwrap();
    for (decision, expected) in [
        (OwnerDecision::Approve, &fx.fallback),
        (OwnerDecision::Decline, &fx.denied),
    ] {
        let (chat, hook) = held_write_turn(&mut host, None, &fx.prompt).await;
        let waiting = hook.ask("overwrite", overwrite);
        let question = host.questions(1).await;
        assert_eq!(question.conversation_id, chat);
        assert_eq!(question.kind, ApprovalKind::Action);
        host.answer(&question, decision);
        let answer = waiting.await.unwrap().unwrap();
        if decision == OwnerDecision::Approve {
            // Allowed, but the runtime never reports it ran.
            assert!(allowed(&answer), "{answer}");
        } else {
            assert!(denied(&answer, reason("declined")), "{answer}");
        }
        pi.release_reply(&hook.session).unwrap();
        let reply = host.finish(&chat).await;
        assert_unverified(&host, &reply, expected);
        assert!(host.turn_ids(&chat).is_empty());
    }
    host.shutdown().await;
}

#[tokio::test]
async fn write_verification_releases_once_then_rebuilds_after_unverified_reply() {
    let fx = &FX.write_verification;
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_replies(&fx.split);
    let mut host = fixture.ready().await;
    let (chat, hook) = held_write_turn(&mut host, None, &fx.prompt).await;
    let write = call("workspace_write");
    let allow = hook.check("write", write).await;
    assert!(allowed(&allow), "{allow}");
    let path = publish_fake_write(pi, write);
    assert!(hook.report(&allow).await.is_some());
    host.wait_snap("the held agent has sent all chunks", |s| {
        s.runtime.context_used.is_some()
    })
    .await;
    assert!(host.turn_ids(&chat).is_empty());
    while let Ok(event) = host.events.try_recv() {
        host.seen.push(event);
    }
    assert!(!host.seen.iter().any(|e| is_message_chunk(e, &chat)));
    pi.release_reply(&hook.session).unwrap();
    host.wait_chunk(&chat).await;
    let reply = host.finish(&chat).await;
    assert_eq!(reply.ok(), fx.split);
    let chunks = host.seen[host.started_at..host.pos]
        .iter()
        .filter(|e| is_message_chunk(e, &chat))
        .count();
    assert_eq!(chunks, 1);
    let turns = host.store.turns(&chat).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].assistant_text, fx.split);
    assert_eq!(
        std::fs::read_to_string(path).unwrap(),
        write["arguments"]["content"].as_str().unwrap()
    );

    // A prior completed operation (including a duplicate report on a reused session) is stale.
    let (_, cached) = held_write_turn(&mut host, Some(&chat), &fx.prompt).await;
    assert_eq!(cached.session, hook.session);
    assert!(cached.report(&allow).await.is_none());
    pi.release_reply(&cached.session).unwrap();
    let reply = host.finish(&chat).await;
    assert_unverified(&host, &reply, &fx.fallback);
    assert_eq!(host.store.turns(&chat).unwrap(), turns);

    let (_, rebuilt) = held_write_turn(&mut host, Some(&chat), &fx.ambiguous).await;
    assert_ne!(rebuilt.session, cached.session);
    let imports = pi.imports();
    let [imported] = imports.as_slice() else {
        panic!("expected one import, got {imports:?}");
    };
    assert_eq!(imported.turns.len(), 1);
    assert_eq!(imported.turns[0].assistant_text, fx.split);
    host.wait_chunk(&chat).await;
    pi.release_reply(&rebuilt.session).unwrap();
    assert_eq!(host.finish(&chat).await.ok(), fx.split);
    host.shutdown().await;
}

#[tokio::test]
async fn write_verification_stop_and_switch_do_not_share_late_effects() {
    let fx = &FX.write_verification;
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_replies(&fx.split);
    let mut host = fixture.ready().await;
    let (chat, hook) = held_write_turn(&mut host, None, &fx.prompt).await;
    let write = call("workspace_write");
    let allow = hook.check("delayed", write).await;
    assert!(allowed(&allow), "{allow}");
    host.wait_snap("the held agent has sent all chunks", |s| {
        s.runtime.context_used.is_some()
    })
    .await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("switch is draining the buffered turn", |s| {
        s.switch
            .as_ref()
            .is_some_and(|s| s.step == SwitchStep::Drain)
    })
    .await;
    let stopped = host.stop(&chat).await;
    assert!(stopped.cancelled);
    assert!(stopped.text.is_empty());
    assert!(host.turn_ids(&chat).is_empty());
    host.wait_ready(RuntimeKind::Hermes).await;

    // The report comes under a launch that is gone: nothing hears it.
    let path = publish_fake_write(pi, write);
    assert!(hook.report(&allow).await.is_none());
    let future = host.prompt(Some(&chat), &fx.prompt).await;
    assert_eq!(future.runtime, RuntimeKind::Hermes);
    assert_unverified(&host, &future, &fx.fallback);
    assert!(path.exists());
    assert!(host.turn_ids(&chat).is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn write_verification_isolates_hosts_and_accepts_a_memory_only_claim() {
    let fx = &FX.write_verification;
    let first = HostFixture::new();
    let second = HostFixture::new();
    first.fakes.pi.hold_replies(&fx.done);
    second.fakes.pi.hold_replies(&fx.done);
    // A directory in place of SQLite makes the audit store unavailable.
    let db = DataLayout::new(&first.dir).permissions_db();
    std::fs::create_dir_all(db).unwrap();
    let (mut verified, mut skipped) = tokio::join!(first.ready(), second.ready());
    let ((a, hook), (b, other)) = tokio::join!(
        held_write_turn(&mut verified, None, &fx.prompt),
        held_write_turn(&mut skipped, None, &fx.prompt),
    );
    let write = call("workspace_write");
    let allow = hook.check("write", write).await;
    assert!(allowed(&allow), "{allow}");
    publish_fake_write(&first.fakes.pi, write);
    assert!(hook.report(&allow).await.is_some());
    first.fakes.pi.release_reply(&hook.session).unwrap();
    second.fakes.pi.release_reply(&other.session).unwrap();
    let (good, bad) = tokio::join!(verified.finish(&a), skipped.finish(&b));
    assert_eq!(good.ok(), fx.done);
    assert_unverified(&skipped, &bad, &fx.fallback);
    tokio::join!(verified.shutdown(), skipped.shutdown());
}

#[tokio::test]
async fn write_verification_keeps_ordinary_clarifications_streaming() {
    let fx = &FX.write_verification;
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_replies(&fx.clarification);
    let mut host = fixture.ready().await;
    let (chat, hook) = held_write_turn(&mut host, None, &fx.ambiguous).await;
    host.wait_chunk(&chat).await;
    fixture.fakes.pi.release_reply(&hook.session).unwrap();
    assert_eq!(host.finish(&chat).await.ok(), fx.clarification);
    host.shutdown().await;
}

#[tokio::test]
async fn write_verification_bounds_the_message_buffer() {
    let fx = &FX.write_verification;
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_replies(&fx.split);
    let opts = Opts::tuned(|o| {
        o.limits.engine.buffered_reply_bytes = fx.done.len();
    });
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let (chat, hook) = held_write_turn(&mut host, None, &fx.prompt).await;
    let write = call("workspace_write");
    let allow = hook.check("write", write).await;
    assert!(allowed(&allow), "{allow}");
    publish_fake_write(pi, write);
    assert!(hook.report(&allow).await.is_some());
    pi.release_reply(&hook.session).unwrap();
    let reply = host.finish(&chat).await;
    assert_unverified(
        &host,
        &reply,
        APPROVAL_TEXT["turn_errors"]["buffered_reply_too_large"]
            .as_str()
            .unwrap(),
    );
    assert!(host.turn_ids(&chat).is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn write_verification_leaves_two_queued_schedule_conversations_independent() {
    let fx = &FX.write_verification;
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    pi.hold_replies(&fx.done);
    let mut host = fixture.ready().await;
    let (active, hook) = held_write_turn(&mut host, None, &fx.prompt).await;
    let baseline = now_ms();
    let due = baseline + FX.scheduling.scheduled_tool_due_in_ms;
    let chats = [new_id(), new_id()];
    for id in &chats {
        host.store
            .create_schedule(
                &host.snap().host_id,
                &ConversationBody {
                    id: id.clone(),
                    title: FX.schedule.title.clone(),
                    created_at_ms: baseline,
                },
                Recurrence {
                    frequency: Frequency::Once,
                    start_local: format_utc_ms(due).trim_end_matches('Z').into(),
                    timezone: FX.schedule.timezone.clone(),
                },
                &fx.prompt,
                baseline,
            )
            .unwrap();
    }
    pi.release_reply(&hook.session).unwrap();
    let reply = host.finish(&active).await;
    assert_unverified(&host, &reply, &fx.fallback);
    host.pass_ms(FX.scheduling.scheduled_tool_due_in_ms);
    for _ in &chats {
        let (chat, _) = host.wait_started().await;
        assert!(chats.contains(&chat));
        assert!(
            matches!(&host.seen[host.started_at], Event::TurnStarted { scheduled: true, user_text, .. } if user_text == &fx.prompt)
        );
        // Scheduled work carries no current owner text for verification and streams normally.
        host.wait_chunk(&chat).await;
        let session = host.snap().runtime.session_id.unwrap();
        pi.release_reply(&session).unwrap();
        assert_eq!(host.finish(&chat).await.ok(), fx.done);
    }
    assert!(chats.iter().all(|chat| host.turn_ids(chat).len() == 1));
    host.shutdown().await;
}

/// Turning native tools off and on again over one data folder: the groups each run gives both
/// runtimes, the checks (names in `approvals.calls`) and what the permission store holds.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InvalidPeerIds {
    garbage: String,
    blank: String,
    later: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Rollback {
    native_tools_on: Vec<ToolGroup>,
    native_tools_off: Vec<ToolGroup>,
    /// A page whose access grant stays in force.
    kept: String,
    /// A send remembered for access and action and reported, sent again under its grants and
    /// never reported, then its action grant withdrawn.
    sent: String,
    states: RollbackStates,
    /// Recovery events in the audit once the interrupted send is marked unknown.
    recovered_events: usize,
}

/// `operations.state` in the permission store.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RollbackStates {
    /// The send allowed again when the host shuts down.
    interrupted: String,
    /// The same send after every later start.
    recovered: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApprovalData {
    prompt: String,
    short: ShortApprovals,
    /// Checks by name: `tool` and `arguments`.
    calls: BTreeMap<String, Value>,
    /// The tab list a browser server prints, for steps on open pages.
    open_pages: String,
    /// What the scripted page namer answers for each site (`null`: it fails).
    page_subjects: BTreeMap<String, Option<String>>,
    /// A site the scripted namer never answers for.
    slow_site: String,
    /// Other arguments a runtime might send for a call id it already checked.
    changed_arguments: Value,
    intents: BTreeMap<String, IntentCase>,
    predictions: BTreeMap<String, Value>,
    malformed_intent: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShortApprovals {
    #[serde(deserialize_with = "millis")]
    approval_timeout_ms: Duration,
    #[serde(deserialize_with = "millis")]
    intent_timeout_ms: Duration,
    #[serde(deserialize_with = "millis")]
    page_subject_timeout_ms: Duration,
    #[serde(deserialize_with = "millis")]
    observe_wait_ms: Duration,
    /// Too short to read and hash a file of `tools.max_observed_bytes`.
    #[serde(deserialize_with = "millis")]
    look_wait_ms: Duration,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct IntentCase {
    text: String,
    selections: Vec<PromptSelection>,
    candidates: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ModelChange {
    /// The documented model override.
    variable: String,
    model: String,
}

/// Fake-agent chunk delays (ms) for turns that must still be streaming at some point.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ChunkDelays {
    streaming_ms: u64,
    drain_race_ms: u64,
    tool_turn_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Backoff {
    attempts: usize,
    #[serde(rename = "delay_ms", deserialize_with = "millis")]
    delay: Duration,
    #[serde(rename = "planned_stop_delay_ms", deserialize_with = "millis")]
    planned_stop_delay: Duration,
}

impl Backoff {
    fn hooks(&self, delay: Duration) -> EngineHooks {
        EngineHooks {
            restart_backoff: Some(vec![delay; self.attempts]),
            ..EngineHooks::default()
        }
    }
}

/// Directory names under each test's temp dir.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    host: String,
    fake_state: PerRuntime,
    other_host: String,
    peers: [String; 3],
    /// `{i}` is the host's index.
    cli_host: String,
    cli_fakes: CliHosts,
    pair_hosts: [String; 2],
    pair_fakes: [String; 2],
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CliHosts {
    a: String,
    s: String,
    c: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Hosts {
    a: String,
    b: String,
    c: String,
    s: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PerRuntime {
    pi: String,
    hermes: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SessionPrefixes {
    /// Ids the fake agent gives `session/new` sessions.
    native: String,
    /// Ids the engine gives imported sessions.
    imported: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Recall {
    plant: String,
    ask: String,
    answer: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RecallCases {
    code: Recall,
    pet: Recall,
    /// Told only in a turn the host never committed: the answer is "unknown".
    pin: Recall,
    car: Recall,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Prompts {
    greeting: String,
    probe: String,
    drain_race: String,
    story: String,
    /// Long enough to still be streaming when the test acts.
    long: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RemoteTurn {
    model: String,
    reply: String,
    duration_ms: i64,
    seq: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleData {
    title: String,
    prompt: String,
    timezone: String,
}

/// Due times relative to now (ms).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scheduling {
    replicated_due_in_ms: i64,
    interrupted_due_in_ms: i64,
    retry_due_in_ms: i64,
    scheduled_tool_due_in_ms: i64,
    /// Records read per origin when counting run attempts.
    run_page: usize,
    peer_grace: PeerGrace,
    missed: Missed,
}

/// A host whose only peer never connects, with a scaled peer startup grace.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerGrace {
    #[serde(rename = "grace_ms", deserialize_with = "millis")]
    grace: Duration,
    due_in_ms: i64,
    /// Generous bound on how long after the grace the run may start.
    #[serde(rename = "late_by_ms", deserialize_with = "millis")]
    late_by: Duration,
}

/// An hourly schedule whose first occurrence was `hours` hours and `extra_ms` ago.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Missed {
    hour_ms: i64,
    hours: i64,
    extra_ms: i64,
}

/// MCP tool names, as the model calls them.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Tools {
    time: String,
    create: String,
    update: String,
    list: String,
    pause: String,
    resume: String,
    remove: String,
    run: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ScheduleTools {
    weekly: Value,
    weekly_prompt: String,
    weekly_next_due_utc: String,
    missing_id: String,
    vague: Value,
    daily: Value,
    another: Value,
    edited_revision: u64,
    removed_revision: u64,
    statuses: Statuses,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Statuses {
    active: String,
    paused: String,
    removed: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryData {
    /// Due time of a one-off schedule, relative to now (ms).
    scheduled_due_in_ms: i64,
    /// Tool calls of a turn synced from a peer.
    tool_activity: Vec<ToolActivity>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PerHostSettings {
    a: HostTuning,
    b: HostTuning,
    /// More start failures than either host retries.
    failing_starts: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HostTuning {
    title_chars: usize,
    restart_attempts: u32,
    #[serde(rename = "restart_delay_ms", deserialize_with = "millis")]
    restart_delay: Duration,
    restart_multiplier: u32,
}

impl HostTuning {
    fn settings(&self) -> evy_host::config::Settings {
        evy_host::config::Settings::defaults_with(|o| {
            o.limits.engine.title_chars = self.title_chars;
            o.timing.engine.restart_delay = self.restart_delay;
            o.timing.engine.restart_multiplier = self.restart_multiplier;
            o.timing.engine.restart_attempts = self.restart_attempts;
        })
        .unwrap()
    }
}

/// The two fake runtimes of one host (state dirs live next to the data dir).
#[derive(Clone)]
struct Fakes {
    pi: Arc<FakeAdapter>,
    hermes: Arc<FakeAdapter>,
}

impl Fakes {
    fn new(root: &Path) -> Fakes {
        Fakes {
            pi: Arc::new(FakeAdapter::new(
                RuntimeKind::Pi,
                root.join(&FX.layout.fake_state.pi),
                AGENT,
            )),
            hermes: Arc::new(FakeAdapter::new(
                RuntimeKind::Hermes,
                root.join(&FX.layout.fake_state.hermes),
                AGENT,
            )),
        }
    }

    fn adapters(&self) -> HashMap<RuntimeKind, Arc<dyn RuntimeAdapter>> {
        let pi: Arc<dyn RuntimeAdapter> = self.pi.clone();
        let hermes: Arc<dyn RuntimeAdapter> = self.hermes.clone();
        HashMap::from([(RuntimeKind::Pi, pi), (RuntimeKind::Hermes, hermes)])
    }
}

struct HostFixture {
    dir: PathBuf,
    fakes: Fakes,
    _temp: tempfile::TempDir,
}

impl HostFixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join(&FX.layout.host);
        let fakes = Fakes::new(temp.path());
        Self {
            dir,
            fakes,
            _temp: temp,
        }
    }

    async fn ready(&self) -> Host {
        Host::ready(&self.dir, &self.fakes, Opts::default()).await
    }

    /// [`Self::ready`] on `kind` instead of the default runtime.
    async fn ready_on(&self, kind: RuntimeKind) -> Host {
        let opts = Opts {
            runtime: Some(kind),
            ..Opts::default()
        };
        Host::ready(&self.dir, &self.fakes, opts).await
    }

    fn assert_intact(&self) {
        assert_intact(&self.dir);
    }
}

fn assert_intact(dir: &Path) {
    let layout = DataLayout::new(dir);
    integrity::assert_intact(&layout.db());
    integrity::assert_intact(&layout.permissions_db());
}

struct Opts {
    name: &'static str,
    runtime: Option<RuntimeKind>,
    sync: SyncConfig,
    hooks: EngineHooks,
    model: Arc<dyn ModelManager>,
    /// `--peer` (also what `--peer-addr` allowlists): pinned peers, allowed beside the saved ones.
    peers: Vec<String>,
    peer_addrs: BTreeMap<String, Vec<SocketAddr>>,
    /// Resolved configuration (packaged defaults when `None`).
    settings: Option<evy_host::config::Settings>,
    /// Answers intent extraction (none: the packaged extractor, which proposes nothing).
    intent: Option<IntentScript>,
    /// Names each page's subject: [`scripted_pages`] unless a test brings its own (none: no
    /// namer, so no page is established).
    pages: Option<PageScript>,
    /// Answers the classifier (none: no classifier, so the decision table alone decides).
    classifier: Option<ClassifierScript>,
    /// Load the packaged classifier with the native library from this folder instead.
    packaged_classifier: Option<PathBuf>,
}

impl Opts {
    /// The packaged settings as `adjust` changes them.
    fn tuned(adjust: impl FnOnce(&mut Operational)) -> Opts {
        Opts {
            settings: Some(evy_host::config::Settings::defaults_with(adjust).unwrap()),
            ..Opts::default()
        }
    }
}

impl Default for Opts {
    fn default() -> Self {
        Opts {
            name: FX.hosts.a.as_str(),
            runtime: None,
            sync: SyncConfig::disabled(),
            hooks: EngineHooks::default(),
            model: Arc::new(NoopModelManager::new()),
            peers: Vec::new(),
            peer_addrs: BTreeMap::new(),
            settings: None,
            intent: None,
            pages: Some(scripted_pages().0),
            classifier: None,
            packaged_classifier: None,
        }
    }
}

struct Host {
    commands: Option<mpsc::UnboundedSender<Command>>,
    events: mpsc::UnboundedReceiver<Event>,
    seen: Vec<Event>,
    /// Index of the next event `wait_event` looks at.
    pos: usize,
    /// Index of the latest `TurnStarted`.
    started_at: usize,
    snapshot: watch::Receiver<HostSnapshot>,
    /// Saved-chat queries, as the UI sends them. `None` once the test drops it.
    history: Option<mpsc::UnboundedSender<HistoryRequest>>,
    /// The engine's own store: reads see its state and writes reach its commit feed.
    store: Arc<Store>,
    done: Option<oneshot::Receiver<()>>,
    observed: Observed,
    /// Moves the engine's clock forward.
    clock: ClockHand,
}

impl Host {
    fn start(dir: &Path, fakes: &Fakes, opts: Opts) -> Host {
        Host::try_start(dir, fakes, opts).expect("engine start")
    }

    fn try_start(dir: &Path, fakes: &Fakes, opts: Opts) -> anyhow::Result<Host> {
        let mut config = HostConfig::new(opts.name, dir);
        if let Some(settings) = opts.settings {
            config = config.with_settings(settings);
        }
        config.runtime = opts.runtime;
        config.peers = opts.peers;
        config.peer_addrs = opts.peer_addrs;
        let mut parts = EngineParts::new(fakes.adapters(), opts.model, opts.sync);
        if let Some(script) = opts.intent {
            // A scripted extractor stands for a benchmarked one.
            parts = parts.with_intent_script(script);
        }
        if let Some(script) = opts.pages {
            parts = parts.with_page_script(script);
        }
        if let Some(script) = opts.classifier {
            parts = parts.with_classifier_script(script);
        }
        if let Some(library) = opts.packaged_classifier {
            config.classifier_library = Some(library);
            parts = parts.with_packaged_classifier();
        }
        parts.hooks = opts.hooks;
        let (clock, hand) = Clock::manual();
        parts.clock = clock;
        let (handle, observed) = Engine::start_with_observed(config, parts)?;
        Ok(Host {
            commands: Some(handle.commands),
            events: handle.events,
            seen: Vec::new(),
            pos: 0,
            started_at: 0,
            snapshot: handle.snapshot,
            history: Some(handle.history),
            store: observed.store.clone(),
            observed,
            clock: hand,
            done: Some(handle.done),
        })
    }

    async fn ready(dir: &Path, fakes: &Fakes, opts: Opts) -> Host {
        let kind = opts.runtime.unwrap_or(
            evy_host::config::Settings::defaults()
                .host()
                .runtime_fallback(),
        );
        let mut host = Host::start(dir, fakes, opts);
        host.wait_ready(kind).await;
        host
    }

    /// Moves the engine's clock `ms` forward: what was due within that time is due now.
    fn pass_ms(&self, ms: i64) {
        self.clock
            .advance(Duration::from_millis(u64::try_from(ms).unwrap()));
    }

    fn send(&self, cmd: Command) {
        self.commands
            .as_ref()
            .expect("engine stopped")
            .send(cmd)
            .expect("engine gone");
    }

    async fn pull(&mut self) {
        let event = timeout(TIMING.timeout(), self.events.recv())
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "no event within {:?}; seen: {:#?}",
                    TIMING.timeout(),
                    self.tail()
                )
            })
            .expect("event channel closed");
        self.seen.push(event);
    }

    fn tail(&self) -> Vec<&Event> {
        self.seen
            .iter()
            .rev()
            .filter(|e| !matches!(e, Event::Chunk { .. }))
            .take(FX.diagnostic_events)
            .collect()
    }

    /// The next event (from `pos` on) matching `pred`; `pos` moves past it.
    async fn wait_event(&mut self, pred: impl Fn(&Event) -> bool) -> Event {
        loop {
            while self.pos < self.seen.len() {
                let e = &self.seen[self.pos];
                self.pos += 1;
                if pred(e) {
                    return e.clone();
                }
            }
            self.pull().await;
        }
    }

    /// Waits for a log line containing `needle` anywhere in the event history (`pos` unchanged).
    async fn wait_logged(&mut self, needle: &str) {
        let mut i = 0;
        loop {
            while i < self.seen.len() {
                if let Event::Log(l) = &self.seen[i]
                    && l.message.contains(needle)
                {
                    return;
                }
                i += 1;
            }
            self.pull().await;
        }
    }

    async fn wait_snap(
        &mut self,
        what: &str,
        pred: impl Fn(&HostSnapshot) -> bool,
    ) -> HostSnapshot {
        let mut rx = self.snapshot.clone();
        let waited = timeout(TIMING.timeout(), async {
            rx.wait_for(|s| pred(s)).await.map(|s| s.clone())
        })
        .await;
        match waited {
            Ok(Ok(s)) => s,
            Ok(Err(_)) => panic!("snapshot closed while waiting for {what}"),
            Err(elapsed) => panic!(
                "timed out waiting for {what} ({elapsed}); snapshot: {:#?}; events: {:#?}",
                self.snapshot.borrow(),
                self.tail()
            ),
        }
    }

    async fn wait_ready(&mut self, kind: RuntimeKind) -> HostSnapshot {
        self.wait_snap(&format!("{kind} ready"), |s| {
            s.runtime.kind == kind && s.runtime.state == RuntimeState::Ready && s.switch.is_none()
        })
        .await
    }

    async fn wait_rollback(&mut self) -> HostSnapshot {
        self.wait_snap("rolled back", |s| {
            s.switch.as_ref().is_some_and(|w| w.error.is_some())
                && s.runtime.kind == RuntimeKind::Pi
                && s.runtime.state == RuntimeState::Ready
        })
        .await
    }

    fn snap(&self) -> HostSnapshot {
        self.snapshot.borrow().clone()
    }

    fn send_prompt(&self, conversation_id: Option<&str>, text: &str) {
        self.send(Command::SendPrompt {
            conversation_id: conversation_id.map(str::to_owned),
            text: text.to_owned(),
        });
    }

    async fn wait_started(&mut self) -> (String, RuntimeKind) {
        let e = self.wait_event(is_admission).await;
        match e {
            Event::TurnStarted {
                conversation_id,
                runtime,
                ..
            } => {
                self.started_at = self.pos - 1;
                (conversation_id, runtime)
            }
            other => panic!("prompt refused: {other:?}"),
        }
    }

    async fn begin(&mut self, conversation_id: Option<&str>, text: &str) -> String {
        self.send_prompt(conversation_id, text);
        self.wait_started().await.0
    }

    async fn finish(&mut self, conversation_id: &str) -> TurnReply {
        let start = self.started_at;
        self.wait_event(|e| is_turn_end(e, conversation_id)).await;
        TurnReply::from_events(conversation_id, &self.seen[start..self.pos])
    }

    async fn prompt(&mut self, conversation_id: Option<&str>, text: &str) -> TurnReply {
        let conv = self.begin(conversation_id, text).await;
        self.finish(&conv).await
    }

    async fn refused(&mut self, conversation_id: Option<&str>, text: &str) -> String {
        self.send_prompt(conversation_id, text);
        match self.wait_event(is_admission).await {
            Event::TurnFailed { error, .. } => error,
            other => panic!("prompt was admitted: {other:?}"),
        }
    }

    async fn wait_chunk(&mut self, conversation_id: &str) {
        self.wait_event(|e| is_message_chunk(e, conversation_id))
            .await;
    }

    async fn switch(&mut self, to: RuntimeKind) {
        self.send(Command::SwitchRuntime(to));
        self.wait_snap(&format!("switched to {to}"), |s| {
            s.selected_runtime == to
                && s.runtime.kind == to
                && s.runtime.state == RuntimeState::Ready
                && s.switch.is_none()
        })
        .await;
    }

    async fn wait_done(&mut self) {
        let done = self.done.take().expect("already stopped");
        timeout(TIMING.timeout(), done)
            .await
            .expect("engine did not stop in time")
            .expect("engine exited without signalling done");
        while let Ok(e) = self.events.try_recv() {
            self.seen.push(e);
        }
    }

    async fn shutdown(&mut self) {
        self.send(Command::Shutdown);
        self.wait_done().await;
    }

    /// Host death: drop the command sender without `Shutdown`.
    async fn kill(&mut self) {
        self.commands = None;
        self.wait_done().await;
    }

    fn turn_ids(&self, conversation_id: &str) -> Vec<String> {
        self.store.turn_ids(conversation_id).unwrap()
    }

    fn ask(&self, request: HistoryRequest) {
        self.history
            .as_ref()
            .expect("history sender dropped")
            .send(request)
            .expect("history worker gone");
    }

    fn ask_list(&self) -> Answer<Vec<ConversationSummary>> {
        let (reply, answer) = oneshot::channel();
        self.ask(HistoryRequest::List { reply });
        answer
    }

    fn ask_open(&self, conversation_id: &str) -> Answer<ConversationHistory> {
        let (reply, answer) = oneshot::channel();
        self.ask(HistoryRequest::Open {
            conversation_id: conversation_id.to_owned(),
            reply,
        });
        answer
    }

    fn ask_permissions(&self) -> Answer<Vec<AuditView>> {
        let (reply, answer) = oneshot::channel();
        self.ask(HistoryRequest::Permissions { reply });
        answer
    }

    /// The permission history, newest first.
    async fn permissions(&self) -> Vec<AuditView> {
        answered("the permission history", self.ask_permissions())
            .await
            .expect("the history worker dropped the reply")
            .expect("the permission history failed")
    }

    async fn list(&self) -> Vec<ConversationSummary> {
        answered("the chat list", self.ask_list())
            .await
            .expect("the history worker dropped the reply")
            .expect("the chat list failed")
    }

    async fn open(&self, conversation_id: &str) -> ConversationHistory {
        answered(
            &format!("chat {conversation_id}"),
            self.ask_open(conversation_id),
        )
        .await
        .expect("the history worker dropped the reply")
        .expect("opening the chat failed")
    }

    fn saved_turns(&self, conversation_id: &str) -> Vec<ConversationTurn> {
        self.store
            .turn_rows(conversation_id)
            .unwrap()
            .into_iter()
            .map(Into::into)
            .collect()
    }

    /// Calls an EVY tool over MCP with `runtime`'s credential, as the runtime does. Returns
    /// the tool's JSON result, or the error text the model would read.
    async fn call_tool(
        &self,
        runtime: RuntimeKind,
        name: &str,
        arguments: Value,
    ) -> Result<Value, String> {
        let (url, authorization) = &self.observed.tool_endpoints[&runtime];
        let call = json!({
            "jsonrpc": RPC.jsonrpc,
            "id": FX.tool_request_id,
            "method": MCP.methods.tools_call,
            "params": {"name": name, "arguments": arguments},
        });
        let response = reqwest::Client::new()
            .post(url)
            .header(reqwest::header::AUTHORIZATION, authorization)
            .json(&call)
            .send()
            .await
            .expect("tool server reachable");
        let response: Value = response.json().await.expect("JSON-RPC response");
        let result = &response["result"];
        let text = result["content"][0]["text"]
            .as_str()
            .unwrap_or_else(|| panic!("no tool result in {response}"));
        if result["isError"] == true {
            Err(text.to_owned())
        } else {
            Ok(serde_json::from_str(text).expect("tool results are JSON"))
        }
    }

    /// Sends `body` on the private permission route with the running launch's hook token, as
    /// its runtime's hook does. Returns the status and the JSON answer (`Null` when there is
    /// none).
    async fn ask_hook(&self, body: &Value) -> (u16, Value) {
        let hook = (self.observed.hook.current()).expect("a launch holds a token");
        (evy_host::runtime::fake::hook_post(&hook, body).await).expect("permission route reachable")
    }

    fn row(&self, conversation_id: &str, kind: RuntimeKind) -> evy_host::store::RuntimeSession {
        self.store
            .runtime_session(conversation_id, kind)
            .unwrap()
            .expect("no runtime session row")
    }
}

type Answer<T> = oneshot::Receiver<Result<T, String>>;

/// The query's answer (`Err` if the engine dropped its reply). Panics if none comes in time.
async fn answered<T>(
    what: &str,
    answer: Answer<T>,
) -> Result<Result<T, String>, oneshot::error::RecvError> {
    timeout(TIMING.timeout(), answer)
        .await
        .unwrap_or_else(|_| panic!("no answer for {what} within {:?}", TIMING.timeout()))
}

/// A gate that holds every read until the test releases it, one read per message.
struct Gate {
    release: std::sync::mpsc::Sender<()>,
    arrived: tokio::sync::Mutex<mpsc::UnboundedReceiver<()>>,
    gate: evy_host::engine::Gate,
}

impl Gate {
    fn new() -> Gate {
        let (release, held) = std::sync::mpsc::channel();
        let (arrived, arrivals) = mpsc::unbounded_channel();
        Gate {
            release,
            arrived: tokio::sync::Mutex::new(arrivals),
            gate: evy_host::engine::Gate {
                arrived,
                release: Arc::new(Mutex::new(held)),
            },
        }
    }

    fn hooks(&self) -> EngineHooks {
        EngineHooks {
            history_gate: Some(self.gate.clone()),
            ..EngineHooks::default()
        }
    }

    /// Waits until the next read is held at the gate.
    async fn wait_held(&self) {
        timeout(TIMING.timeout(), self.arrived.lock().await.recv())
            .await
            .expect("no history read reached the gate")
            .expect("the engine dropped the gate");
    }

    fn release_one(&self) {
        self.release.send(()).expect("the engine dropped the gate");
    }
}

fn key_id(dir: &Path) -> String {
    host_id(&DataLayout::new(dir).load_or_create_secret_key().unwrap())
}

fn read_sync_addrs(dir: &Path) -> Vec<SocketAddr> {
    let text = std::fs::read_to_string(DataLayout::new(dir).sync_addr()).expect("sync.addr");
    let addrs: Vec<SocketAddr> = text.lines().map(|l| l.parse().unwrap()).collect();
    assert!(!addrs.is_empty(), "no sync address in {}", dir.display());
    addrs
}

#[expect(unsafe_code, reason = "libc::kill FFI call")]
fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process exists.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// The stopped host no longer holds its data dir. Tests share one process: a child that another
/// test is spawning at this instant inherits the lock file until it execs, so allow a moment.
async fn lock_released(dir: &Path, what: &str) {
    wait_until(what, || DataLayout::new(dir).lock().is_ok()).await;
}

async fn wait_until(what: &str, f: impl Fn() -> bool) {
    let deadline = tokio::time::Instant::now() + TIMING.timeout();
    while !f() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for {what}"
        );
        tokio::time::sleep(TIMING.poll()).await;
    }
}

fn remote_turn(
    conversation_id: &str,
    user: &str,
    assistant: &str,
    completed_at_ms: i64,
) -> TurnBody {
    TurnBody {
        id: new_id(),
        conversation_id: conversation_id.to_owned(),
        parent_turn_id: None,
        runtime: RuntimeKind::Hermes,
        model: FX.remote_turn.model.clone(),
        user_text: user.into(),
        assistant_text: assistant.into(),
        tool_activity: Vec::new(),
        scheduled: None,
        started_at_ms: completed_at_ms - FX.remote_turn.duration_ms,
        completed_at_ms,
    }
}

fn ids(turns: &[evy_host::runtime::HistoryTurn]) -> Vec<String> {
    turns.iter().map(|t| t.turn_id.clone()).collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn prompt_streams_then_commits_conversation_and_turn() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    fakes.pi.set_chunk_delay_ms(FX.chunk_delays.streaming_ms);
    let mut host = Host::start(&fixture.dir, fakes, Opts::default());

    let states = Arc::new(Mutex::new(Vec::<RuntimeState>::new()));
    let mut rx = host.snapshot.clone();
    let recorder = {
        let states = states.clone();
        tokio::spawn(async move {
            loop {
                let state = rx.borrow_and_update().runtime.state.clone();
                {
                    let mut s = states.lock().unwrap();
                    if s.last() != Some(&state) {
                        s.push(state);
                    }
                }
                if rx.changed().await.is_err() {
                    return;
                }
            }
        })
    };

    let snap = host.wait_ready(RuntimeKind::Pi).await;
    assert!(snap.can_send());
    assert_eq!(snap.runtime.agent.as_ref().unwrap().name, FX.agent_names.pi);
    assert_eq!(fakes.pi.cleanups(), 1);
    assert_eq!(fakes.hermes.cleanups(), 1);
    assert_eq!(fakes.pi.prepares(), 1);

    let reply = host.prompt(None, &FX.prompts.greeting).await;
    assert_eq!(reply.runtime, RuntimeKind::Pi);
    assert_eq!(reply.ok(), FAKE.replies.echo(&FX.prompts.greeting));
    assert!(reply.thoughts >= 1);
    let conv = reply.conversation_id.clone();

    // The records exist by the time TurnFinished arrives.
    let convs = host.store.conversations().unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(convs[0].id, conv);
    assert_eq!(convs[0].title, FX.prompts.greeting);
    let turns = host.store.turns(&conv).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(Some(&turns[0].id), reply.turn_id.as_ref());
    assert_eq!(turns[0].assistant_text, reply.text);
    assert_eq!(turns[0].user_text, FX.prompts.greeting);
    assert_eq!(turns[0].runtime, RuntimeKind::Pi);
    assert_eq!(host.store.counts().unwrap().records, 2);
    let row = host.row(&conv, RuntimeKind::Pi);
    assert!(!row.dirty);
    assert_eq!(row.seen_hash, Store::history_hash(&[turns[0].id.clone()]));

    host.wait_event(|e| matches!(e, Event::StoreChanged)).await;
    let snap = host
        .wait_snap("counts", |s| {
            s.counts.turns == 1 && s.runtime.state == RuntimeState::Ready
        })
        .await;
    assert_eq!(snap.counts.conversations, 1);
    assert_eq!(snap.cursors.get(&snap.host_id), Some(&2));
    assert_eq!(
        snap.runtime.session_id.as_deref(),
        Some(row.session_id.as_str())
    );
    assert!(snap.runtime.last_turn_ms.is_some());
    assert!(snap.runtime.context_used.is_some());
    assert!(snap.active_turn.is_none());

    // Busy → Ready. Snapshots are coalesced, so the recorder may miss the Ready before the turn.
    let seen = states.lock().unwrap().clone();
    let pos_busy = seen
        .iter()
        .position(|s| *s == RuntimeState::Busy)
        .unwrap_or_else(|| panic!("never Busy: {seen:?}"));
    assert!(seen[pos_busy..].contains(&RuntimeState::Ready), "{seen:?}");
    recorder.abort();

    host.wait_logged("committed").await;
    let log = std::fs::read_to_string(DataLayout::new(&fixture.dir).host_log()).unwrap();
    assert!(log.contains("engine: turn"), "{log}");
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn second_prompt_reuses_the_native_session() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;

    let first = host.prompt(None, &FX.recall.code.plant).await;
    first.ok();
    let conv = first.conversation_id;
    let row = host.row(&conv, RuntimeKind::Pi);
    assert!(
        row.session_id.starts_with(&FX.session_prefixes.native),
        "session/new: {row:?}"
    );

    let second = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(second.ok(), FX.recall.code.answer);
    assert!(fixture.fakes.pi.imports().is_empty());
    let after = host.row(&conv, RuntimeKind::Pi);
    assert_eq!(after.session_id, row.session_id);
    assert!(!after.dirty);
    assert_eq!(after.seen_hash, Store::history_hash(&host.turn_ids(&conv)));
    assert_eq!(host.turn_ids(&conv).len(), 2);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_prompt_while_busy_is_refused() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;

    let conv = host.begin(None, &FAKE.keywords.slow).await;
    host.wait_chunk(&conv).await;
    host.wait_snap("busy", |s| {
        s.runtime.state == RuntimeState::Busy && !s.can_send()
    })
    .await;
    let error = host.refused(Some(&conv), &FX.prompts.probe).await;
    assert!(error.contains("still answering"), "{error}");
    let error = host.refused(None, &FX.prompts.probe).await;
    assert!(error.contains("still answering"), "{error}");

    host.send(Command::CancelTurn);
    let reply = host.finish(&conv).await;
    assert!(reply.cancelled, "{reply:?}");
    assert_eq!(host.store.counts().unwrap().records, 0);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cancelled_turn_writes_nothing_and_the_next_prompt_reimports() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;

    let first = host.prompt(None, &FX.recall.code.plant).await;
    first.ok();
    let conv = first.conversation_id;
    let before = host.row(&conv, RuntimeKind::Pi);

    host.begin(Some(&conv), &FAKE.keywords.slow).await;
    host.wait_chunk(&conv).await;
    host.send(Command::CancelTurn);
    let cancelled = host.finish(&conv).await;
    assert!(
        cancelled.cancelled && cancelled.turn_id.is_none(),
        "{cancelled:?}"
    );
    assert!(
        cancelled
            .text
            .starts_with(&fill(&FAKE.replies.tick, &[("n", "1")]))
    );
    assert_eq!(
        host.turn_ids(&conv).len(),
        1,
        "a cancelled turn is not recorded"
    );
    let dirty = host.row(&conv, RuntimeKind::Pi);
    assert!(dirty.dirty);
    assert_eq!(dirty.session_id, before.session_id);

    let next = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(next.ok(), FX.recall.code.answer);
    let imports = fakes.pi.imports();
    assert_eq!(imports.len(), 1);
    assert!(
        imports[0]
            .session_id
            .starts_with(&FX.session_prefixes.imported)
    );
    assert_ne!(imports[0].session_id, before.session_id);
    assert_eq!(ids(&imports[0].turns), vec![first.turn_id.clone().unwrap()]);
    let row = host.row(&conv, RuntimeKind::Pi);
    assert_eq!(row.session_id, imports[0].session_id);
    assert!(!row.dirty);
    assert_eq!(fakes.pi.discarded(), vec![before.session_id.clone()]);
    assert!(!fakes.pi.session_file(&before.session_id).exists());

    let conv2 = host.begin(None, &FAKE.keywords.slow).await;
    host.wait_chunk(&conv2).await;
    host.send(Command::CancelTurn);
    assert!(host.finish(&conv2).await.cancelled);
    assert!(host.store.conversation(&conv2).unwrap().is_none());
    let reply = host.prompt(Some(&conv2), &FX.prompts.greeting).await;
    reply.ok();
    assert_eq!(
        host.store.conversation(&conv2).unwrap().unwrap().title,
        FX.prompts.greeting
    );
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_import_is_retried_under_a_new_session_id() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let conv = host
        .prompt(None, &FX.recall.code.plant)
        .await
        .conversation_id;
    host.switch(RuntimeKind::Hermes).await;

    fakes.hermes.fail_next_import();
    let failed = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert!(failed.turn_id.is_none() && !failed.cancelled, "{failed:?}");
    assert!(
        host.store
            .runtime_session(&conv, RuntimeKind::Hermes)
            .unwrap()
            .is_none(),
        "no mapping after a failed import"
    );

    let ok = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(ok.ok(), FX.recall.code.answer);
    let imports = fakes.hermes.imports();
    assert_eq!(imports.len(), 2);
    assert!(!imports[0].ok && imports[1].ok);
    assert_ne!(imports[0].session_id, imports[1].session_id);
    assert_eq!(
        host.row(&conv, RuntimeKind::Hermes).session_id,
        imports[1].session_id
    );
    assert_eq!(host.turn_ids(&conv).len(), 2);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_load_after_import_is_retried_under_a_new_session_id() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let conv = host
        .prompt(None, &FX.recall.code.plant)
        .await
        .conversation_id;
    host.switch(RuntimeKind::Hermes).await;

    fakes.hermes.corrupt_next_import();
    let failed = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert!(failed.turn_id.is_none(), "{failed:?}");
    assert!(
        failed.error.as_deref().unwrap().contains("loading"),
        "{failed:?}"
    );
    assert!(
        host.store
            .runtime_session(&conv, RuntimeKind::Hermes)
            .unwrap()
            .is_none(),
        "no mapping after a failed load"
    );

    let ok = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(ok.ok(), FX.recall.code.answer);
    let imports = fakes.hermes.imports();
    assert_eq!(imports.len(), 2);
    assert_ne!(imports[0].session_id, imports[1].session_id);
    assert_eq!(
        host.row(&conv, RuntimeKind::Hermes).session_id,
        imports[1].session_id
    );
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hot_swap_keeps_the_conversation_in_both_directions() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;

    let told = host.prompt(None, &FX.recall.code.plant).await;
    told.ok();
    let conv = told.conversation_id;

    host.switch(RuntimeKind::Hermes).await;
    assert_eq!(
        host.snap().runtime.agent.unwrap().name,
        FX.agent_names.hermes
    );
    assert_eq!(fakes.pi.stops(), 1, "the old runtime was stopped");
    let on_hermes = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(on_hermes.runtime, RuntimeKind::Hermes);
    assert_eq!(on_hermes.ok(), FX.recall.code.answer);
    assert_eq!(fakes.hermes.imports().len(), 1);
    assert_eq!(
        host.store
            .get_setting(settings_keys::selected_runtime())
            .unwrap()
            .as_deref(),
        Some(RuntimeKind::Hermes.as_str())
    );

    host.switch(RuntimeKind::Pi).await;
    let back = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(back.runtime, RuntimeKind::Pi);
    assert_eq!(back.ok(), FX.recall.code.answer);
    // Pi's session missed the Hermes turn, so it re-imported both turns.
    let pi_imports = fakes.pi.imports();
    assert_eq!(pi_imports.len(), 1);
    assert_eq!(pi_imports[0].turns.len(), 2);
    let turns = host.store.turns(&conv).unwrap();
    let runtimes: Vec<_> = turns.iter().map(|t| t.runtime).collect();
    assert_eq!(
        runtimes,
        vec![RuntimeKind::Pi, RuntimeKind::Hermes, RuntimeKind::Pi]
    );
    assert_eq!(fakes.pi.starts(), 2);
    assert_eq!(fakes.hermes.stops(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switch_waits_for_the_active_turn_and_refuses_prompts_while_draining() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    fakes.pi.hold_turns().unwrap();
    let mut host = fixture.ready().await;
    let store = host.store.clone();
    let turns_at_stop = Arc::new(Mutex::new(None));
    {
        let turns_at_stop = turns_at_stop.clone();
        fakes.pi.on_stop(move || {
            *turns_at_stop.lock().unwrap() = Some(store.counts().unwrap().turns);
        });
    }

    let conv = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&conv).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host
        .wait_snap("draining", |s| s.runtime.state == RuntimeState::Draining)
        .await;
    assert_eq!(snap.switch.as_ref().unwrap().step, SwitchStep::Drain);
    assert!(snap.active_turn.is_some());
    assert!(!snap.can_send());

    let error = host.refused(None, &FX.prompts.probe).await;
    assert!(error.contains("switching to Hermes"), "{error}");

    fakes.pi.release_turns().unwrap();
    let reply = host.finish(&conv).await;
    assert_eq!(reply.ok(), FAKE.replies.echo(&FX.prompts.long));
    host.wait_ready(RuntimeKind::Hermes).await;
    assert_eq!(
        *turns_at_stop.lock().unwrap(),
        Some(1),
        "committed before Pi stopped"
    );
    let turns = host.store.turns(&conv).unwrap();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].runtime, RuntimeKind::Pi);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_finishing_as_drain_begins_is_committed_before_the_old_runtime_stops() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    fakes.pi.set_chunk_delay_ms(FX.chunk_delays.drain_race_ms);
    let mut host = fixture.ready().await;
    let store = host.store.clone();
    let turns_at_stop = Arc::new(Mutex::new(None));
    {
        let turns_at_stop = turns_at_stop.clone();
        fakes.pi.on_stop(move || {
            *turns_at_stop.lock().unwrap() = Some(store.counts().unwrap().turns);
        });
    }

    let gate = fakes.hermes.hold_next_prepare();
    host.send_prompt(None, &FX.prompts.drain_race);
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let (conv, _) = host.wait_started().await;
    host.wait_chunk(&conv).await;
    // Drain begins while the reply is finishing.
    gate.notify_one();
    let reply = host.finish(&conv).await;
    assert_eq!(reply.ok(), FAKE.replies.echo(&FX.prompts.drain_race));
    host.wait_ready(RuntimeKind::Hermes).await;
    assert_eq!(*turns_at_stop.lock().unwrap(), Some(1));
    assert_eq!(host.turn_ids(&conv).len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancel_during_drain_lets_the_switch_proceed() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;

    let conv = host.begin(None, &FAKE.keywords.slow).await;
    host.wait_chunk(&conv).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("draining", |s| s.runtime.state == RuntimeState::Draining)
        .await;
    host.send(Command::CancelTurn);
    let reply = host.finish(&conv).await;
    assert!(reply.cancelled, "{reply:?}");
    host.wait_ready(RuntimeKind::Hermes).await;
    assert_eq!(host.snap().selected_runtime, RuntimeKind::Hermes);
    assert_eq!(host.store.counts().unwrap().turns, 0);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn switching_to_the_selected_runtime_is_a_no_op() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let pid = fakes.pi.agent_pid().unwrap();

    host.send(Command::SwitchRuntime(RuntimeKind::Pi));
    host.wait_logged("already selected").await;
    let snap = host.snap();
    assert!(snap.switch.is_none());
    assert_eq!(snap.runtime.state, RuntimeState::Ready);
    assert_eq!(
        (fakes.pi.prepares(), fakes.pi.starts(), fakes.pi.stops()),
        (1, 1, 0)
    );
    assert_eq!(fakes.hermes.prepares(), 0);
    assert_eq!(fakes.pi.agent_pid(), Some(pid));
    host.prompt(None, &FX.prompts.greeting).await.ok();
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_second_switch_request_is_refused_while_one_runs() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;

    let gate = fakes.hermes.hold_next_prepare();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("preparing", |s| {
        s.switch
            .as_ref()
            .is_some_and(|w| w.step == SwitchStep::Prepare)
    })
    .await;
    // The current runtime keeps answering while the target prepares.
    host.prompt(None, &FX.prompts.greeting).await.ok();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.send(Command::SwitchRuntime(RuntimeKind::Pi));
    host.wait_logged("switch to Pi refused").await;
    host.wait_logged("switch to Hermes refused").await;
    gate.notify_one();
    host.wait_ready(RuntimeKind::Hermes).await;
    assert_eq!(fakes.hermes.prepares(), 1);
    assert_eq!(fakes.hermes.starts(), 1);
    assert_eq!(host.snap().selected_runtime, RuntimeKind::Hermes);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_target_start_rolls_back_to_the_previous_runtime() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let conv = host
        .prompt(None, &FX.recall.code.plant)
        .await
        .conversation_id;

    fakes.hermes.fail_next_starts(1);
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host.wait_rollback().await;
    let status = snap.switch.unwrap();
    assert_eq!(
        (status.from, status.to),
        (RuntimeKind::Pi, RuntimeKind::Hermes)
    );
    assert!(status.error.unwrap().contains("scripted start failure"));
    assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    assert_ne!(
        host.store
            .get_setting(settings_keys::selected_runtime())
            .unwrap()
            .as_deref(),
        Some(RuntimeKind::Hermes.as_str())
    );
    assert_eq!(fakes.hermes.stops(), 1, "the failed target was stopped");
    assert_eq!(fakes.pi.starts(), 2, "Pi was started again");

    let reply = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(reply.runtime, RuntimeKind::Pi);
    assert_eq!(reply.ok(), FX.recall.code.answer);
    host.shutdown().await;
    fixture.assert_intact();
}

/// A failed stop of the old runtime fails the switch before the target starts; Pi comes back with
/// the error; the failed switch cleared its in-flight state, so the next switch runs to
/// completion. (The held-rollback quit test checks what is shown while rollback runs.)
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_stop_rolls_back_and_a_later_switch_succeeds() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let conv = host
        .prompt(None, &FX.recall.code.plant)
        .await
        .conversation_id;
    let old_pid = fakes.pi.agent_pid().unwrap();
    assert!(alive(old_pid));

    fakes.pi.fail_next_stop();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host.wait_rollback().await;
    let status = snap.switch.unwrap();
    assert_eq!(
        (status.from, status.to, status.step),
        (RuntimeKind::Pi, RuntimeKind::Hermes, SwitchStep::RollBack)
    );
    let error = status.error.unwrap();
    assert!(error.contains("stopping Pi"), "{error}");
    assert!(error.contains("scripted stop failure"), "{error}");
    host.wait_logged("switch to Hermes failed").await;
    assert_eq!(
        fakes.hermes.starts(),
        0,
        "the failed switch never started Hermes"
    );
    assert_eq!(fakes.pi.stops(), 1);
    assert_eq!(fakes.pi.starts(), 2, "Pi was started again");
    assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    assert_ne!(
        host.store
            .get_setting(settings_keys::selected_runtime())
            .unwrap()
            .as_deref(),
        Some(RuntimeKind::Hermes.as_str())
    );
    assert!(!alive(old_pid), "the old Pi agent was shut down");
    let restarted = fakes.pi.agent_pid().unwrap();
    assert_ne!(restarted, old_pid);
    assert!(alive(restarted));

    let reply = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(reply.runtime, RuntimeKind::Pi);
    assert_eq!(reply.ok(), FX.recall.code.answer);

    host.switch(RuntimeKind::Hermes).await;
    assert!(host.snap().switch.is_none());
    assert_eq!(fakes.hermes.starts(), 1);
    assert_eq!(
        fakes.pi.stops(),
        2,
        "the restarted Pi was stopped for the second switch"
    );
    assert_eq!(
        host.store
            .get_setting(settings_keys::selected_runtime())
            .unwrap()
            .as_deref(),
        Some(RuntimeKind::Hermes.as_str())
    );
    let on_hermes = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(on_hermes.runtime, RuntimeKind::Hermes);
    assert_eq!(on_hermes.ok(), FX.recall.code.answer);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_stop_rolls_back_when_stopping_the_unstarted_target_also_fails() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;

    fakes.pi.fail_next_stop();
    fakes.hermes.fail_next_stop();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host.wait_rollback().await;
    let error = snap.switch.unwrap().error.unwrap();
    assert!(error.contains("stopping Pi"), "{error}");
    assert!(!error.contains("stopping Hermes"), "{error}");
    host.wait_logged("stopping Hermes").await;

    assert_eq!(fakes.hermes.starts(), 0);
    assert_eq!(
        fakes.hermes.stops(),
        1,
        "rollback stopped the target and continued"
    );
    assert_eq!(fakes.pi.stops(), 1);
    assert_eq!(fakes.pi.starts(), 2);
    assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    assert_eq!(
        host.prompt(None, &FX.prompts.greeting).await.runtime,
        RuntimeKind::Pi
    );
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_stop_and_a_failed_rollback_start_leaves_the_runtime_failed() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let conv = host
        .prompt(None, &FX.recall.code.plant)
        .await
        .conversation_id;
    let old_pid = fakes.pi.agent_pid().unwrap();

    fakes.pi.fail_next_stop();
    fakes.pi.fail_next_starts(1);
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host
        .wait_snap("rollback failed", |s| {
            s.switch.as_ref().is_some_and(|w| w.error.is_some())
                && s.runtime.kind == RuntimeKind::Pi
                && matches!(s.runtime.state, RuntimeState::Failed { .. })
        })
        .await;
    let status = snap.switch.unwrap();
    assert_eq!(
        (status.from, status.to, status.step),
        (RuntimeKind::Pi, RuntimeKind::Hermes, SwitchStep::RollBack)
    );
    let switch_error = status.error.unwrap();
    assert!(switch_error.contains("stopping Pi"), "{switch_error}");
    assert!(
        switch_error.contains("scripted stop failure"),
        "{switch_error}"
    );
    let RuntimeState::Failed { error } = snap.runtime.state else {
        unreachable!()
    };
    assert!(error.contains("starting Pi"), "{error}");
    assert!(error.contains("scripted start failure"), "{error}");
    assert!(snap.runtime.agent.is_none());
    assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    assert_ne!(
        host.store
            .get_setting(settings_keys::selected_runtime())
            .unwrap()
            .as_deref(),
        Some(RuntimeKind::Hermes.as_str())
    );
    assert_eq!(fakes.hermes.starts(), 0, "the target was never started");
    assert_eq!(fakes.pi.stops(), 1);
    assert_eq!(fakes.pi.starts(), 2, "the rollback start was attempted");
    assert!(!alive(old_pid), "the old agent was shut down");
    host.wait_logged("going back failed too").await;

    let refused = host.refused(Some(&conv), &FX.recall.code.ask).await;
    assert!(refused.contains("can't answer"), "{refused}");
    assert!(refused.contains("scripted start failure"), "{refused}");

    tokio::time::sleep(TIMING.settle()).await;
    assert_eq!(fakes.pi.starts(), 2, "a failed rollback is not retried");
    assert_eq!(fakes.hermes.starts(), 0);
    host.shutdown().await;
    fixture.assert_intact();
}

/// EVY cannot prepare this launch's command prefix (its mark file cannot be written): the start
/// fails and says so, rather than leaving a runtime whose every command is denied.
#[tokio::test]
async fn a_launch_that_cannot_prepare_commands_fails_the_start() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let place = native_tools::command_marks(&DataLayout::new(&fixture.dir), RuntimeKind::Pi);
    let blocked = Path::new(&pi.describe().session_cwd).join(place.path.file_name().unwrap());
    std::fs::create_dir_all(&blocked).unwrap();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let snap = host
        .wait_snap("the start failed", |s| {
            matches!(s.runtime.state, RuntimeState::Failed { .. })
        })
        .await;
    let RuntimeState::Failed { error } = snap.runtime.state else {
        unreachable!()
    };
    assert!(error.contains("starting Pi"), "{error}");
    assert!(error.contains(blocked.to_str().unwrap()), "{error}");
    host.wait_logged(&error).await;
    assert_eq!(pi.agent_pid(), None, "nothing was started");

    std::fs::remove_dir(&blocked).unwrap();
    host.send(Command::RestartRuntime);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_target_prepare_changes_nothing() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let pid = fakes.pi.agent_pid().unwrap();

    fakes.hermes.fail_next_prepare();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host
        .wait_snap("switch failed", |s| {
            s.switch.as_ref().is_some_and(|w| w.error.is_some())
        })
        .await;
    assert_eq!(snap.switch.unwrap().step, SwitchStep::Prepare);
    assert_eq!(snap.runtime.state, RuntimeState::Ready);
    assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    assert_eq!((fakes.pi.starts(), fakes.pi.stops()), (1, 0));
    assert_eq!(fakes.hermes.starts(), 0);
    assert_eq!(fakes.pi.agent_pid(), Some(pid));
    assert!(alive(pid));
    assert_eq!(
        host.prompt(None, &FX.prompts.greeting).await.runtime,
        RuntimeKind::Pi
    );

    host.switch(RuntimeKind::Hermes).await;
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failing_selection_write_rolls_back() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;

    let fault = WriteFault::on_selected_runtime(
        &DataLayout::new(&fixture.dir).db(),
        &[Write::Insert, Write::Update],
    );

    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host.wait_rollback().await;
    let status = snap.switch.unwrap();
    assert_eq!(status.step, SwitchStep::RollBack);
    assert!(status.error.unwrap().contains("saving the selection"));
    assert_eq!(snap.selected_runtime, RuntimeKind::Pi);
    assert_eq!(fakes.hermes.starts(), 1, "the target had started");
    assert_eq!(fakes.hermes.stops(), 1, "and was stopped again");
    assert_eq!(fakes.pi.starts(), 2);
    assert_eq!(
        host.prompt(None, &FX.prompts.greeting).await.runtime,
        RuntimeKind::Pi
    );

    drop(fault);
    host.switch(RuntimeKind::Hermes).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// Rollback could not stop the target that had started, so it may still run: quitting stops it
/// too, after the current runtime.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quitting_after_a_rollback_whose_stop_failed_stops_both_runtimes() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let stops = Arc::new(Mutex::new(Vec::new()));
    for (fake, kind) in [
        (&fakes.pi, RuntimeKind::Pi),
        (&fakes.hermes, RuntimeKind::Hermes),
    ] {
        let stops = stops.clone();
        fake.on_stop(move || stops.lock().unwrap().push(kind));
    }
    let _fault =
        WriteFault::on_selected_runtime(&DataLayout::new(&fixture.dir).db(), &[Write::Insert]);

    fakes.hermes.fail_next_stop();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_rollback().await;
    host.wait_logged("stopping Hermes: scripted stop failure")
        .await;
    assert_eq!(fakes.hermes.starts(), 1, "the target had started");
    assert_eq!(
        *stops.lock().unwrap(),
        [RuntimeKind::Pi, RuntimeKind::Hermes]
    );

    host.shutdown().await;
    assert_eq!(
        *stops.lock().unwrap(),
        [
            RuntimeKind::Pi,
            RuntimeKind::Hermes,
            RuntimeKind::Pi,
            RuntimeKind::Hermes
        ],
        "quitting stops Pi, then Hermes"
    );
}

/// Quit while rollback is stuck stopping the target: both runtimes are still stopped, and the
/// engine does not wait for that stop to finish.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quitting_during_a_rollback_stops_both_runtimes() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let old_pid = fakes.pi.agent_pid().unwrap();

    let _held = fakes.hermes.hold_next_stop();
    fakes.pi.fail_next_stop();
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("rolling back", |s| {
        s.switch
            .as_ref()
            .is_some_and(|w| w.step == SwitchStep::RollBack && w.error.is_none())
    })
    .await;
    timeout(TIMING.short_timeout(), async {
        while fakes.hermes.stops() == 0 {
            tokio::time::sleep(TIMING.poll()).await;
        }
    })
    .await
    .expect("rollback did not reach Hermes stop");
    assert!(
        host.snap()
            .switch
            .as_ref()
            .is_some_and(|w| w.step == SwitchStep::RollBack && w.error.is_none()),
        "rollback shows no error while it stops Hermes, and quit arrives before it does"
    );

    host.shutdown().await;
    assert_eq!(host.snap().runtime.state, RuntimeState::Stopped);
    assert_eq!(
        fakes.pi.starts(),
        1,
        "rollback was aborted before Pi restarted"
    );
    assert_eq!(fakes.hermes.starts(), 0);
    assert_eq!(fakes.pi.stops(), 2, "the failed switch plus quit");
    assert_eq!(fakes.hermes.stops(), 2, "the held rollback stop plus quit");
    assert!(!alive(old_pid));
    lock_released(&fixture.dir, "lock released").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn quitting_still_finishes_when_stopping_the_second_runtime_fails() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let pid = fakes.pi.agent_pid().unwrap();

    fakes.hermes.fail_next_stop();
    host.shutdown().await;
    assert_eq!(host.snap().runtime.state, RuntimeState::Stopped);
    assert!(host.seen.iter().any(|e| matches!(
        e,
        Event::Log(l) if l.message.contains("stopping Hermes") && l.message.contains("scripted stop failure")
    )));
    assert_eq!(fakes.pi.stops(), 1);
    assert_eq!(fakes.hermes.stops(), 1);
    assert!(!alive(pid));
    lock_released(&fixture.dir, "lock released").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_crash_mid_turn_fails_the_turn_and_restarts_the_runtime() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let conv = host
        .prompt(None, &FX.recall.code.plant)
        .await
        .conversation_id;
    let old_pid = fakes.pi.agent_pid().unwrap();

    let crashed = host.prompt(Some(&conv), &FAKE.keywords.crash).await;
    assert!(
        crashed.turn_id.is_none() && !crashed.cancelled,
        "{crashed:?}"
    );
    assert_eq!(host.turn_ids(&conv).len(), 1);

    // Default backoff: the first restart comes after 1 s.
    let snap = host
        .wait_snap("restarted", |s| {
            s.runtime.state == RuntimeState::Ready && s.runtime.restart_count == 1
        })
        .await;
    assert_eq!(fakes.pi.starts(), 2);
    assert_ne!(fakes.pi.agent_pid(), Some(old_pid));
    assert!(snap.runtime.agent.is_some());

    let reply = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(reply.ok(), FX.recall.code.answer);
    assert_eq!(
        fakes.pi.imports().len(),
        1,
        "the crashed turn left the row dirty"
    );
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_restarts_back_off_then_fail_and_restart_runtime_recovers() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let backoff = &FX.restart_backoff;
    let hooks = backoff.hooks(backoff.delay);
    let opts = Opts {
        hooks,
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, fakes, opts).await;

    fakes.pi.fail_next_starts(backoff.attempts);
    let crashed = host.prompt(None, &FAKE.keywords.crash).await;
    assert!(crashed.turn_id.is_none());
    let snap = host
        .wait_snap("failed", |s| {
            matches!(s.runtime.state, RuntimeState::Failed { .. })
        })
        .await;
    assert_eq!(snap.runtime.restart_count as usize, backoff.attempts);
    assert_eq!(fakes.pi.starts(), backoff.attempts + 1);
    let error = host.refused(None, &FX.prompts.probe).await;
    assert!(error.contains("can't answer"), "{error}");

    host.send(Command::RestartRuntime);
    let snap = host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(snap.runtime.restart_count, 0);
    assert_eq!(fakes.pi.starts(), backoff.attempts + 2);
    host.prompt(None, &FX.prompts.greeting).await.ok();
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_runtime_replaces_the_connection() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let conv = host
        .prompt(None, &FX.recall.code.plant)
        .await
        .conversation_id;
    let old_pid = fakes.pi.agent_pid().unwrap();

    host.send(Command::RestartRuntime);
    host.wait_snap("restarted", |s| {
        s.runtime.state == RuntimeState::Ready && s.runtime.agent.is_some()
    })
    .await;
    wait_until("new agent", || fakes.pi.starts() == 2).await;
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(fakes.pi.stops(), 1);
    assert_eq!(fakes.pi.prepares(), 2);
    assert_ne!(fakes.pi.agent_pid(), Some(old_pid));
    // A planned restart is not a supervised one.
    assert_eq!(host.snap().runtime.restart_count, 0);
    // The row is clean but the new connection has not loaded it: load, no import.
    assert_eq!(
        host.prompt(Some(&conv), &FX.recall.code.ask).await.ok(),
        FX.recall.code.answer
    );
    assert!(fakes.pi.imports().is_empty());
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_planned_stop_during_a_switch_is_not_supervised() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let backoff = &FX.restart_backoff;
    let hooks = backoff.hooks(backoff.planned_stop_delay);
    let opts = Opts {
        hooks,
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, fakes, opts).await;
    let pi_pid = fakes.pi.agent_pid().unwrap();

    host.switch(RuntimeKind::Hermes).await;
    wait_until("old Pi agent exits", || !alive(pi_pid)).await;
    // Many times the restart delay: a supervised restart would have happened by now.
    tokio::time::sleep(TIMING.settle()).await;
    assert_eq!(fakes.pi.starts(), 1);
    let snap = host.snap();
    assert_eq!(snap.runtime.restart_count, 0);
    assert_eq!(
        (snap.runtime.kind, snap.runtime.state),
        (RuntimeKind::Hermes, RuntimeState::Ready)
    );
    host.shutdown().await;
}

fn insert_peer_turn(host: &Host, origin: &str, turn: &TurnBody) {
    let outcome = host
        .store
        .insert_remote(&Record {
            id: turn.id.clone(),
            origin: origin.to_owned(),
            seq: FX.remote_turn.seq,
            kind: RecordKind::Turn,
            body: serde_json::to_value(turn).unwrap(),
        })
        .unwrap();
    assert_eq!(outcome, evy_host::store::InsertOutcome::Inserted);
}

/// A turn that used tools on the other runtime is imported with its reply untouched: the tool
/// record follows the request, so the runtime never reads one as something it once wrote.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_imported_turn_keeps_its_tool_calls_out_of_the_reply() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let conv = host
        .prompt(None, &FX.recall.code.plant)
        .await
        .conversation_id;
    let other = key_id(&fixture.dir.with_file_name(&FX.layout.other_host));
    let mut peer = remote_turn(&conv, &FX.recall.pet.plant, &FX.remote_turn.reply, now_ms());
    peer.tool_activity = FX.history.tool_activity.clone();
    insert_peer_turn(&host, &other, &peer);

    host.prompt(Some(&conv), &FX.recall.pet.ask).await.ok();
    let import = fakes.pi.imports().pop().unwrap();
    let imported = (import.turns.iter())
        .find(|turn| turn.turn_id == peer.id)
        .unwrap();
    assert_eq!(imported.assistant_text, FX.remote_turn.reply);
    assert!(imported.user_text.starts_with(&FX.recall.pet.plant));
    for call in &FX.history.tool_activity {
        let title = call.title.as_deref().unwrap();
        assert!(imported.user_text.contains(title), "{imported:?}");
        assert!(!imported.assistant_text.contains(title), "{imported:?}");
    }
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_turn_synced_mid_turn_leaves_the_row_dirty_and_the_next_prompt_reimports_in_order() {
    let tmp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new(tmp.path());
    let mut host = Host::ready(&tmp.path().join(&FX.layout.host), &fakes, Opts::default()).await;
    let first = host.prompt(None, &FX.recall.code.plant).await;
    let conv = first.conversation_id.clone();

    fakes.pi.hold_turns().unwrap();
    host.begin(Some(&conv), &FX.prompts.long).await;
    host.wait_chunk(&conv).await;
    let other = key_id(&tmp.path().join(&FX.layout.other_host));
    let remote = remote_turn(&conv, &FX.recall.pet.plant, &FX.remote_turn.reply, now_ms());
    insert_peer_turn(&host, &other, &remote);
    fakes.pi.release_turns().unwrap();
    let mine = host.finish(&conv).await;
    mine.ok();

    let row = host.row(&conv, RuntimeKind::Pi);
    assert!(row.dirty, "the native session missed the synced turn");
    let canonical = host.turn_ids(&conv);
    assert_eq!(
        canonical,
        vec![
            first.turn_id.clone().unwrap(),
            remote.id.clone(),
            mine.turn_id.clone().unwrap()
        ]
    );

    let next = host.prompt(Some(&conv), &FX.recall.pet.ask).await;
    assert_eq!(next.ok(), FX.recall.pet.answer);
    let imports = fakes.pi.imports();
    assert_eq!(imports.len(), 1);
    assert_eq!(ids(&imports[0].turns), canonical);
    assert_ne!(imports[0].session_id, row.session_id);
    host.shutdown().await;
    assert_intact(&tmp.path().join(&FX.layout.host));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_death_before_the_commit_discards_the_reply() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let hooks = EngineHooks::default();
    let opts = Opts {
        hooks: hooks.clone(),
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, fakes, opts).await;
    let first = host.prompt(None, &FX.recall.code.plant).await;
    let conv = first.conversation_id.clone();

    hooks.die_before_commit.store(true, Ordering::SeqCst);
    host.begin(Some(&conv), &FX.recall.pin.plant).await;
    host.wait_done().await;
    let finished = host
        .seen
        .iter()
        .filter(|e| matches!(e, Event::TurnFinished { .. }))
        .count();
    assert_eq!(finished, 1, "the second turn never finished");
    // The runtime finished and saved the reply in its own session; the store did not.
    let row = host.row(&conv, RuntimeKind::Pi);
    assert!(row.dirty);
    let native = std::fs::read_to_string(fakes.pi.session_file(&row.session_id)).unwrap();
    assert!(native.contains(&FX.recall.pin.plant), "{native}");
    assert_eq!(host.turn_ids(&conv).len(), 1);
    drop(host);

    let mut host = fixture.ready().await;
    assert_eq!(host.store.conversations().unwrap().len(), 1);
    assert_eq!(host.turn_ids(&conv), vec![first.turn_id.clone().unwrap()]);
    let reply = host.prompt(Some(&conv), &FX.recall.pin.ask).await;
    assert_eq!(reply.ok(), FX.recall.pin.answer);
    let imports = fakes.pi.imports();
    assert_eq!(imports.len(), 1);
    assert_eq!(ids(&imports[0].turns), vec![first.turn_id.unwrap()]);
    assert_eq!(
        host.prompt(Some(&conv), &FX.recall.code.ask).await.ok(),
        FX.recall.code.answer
    );
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn host_death_after_the_commit_keeps_the_turn_once_and_restart_loads_it() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let first = host.prompt(None, &FX.recall.code.plant).await;
    let conv = first.conversation_id.clone();
    host.kill().await;
    drop(host);

    let mut host = fixture.ready().await;
    let convs = host.store.conversations().unwrap();
    assert_eq!(convs.len(), 1);
    assert_eq!(
        (convs[0].id.as_str(), convs[0].turn_count),
        (conv.as_str(), 1)
    );
    assert_eq!(host.turn_ids(&conv), vec![first.turn_id.unwrap()]);
    assert_eq!(host.snap().counts.turns, 1);
    // The row is clean; the new connection loads the native session instead of importing.
    let reply = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(reply.ok(), FX.recall.code.answer);
    assert!(fixture.fakes.pi.imports().is_empty());
    assert_eq!(host.turn_ids(&conv).len(), 2);
    host.shutdown().await;
    fixture.assert_intact();
}

/// A restart under another model keeps the canonical history but never reuses a native session
/// cached for the old model: the next turn re-imports it, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_model_change_on_restart_reimports_instead_of_reusing_a_session() {
    let case = &FX.model_change;
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let first = host.prompt(None, &FX.recall.code.plant).await;
    let conv = first.conversation_id.clone();
    let before = host.store.turns(&conv).unwrap();
    host.shutdown().await;
    drop(host);
    lock_released(&fixture.dir, "first run released the lock").await;

    let other =
        evy_host::config::Settings::resolve(&evy_host::config::Environment::from_pairs([(
            case.variable.as_str(),
            case.model.as_str(),
        )]))
        .unwrap();
    let opts = || Opts {
        model: Arc::new(NoopModelManager::for_settings(&other)),
        settings: Some(other.clone()),
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, fakes, opts()).await;
    assert_eq!(
        host.store.turns(&conv).unwrap(),
        before,
        "history unchanged"
    );
    let row = host
        .store
        .runtime_session(&conv, RuntimeKind::Pi)
        .unwrap()
        .unwrap();
    assert!(row.dirty, "the cached session is stale");
    let reply = host.prompt(Some(&conv), &FX.recall.code.ask).await;
    assert_eq!(reply.ok(), FX.recall.code.answer);
    let imports = fakes.pi.imports();
    assert_eq!(imports.len(), 1);
    assert_ne!(imports[0].session_id, row.session_id);
    assert_eq!(imports[0].turns.len(), before.len());
    let turns = host.store.turns(&conv).unwrap();
    assert_eq!(turns[..before.len()], before[..]);
    assert_eq!(turns.last().unwrap().model, case.model);
    host.shutdown().await;
    drop(host);
    lock_released(&fixture.dir, "second run released the lock").await;

    // Same model again: the new session is reused, nothing more is imported.
    let mut host = Host::ready(&fixture.dir, fakes, opts()).await;
    host.prompt(Some(&conv), &FX.recall.code.ask).await.ok();
    assert_eq!(fakes.pi.imports().len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shutdown_cancels_the_turn_stops_the_runtime_and_releases_the_lock() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    let mut host = fixture.ready().await;
    let pid = fakes.pi.agent_pid().unwrap();
    assert!(DataLayout::new(&fixture.dir).lock().is_err());

    let conv = host.begin(None, &FAKE.keywords.slow).await;
    host.wait_chunk(&conv).await;
    // Losing every sender once `Shutdown` is in is not host death: the stop stays graceful
    // (the adapter is stopped, which an abrupt stop never does).
    host.send(Command::Shutdown);
    host.commands = None;
    host.wait_done().await;
    assert!(host.seen.iter().any(|e| matches!(
        e,
        Event::TurnFailed { conversation_id, cancelled: true, .. } if *conversation_id == conv
    )));
    assert_eq!(host.store.counts().unwrap().records, 0);
    assert_eq!(fakes.pi.stops(), 1);
    assert!(!alive(pid), "the agent was stopped");
    assert_eq!(host.snap().runtime.state, RuntimeState::Stopped);
    lock_released(&fixture.dir, "lock released").await;
    drop(host);

    let mut host = fixture.ready().await;
    host.prompt(None, &FX.prompts.greeting).await.ok();
    host.shutdown().await;
    fixture.assert_intact();
}

/// A restart while a session is still being set up stops the old agent at once: the stop does
/// not wait for the session task that still holds the connection.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn restart_during_session_setup_stops_the_old_agent() {
    let fixture = HostFixture::new();
    let fakes = &fixture.fakes;
    // The held agent does not read its closed input, so the stop ends with the grace.
    let opts = Opts::tuned(|o| {
        o.timing.engine.stop_grace = TIMING.settle();
    });
    let mut host = Host::ready(&fixture.dir, fakes, opts).await;
    let old_pid = fakes.pi.agent_pid().unwrap();
    fakes.pi.hold_sessions().unwrap();
    host.begin(None, &FX.prompts.greeting).await;

    host.send(Command::RestartRuntime);
    wait_until("the old agent stopped", || !alive(old_pid)).await;
    fakes.pi.release_sessions().unwrap();
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

/// `evy --data-dir target/dev-hosts/a` passes a relative path; runtime launches and hook files
/// need absolute ones, so the engine resolves it before the adapters (and the snapshot) see it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_relative_data_dir_is_made_absolute() {
    let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let fakes = Fakes::new(tmp.path());
    let absolute = tmp.path().join(&FX.layout.host);
    let cwd = std::env::current_dir().unwrap();
    let common = cwd
        .ancestors()
        .find(|a| absolute.starts_with(a))
        .expect("a common ancestor");
    let ups = cwd.strip_prefix(common).unwrap().components().count();
    let relative = (0..ups)
        .fold(PathBuf::new(), |p, _| p.join(".."))
        .join(absolute.strip_prefix(common).unwrap());
    assert!(relative.is_relative());

    let mut host = Host::ready(&relative, &fakes, Opts::default()).await;
    let snap = host.snap();
    assert!(snap.data_dir.is_absolute(), "{}", snap.data_dir.display());
    assert_eq!(
        snap.data_dir.canonicalize().unwrap(),
        absolute.canonicalize().unwrap()
    );
    host.prompt(None, &FX.prompts.greeting).await.ok();
    host.shutdown().await;
    assert_intact(&absolute);
}

/// The saved runtime is the one the next start uses. Any value EVY does not write fails the
/// start, also when a runtime is given at launch, until the setting is put right.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_saved_runtime_evy_does_not_write_fails_the_start() {
    let fixture = HostFixture::new();
    let key = settings_keys::selected_runtime();
    let fallback = evy_host::config::Settings::defaults()
        .host()
        .runtime_fallback();
    let saved = fallback.other();
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, Opts::default()).await;
    assert_eq!(host.store.get_setting(key).unwrap(), None);
    assert_eq!(host.snap().selected_runtime, fallback);
    host.shutdown().await;
    drop(host);

    let db = rusqlite::Connection::open(DataLayout::new(&fixture.dir).db()).unwrap();
    let save = |value: &str| {
        db.execute(
            "INSERT INTO settings(key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [key, value],
        )
        .unwrap()
    };
    let word = saved.as_str();
    for wrong in [
        String::new(),
        format!("{word}x"),
        format!(" {word}"),
        word.to_uppercase(),
    ] {
        save(&wrong);
        for runtime in [None, Some(saved)] {
            let opts = Opts {
                runtime,
                ..Opts::default()
            };
            let error = Host::try_start(&fixture.dir, &fixture.fakes, opts)
                .err()
                .unwrap_or_else(|| panic!("started on {wrong:?} with {runtime:?}"));
            assert!(format!("{error:#}").contains(key), "{error:#}");
        }
    }

    save(word);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    let snap = host.wait_ready(saved).await;
    assert_eq!(snap.selected_runtime, saved);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn hermes_with_a_short_served_context_logs_a_warning() {
    struct ShortContext(watch::Sender<ModelStatus>);
    #[async_trait]
    impl ModelManager for ShortContext {
        fn start(&self, _log: LogSink) {}
        fn status(&self) -> watch::Receiver<ModelStatus> {
            self.0.subscribe()
        }
        async fn shutdown(&self) {}
    }
    let model = ShortContext(watch::Sender::new(ModelStatus {
        state: ModelState::Ready,
        context_length: Some(FX.short_context_tokens),
        ..ModelStatus::default()
    }));

    let fixture = HostFixture::new();
    let opts = Opts {
        runtime: Some(RuntimeKind::Hermes),
        model: Arc::new(model),
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let tokens = FX.short_context_tokens;
    host.wait_logged(&format!("{tokens}-token context")).await;
    assert_eq!(host.snap().model.context_length, Some(tokens));
    assert_eq!(
        host.store
            .get_setting(settings_keys::selected_runtime())
            .unwrap()
            .as_deref(),
        Some(RuntimeKind::Hermes.as_str()),
        "the --runtime override is saved"
    );
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn peers_are_saved_and_applied_live() {
    let tmp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new(tmp.path());
    let dir = tmp.path().join(&FX.layout.host);
    let me = key_id(&dir);
    let [p1, p2, p3] = &FX.layout.peers;
    let peer1 = key_id(&tmp.path().join(p1));
    let peer2 = key_id(&tmp.path().join(p2));
    let opts = || Opts {
        sync: SyncConfig::local_test(&FX.hosts.a),
        ..Opts::default()
    };
    let mut host = Host::ready(&dir, &fakes, opts()).await;

    host.send(Command::AddPeer(peer1.clone()));
    host.send(Command::AddPeer(peer2.clone()));
    host.wait_snap("peers listed", |s| s.peers.len() == 2).await;
    host.send(Command::AddPeer(FX.invalid_peer_ids.garbage.clone()));
    host.wait_logged("peer not added").await;
    host.send(Command::AddPeer(me.clone()));
    host.wait_logged("own ID").await;

    // A change that cannot be saved is not applied either.
    let fault = WriteFault::on(
        &DataLayout::new(&dir).db(),
        "peers",
        &[Write::Insert, Write::Delete],
    );
    host.send(Command::RemovePeer(peer1.clone()));
    host.wait_logged("peer not removed").await;
    let peer3 = key_id(&tmp.path().join(p3));
    host.send(Command::AddPeer(peer3.clone()));
    host.wait_logged("peer not added: saving the peer").await;
    tokio::time::sleep(TIMING.settle()).await;
    let ids: Vec<_> = host.snap().peers.into_iter().map(|p| p.id).collect();
    assert_eq!(ids.len(), 2, "{ids:?}");
    assert!(ids.contains(&peer1) && !ids.contains(&peer3), "{ids:?}");
    drop(fault);

    host.send(Command::RemovePeer(peer1.clone()));
    let snap = host.wait_snap("peer removed", |s| s.peers.len() == 1).await;
    assert_eq!(snap.peers[0].id, peer2);
    assert_eq!(host.store.peers().unwrap(), vec![peer2.clone()]);
    host.shutdown().await;
    drop(host);

    let mut host = Host::ready(&dir, &fakes, opts()).await;
    let snap = host.wait_snap("saved peer", |s| s.peers.len() == 1).await;
    assert_eq!(snap.peers[0].id, peer2);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_invalid_peer_id_leaves_the_saved_list_untouched() {
    let tmp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new(tmp.path());
    let dir = tmp.path().join(&FX.layout.host);
    let me = key_id(&dir);
    let peer = key_id(&tmp.path().join(&FX.layout.peers[0]));
    let mut host = Host::ready(
        &dir,
        &fakes,
        Opts {
            sync: SyncConfig::local_test(&FX.hosts.a),
            ..Opts::default()
        },
    )
    .await;

    let saved = |host: &Host| host.store.peers().unwrap();
    assert!(saved(&host).is_empty());
    host.send(Command::AddPeer(FX.invalid_peer_ids.garbage.clone()));
    host.send(Command::AddPeer(FX.invalid_peer_ids.blank.clone()));
    host.send(Command::AddPeer(me));
    host.wait_logged("own ID").await;
    assert!(
        saved(&host).is_empty(),
        "nothing was written for the refused ids"
    );

    host.send(Command::AddPeer(peer.clone()));
    host.wait_snap("peer listed", |s| s.peers.len() == 1).await;
    assert_eq!(saved(&host), vec![peer.clone()]);
    host.send(Command::AddPeer(FX.invalid_peer_ids.later.clone()));
    host.send(Command::AddPeer(String::new()));
    loop {
        let empty_refusals = host
            .seen
            .iter()
            .filter(|e| matches!(e, Event::Log(l) if l.message.contains("\"\" is not a host ID")))
            .count();
        let garbage = host
            .seen
            .iter()
            .filter(
                |e| matches!(e, Event::Log(l) if l.message.contains(&FX.invalid_peer_ids.later)),
            )
            .count();
        if empty_refusals >= 2 && garbage >= 1 {
            break;
        }
        host.pull().await;
    }
    assert_eq!(saved(&host), vec![peer]);
    assert_eq!(host.snap().peers.len(), 1);
    host.shutdown().await;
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
    let mut host = Host::ready(
        &tmp.path().join(&FX.layout.host),
        &fakes,
        Opts {
            sync: SyncConfig::local_test(&FX.hosts.a),
            peers: vec![pinned.clone()],
            ..Opts::default()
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
    assert!(host.store.peers().unwrap().is_empty());
    host.shutdown().await;
}

/// With sync down (its port was taken), a peer the owner adds is still saved, and connects on
/// the next start.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_peer_added_while_sync_is_down_is_saved_for_the_next_start() {
    let tmp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new(tmp.path());
    let dir = tmp.path().join(&FX.layout.host);
    let peer = key_id(&tmp.path().join(&FX.layout.peers[0]));
    let mut sync = SyncConfig::local_test(&FX.hosts.a);
    let taken = std::net::UdpSocket::bind(sync.bind_addr.unwrap()).unwrap();
    sync.bind_addr = Some(taken.local_addr().unwrap());
    let mut host = Host::ready(
        &dir,
        &fakes,
        Opts {
            sync,
            ..Opts::default()
        },
    )
    .await;
    host.wait_logged("sync could not start").await;

    host.send(Command::AddPeer(peer.clone()));
    host.wait_logged("added").await;
    assert!(
        host.snap().peers.is_empty(),
        "nothing connects without sync"
    );
    assert_eq!(host.store.peers().unwrap(), vec![peer.clone()]);
    host.shutdown().await;
    drop((host, taken));
    lock_released(&dir, "the first run released the lock").await;

    let mut host = Host::ready(
        &dir,
        &fakes,
        Opts {
            sync: SyncConfig::local_test(&FX.hosts.a),
            ..Opts::default()
        },
    )
    .await;
    let snap = host.wait_snap("saved peer", |s| s.peers.len() == 1).await;
    assert_eq!(snap.peers[0].id, peer);
    host.shutdown().await;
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

    let mut first = Host::ready(
        dir_a,
        &fakes_a,
        Opts {
            sync: SyncConfig::local_test(&FX.hosts.a),
            ..Opts::default()
        },
    )
    .await;
    first.send(Command::AddPeer(id_s.clone()));
    first
        .wait_snap("saved peer listed", |s| {
            s.peers.iter().any(|p| p.id == id_s)
        })
        .await;
    first.shutdown().await;
    drop(first);

    let mut c = Host::ready(
        dir_c,
        &fakes_c,
        Opts {
            name: &FX.hosts.c,
            sync: SyncConfig::local_test(&FX.hosts.c),
            peers: vec![id_a.clone()],
            ..Opts::default()
        },
    )
    .await;
    let c_addrs = read_sync_addrs(dir_c);

    // S is repeated on the command line (already saved) and must still appear once.
    let mut a = Host::ready(
        dir_a,
        &fakes_a,
        Opts {
            name: &FX.hosts.a,
            sync: SyncConfig::local_test(&FX.hosts.a),
            peers: vec![id_s.clone(), id_c.clone(), id_s.clone()],
            peer_addrs: BTreeMap::from([(id_c.clone(), c_addrs)]),
            ..Opts::default()
        },
    )
    .await;
    let a_addrs = read_sync_addrs(dir_a);

    let mut s = Host::ready(
        dir_s,
        &fakes_s,
        Opts {
            name: &FX.hosts.s,
            sync: SyncConfig::local_test(&FX.hosts.s),
            peers: vec![id_a.clone()],
            peer_addrs: BTreeMap::from([(id_a.clone(), a_addrs)]),
            ..Opts::default()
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

    assert_eq!(a.store.peers().unwrap(), vec![id_s.clone()]);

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

/// Two engines on loopback. B has the lower ID, so B dials A at A's `sync.addr`.
async fn synced_pair(
    tmp: &Path,
    rank_a: Option<HostRank>,
    rank_b: Option<HostRank>,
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
            peers: vec![id_b.clone()],
            hooks: EngineHooks {
                host_rank: rank_a,
                ..EngineHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    let addrs: Vec<SocketAddr> = std::fs::read_to_string(DataLayout::new(&dir_a).sync_addr())
        .expect("sync.addr written")
        .lines()
        .map(|l| l.parse().unwrap())
        .collect();
    assert!(!addrs.is_empty());

    let mut b = Host::ready(
        &dir_b,
        &fakes_b,
        Opts {
            name: &FX.hosts.b,
            runtime: Some(RuntimeKind::Hermes),
            sync: SyncConfig::local_test(&FX.hosts.b),
            peers: vec![id_a.clone()],
            peer_addrs: BTreeMap::from([(id_a.clone(), addrs)]),
            hooks: EngineHooks {
                host_rank: rank_b,
                ..EngineHooks::default()
            },
            ..Opts::default()
        },
    )
    .await;
    b.wait_snap("B connected to A", |s| {
        s.peers
            .iter()
            .any(|p| p.id == id_a && p.state == PeerState::Connected)
    })
    .await;
    (a, b, fakes_a, fakes_b, dir_a, dir_b)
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

fn schedule_for(host: &Host, frequency: Frequency, baseline: i64, due: i64) -> Schedule {
    schedule_in(host, &new_id(), frequency, baseline, due)
}

fn schedule_in(
    host: &Host,
    conversation_id: &str,
    frequency: Frequency,
    baseline: i64,
    due: i64,
) -> Schedule {
    host.store
        .create_schedule(
            &host.snap().host_id,
            &ConversationBody {
                id: conversation_id.to_owned(),
                title: FX.schedule.title.clone(),
                created_at_ms: baseline,
            },
            Recurrence {
                frequency,
                start_local: format_utc_ms(due).trim_end_matches('Z').into(),
                timezone: FX.schedule.timezone.clone(),
            },
            &FX.schedule.prompt,
            baseline,
        )
        .unwrap()
}

async fn scheduled_turn(host: &mut Host) -> Schedule {
    let now = now_ms();
    let due = now + FX.scheduling.scheduled_tool_due_in_ms;
    let schedule = schedule_for(host, Frequency::Once, now, due);
    host.pass_ms(FX.scheduling.scheduled_tool_due_in_ms);
    host.wait_event(|e| {
        matches!(
            e,
            Event::TurnStarted {
                scheduled: true,
                ..
            }
        )
    })
    .await;
    schedule
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_schedule_replicates_and_the_elected_peer_runs_it_once() {
    let tmp = tempfile::tempdir().unwrap();
    let rank_a = HostRank {
        plugged_in: true,
        enough_memory: true,
        connectivity: Connectivity::Ethernet,
        ..HostRank::default()
    };
    let rank_b = HostRank {
        connectivity: Connectivity::Wifi,
        ..rank_a
    };
    let (mut a, mut b, _, _, dir_a, dir_b) =
        synced_pair(tmp.path(), Some(rank_a), Some(rank_b)).await;
    assert!(a.snap().host_id > b.snap().host_id);
    let now = now_ms();
    let schedule = schedule_for(
        &b,
        Frequency::Once,
        now,
        now + FX.scheduling.replicated_due_in_ms,
    );
    wait_until("schedule synced to A", || {
        a.store.schedule(&schedule.id).unwrap().is_some()
    })
    .await;
    wait_until("both hosts have the scheduled reply", || {
        let a_turns = a.store.turns(&schedule.conversation_id).unwrap();
        a_turns.len() == 1 && a_turns == b.store.turns(&schedule.conversation_id).unwrap()
    })
    .await;
    let row = &a.store.turn_rows(&schedule.conversation_id).unwrap()[0];
    assert_eq!(row.origin, a.snap().host_id);
    assert_eq!(row.turn.runtime, RuntimeKind::Pi);
    assert_eq!(row.turn.user_text, FX.schedule.prompt);
    let occurrence = row.turn.scheduled.as_ref().unwrap();
    assert_eq!(occurrence.schedule_id, schedule.id);
    let attempts: Vec<_> = a.store.cursors().unwrap().keys().flat_map(|origin| {
        a.store.records_after(origin, 0, FX.scheduling.run_page).unwrap()
    }).filter(|record| {
        matches!(record.decode().unwrap(), RecordBody::Run(event) if event.run.state == RunState::Started)
    }).collect();
    assert_eq!(attempts.len(), 1);
    for (host, rank, position) in [(&mut a, rank_a, 1), (&mut b, rank_b, 2)] {
        let snapshot = host
            .wait_snap("both hosts ranked", |s| {
                s.schedule_rank
                    == ScheduleRank::Ranked {
                        position,
                        eligible: 2,
                    }
            })
            .await;
        assert_eq!(snapshot.host_rank.unwrap().rank, rank);
    }
    a.shutdown().await;
    b.shutdown().await;
    assert_intact(&dir_a);
    assert_intact(&dir_b);
}

/// A host with a peer waits up to the peer startup grace for the peer's first offer. When the
/// peer never connects, the host runs a due schedule itself once the grace is over.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_host_with_an_absent_peer_runs_schedules_after_the_peer_grace() {
    let g = &FX.scheduling.peer_grace;
    let tmp = tempfile::tempdir().unwrap();
    let fakes = Fakes::new(tmp.path());
    let peer = key_id(&tmp.path().join(&FX.layout.peers[0]));
    let settings = evy_host::config::Settings::defaults_with(|o| {
        o.timing.scheduler.peer_startup_grace = g.grace;
    })
    .unwrap();
    assert_eq!(settings.engine().scheduler.peer_startup_grace, g.grace);
    // Taken before the engine (and its scheduler) starts.
    let opened = now_ms();
    let mut host = Host::ready(
        &tmp.path().join(&FX.layout.host),
        &fakes,
        Opts {
            sync: SyncConfig::local_test(&FX.hosts.a),
            peers: vec![peer],
            settings: Some(settings),
            ..Opts::default()
        },
    )
    .await;
    host.wait_snap("the peer is listed", |s| s.peers.len() == 1)
        .await;
    let now = now_ms();
    let schedule = schedule_for(&host, Frequency::Once, now, now + g.due_in_ms);
    wait_until("the schedule ran", || {
        host.turn_ids(&schedule.conversation_id).len() == 1
    })
    .await;
    assert!(
        host.snap()
            .peers
            .iter()
            .all(|p| p.state != PeerState::Connected)
    );
    let origin = host.snap().host_id;
    let started: Vec<i64> = host
        .store
        .records_after(&origin, 0, FX.scheduling.run_page)
        .unwrap()
        .into_iter()
        .filter_map(|record| match record.decode().unwrap() {
            RecordBody::Run(event)
                if event.run.state == RunState::Started
                    && event.run.occurrence.schedule_id == schedule.id =>
            {
                Some(event.run.at_ms)
            }
            _ => None,
        })
        .collect();
    assert_eq!(started.len(), 1, "{started:?}");
    let waited = started[0] - opened;
    let grace = i64::try_from(g.grace.as_millis()).unwrap();
    let late_by = i64::try_from(g.late_by.as_millis()).unwrap();
    assert!(waited >= grace, "ran {waited} ms after opening");
    assert!(waited < grace + late_by, "ran {waited} ms after opening");
    host.shutdown().await;
    assert_intact(&tmp.path().join(&FX.layout.host));
}

#[tokio::test]
async fn one_answer_settles_every_missed_run_with_one_catch_up() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let missed = &FX.scheduling.missed;
    let first = now_ms() - missed.hours * missed.hour_ms - missed.extra_ms;
    let schedule = schedule_for(&host, Frequency::Hourly, first, first);
    let snap = host
        .wait_snap("a missed-run question", |snap| {
            snap.missed_schedules.len() == 1
        })
        .await;
    // `hours + 1` hours were missed. The question lists the first `missed_listed` and nothing
    // runs unasked.
    let group = &snap.missed_schedules[0];
    assert_eq!(
        group.occurrences.len(),
        evy_host::config::Settings::defaults()
            .engine()
            .scheduler
            .limits
            .missed_listed
    );
    assert!(group.capped);
    assert!(host.turn_ids(&schedule.conversation_id).is_empty());
    host.switch(RuntimeKind::Hermes).await;
    let decision = Command::ResolveMissed {
        version: group.version.clone(),
        run: true,
    };
    host.send(decision.clone());
    host.send(decision);
    wait_until("the catch-up run completed", || {
        host.turn_ids(&schedule.conversation_id).len() == 1
    })
    .await;
    // The scheduled start is announced only after the session import on Hermes, and it carries
    // the id the run is saved and finished under.
    let finished = host
        .wait_event(|e| is_turn_end(e, &schedule.conversation_id))
        .await;
    let started = host.seen.iter().find_map(|e| match e {
        Event::TurnStarted {
            conversation_id,
            turn_id,
            scheduled: true,
            ..
        } if *conversation_id == schedule.conversation_id => Some(turn_id.clone()),
        _ => None,
    });
    let Event::TurnFinished { turn_id, .. } = finished else {
        panic!("the catch-up run failed: {finished:?}");
    };
    assert_eq!(started.as_ref(), Some(&turn_id));
    host.wait_snap("missed question cleared", |snap| {
        snap.missed_schedules.is_empty()
    })
    .await;
    host.shutdown().await;
    // One reply, for the latest missed hour and not the last one listed. The rest are skipped.
    let rows = host.store.turn_rows(&schedule.conversation_id).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].turn.id, turn_id);
    assert_eq!(rows[0].turn.runtime, RuntimeKind::Hermes);
    let ran = rows[0].turn.scheduled.as_ref().unwrap();
    assert_eq!(ran.due_ms, first + missed.hours * missed.hour_ms);
    let runs = host.store.runs().unwrap();
    assert_eq!(runs.len() as i64, missed.hours + 1);
    let skipped = runs.iter().filter(|run| run.state == RunState::Skipped);
    assert_eq!(skipped.count() as i64, missed.hours);
    let latest = host.store.run(ran).unwrap().unwrap();
    assert!(matches!(latest.state, RunState::Completed { .. }));
    fixture.assert_intact();
}

#[tokio::test]
async fn restart_marks_dispatched_occurrence_interrupted_without_replaying_it() {
    let fixture = HostFixture::new();
    let hooks = EngineHooks::default();
    hooks.die_before_commit.store(true, Ordering::SeqCst);
    let mut before = Host::ready(
        &fixture.dir,
        &fixture.fakes,
        Opts {
            hooks,
            ..Opts::default()
        },
    )
    .await;
    let now = now_ms();
    let schedule = schedule_for(
        &before,
        Frequency::Once,
        now,
        now + FX.scheduling.interrupted_due_in_ms,
    );
    before.pass_ms(FX.scheduling.interrupted_due_in_ms);
    before.wait_done().await;
    let runs = before.store.runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].state, RunState::Started);
    let mut after = fixture.ready().await;
    assert_eq!(
        after.store.run(&runs[0].occurrence).unwrap().unwrap().state,
        RunState::Interrupted
    );
    after.shutdown().await;
    assert!(after.turn_ids(&schedule.conversation_id).is_empty());
    assert!(
        !after
            .seen
            .iter()
            .any(|event| matches!(event, Event::TurnStarted { .. }))
    );
    fixture.assert_intact();
}

#[tokio::test]
async fn a_failed_scheduled_session_import_can_retry_before_dispatch() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let first = host.prompt(None, &FX.prompts.greeting).await;
    let conversation = first.conversation_id;
    host.switch(RuntimeKind::Hermes).await;
    fixture.fakes.hermes.fail_next_import();
    let now = now_ms();
    schedule_in(
        &host,
        &conversation,
        Frequency::Once,
        now,
        now + FX.scheduling.retry_due_in_ms,
    );
    host.pass_ms(FX.scheduling.retry_due_in_ms);
    host.wait_logged("failed: EVY couldn't open this chat in Hermes: ")
        .await;
    host.clock.advance(
        evy_host::config::Settings::defaults()
            .engine()
            .scheduler
            .setup_retry,
    );
    wait_until("scheduled turn finished after retry", || {
        host.turn_ids(&conversation).len() == 2
    })
    .await;
    let runs = host.store.runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert!(matches!(runs[0].state, RunState::Completed { .. }));
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn schedule_tools_act_for_the_turn_that_calls_them_and_outlast_it() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let mut host = fixture.ready().await;
    let (tools, data) = (&FX.tools, &FX.schedule_tools);
    let statuses = &data.statuses;
    let pi = RuntimeKind::Pi;
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;
    let time = host.call_tool(pi, &tools.time, json!({})).await.unwrap();
    assert!(time["utc"].as_str().unwrap().ends_with('Z'));
    assert!(time.get("local").is_some() && time.get("time_zone").is_some());

    // EVY supplies the chat the schedule belongs to. The model supplies the prompt and time.
    let weekly = data.weekly.clone();
    let created = host.call_tool(pi, &tools.create, weekly.clone()).await;
    let created = created.unwrap();
    let id = created["schedule"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["schedule"]["conversation_id"], chat);
    assert_eq!(created["schedule"]["prompt"], data.weekly_prompt.as_str());
    assert_eq!(created["next_due_utc"], data.weekly_next_due_utc.as_str());
    // A model that repeats the call gets the first answer, not a second schedule.
    let repeated = host.call_tool(pi, &tools.create, weekly).await;
    assert_eq!(repeated.unwrap(), created);
    let listed = host.call_tool(pi, &tools.list, json!({})).await.unwrap();
    assert_eq!(listed.as_array().unwrap().len(), 1);

    let by_id = json!({"id": id});
    // The stopped runtime's credential cannot act in this turn.
    let other = host
        .call_tool(RuntimeKind::Hermes, &tools.pause, by_id.clone())
        .await;
    assert!(other.unwrap_err().contains("no longer active"));
    let missing = host
        .call_tool(pi, &tools.pause, json!({"id": data.missing_id}))
        .await;
    assert!(missing.unwrap_err().contains("does not exist"));
    let vague = data.vague.clone();
    assert!(host.call_tool(pi, &tools.create, vague).await.is_err());

    // Pausing cancels a run that is still queued behind this turn.
    let queued = host.call_tool(pi, &tools.run, by_id.clone()).await;
    assert!(queued.unwrap()["queued"]["manual_id"].is_string());
    assert_eq!(host.store.requested_runs().unwrap().len(), 1);
    let paused = host.call_tool(pi, &tools.pause, by_id.clone()).await;
    assert_eq!(paused.unwrap()["status"], statuses.paused.as_str());
    let runs = host.store.runs().unwrap();
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].state, RunState::Skipped);
    let queued = host.call_tool(pi, &tools.run, by_id.clone()).await;
    assert!(queued.unwrap_err().contains("no longer active"));
    // Only an immediate repeat is answered from memory: each of these reaches the schedule.
    for (tool, status) in [
        (&tools.resume, &statuses.active),
        (&tools.pause, &statuses.paused),
        (&tools.resume, &statuses.active),
    ] {
        let changed = host.call_tool(pi, tool, by_id.clone()).await.unwrap();
        assert_eq!(changed["status"], status.as_str());
        let saved = host.store.schedule(&id).unwrap().unwrap();
        assert_eq!(json!(saved.status), status.as_str());
    }

    let mut daily = data.daily.clone();
    let missing_id = host.call_tool(pi, &tools.update, daily.clone()).await;
    assert!(missing_id.unwrap_err().contains("requires an id"));
    daily["id"] = json!(data.missing_id);
    let unknown_id = host.call_tool(pi, &tools.update, daily.clone()).await;
    assert!(unknown_id.unwrap_err().contains("does not exist"));
    daily["id"] = json!(id);
    let create_with_id = host.call_tool(pi, &tools.create, daily.clone()).await;
    assert!(create_with_id.unwrap_err().contains("unknown field `id`"));
    let edited = host.call_tool(pi, &tools.update, daily).await.unwrap();
    assert_eq!(edited["schedule"]["id"], id.as_str());
    assert_eq!(edited["schedule"]["revision"], data.edited_revision);
    assert_eq!(edited["schedule"]["conversation_id"], chat);
    let removed = host.call_tool(pi, &tools.remove, by_id).await;
    assert_eq!(removed.unwrap()["status"], statuses.removed.as_str());
    let listed = host.call_tool(pi, &tools.list, json!({})).await.unwrap();
    assert_eq!(listed, json!([]));

    // A tool's effect is saved when the tool replies. Stopping the turn keeps it, with the chat
    // it belongs to, even though this first turn is never saved.
    host.send(Command::CancelTurn);
    assert!(host.finish(&chat).await.cancelled);
    let list = host.call_tool(pi, &tools.list, json!({})).await;
    assert_eq!(list.unwrap_err(), "This tool needs an active EVY turn");
    assert!(host.turn_ids(&chat).is_empty());
    assert!(host.store.conversation(&chat).unwrap().is_some());
    let schedule = host.store.schedule(&id).unwrap().unwrap();
    assert_eq!(schedule.status, ScheduleStatus::Removed);
    assert_eq!(schedule.prompt, data.daily["prompt"].as_str().unwrap());
    assert_eq!(schedule.revision, data.removed_revision);
    host.shutdown().await;
    fixture.assert_intact();
}

/// `config/fixtures/host/tools.json`: the bodies a runtime's hook sends on the permission route.
static WIRE: LazyLock<Value> = LazyLock::new(|| {
    let tools: Value =
        serde_json::from_str(include_str!("../../../config/fixtures/host/tools.json")).unwrap();
    tools["permissions"].clone()
});

#[tokio::test]
async fn approval_state_refuses_calls_outside_the_live_turn() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let mut host = fixture.ready().await;
    let pi = RuntimeKind::Pi;

    // Outside a turn a check is denied before the engine hears anything.
    let (status, reply) = host.ask_hook(&WIRE["check"]).await;
    assert_eq!(status, 200);
    assert!(denied(&reply, HookDenial::NoActiveTurn.as_str()), "{reply}");
    // An outcome the engine did not record is an error, never an empty success.
    let (status, _) = host.ask_hook(&WIRE["report"]).await;
    assert_ne!(status, 200);

    // In a turn, a check for a session EVY did not start is denied, and a report for an
    // operation the engine never issued is still not recorded.
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;
    let (status, reply) = host.ask_hook(&WIRE["check"]).await;
    assert_eq!(status, 200);
    assert!(denied(&reply, reason("unknown_session")), "{reply}");
    let (status, _) = host.ask_hook(&WIRE["report"]).await;
    assert_ne!(status, 200);
    let time = host.call_tool(pi, &FX.tools.time, json!({})).await;
    assert!(time.is_ok());

    host.send(Command::CancelTurn);
    assert!(host.finish(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_scheduled_turn_can_list_schedules_but_not_change_them() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let mut host = fixture.ready().await;
    let tools = &FX.tools;
    let schedule = scheduled_turn(&mut host).await;
    let chat = schedule.conversation_id.clone();
    host.wait_chunk(&chat).await;

    let pi = RuntimeKind::Pi;
    let listed = host.call_tool(pi, &tools.list, json!({})).await.unwrap();
    assert_eq!(listed[0]["id"], schedule.id.as_str());
    let by_id = json!({"id": schedule.id});
    let another = FX.schedule_tools.another.clone();
    for (tool, arguments) in [
        (&tools.pause, by_id.clone()),
        (&tools.remove, by_id.clone()),
        (&tools.update, by_id.clone()),
        (&tools.run, by_id),
        (&tools.create, another),
    ] {
        let refused = host.call_tool(pi, tool, arguments).await.unwrap_err();
        assert!(
            refused.contains("scheduled turn cannot"),
            "{tool}: {refused}"
        );
    }

    fixture.fakes.pi.release_turns().unwrap();
    wait_until("the scheduled reply is saved", || {
        host.turn_ids(&chat).len() == 1
    })
    .await;
    assert_eq!(host.store.schedules().unwrap(), [schedule]);
    assert_eq!(host.store.runs().unwrap().len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

/// Two engines in one process, each on its own deliberately small settings: titles and retries
/// follow each host's snapshot and never the other's.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_engines_keep_their_own_operational_settings() {
    let tmp = tempfile::tempdir().unwrap();
    let tuning = &FX.per_host_settings;
    let [name_a, name_b] = &FX.layout.pair_fakes;
    let fakes_a = Fakes::new(&tmp.path().join(name_a));
    let fakes_b = Fakes::new(&tmp.path().join(name_b));
    let opts = |name, settings| Opts {
        name,
        settings: Some(settings),
        ..Opts::default()
    };
    let (dir_a, dir_b) = (
        tmp.path().join(name_a).join(&FX.layout.host),
        tmp.path().join(name_b).join(&FX.layout.host),
    );
    let (mut a, mut b) = tokio::join!(
        Host::ready(&dir_a, &fakes_a, opts(&FX.hosts.a, tuning.a.settings())),
        Host::ready(&dir_b, &fakes_b, opts(&FX.hosts.b, tuning.b.settings())),
    );

    let prompt = FX.prompts.story.as_str();
    let (_, _) = tokio::join!(a.prompt(None, prompt), b.prompt(None, prompt));
    let title = |host: &Host| {
        host.seen
            .iter()
            .find_map(|e| match e {
                Event::TurnStarted { title, .. } => Some(title.clone()),
                _ => None,
            })
            .expect("a started turn")
    };
    let short = tuning.a.title_chars;
    assert_eq!(
        title(&a),
        evy_host::record::title_from_prompt(prompt, short)
    );
    assert!(title(&a).chars().count() <= short);
    assert_eq!(title(&b), prompt);

    fakes_a.pi.fail_next_starts(tuning.failing_starts);
    fakes_b.pi.fail_next_starts(tuning.failing_starts);
    let crash = FAKE.keywords.crash.as_str();
    let (_, _) = tokio::join!(a.prompt(None, crash), b.prompt(None, crash));
    let failed = |s: &HostSnapshot| matches!(s.runtime.state, RuntimeState::Failed { .. });
    let (snap_a, snap_b) = tokio::join!(
        a.wait_snap("A failed", failed),
        b.wait_snap("B failed", failed)
    );
    assert_eq!(
        snap_a.runtime.restart_count as usize,
        tuning.a.restart_attempts as usize
    );
    assert_eq!(
        snap_b.runtime.restart_count as usize,
        tuning.b.restart_attempts as usize
    );
    assert_eq!(fakes_a.pi.starts(), tuning.a.restart_attempts as usize + 1);
    assert_eq!(fakes_b.pi.starts(), tuning.b.restart_attempts as usize + 1);

    tokio::join!(a.shutdown(), b.shutdown());
    assert_intact(&dir_a);
    assert_intact(&dir_b);
}

/// How much of a browser step's result the host asks a runtime to report:
/// `config/limits.json`'s `tools.max_result_bytes`.
fn wanted_result() -> Value {
    LIMITS["tools"]["max_result_bytes"].clone()
}

static LIMITS: LazyLock<Value> =
    LazyLock::new(|| serde_json::from_str(include_str!("../../../config/limits.json")).unwrap());

fn reason(name: &str) -> &'static str {
    (HookDenial::ALL.into_iter())
        .map(HookDenial::as_str)
        .find(|word| *word == name)
        .unwrap()
}

/// A policy reason's word in the audit (`vocabulary.reasons` in `config/contracts/permissions.json`).
fn policy_reason(name: &str) -> &'static str {
    static WORDS: LazyLock<Value> = LazyLock::new(|| {
        let permissions: Value =
            serde_json::from_str(include_str!("../../../config/contracts/permissions.json"))
                .unwrap();
        permissions["vocabulary"]["reasons"].clone()
    });
    WORDS
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .find(|word| *word == name)
        .unwrap_or_else(|| panic!("no policy reason {name}"))
}

fn call(name: &str) -> &'static Value {
    &FX.approvals.calls[name]
}

fn allowed(reply: &Value) -> bool {
    reply["decision"] == WIRE["replies"]["allow"]["decision"]
}

/// Denied for the reason word `why`, with the text the hook shows the model for it.
fn denied(reply: &Value, why: &str) -> bool {
    reply["decision"] == WIRE["replies"]["deny"]["decision"]
        && reply["reason"] == evy_host::hook_denial(why)
}

#[derive(Clone)]
struct Hook {
    endpoint: HookEndpoint,
    session: String,
}

impl Hook {
    /// The JSON answer; `None` when the route was unreachable or did not answer 200.
    async fn send(&self, body: Value) -> Option<Value> {
        let sent = evy_host::runtime::fake::hook_post(&self.endpoint, &body);
        let (status, answer) = sent.await.ok()?;
        (status == 200).then_some(answer)
    }

    fn check_body(&self, call_id: &str, call: &Value) -> Value {
        json!({
            "verb": WIRE["check"]["verb"],
            "session_id": self.session,
            "tool_call_id": call_id,
            "tool": call["tool"],
            "arguments": call["arguments"],
        })
    }

    async fn check(&self, call_id: &str, call: &Value) -> Value {
        self.send(self.check_body(call_id, call))
            .await
            .expect("check answered")
    }

    /// Checks in the background, for a call that waits on the owner.
    fn ask(&self, call_id: &str, call: &Value) -> tokio::task::JoinHandle<Option<Value>> {
        let (hook, body) = (self.clone(), self.check_body(call_id, call));
        tokio::spawn(async move { hook.send(body).await })
    }

    /// Reports the allowed call `allow` completed; `Some` when the engine recorded it.
    async fn report(&self, allow: &Value) -> Option<Value> {
        self.report_with(allow, &WIRE["report"]["outcome"], None)
            .await
    }

    async fn report_with(
        &self,
        allow: &Value,
        outcome: &Value,
        result: Option<&str>,
    ) -> Option<Value> {
        let mut body = json!({
            "verb": WIRE["report"]["verb"],
            "operation": allow["operation"],
            "outcome": outcome,
        });
        if let Some(result) = result {
            body["result"] = result.into();
        }
        self.send(body).await
    }

    /// List the browser's pages under the call id `call_id`, as a runtime does, so EVY knows the
    /// open pages' addresses.
    async fn list_pages(&self, call_id: &str) {
        let reply = self.check(call_id, call("list_pages")).await;
        assert!(allowed(&reply), "{reply}");
        assert_eq!(reply["result"], wanted_result(), "{reply}");
        let listed = self
            .report_with(
                &reply,
                &WIRE["report"]["outcome"],
                Some(&FX.approvals.open_pages),
            )
            .await;
        assert!(listed.is_some());
    }

    async fn run(&self, call_id: &str, call: &Value) -> Value {
        let reply = self.check(call_id, call).await;
        assert!(allowed(&reply), "{call_id}: {reply}");
        assert!(self.report(&reply).await.is_some());
        reply
    }
}

impl Host {
    fn hook(&self, session: String) -> Hook {
        Hook {
            endpoint: (self.observed.hook.current()).expect("a launch holds a token"),
            session,
        }
    }

    async fn hook_for(&mut self, chat: &str) -> Hook {
        self.wait_event(
            |e| matches!(e, Event::Chunk { conversation_id, .. } if conversation_id == chat),
        )
        .await;
        let session = self.snap().runtime.session_id.expect("a native session");
        self.hook(session)
    }

    async fn streaming(&mut self, text: &str) -> (String, Hook) {
        let chat = self.begin(None, text).await;
        let hook = self.hook_for(&chat).await;
        (chat, hook)
    }

    async fn streaming_request(&mut self, case: &IntentCase) -> (String, Hook) {
        self.send(Command::SendPromptWithSelections {
            conversation_id: None,
            text: case.text.clone(),
            selections: case.selections.clone(),
        });
        let (chat, _) = self.wait_started().await;
        let hook = self.hook_for(&chat).await;
        (chat, hook)
    }

    async fn questions(&mut self, count: usize) -> ApprovalView {
        let snap = self
            .wait_snap(&format!("{count} pending questions"), |s| {
                s.pending_approvals.len() == count
            })
            .await;
        snap.pending_approvals.last().cloned().expect("a question")
    }

    async fn next_question(&mut self, answered: &ApprovalView) -> ApprovalView {
        let key = answered.request.clone();
        let snap = self
            .wait_snap("the next question", |s| {
                s.pending_approvals.len() == 1 && s.pending_approvals[0].request != key
            })
            .await;
        snap.pending_approvals[0].clone()
    }

    fn answer(&self, view: &ApprovalView, decision: OwnerDecision) {
        self.send(Command::ResolvePermission {
            request: view.request.clone(),
            decision,
        });
    }

    /// Checks a call that asks the owner once, approves it and returns the hook's answer.
    async fn approve(&mut self, hook: &Hook, call_id: &str, call: &Value) -> Value {
        let waiting = hook.ask(call_id, call);
        let question = self.questions(1).await;
        self.answer(&question, OwnerDecision::Approve);
        waiting.await.unwrap().expect("an answer")
    }

    async fn stop(&mut self, chat: &str) -> TurnReply {
        self.send(Command::CancelTurn);
        self.finish(chat).await
    }

    async fn revoke(&mut self, id: &str) -> RevokeOutcome {
        self.send(Command::RevokeGrant {
            grant: id.to_owned(),
        });
        let Event::GrantRevoked { grant, outcome } = self
            .wait_event(|e| matches!(e, Event::GrantRevoked { .. }))
            .await
        else {
            unreachable!()
        };
        assert_eq!(grant, id);
        outcome
    }
}

fn decisions(view: &ApprovalView) -> Vec<OwnerDecision> {
    view.choices.iter().map(|c| c.decision).collect()
}

/// A host whose fake Pi keeps each turn open until the test stops or releases it, so questions
/// are answered mid-turn.
async fn approval_host(opts: Opts) -> (HostFixture, Host) {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    (fixture, host)
}

fn short_approvals() -> Opts {
    let short = &FX.approvals.short;
    Opts::tuned(|o| {
        o.timing.approvals.timeout = short.approval_timeout_ms;
        o.timing.intent.timeout = short.intent_timeout_ms;
        o.timing.page_subject.timeout = short.page_subject_timeout_ms;
    })
}

/// The scripted page namer: each fixture site's subject, by the address's site; the slow site
/// never answers. Counts the sites it was asked about.
fn scripted_pages() -> (PageScript, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let script: PageScript = Arc::new(move |address: &str, _title: Option<&str>| {
        let url = url::Url::parse(address).expect("an address");
        let host = url.host_str().unwrap_or_default();
        let site = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        seen.lock().unwrap().push(site.clone());
        if site == FX.approvals.slow_site {
            return Box::pin(std::future::pending());
        }
        let answer = FX.approvals.page_subjects.get(&site).cloned().flatten();
        Box::pin(std::future::ready(answer))
    });
    (script, asked)
}

fn scripted_intent() -> IntentScript {
    Arc::new(|text: &str| {
        let answer = FX
            .approvals
            .intents
            .values()
            .find(|case| case.text == text)
            .map(|case| case.candidates.to_string());
        Box::pin(std::future::ready(answer))
    })
}

#[tokio::test]
async fn approval_ordinary_research_asks_nothing() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let workspace = std::fs::canonicalize(fixture.fakes.pi.describe().session_cwd).unwrap();
    for name in [
        "workspace_write",
        "workspace_read",
        "workspace_list",
        "public_page",
        "outside_read",
    ] {
        let reply = hook.run(name, call(name)).await;
        // A file tool runs on the absolute path EVY checked, whatever the model wrote.
        if let Some(path) = call(name)["arguments"]["path"].as_str() {
            let absolute = workspace.join(path);
            let checked = std::fs::canonicalize(&absolute).unwrap_or(absolute);
            assert_eq!(
                reply["arguments"]["path"],
                checked.to_str().unwrap(),
                "{name}"
            );
        }
    }
    // A tool this launch did not turn on is not run.
    let reply = hook.check("unknown_tool", call("unknown_tool")).await;
    assert!(denied(&reply, reason("not_enabled")), "{reply}");
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.snap().grants.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn approval_pi_replacements_require_one_decision_each() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let mut write = call("workspace_write").clone();
    // The file exists: EVY reads it, so a write replaces something.
    let existing = publish_fake_write(&fixture.fakes.pi, &write);
    for tool in ["write", "edit"] {
        write["tool"] = json!(tool);
        let waiting = hook.ask(tool, &write);
        let question = host.questions(1).await;
        assert_eq!(question.kind, ApprovalKind::Action);
        assert!(question.question.contains("plan.txt"));
        assert!(question.remembers.is_none());
        assert!(!decisions(&question).contains(&OwnerDecision::Remember));
        host.answer(&question, OwnerDecision::Approve);
        let reply = waiting.await.unwrap().unwrap();
        assert!(allowed(&reply));
        assert!(hook.report(&reply).await.is_some());
        assert!(hook.report(&reply).await.is_none());
    }
    // A file that changes while the owner decides is not written.
    write["tool"] = json!("write");
    let waiting = hook.ask("changed", &write);
    let question = host.questions(1).await;
    std::fs::write(&existing, FX.write_verification.fabricated.as_bytes()).unwrap();
    host.answer(&question, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().unwrap();
    assert!(denied(&reply, reason("changed")), "{reply}");
    assert!(host.snap().grants.is_empty());
    let audit = permission_records(&fixture.dir).audit().unwrap();
    assert!(
        !audit.is_empty() && audit.iter().all(|row| !row.outside),
        "{audit:?}"
    );
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn approval_sensitive_read_asks_once_and_the_answer_decides_it() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let page = call("mail_page");

    let waiting = hook.ask("first", page);
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Access);
    assert_eq!(question.conversation_id, chat);
    assert!(!question.scheduled);
    assert_eq!(
        decisions(&question),
        [
            OwnerDecision::Approve,
            OwnerDecision::Remember,
            OwnerDecision::Decline
        ]
    );
    assert!(question.remembers.is_some());
    assert!(!question.question.is_empty() && !question.effect.is_empty());
    host.answer(&question, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(allowed(&reply), "{reply}");
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("no question", |s| s.pending_approvals.is_empty())
        .await;

    // Approve counted once: the same read asks again, and Decline denies it.
    let waiting = hook.ask("second", page);
    let again = host.questions(1).await;
    assert_ne!(again.request, question.request);
    host.answer(&again, OwnerDecision::Decline);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(denied(&reply, reason("declined")), "{reply}");
    assert!(host.snap().grants.is_empty());

    let rows = host.permissions().await;
    assert!(!rows.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn approval_a_slow_history_read_does_not_block_stop() {
    let held = Gate::new();
    let (_fixture, mut host) = approval_host(Opts {
        hooks: held.hooks(),
        ..Opts::default()
    })
    .await;
    let (chat, _) = host.streaming(&FX.approvals.prompt).await;
    let history = host.ask_permissions();
    held.wait_held().await;
    assert!(host.stop(&chat).await.cancelled);
    held.release_one();
    answered("permission history", history)
        .await
        .unwrap()
        .unwrap();
    host.shutdown().await;
}

#[tokio::test]
async fn approval_remember_then_decline_saves_nothing() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let form = call("mail_send");

    let waiting = hook.ask("first", form);
    let access = host.questions(1).await;
    assert_eq!(access.kind, ApprovalKind::Access);
    host.answer(&access, OwnerDecision::Remember);
    let action = host.next_question(&access).await;
    assert_eq!(action.kind, ApprovalKind::Action);
    assert!(host.snap().grants.is_empty());
    host.answer(&action, OwnerDecision::Decline);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(denied(&reply, reason("declined")), "{reply}");
    assert!(host.snap().grants.is_empty());

    // Nothing was saved, so the same step can still be remembered from the start.
    let waiting = hook.ask("second", form);
    let access = host.questions(1).await;
    assert_eq!(access.kind, ApprovalKind::Access);
    host.answer(&access, OwnerDecision::Remember);
    let action = host.next_question(&access).await;
    assert!(host.snap().grants.is_empty());
    host.answer(&action, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(allowed(&reply), "{reply}");
    assert!(host.snap().grants.is_empty());
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("two saved grants", |s| s.grants.len() == 2)
        .await;
    assert!(allowed(&hook.check("covered", form).await));

    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn approval_remembered_grants_cover_the_same_step_until_revoked() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let form = call("mail_send");

    let waiting = hook.ask("first", form);
    let access = host.questions(1).await;
    assert_eq!(
        (access.kind, access.risk),
        (ApprovalKind::Access, ApprovalRisk::Medium)
    );
    host.answer(&access, OwnerDecision::Remember);
    let action = host.next_question(&access).await;
    assert_eq!(
        (action.kind, action.risk),
        (ApprovalKind::Action, ApprovalRisk::Medium)
    );
    assert!(decisions(&action).contains(&OwnerDecision::Remember));
    host.answer(&action, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(allowed(&reply), "{reply}");
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("two saved grants", |s| s.grants.len() == 2)
        .await;

    let covered = hook.check("second", form).await;
    assert!(allowed(&covered), "{covered}");
    assert!(host.snap().pending_approvals.is_empty());

    let grants = host.snap().grants;
    let (first, second) = (&grants[0].id, &grants[1].id);
    let fault = WriteFault::on(
        &DataLayout::new(&fixture.dir).permissions_db(),
        "grants",
        &[Write::UpdateOf("revoked_at_ms")],
    );
    assert_eq!(
        host.revoke(first).await,
        RevokeOutcome::Failed {
            message: APPROVAL_TEXT["revoke_failed"].as_str().unwrap().to_owned(),
        }
    );
    assert_eq!(host.snap().grants, grants);
    drop(fault);

    // The write succeeds, but the other row cannot be decoded on refresh.
    let db = rusqlite::Connection::open(DataLayout::new(&fixture.dir).permissions_db()).unwrap();
    db.execute(
        "UPDATE grants SET account_label=CAST(x'80' AS TEXT) WHERE id=?1",
        [second],
    )
    .unwrap();
    assert_eq!(
        host.revoke(first).await,
        RevokeOutcome::RefreshFailed {
            message: APPROVAL_TEXT["refresh_failed"].as_str().unwrap().to_owned(),
        }
    );
    host.wait_logged("reading the saved permissions: ").await;
    host.wait_snap("only the confirmed withdrawal disappears", |s| {
        s.grants == grants[1..]
    })
    .await;
    let unread = hook.check("unread", form).await;
    assert!(denied(&unread, reason("store_unavailable")), "{unread}");
    host.wait_logged("reading the saved permissions for operation ")
        .await;
    db.execute("UPDATE grants SET account_label=NULL WHERE id=?1", [second])
        .unwrap();
    assert_eq!(host.revoke(first).await, RevokeOutcome::Absent);
    assert_eq!(host.revoke(second).await, RevokeOutcome::Revoked);
    host.wait_snap("no saved grants", |s| s.grants.is_empty())
        .await;
    // With the grants gone, the same step asks again.
    let waiting = hook.ask("third", form);
    host.questions(1).await;
    assert!(host.stop(&chat).await.cancelled);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(denied(&reply, reason("cancelled")), "{reply}");
    host.shutdown().await;
}

/// A saved grant EVY could not have written makes the store unavailable: a protected step is
/// neither asked about nor dispatched, and routine work runs without a record.
#[tokio::test]
async fn approval_an_unreadable_grant_pauses_protected_steps_only() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let page = call("mail_page");
    let waiting = hook.ask("first", page);
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(allowed(&reply), "{reply}");
    assert!(hook.report(&reply).await.is_some());
    let saved = host
        .wait_snap("one saved grant", |s| s.grants.len() == 1)
        .await
        .grants;

    let path = DataLayout::new(&fixture.dir).permissions_db();
    let db = rusqlite::Connection::open(path).unwrap();
    db.execute("UPDATE grants SET kind = '' WHERE id = ?1", [&saved[0].id])
        .unwrap();
    let recorded = || -> i64 {
        db.query_row("SELECT COUNT(*) FROM operations", [], |row| row.get(0))
            .unwrap()
    };
    let before = recorded();
    let protected = hook.check("protected", page).await;
    assert!(
        denied(&protected, reason("store_unavailable")),
        "{protected}"
    );
    host.wait_logged("reading the saved permissions for operation ")
        .await;
    assert!(host.snap().pending_approvals.is_empty());

    let routine = hook.check("routine", call("workspace_write")).await;
    assert!(allowed(&routine), "{routine}");
    assert!(hook.report(&routine).await.is_some());
    assert_eq!(recorded(), before);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// A grant I withdraw while another question of the step waits no longer covers it: the store
/// refuses the commit, and the log says why.
#[tokio::test]
async fn approval_a_grant_withdrawn_while_a_question_waits_refuses_the_step() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let form = call("mail_send");
    let waiting = hook.ask("first", form);
    let access = host.questions(1).await;
    host.answer(&access, OwnerDecision::Remember);
    let action = host.next_question(&access).await;
    host.answer(&action, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(hook.report(&reply).await.is_some());
    let grants = (host.wait_snap("one saved grant", |s| s.grants.len() == 1))
        .await
        .grants;

    let waiting = hook.ask("second", form);
    let action = host.questions(1).await;
    assert_eq!(action.kind, ApprovalKind::Action);
    assert_eq!(host.revoke(&grants[0].id).await, RevokeOutcome::Revoked);
    host.answer(&action, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(denied(&reply, "grant_revoked"), "{reply}");
    host.wait_logged(" refused: grant_revoked").await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// A grant given on a page holds for that page's site, as one given in any other account: the
/// same site again, by another path, asks nothing; another site, or another port, asks again.
#[tokio::test]
async fn approval_a_page_grant_holds_for_its_site_only() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let page = call("taxly_page");
    let waiting = hook.ask("first", page);
    let question = host.questions(1).await;
    assert_eq!(
        (question.kind, question.risk),
        (ApprovalKind::Access, ApprovalRisk::Medium)
    );
    assert!(decisions(&question).contains(&OwnerDecision::Remember));
    let site = url::Url::parse(page["arguments"]["url"].as_str().unwrap()).unwrap();
    assert!(
        question.question.contains(site.host_str().unwrap()),
        "{question:?}"
    );
    host.answer(&question, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().unwrap();
    assert!(allowed(&reply));
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("one saved grant", |s| s.grants.len() == 1)
        .await;
    assert!(allowed(&hook.check("same", page).await));
    assert!(allowed(
        &hook.check("same-site", call("taxly_other_path")).await
    ));
    assert!(host.snap().pending_approvals.is_empty());

    for other in ["tax_page", "taxly_other_port"] {
        let waiting = hook.ask(other, call(other));
        let question = host.questions(1).await;
        assert_eq!(question.risk, ApprovalRisk::Medium, "{other}");
        host.answer(&question, OwnerDecision::Decline);
        assert!(
            denied(&waiting.await.unwrap().unwrap(), reason("declined")),
            "{other}"
        );
    }
    assert_eq!(host.snap().grants.len(), 1);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// What a page is about decides its step, by the decision table: an ordinary page asks nothing;
/// reading a bank page asks for access each time and never saves a grant; acting on it asks for
/// the action too (a click sends what is on the page, so it asks for both; a script only acts);
/// a password page asks as well. Each site is named once.
#[tokio::test]
async fn approval_page_subjects_decide_browser_steps() {
    let (scripted, asked) = scripted_pages();
    let opts = Opts {
        pages: Some(scripted),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.run("public", call("public_page")).await;
    hook.run("public-again", call("public_page")).await;
    assert!(host.snap().pending_approvals.is_empty());

    for attempt in ["first", "second"] {
        let waiting = hook.ask(attempt, call("bank_page"));
        let question = host.questions(1).await;
        assert_eq!(
            (question.kind, question.risk),
            (ApprovalKind::Access, ApprovalRisk::High),
            "{attempt}"
        );
        assert_eq!(
            decisions(&question),
            [OwnerDecision::Approve, OwnerDecision::Decline]
        );
        assert!(question.remembers.is_none());
        // A choice that was not offered changes nothing: the question stays open.
        host.answer(&question, OwnerDecision::Remember);
        host.answer(&question, OwnerDecision::Approve);
        let reply = waiting.await.unwrap().expect("an answer");
        assert!(allowed(&reply), "{reply}");
        host.wait_snap("no question", |s| s.pending_approvals.is_empty())
            .await;
    }
    assert!(host.snap().grants.is_empty());

    hook.list_pages("list").await;
    let waiting = hook.ask("click", call("bank_click"));
    let access = host.questions(1).await;
    assert_eq!(
        (access.kind, access.risk),
        (ApprovalKind::Access, ApprovalRisk::High)
    );
    host.answer(&access, OwnerDecision::Approve);
    let action = host.next_question(&access).await;
    assert_eq!(
        (action.kind, action.risk),
        (ApprovalKind::Action, ApprovalRisk::High)
    );
    host.answer(&action, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    let waiting = hook.ask("script", call("bank_script"));
    let action = host.questions(1).await;
    assert_eq!(
        (action.kind, action.risk),
        (ApprovalKind::Action, ApprovalRisk::High)
    );
    host.answer(&action, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));

    let waiting = hook.ask("vault", call("vault_page"));
    let question = host.questions(1).await;
    assert_eq!(
        (question.kind, question.risk),
        (ApprovalKind::Access, ApprovalRisk::High)
    );
    host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    assert!(host.snap().grants.is_empty());

    let asked = asked.lock().unwrap().clone();
    let mut sites = asked.clone();
    sites.sort();
    sites.dedup();
    assert_eq!(asked.len(), sites.len(), "{asked:?}");
    assert_eq!(asked.len(), 3, "{asked:?}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// What the permission database of the host in `dir` recorded.
fn permission_records(dir: &Path) -> PermissionRecords {
    PermissionRecords::open(&DataLayout::new(dir).permissions_db()).unwrap()
}

fn unestablished_rows(dir: &Path) -> usize {
    let reason = policy_reason("unestablished_resource");
    (permission_records(dir).audit().unwrap().iter())
        .filter(|line| line.reason.as_deref() == Some(reason))
        .count()
}

/// How many audit lines the startup recovery of the host in `dir` wrote.
fn recovered_rows(records: &PermissionRecords) -> usize {
    (records.audit().unwrap().iter())
        .filter(|line| line.source == "recovery")
        .count()
}

/// A page whose subject the local model does not give (it says it cannot tell, it fails, it
/// answers with a word it may not use, it does not answer in time, or there is no model at all)
/// goes ahead without a question and is recorded as not established. Only a named subject asks.
#[tokio::test]
async fn approval_a_page_the_model_cannot_name_goes_ahead() {
    let (fixture, mut host) = approval_host(short_approvals()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let pages = [
        "unknown_page",
        "unnamed_page",
        "malformed_page",
        "slow_page",
    ];
    for name in pages {
        hook.run(name, call(name)).await;
    }
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    assert_eq!(unestablished_rows(&fixture.dir), pages.len());

    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let opts = Opts {
        pages: None,
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.run("bank", call("bank_page")).await;
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    assert_eq!(unestablished_rows(&fixture.dir), 1);
}

/// A command asks only what the resource it touches needs. In the workspace, outside it and
/// behind shell syntax, an ordinary command runs without a question and saves nothing; the
/// audit records the ones whose resource EVY could not establish.
#[tokio::test]
async fn approval_shell_commands_ask_only_what_they_touch_needs() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    for name in [
        "command",
        "workspace_list",
        "outside_command",
        "command_with_syntax",
    ] {
        hook.run(name, call(name)).await;
    }
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.snap().grants.is_empty());
    let rows = host.permissions().await;
    assert!(
        rows.iter()
            .all(|row| row.outcome != AuditOutcome::Requested),
        "{rows:?}"
    );
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    // `ls -la notes` stays in the workspace; the redirect, the outside path and the pipe do not
    // establish what they touch.
    assert_eq!(unestablished_rows(&fixture.dir), 3);
}

/// A bank page asks even when I asked for it: a high-risk step is always confirmed, each time,
/// and nothing is remembered. The allow covers exactly that call, once: the same call id is not
/// checked again, and its report is recorded once, also after the turn.
#[tokio::test]
async fn approval_a_bank_page_asks_even_when_requested() {
    let opts = Opts {
        intent: Some(scripted_intent()),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming_request(&FX.approvals.intents["bank"]).await;
    let page = call("bank_page");

    let waiting = hook.ask("open", page);
    let question = host.questions(1).await;
    assert_eq!(
        (question.kind, question.risk),
        (ApprovalKind::Access, ApprovalRisk::High)
    );
    assert!(question.remembers.is_none());
    assert!(!decisions(&question).contains(&OwnerDecision::Remember));
    host.answer(&question, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().expect("an answer");
    assert!(allowed(&reply), "{reply}");
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.snap().grants.is_empty());
    let changed = json!({"tool": page["tool"], "arguments": FX.approvals.changed_arguments});
    for again in [page, &changed] {
        let repeated = hook.check("open", again).await;
        assert!(denied(&repeated, reason("repeated_call")), "{repeated}");
    }

    let waiting = hook.ask("open-again", page);
    let question = host.questions(1).await;
    assert_eq!(question.risk, ApprovalRisk::High);
    assert!(host.stop(&chat).await.cancelled);
    assert!(denied(
        &waiting.await.unwrap().unwrap(),
        reason("cancelled")
    ));
    // The outcome of the dispatched read is still recorded after the turn, once; a key EVY did
    // not issue is not.
    assert!(hook.report(&reply).await.is_some());
    assert!(hook.report(&reply).await.is_none());
    let forged = json!({"operation": WIRE["report"]["operation"]});
    assert!(hook.report(&forged).await.is_none());
    host.shutdown().await;
}

/// When my own request names the site, reading that page needs no question, as for any other
/// route: once, below high risk. Another site of the same kind is not the one I named.
#[tokio::test]
async fn approval_a_request_naming_the_site_covers_its_page() {
    let opts = Opts {
        intent: Some(scripted_intent()),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming_request(&FX.approvals.intents["taxes"]).await;
    hook.run("check", call("taxly_page")).await;
    assert!(host.snap().pending_approvals.is_empty());

    let waiting = hook.ask("other", call("tax_page"));
    let question = host.questions(1).await;
    assert_eq!(
        (question.kind, question.risk),
        (ApprovalKind::Access, ApprovalRisk::Medium)
    );
    host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    assert!(host.snap().grants.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

fn counted_intent(
    answer: impl Fn(&str) -> Option<String> + Send + Sync + 'static,
) -> (IntentScript, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&calls);
    let script: IntentScript = Arc::new(move |text| {
        counter.fetch_add(1, Ordering::SeqCst);
        Box::pin(std::future::ready(answer(text)))
    });
    (script, calls)
}

#[tokio::test]
async fn approval_intent_runs_on_every_interactive_turn_at_its_first_native_step() {
    let scripted = scripted_intent();
    let (script, calls) = counted_intent(move |text| futures::executor::block_on(scripted(text)));
    let opts = Opts {
        intent: Some(script),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let page = call("taxly_page");
    let deny = WIRE["replies"]["deny"]["reason"].as_str().unwrap();
    // Every interactive turn is read, with no setting to turn it off: a matched prohibition
    // denies opening the page each time. The turn is read once, at its first native step.
    for turn in 1..=2 {
        let (chat, hook) = host
            .streaming_request(&FX.approvals.intents["prohibited_taxes"])
            .await;
        assert_eq!(calls.load(Ordering::SeqCst), turn - 1, "not before a step");
        let reply = hook.check("open", page).await;
        assert!(denied(&reply, deny), "{reply}");
        assert!(host.snap().pending_approvals.is_empty());
        assert!(allowed(&hook.check("write", call("workspace_write")).await));
        assert!(host.stop(&chat).await.cancelled);
        assert_eq!(calls.load(Ordering::SeqCst), turn);
    }
    // A turn that uses no native tool leaves the shared model to the agent.
    let (chat, _hook) = host
        .streaming_request(&FX.approvals.intents["prohibited_taxes"])
        .await;
    assert!(host.stop(&chat).await.cancelled);
    assert_eq!(calls.load(Ordering::SeqCst), 2);
    host.shutdown().await;
}

/// A failed extraction (no answer, a malformed reply, evidence that is not the owner's words, a
/// timeout) supplies nothing: the tax page asks as it would without any extraction, and the
/// owner's prohibition is not inferred.
#[tokio::test]
async fn approval_a_failed_extraction_leaves_ordinary_policy() {
    let case = &FX.approvals.intents["prohibited_taxes"];
    // Another request's candidates: their evidence is not in this message.
    let foreign = FX.approvals.intents["bank"].candidates.to_string();
    let failures: [(&str, IntentScript); 4] = [
        ("missing", Arc::new(|_| Box::pin(std::future::ready(None)))),
        (
            "malformed",
            Arc::new(|_| {
                Box::pin(std::future::ready(Some(
                    FX.approvals.malformed_intent.clone(),
                )))
            }),
        ),
        (
            "not the owner's words",
            Arc::new(move |_| Box::pin(std::future::ready(Some(foreign.clone())))),
        ),
        ("timeout", Arc::new(|_| Box::pin(std::future::pending()))),
    ];
    for (why, script) in failures {
        let opts = Opts {
            intent: Some(script),
            ..short_approvals()
        };
        let (_fixture, mut host) = approval_host(opts).await;
        let (chat, hook) = host.streaming_request(case).await;
        let waiting = hook.ask("open", call("taxly_page"));
        let question = host.questions(1).await;
        assert_eq!(
            (question.kind, question.risk),
            (ApprovalKind::Access, ApprovalRisk::Medium),
            "{why}"
        );
        host.answer(&question, OwnerDecision::Decline);
        assert!(
            denied(&waiting.await.unwrap().unwrap(), reason("declined")),
            "{why}"
        );
        assert!(
            allowed(&hook.check("write", call("workspace_write")).await),
            "{why}"
        );
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

#[tokio::test]
async fn approval_stop_cancels_an_unfinished_extraction() {
    let (started, mut calls) = mpsc::unbounded_channel();
    let opts = Opts {
        intent: Some(Arc::new(move |_| {
            let (reply, pending) = oneshot::channel();
            started.send(reply).unwrap();
            Box::pin(async move { pending.await.ok() })
        })),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming_request(&FX.approvals.intents["taxes"]).await;
    let waiting = hook.ask("open", call("taxly_page"));
    let mut reply = next_call(&mut calls).await;
    timeout(TIMING.timeout(), host.observed.next_projected())
        .await
        .expect("the operation was projected in time")
        .expect("the engine is running");
    // The turn's first step waits for the extraction.
    assert!(host.snap().pending_approvals.is_empty());
    host.send(Command::CancelTurn);
    timeout(TIMING.timeout(), reply.closed())
        .await
        .expect("extractor still running");
    assert!(denied(
        &waiting.await.unwrap().unwrap(),
        reason("cancelled")
    ));
    assert!(host.finish(&chat).await.cancelled);
    assert!(host.snap().pending_approvals.is_empty());
    host.shutdown().await;
}

fn scripted_classifier(answer: &'static str) -> ClassifierScript {
    Arc::new(move |_inputs| {
        let json = FX.approvals.predictions[answer].to_string();
        Box::pin(std::future::ready(Some(json)))
    })
}

/// The reply handle of the next call a scripted model gets.
async fn next_call(
    calls: &mut mpsc::UnboundedReceiver<oneshot::Sender<String>>,
) -> oneshot::Sender<String> {
    (timeout(TIMING.timeout(), calls.recv()).await)
        .expect("the model was called in time")
        .expect("the engine is running")
}

/// A classifier whose every answer the test gives through the reply handle it receives.
fn held_classifier() -> (
    ClassifierScript,
    mpsc::UnboundedReceiver<oneshot::Sender<String>>,
) {
    let (started, calls) = mpsc::unbounded_channel();
    let script: ClassifierScript = Arc::new(move |_inputs| {
        let (reply, answer) = oneshot::channel();
        started.send(reply).unwrap();
        Box::pin(async move { answer.await.ok() })
    });
    (script, calls)
}

/// A step the table lets go ahead asks when the classifier flags it; the history says EVY added
/// the check. One it clears goes ahead.
#[tokio::test]
async fn classifier_adds_a_check_the_table_did_not_need() {
    let opts = Opts {
        classifier: Some(scripted_classifier("flags_action")),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    assert_eq!(host.snap().classifier, ClassifierStatus::Ready);
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let write = call("workspace_write");
    let waiting = hook.ask("write", write);
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Action);
    host.answer(&question, OwnerDecision::Approve);
    let reply = waiting.await.unwrap().unwrap();
    assert!(allowed(&reply), "{reply}");
    assert!(hook.report(&reply).await.is_some());
    host.wait_logged("adds a check").await;
    let history = host.permissions().await;
    assert!(history.iter().any(|row| row.added_by_evy), "{history:#?}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;

    let opts = Opts {
        classifier: Some(scripted_classifier("clears")),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.run("write", write).await;
    // Clearing never removes a check the table needs.
    let waiting = hook.ask("page", call("mail_page"));
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Access);
    host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn classifier_timeout_and_late_answers_leave_the_table() {
    let (script, mut calls) = held_classifier();
    let opts = Opts {
        classifier: Some(script),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("write", call("workspace_write"));
    let late = next_call(&mut calls).await;
    let reply = waiting.await.unwrap().unwrap();
    assert!(allowed(&reply), "{reply}");
    host.wait_logged("no answer from the local permission model")
        .await;
    // The scoring was given up: its answer has nowhere to go.
    assert!(late.is_closed());
    let _ = late.send(FX.approvals.predictions["flags_action"].to_string());
    assert!(host.snap().pending_approvals.is_empty());
    assert!(
        !(host.seen.iter())
            .any(|e| matches!(e, Event::Log(l) if l.message.contains("adds a check")))
    );
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn classifier_stop_while_scoring_denies_the_step() {
    let (script, mut calls) = held_classifier();
    let opts = Opts {
        classifier: Some(script),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("write", call("workspace_write"));
    let mut scoring = next_call(&mut calls).await;
    assert!(host.snap().pending_approvals.is_empty());
    host.send(Command::CancelTurn);
    timeout(TIMING.timeout(), scoring.closed())
        .await
        .expect("scoring still running");
    assert!(denied(
        &waiting.await.unwrap().unwrap(),
        reason("cancelled")
    ));
    assert!(host.finish(&chat).await.cancelled);
    assert!(host.snap().pending_approvals.is_empty());
    host.shutdown().await;
}

/// An answer for an operation of an earlier turn never decides one of the next turn: the
/// earlier scoring is cancelled with its turn, and the new operation waits for its own.
#[tokio::test]
async fn classifier_answers_are_matched_by_operation() {
    let (script, mut calls) = held_classifier();
    let opts = Opts {
        classifier: Some(script),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let first = hook.ask("write", call("workspace_write"));
    let earlier = next_call(&mut calls).await;
    host.send(Command::CancelTurn);
    assert!(denied(&first.await.unwrap().unwrap(), reason("cancelled")));
    assert!(host.finish(&chat).await.cancelled);

    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let second = hook.ask("write", call("workspace_write"));
    let current = next_call(&mut calls).await;
    // The earlier answer is a flag; it cannot reach the new operation.
    let _ = earlier.send(FX.approvals.predictions["flags_action"].to_string());
    assert!(host.snap().pending_approvals.is_empty());
    current
        .send(FX.approvals.predictions["clears"].to_string())
        .unwrap();
    let reply = second.await.unwrap().unwrap();
    assert!(allowed(&reply), "{reply}");
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn classifier_unavailable_leaves_the_table_in_charge() {
    let missing = tempfile::tempdir().unwrap();
    for packaged in [None, Some(missing.path().to_owned())] {
        let opts = Opts {
            packaged_classifier: packaged.clone(),
            ..Opts::default()
        };
        let (_fixture, mut host) = approval_host(opts).await;
        let snap = host
            .wait_snap("the classifier unavailable", |s| {
                matches!(s.classifier, ClassifierStatus::Unavailable(_))
            })
            .await;
        if packaged.is_some() {
            let ClassifierStatus::Unavailable(why) = snap.classifier else {
                unreachable!()
            };
            assert!(why.contains("fetch-classifier.sh"), "{why}");
            host.wait_logged("the decision table alone decides").await;
        }
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        hook.run("write", call("workspace_write")).await;
        let waiting = hook.ask("page", call("mail_page"));
        let question = host.questions(1).await;
        assert_eq!(question.kind, ApprovalKind::Access);
        host.answer(&question, OwnerDecision::Decline);
        assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
}

/// The packaged bundle and the pinned library load at startup, off the engine loop.
#[tokio::test]
async fn classifier_packaged_loads_and_scores_ordinary_work() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let library = fetched_library_dir(&root);
    let opts = Opts {
        packaged_classifier: Some(library.clone()),
        ..Opts::default()
    };
    let (_fixture, mut host) = approval_host(opts).await;
    let snap = host
        .wait_snap("the classifier started", |s| {
            s.classifier != ClassifierStatus::Starting
        })
        .await;
    assert_eq!(
        snap.classifier,
        ClassifierStatus::Ready,
        "no CatBoost library in {}: run scripts/fetch-classifier.sh",
        library.display()
    );
    host.wait_logged("the local permission model is ready")
        .await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.run("write", call("workspace_write")).await;
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn approval_duplicate_answers_settle_one_question() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let waiting = hook.ask("form", call("mail_send"));
    let access = host.questions(1).await;
    host.answer(&access, OwnerDecision::Approve);
    host.answer(&access, OwnerDecision::Approve);
    // The second click names a question that is gone: the action question stays open.
    let action = host.next_question(&access).await;
    assert_eq!(action.kind, ApprovalKind::Action);
    host.answer(&action, OwnerDecision::Approve);
    assert!(allowed(&waiting.await.unwrap().unwrap()));
    assert!(host.snap().grants.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn approval_calls_from_another_session_or_turn_are_refused() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let write = call("workspace_write");

    let mut other = hook.clone();
    other.session = WIRE["check"]["session_id"].as_str().unwrap().to_owned();
    assert!(denied(
        &other.check("write", write).await,
        reason("unknown_session")
    ));

    // Each call is checked once: the same id again, allowed or not, is not run again.
    let permitted = hook.check("write", write).await;
    assert!(allowed(&permitted));
    let retried = hook.check("write", write).await;
    assert!(denied(&retried, reason("repeated_call")), "{retried}");
    let empty = hook.check("", write).await;
    assert!(denied(&empty, reason("repeated_call")), "{empty}");
    assert!(host.stop(&chat).await.cancelled);
    let late = hook.check("late", write).await;
    assert!(denied(&late, HookDenial::NoActiveTurn.as_str()), "{late}");
    host.shutdown().await;
}

#[tokio::test]
async fn approval_two_questions_share_the_checks_deadline() {
    let (_fixture, mut host) = approval_host(short_approvals()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let waiting = hook.ask("form", call("mail_send"));
    let access = host.questions(1).await;
    let budget = FX.approvals.short.approval_timeout_ms;
    host.clock.advance(budget / 2);
    host.answer(&access, OwnerDecision::Approve);
    let action = host.next_question(&access).await;
    assert_eq!(action.kind, ApprovalKind::Action);
    assert_eq!(action.expires_at_ms, access.expires_at_ms);
    let reply = waiting.await.unwrap().unwrap();
    assert!(denied(&reply, reason("expired")), "{reply}");
    host.answer(&action, OwnerDecision::Remember);
    let result = host.finish(&chat).await;
    assert_eq!(
        result.error.as_deref(),
        APPROVAL_TEXT["turn_errors"]["expired"].as_str()
    );
    assert!(host.snap().grants.is_empty());
    host.shutdown().await;
}

fn in_state(records: &PermissionRecords, state: &str) -> Vec<String> {
    records.operations_in(state).unwrap()
}

/// A commit that fails partway records nothing and its call does not run. A host that dies while
/// an allowed call runs does not run it again. While recovery fails, protected work waits and
/// routine work runs in memory only.
#[tokio::test]
async fn approval_failed_recovery_pauses_protected_work_until_restart() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (_, hook) = host.streaming(&FX.approvals.prompt).await;
    let write = call("workspace_write");
    let db = DataLayout::new(&fixture.dir).permissions_db();
    // Allowed and never reported: the host dies while it runs.
    let in_flight = hook.check("in-flight", write).await;
    assert!(allowed(&in_flight), "{in_flight}");
    let fault = WriteFault::on(&db, "operations", &[Write::Insert]);
    let failed = hook.check("failed", write).await;
    assert!(denied(&failed, reason("store_unavailable")), "{failed}");
    host.wait_logged(faults::MESSAGE).await;
    let refused = (host.seen.iter())
        .find_map(|event| match event {
            Event::Log(line) => line.message.strip_prefix("commit of operation "),
            _ => None,
        })
        .and_then(|rest| rest.split_once(" failed: "))
        .map(|(id, _)| id.to_owned())
        .expect("the failed commit's operation");
    let only_in_flight = |records: &PermissionRecords| {
        let [id] =
            (in_state(records, "dispatching").try_into()).expect("one dispatching operation");
        id
    };
    let records = permission_records(&fixture.dir);
    assert_eq!(records.operation_state(&refused).unwrap(), None);
    let in_flight: String = only_in_flight(&records);
    host.kill().await;
    drop(host);
    drop(fault);

    // Opening succeeds. Only the recovery transaction fails: it cannot read the operation.
    let stored = rusqlite::Connection::open(&db).unwrap();
    let kind: String = stored
        .query_row(
            "SELECT kind FROM operations WHERE id = ?1",
            [&in_flight],
            |row| row.get(0),
        )
        .unwrap();
    let set_kind = |kind: &str| {
        stored
            .execute(
                "UPDATE operations SET kind = ?2 WHERE id = ?1",
                [in_flight.as_str(), kind],
            )
            .unwrap()
    };
    set_kind("");
    let mut host = fixture.ready().await;
    host.wait_logged("recovering permissions failed").await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let protected = hook.check("page", call("mail_page")).await;
    assert!(
        denied(&protected, reason("store_unavailable")),
        "{protected}"
    );
    let routine = hook.check("routine", write).await;
    assert!(allowed(&routine), "{routine}");
    assert!(hook.report(&routine).await.is_some());
    assert!(hook.report(&routine).await.is_none());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;

    set_kind(&kind);
    let records = permission_records(&fixture.dir);
    assert_eq!(only_in_flight(&records), in_flight);
    let state = |id: &str| records.operation_state(id).unwrap();
    for _ in 0..2 {
        let mut host = fixture.ready().await;
        assert_eq!(state(&in_flight).as_deref(), Some("unknown"));
        assert_eq!(recovered_rows(&records), 1);
        host.shutdown().await;
    }
}

/// EVY waits for a bounded number of reports at once. Past the limit the
/// oldest allowed call is forgotten: its report is not recorded, the newer one's is.
#[tokio::test]
async fn approval_only_the_newest_unreported_calls_are_remembered() {
    let opts = Opts::tuned(|o| {
        o.limits.tools.max_unreported_calls = 1;
    });
    let (_fixture, mut host) = approval_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let read = call("workspace_read");
    let older = hook.check("older", read).await;
    assert!(allowed(&older), "{older}");
    let newer = hook.check("newer", read).await;
    assert!(allowed(&newer), "{newer}");
    assert!(hook.report(&older).await.is_none());
    assert!(hook.report(&newer).await.is_some());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// An allow is committed when it is given: nothing waits on it to expire, and its report is
/// recorded whenever it comes in the turn's launch.
#[tokio::test]
async fn approval_an_allow_does_not_expire_and_a_later_check_gets_its_full_time() {
    let (_fixture, mut host) = approval_host(short_approvals()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let write = call("workspace_write");
    let permitted = hook.check("write", write).await;
    assert!(allowed(&permitted));
    host.clock.advance(FX.approvals.short.approval_timeout_ms);
    assert!(hook.report(&permitted).await.is_some());
    // A request made after the clock moved still gets its full time.
    let late = host.approve(&hook, "page", call("mail_page")).await;
    assert!(allowed(&late), "{late}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn approval_stop_while_a_question_waits_denies_it_and_grants_nothing() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("page", call("mail_page"));
    let question = host.questions(1).await;
    let reply = host.stop(&chat).await;
    assert!(reply.cancelled && reply.turn_id.is_none());
    assert!(denied(
        &waiting.await.unwrap().unwrap(),
        reason("cancelled")
    ));
    // A late answer changes nothing.
    host.answer(&question, OwnerDecision::Remember);
    host.wait_snap("no question", |s| s.pending_approvals.is_empty())
        .await;
    assert!(host.snap().grants.is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn approval_a_switch_drain_keeps_the_question_answerable() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("page", call("mail_page"));
    let question = host.questions(1).await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    host.wait_snap("draining", |s| s.runtime.state == RuntimeState::Draining)
        .await;
    assert_eq!(host.snap().pending_approvals.len(), 1);
    host.answer(&question, OwnerDecision::Approve);
    assert!(allowed(&waiting.await.unwrap().unwrap()));
    host.stop(&chat).await;
    host.wait_ready(RuntimeKind::Hermes).await;
    assert!(host.snap().pending_approvals.is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn approval_shutdown_while_a_question_waits_permits_nothing() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (_chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("page", call("mail_page"));
    host.questions(1).await;
    host.shutdown().await;
    let reply = waiting.await.unwrap();
    assert!(
        reply
            .as_ref()
            .is_none_or(|r| denied(r, reason("cancelled"))),
        "{reply:?}"
    );
}

#[tokio::test]
async fn approval_an_unanswered_question_ends_a_background_run_with_a_message() {
    let (script, intent_calls) = counted_intent(|_| None);
    let opts = Opts {
        intent: Some(script),
        ..short_approvals()
    };
    let (fixture, mut host) = approval_host(opts).await;
    let chat = scheduled_turn(&mut host).await.conversation_id;
    let hook = host.hook_for(&chat).await;
    let waiting = hook.ask("page", call("bank_page"));
    let question = host.questions(1).await;
    assert!(question.scheduled);
    host.clock.advance(FX.approvals.short.approval_timeout_ms);
    let failed = host.wait_event(|e| is_turn_end(e, &chat)).await;
    let expired = APPROVAL_TEXT["turn_errors"]["expired"].as_str().unwrap();
    assert!(
        matches!(&failed, Event::TurnFailed { error, cancelled: false, .. } if error == expired),
        "{failed:?}"
    );
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("expired")));
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.turn_ids(&chat).is_empty());
    // Nobody wrote a scheduled turn's prompt just now: it is never read for intent.
    assert_eq!(intent_calls.load(Ordering::SeqCst), 0);
    host.shutdown().await;
    fixture.assert_intact();
}

#[tokio::test]
async fn approval_too_many_questions_stop_the_turn_and_grant_nothing() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let first = hook.ask("page", call("mail_page"));
    host.questions(1).await;
    let second = hook.ask("form", call("mail_send"));
    let failed = host.finish(&chat).await;
    let too_many = APPROVAL_TEXT["turn_errors"]["too_many_questions"]
        .as_str()
        .unwrap();
    assert_eq!(failed.error.as_deref(), Some(too_many));
    assert!(!failed.cancelled);
    for waiting in [first, second] {
        assert!(denied(
            &waiting.await.unwrap().unwrap(),
            reason("too_many_questions")
        ));
    }
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.snap().grants.is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn approval_a_restart_forgets_the_pending_question() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, Opts::default()).await;
    let (_chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("page", call("mail_page"));
    host.questions(1).await;
    host.kill().await;
    drop(host);
    let reply = waiting.await.unwrap();
    assert!(reply.as_ref().is_none_or(|r| !allowed(r)), "{reply:?}");

    fixture.fakes.pi.release_turns().unwrap();
    let mut host = fixture.ready().await;
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.snap().grants.is_empty());
    host.prompt(None, &FX.prompts.greeting).await.ok();
    host.shutdown().await;
    fixture.assert_intact();
}

/// Turning native tools off (README "To turn commands off", architecture
/// `#permission-rollback`): quit normally, restart with `native_tools` empty for both runtimes
/// over the same data folder, then turn them on again. Saved grants stay listed and in force, a
/// withdrawn one stays withdrawn, an interrupted dispatch is unknown in the owner's history and
/// never runs again, no question survives, and EVY's time and schedule tools keep working.
#[tokio::test]
async fn approval_turning_native_tools_off_and_on_keeps_grants_revocations_and_duplicate_prevention()
 {
    let fx = &FX.rollback;
    let (kept, sent) = (call(&fx.kept), call(&fx.sent));
    let opts = |groups: &[ToolGroup]| Opts {
        settings: Some(
            RuntimeKind::ALL
                .into_iter()
                .fold(evy_host::config::Settings::defaults(), |settings, kind| {
                    settings.with_native_tools(kind, groups).unwrap()
                }),
        ),
        ..Opts::default()
    };
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();

    // Native tools on. One turn saves a page grant that stays in force. The next sends a form,
    // saving its grants when the send is reported; the same send again is covered and its
    // report is lost; then the owner withdraws the send's action grant and leaves a question
    // nobody answers.
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts(&fx.native_tools_on)).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let waiting = hook.ask("kept", kept);
    let access = host.questions(1).await;
    assert_eq!(access.kind, ApprovalKind::Access);
    host.answer(&access, OwnerDecision::Remember);
    let reply = waiting.await.unwrap().unwrap();
    assert!(allowed(&reply), "{reply}");
    assert!(host.snap().grants.is_empty());
    assert!(hook.report(&reply).await.is_some());
    host.wait_snap("one saved grant", |s| s.grants.len() == 1)
        .await;
    assert!(host.stop(&chat).await.cancelled);

    let (_, hook) = host.streaming(&FX.approvals.prompt).await;
    hook.list_pages("list").await;
    let waiting = hook.ask("sent", sent);
    let access = host.questions(1).await;
    assert_eq!(access.kind, ApprovalKind::Access);
    host.answer(&access, OwnerDecision::Remember);
    let action = host.next_question(&access).await;
    assert_eq!(action.kind, ApprovalKind::Action);
    host.answer(&action, OwnerDecision::Remember);
    let first = waiting.await.unwrap().unwrap();
    assert!(allowed(&first), "{first}");
    assert!(hook.report(&first).await.is_some());
    let saved = host
        .wait_snap("three saved grants", |s| s.grants.len() == 3)
        .await
        .grants;
    let interrupted = hook.check("sent-again", sent).await;
    assert!(allowed(&interrupted), "{interrupted}");
    let withdrawn = (saved.iter())
        .find(|g| g.kind == ApprovalKind::Action)
        .expect("the send's action grant")
        .id
        .clone();
    assert_eq!(host.revoke(&withdrawn).await, RevokeOutcome::Revoked);
    let in_force = host
        .wait_snap("two grants in force", |s| s.grants.len() == 2)
        .await
        .grants;
    assert!(in_force.iter().all(|g| g.id != withdrawn));

    // The send's access grant still covers it, so only the action is asked.
    let waiting = hook.ask("unanswered", sent);
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Action);
    host.shutdown().await;
    let reply = waiting.await.unwrap();
    assert!(
        reply
            .as_ref()
            .is_none_or(|r| denied(r, reason("cancelled"))),
        "{reply:?}"
    );

    let records = permission_records(&fixture.dir);
    let [dispatched] = in_state(&records, &fx.states.interrupted)
        .try_into()
        .expect("one interrupted send");
    let state = || records.operation_state(&dispatched).unwrap();
    let revoked_at = || records.grant_revoked_at(&withdrawn).unwrap();
    let recovered = || recovered_rows(&records);
    let withdrawn_at = revoked_at().expect("the action grant is withdrawn");
    assert_eq!(recovered(), 0);

    for groups in [&fx.native_tools_off, &fx.native_tools_on] {
        let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts(groups)).await;
        let snap = host.snap();
        assert!(snap.pending_approvals.is_empty(), "{groups:?}");
        assert_eq!(snap.grants, in_force, "{groups:?}");
        assert_eq!(revoked_at(), Some(withdrawn_at), "{groups:?}");
        assert_eq!(state().as_ref(), Some(&fx.states.recovered), "{groups:?}");
        // Recovered once, at the first start after the interruption, and never again.
        assert_eq!(recovered(), fx.recovered_events, "{groups:?}");
        let history = host.permissions().await;
        let unknown = (history.iter()).filter(|row| row.outcome == AuditOutcome::Unknown);
        assert_eq!(unknown.count(), 1, "{groups:?}: {history:#?}");

        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        let pi = RuntimeKind::Pi;
        assert!(host.call_tool(pi, &FX.tools.time, json!({})).await.is_ok());
        let listed = host.call_tool(pi, &FX.tools.list, json!({})).await;
        assert_eq!(listed.unwrap(), json!([]), "{groups:?}");
        // The interrupted send's key belongs to a launch that is gone.
        assert!(hook.report(&interrupted).await.is_none(), "{groups:?}");
        if groups == &fx.native_tools_on {
            assert!(allowed(&hook.check("kept-again", kept).await));
            assert!(host.snap().pending_approvals.is_empty());
            // The withdrawn one does not: the same send is a new operation that asks for the
            // action again, and declining it sends nothing.
            hook.list_pages("list").await;
            let waiting = hook.ask("sent-again", sent);
            let question = host.questions(1).await;
            assert_eq!(question.kind, ApprovalKind::Action);
            host.answer(&question, OwnerDecision::Decline);
            assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
        }
        assert!(host.stop(&chat).await.cancelled);
        host.shutdown().await;
    }
    fixture.assert_intact();
}

#[tokio::test]
async fn approval_an_unverified_check_cannot_share_a_native_question_even_with_the_same_id() {
    let fixture = HostFixture::new();
    fixture
        .fakes
        .pi
        .set_chunk_delay_ms(FX.chunk_delays.tool_turn_ms);
    let mut host = fixture.ready().await;
    let chat = host.begin(None, &FAKE.keywords.permission).await;
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Action);
    assert_eq!(
        decisions(&question),
        [OwnerDecision::Approve, OwnerDecision::Decline]
    );
    let session = host.snap().runtime.session_id.expect("a native session");
    let hook = host.hook(session);
    // A check that needs a question of its own, under the native request's id.
    let waiting = hook.ask(&FAKE.permission.tool_call, call("mail_page"));
    // The second question exceeds the configured limit. Neither may proceed.
    let reply = host.finish(&chat).await;
    assert_eq!(
        reply.error.as_deref(),
        APPROVAL_TEXT["turn_errors"]["too_many_questions"].as_str()
    );
    assert!(denied(
        &waiting.await.unwrap().unwrap(),
        reason("too_many_questions")
    ));
    assert!(host.snap().grants.is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn approval_a_withdrawn_native_question_cannot_commit_the_turn() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let reply = host.prompt(None, &FAKE.keywords.permission_withdraw).await;
    assert!(reply.cancelled && reply.turn_id.is_none(), "{reply:?}");
    assert!(host.snap().pending_approvals.is_empty());
    host.shutdown().await;
}

/// A second native request past the ACP limit: Core overflows, retires what was waiting,
/// rejects new tool work, and ends with the too-many error.
#[tokio::test]
async fn approval_native_overflow_stops_the_turn_and_rejects_new_work() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let chat = host.begin(None, &FAKE.keywords.permission_two).await;
    let snap = host
        .wait_snap("native overflow cancels the turn", |s| {
            s.active_turn
                .as_ref()
                .is_some_and(|turn| turn.cancelling && turn.conversation_id == chat)
                && s.pending_approvals.is_empty()
        })
        .await;
    let session = snap.runtime.session_id.expect("a native session");
    let hook = host.hook(session);
    let reply = hook.check("during-overflow", call("mail_page")).await;
    assert!(denied(&reply, reason("no_active_turn")), "{reply}");
    let bogus = json!({"operation": chat});
    assert!(hook.report(&bogus).await.is_none());
    let failed = host.finish(&chat).await;
    let too_many = APPROVAL_TEXT["turn_errors"]["too_many_questions"]
        .as_str()
        .unwrap();
    assert_eq!(failed.error.as_deref(), Some(too_many));
    assert!(!failed.cancelled && failed.turn_id.is_none(), "{failed:?}");
    assert!(host.turn_ids(&chat).is_empty());
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.snap().grants.is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn approval_a_stop_accepted_before_a_late_normal_end_is_not_committed() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.end_turn_after_cancel();
    let mut host = fixture.ready().await;
    let chat = host.begin(None, &FX.prompts.greeting).await;
    host.wait_chunk(&chat).await;
    let reply = host.stop(&chat).await;
    assert!(reply.cancelled && reply.turn_id.is_none(), "{reply:?}");
    assert!(host.turn_ids(&chat).is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn approval_a_native_request_on_its_own_is_the_owners_choice() {
    let fixture = HostFixture::new();
    fixture
        .fakes
        .pi
        .set_chunk_delay_ms(FX.chunk_delays.tool_turn_ms);
    let mut host = fixture.ready().await;
    let chat = host.begin(None, &FAKE.keywords.permission).await;
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Decline);
    let reply = host.finish(&chat).await;
    let refused = FAKE.replies.permission(
        &FAKE.replies.permission_selected(&FAKE.permission.reject.id),
        1,
    );
    assert_eq!(reply.ok(), refused);
    assert!(host.snap().grants.is_empty());
    host.shutdown().await;
    fixture.assert_intact();
}

/// The text the runtime is stopped with, once its stop ended in `stop`.
fn runtime_stop(why: &str, kind: RuntimeKind, stop: &str) -> String {
    let stops = &APPROVAL_TEXT["runtime_stops"];
    let stop = stops[stop].as_str().unwrap();
    let why = APPROVAL_TEXT["own_stops"][why]["runtime"].as_str().unwrap();
    fill(why, &[("runtime", kind.display_name()), ("stop", stop)])
}

/// The runtime EVY stopped for `why` stays failed until the owner restarts it, and the launch's
/// hook token opens nothing any more.
async fn stopped_for(host: &mut Host, why: &str, kind: RuntimeKind) {
    let expected = runtime_stop(why, kind, "exited");
    host.wait_snap(
        "the runtime stopped by EVY",
        |s| matches!(&s.runtime.state, RuntimeState::Failed { error } if *error == expected),
    )
    .await;
    assert!(host.observed.hook.current().is_none());
}

/// The session the engine opened for the live turn, once it waits for that session's hook (any
/// session but `before`, the one the snapshot showed until then).
async fn opened_session(host: &mut Host, before: Option<&str>) -> String {
    let before = before.map(str::to_owned);
    let snap = host
        .wait_snap("the turn's session opened", |s| {
            s.runtime.session_id.is_some() && s.runtime.session_id != before
        })
        .await;
    snap.runtime.session_id.unwrap()
}

/// Restarts `kind` on request and waits for the new launch to be ready.
async fn restart(host: &mut Host, kind: RuntimeKind) {
    let before = host.snap().runtime.started_at_ms;
    host.send(Command::RestartRuntime);
    host.wait_snap("restarted", |s| {
        s.runtime.kind == kind
            && s.runtime.state == RuntimeState::Ready
            && s.runtime.started_at_ms.is_some()
            && s.runtime.started_at_ms != before
    })
    .await;
}

/// A session is prompted only once its hook attached on this launch. A hook that never attaches
/// stops the runtime before the message is sent; attaches do not outlive their launch.
#[tokio::test]
async fn hooks_a_session_is_prompted_only_after_its_hook_attached() {
    let pi = RuntimeKind::Pi;
    let wait = evy_host::config::Settings::defaults()
        .engine()
        .approvals
        .attach_wait;

    // The hook attaches after the session is ready: the turn waits for it, then runs.
    let fixture = HostFixture::new();
    fixture.fakes.pi.skip_attach();
    let mut host = fixture.ready().await;
    let chat = host.begin(None, &FX.prompts.greeting).await;
    let session = opened_session(&mut host, None).await;
    assert!(!fixture.fakes.pi.prompted().contains(&session));
    let attach = json!({
        "verb": WIRE["attach"]["verb"],
        "session_id": session,
    });
    assert_eq!(host.ask_hook(&attach).await, (200, json!({})));
    assert!(host.finish(&chat).await.turn_id.is_some());
    assert_eq!(fixture.fakes.pi.prompted(), std::slice::from_ref(&session));

    // A hook that never attaches: nothing is sent, and the runtime is stopped once the wait
    // that started when the session opened has passed.
    let next = host.begin(None, &FX.prompts.greeting).await;
    let unattached = opened_session(&mut host, Some(&session)).await;
    host.clock.advance(wait);
    let failed = host.finish(&next).await;
    assert_eq!(
        failed.error.as_deref(),
        Some(own_stop_error("not_attached", pi).as_str())
    );
    assert!(failed.text.is_empty() && !failed.cancelled, "{failed:?}");
    stopped_for(&mut host, "not_attached", pi).await;
    assert!(!fixture.fakes.pi.prompted().contains(&unattached));
    host.shutdown().await;

    // Attached on one launch, the chat's session is loaded on the next and must attach again.
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let first = host.prompt(None, &FX.prompts.greeting).await;
    assert!(first.turn_id.is_some(), "{first:?}");
    fixture.fakes.pi.skip_attach();
    restart(&mut host, pi).await;
    let again = host
        .begin(Some(&first.conversation_id), &FX.prompts.greeting)
        .await;
    let loaded = opened_session(&mut host, None).await;
    host.clock.advance(wait);
    let failed = host.finish(&again).await;
    assert_eq!(
        failed.error.as_deref(),
        Some(own_stop_error("not_attached", pi).as_str())
    );
    stopped_for(&mut host, "not_attached", pi).await;
    assert_eq!(fixture.fakes.pi.prompted(), [loaded]);
    host.shutdown().await;
}

/// Each ACP open is an attempt of its own. A Pi open that fails with the agent failing inside
/// before its hook attached (its `pi` exited because the hook did not load) stops Pi as a hook
/// that never attaches does. One that fails after its hook attached, or that the agent refuses
/// (an unknown session), is an ordinary failure: Pi stays. A load that fails is replaced by an
/// import, which must attach on its own: the failed load's attach does not vouch for it.
#[tokio::test]
async fn hooks_a_pi_open_that_fails_before_its_hook_attached_stops_pi() {
    let pi = RuntimeKind::Pi;
    for ordinary in [FakeOpen::Fail, FakeOpen::Refuse] {
        let fixture = HostFixture::new();
        fixture.fakes.pi.script_opens(&[ordinary]).unwrap();
        let mut host = fixture.ready().await;
        let failed = host.prompt(None, &FX.prompts.greeting).await;
        assert!(failed.turn_id.is_none(), "{ordinary:?}: {failed:?}");
        let error = failed.error.as_deref().unwrap();
        assert!(error.starts_with("EVY couldn't open this chat"), "{error}");
        host.wait_logged(&format!("failed: {error}")).await;
        assert_ne!(
            failed.error.as_deref(),
            Some(own_stop_error("not_attached", pi).as_str())
        );
        assert_eq!(
            host.snap().runtime.state,
            RuntimeState::Ready,
            "{ordinary:?}"
        );
        host.shutdown().await;
    }

    let fixture = HostFixture::new();
    fixture.fakes.pi.script_opens(&[FakeOpen::Die]).unwrap();
    let mut host = fixture.ready().await;
    let failed = host.prompt(None, &FX.prompts.greeting).await;
    assert_eq!(
        failed.error.as_deref(),
        Some(own_stop_error("not_attached", pi).as_str())
    );
    stopped_for(&mut host, "not_attached", pi).await;
    assert!(fixture.fakes.pi.prompted().is_empty());
    host.shutdown().await;

    // The chat's session is loaded again after a restart. A load refused as unknown, or one
    // that failed after attaching, is replaced by an import that attaches; one that failed
    // after attaching is replaced by an import whose `pi` exits before attaching: Pi stops.
    for (opens, commits) in [
        (&[FakeOpen::Refuse][..], true),
        (&[FakeOpen::Fail][..], true),
        (&[FakeOpen::Fail, FakeOpen::Die][..], false),
    ] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready().await;
        let first = host.prompt(None, &FX.prompts.greeting).await;
        assert!(first.turn_id.is_some(), "{first:?}");
        restart(&mut host, pi).await;
        fixture.fakes.pi.script_opens(opens).unwrap();
        let again = host
            .prompt(Some(&first.conversation_id), &FX.prompts.greeting)
            .await;
        if commits {
            assert!(again.turn_id.is_some(), "{opens:?}: {again:?}");
            assert_eq!(fixture.fakes.pi.imports().len(), 1, "{opens:?}");
        } else {
            assert_eq!(
                again.error.as_deref(),
                Some(own_stop_error("not_attached", pi).as_str()),
                "{opens:?}"
            );
            stopped_for(&mut host, "not_attached", pi).await;
        }
        host.shutdown().await;
    }
}

/// An open the owner stopped admits nothing, though its hook attached: the next prompt in the
/// chat opens its session again, and that open's attach lets it run.
#[tokio::test]
async fn hooks_a_stopped_open_leaves_nothing_and_the_chat_opens_again() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    fixture.fakes.pi.hold_sessions().unwrap();
    let chat = host.begin(None, &FX.prompts.greeting).await;
    host.send(Command::CancelTurn);
    host.wait_logged("cancelling the turn").await;
    fixture.fakes.pi.release_sessions().unwrap();
    assert!(host.finish(&chat).await.cancelled);
    let again = host.prompt(Some(&chat), &FX.prompts.greeting).await;
    assert!(again.turn_id.is_some(), "{again:?}");
    assert_eq!(host.snap().runtime.state, RuntimeState::Ready);
    host.shutdown().await;
}

/// Attaches are kept only for sessions being opened or admitted on this
/// launch. One outside any open is refused and kept nowhere, and a full launch makes room by
/// dropping the oldest attach instead of refusing the next session (the dropped session is
/// loaded, and attached, again when its chat is next used).
#[tokio::test]
async fn hooks_attaches_are_kept_only_for_open_or_admitted_sessions() {
    let fixture = HostFixture::new();
    let opts = Opts::tuned(|o| {
        o.limits.tools.max_attached_sessions = 1;
    });
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let attach = json!({
        "verb": WIRE["attach"]["verb"],
        "session_id": FX.prompts.greeting,
    });
    assert_eq!(host.ask_hook(&attach).await.0, 403);
    let session = &FX.prompts.greeting;
    host.wait_logged(&format!("attach of session {session:?} refused: no_open"))
        .await;
    let first = host.prompt(None, &FX.prompts.greeting).await;
    assert!(first.turn_id.is_some(), "{first:?}");
    let second = host.prompt(None, &FX.prompts.greeting).await;
    assert!(second.turn_id.is_some(), "{second:?}");
    let again = host
        .prompt(Some(&first.conversation_id), &FX.prompts.greeting)
        .await;
    assert!(again.turn_id.is_some(), "{again:?}");
    assert_eq!(host.snap().runtime.state, RuntimeState::Ready);
    host.shutdown().await;
}

/// A tool call the stream shows that no check allowed stops the runtime: Pi's completed call,
/// Pi's call still open with an empty id when the turn ends, and any call Hermes starts.
#[tokio::test]
async fn hooks_an_unchecked_tool_call_stops_the_runtime() {
    let keywords = &FAKE.keywords;
    for (kind, keyword) in [
        (RuntimeKind::Pi, &keywords.unchecked_call),
        (RuntimeKind::Pi, &keywords.unchecked_open),
        (RuntimeKind::Hermes, &keywords.unchecked_call),
    ] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready_on(kind).await;
        let reply = host.prompt(None, keyword).await;
        assert_eq!(
            reply.error.as_deref(),
            Some(own_stop_error("unchecked", kind).as_str()),
            "{kind} {keyword}: {reply:?}"
        );
        assert!(reply.turn_id.is_none() && !reply.cancelled, "{reply:?}");
        assert!(host.turn_ids(&reply.conversation_id).is_empty());
        host.wait_logged("which EVY did not check; stopping").await;
        stopped_for(&mut host, "unchecked", kind).await;
        // The owner restarts it, and it answers again.
        restart(&mut host, kind).await;
        assert!(
            host.prompt(None, &FX.prompts.greeting)
                .await
                .turn_id
                .is_some()
        );
        host.shutdown().await;
    }
}

/// A prompt that runs the fake hook `steps` in order.
fn hook_steps(steps: &[&String]) -> String {
    let words: Vec<&str> = steps.iter().map(|step| step.as_str()).collect();
    format!("{} {}", FAKE.keywords.hook_steps, words.join(" "))
}

/// Each occurrence of a tool call needs its own check. Hermes may start a call once per allow,
/// even after the call was reported; Pi may not leave a second start of an allowed id open
/// because the first failed; a denied call Pi shows only the start of (an empty id) does not
/// stop it; and the stream is watched while the turn is being cancelled.
#[tokio::test]
async fn hooks_each_occurrence_of_a_call_needs_its_own_check() {
    let (pi, hermes) = (RuntimeKind::Pi, RuntimeKind::Hermes);
    let s = &FAKE.hook.steps;
    for (kind, steps) in [
        (hermes, &[&s.check, &s.start, &s.report, &s.start][..]),
        (pi, &[&s.check, &s.start, &s.start, &s.fail][..]),
    ] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready_on(kind).await;
        let reply = host.prompt(None, &hook_steps(steps)).await;
        assert_eq!(
            reply.error.as_deref(),
            Some(own_stop_error("unchecked", kind).as_str()),
            "{kind} {steps:?}: {reply:?}"
        );
        stopped_for(&mut host, "unchecked", kind).await;
        host.shutdown().await;
    }

    let fixture = HostFixture::new();
    let mut host = fixture.ready_on(pi).await;
    let refused = hook_steps(&[&s.check_empty, &s.start_empty]);
    let reply = host.prompt(None, &refused).await;
    assert_eq!(reply.ok(), FAKE.replies.echo(&refused));
    assert_eq!(host.snap().runtime.state, RuntimeState::Ready);
    host.shutdown().await;

    let fixture = HostFixture::new();
    let mut host = fixture.ready_on(hermes).await;
    let chat = host
        .begin(None, &hook_steps(&[&s.wait_cancel, &s.start]))
        .await;
    host.wait_event(|e| is_thought_chunk(e, &chat)).await;
    let reply = host.stop(&chat).await;
    assert_eq!(
        reply.error.as_deref(),
        Some(own_stop_error("unchecked", hermes).as_str()),
        "{reply:?}"
    );
    stopped_for(&mut host, "unchecked", hermes).await;
    host.shutdown().await;
}

/// A stop EVY makes itself is not reported failed until it ended, a restart
/// asked for meanwhile waits for it and does not stop the runtime again, a stop whose end was
/// not seen says so, the owner is told
/// what the runtime's commands left running (while any other stop only logs it and carries on),
/// and a launch that failed to start leaves no token behind.
#[tokio::test]
async fn hooks_a_stop_evy_makes_itself_ends_before_anything_starts() {
    let pi = RuntimeKind::Pi;
    let unchecked = hook_steps(&[&FAKE.hook.steps.start]);
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let gate = fixture.fakes.pi.hold_next_stop();
    let reply = host.prompt(None, &unchecked).await;
    assert_eq!(
        reply.error.as_deref(),
        Some(own_stop_error("unchecked", pi).as_str())
    );
    let stopping = runtime_stop("unchecked", pi, "stopping");
    let refused = host.refused(None, &FX.prompts.probe).await;
    assert!(refused.ends_with(&stopping), "{refused}");
    assert_eq!(host.snap().runtime.state, RuntimeState::Stopped);
    let starts = fixture.fakes.pi.starts();
    host.send(Command::RestartRuntime);
    host.wait_snap("the restart waits for the stop", |s| {
        matches!(s.runtime.state, RuntimeState::Preparing { .. })
    })
    .await;
    assert_eq!(fixture.fakes.pi.starts(), starts);
    gate.notify_one();
    host.wait_snap("restarted after the stop", |s| {
        s.runtime.state == RuntimeState::Ready
    })
    .await;
    assert_eq!(fixture.fakes.pi.starts(), starts + 1);
    assert_eq!(
        fixture.fakes.pi.stops(),
        1,
        "the self-stop only: the restart does not stop it again"
    );
    host.shutdown().await;

    // A stop task that never saw the connection end reports that, not an exit.
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let once = std::sync::atomic::AtomicBool::new(false);
    let panic = "the stop broke";
    fixture.fakes.pi.on_stop(move || {
        assert!(once.swap(true, Ordering::SeqCst), "{panic}");
    });
    host.prompt(None, &unchecked).await;
    let unknown = APPROVAL_TEXT["runtime_stops"]["unknown"].as_str().unwrap();
    let state = host
        .wait_snap("the stop ended", |s| {
            matches!(s.runtime.state, RuntimeState::Failed { .. })
        })
        .await;
    let RuntimeState::Failed { error } = state.runtime.state else {
        unreachable!()
    };
    assert!(error.contains(unknown) && error.contains(panic), "{error}");
    host.shutdown().await;

    // What the runtime's commands left running is part of what the owner is told.
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let left = FX.left_running.clone();
    fixture.fakes.pi.leave_running_on_next_stop(left.clone());
    host.prompt(None, &unchecked).await;
    let ids: Vec<String> = left.iter().map(u32::to_string).collect();
    let stops = &APPROVAL_TEXT["runtime_stops"];
    let stop = fill(
        stops["left_running"].as_str().unwrap(),
        &[
            ("stop", stops["exited"].as_str().unwrap()),
            ("ids", &ids.join(", ")),
        ],
    );
    let expected = fill(
        APPROVAL_TEXT["own_stops"]["unchecked"]["runtime"]
            .as_str()
            .unwrap(),
        &[("runtime", pi.display_name()), ("stop", &stop)],
    );
    host.wait_snap(
        "the stop named what was left",
        |s| matches!(&s.runtime.state, RuntimeState::Failed { error } if *error == expected),
    )
    .await;
    host.shutdown().await;

    // Anywhere else, what a stop left running is only logged: a switch carries on.
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    fixture.fakes.pi.leave_running_on_next_stop(left);
    host.switch(RuntimeKind::Hermes).await;
    host.shutdown().await;

    // A launch that failed to start: its token opens nothing.
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    fixture.fakes.pi.fail_next_starts(1);
    host.send(Command::RestartRuntime);
    host.wait_snap("the restart failed", |s| {
        matches!(s.runtime.state, RuntimeState::Failed { .. })
    })
    .await;
    assert!(host.observed.hook.current().is_none());
    host.shutdown().await;
}

/// A call the hook checked runs, shows on the stream and is reported: the turn commits.
#[tokio::test]
async fn hooks_a_checked_call_runs_and_the_turn_commits() {
    for kind in RuntimeKind::ALL {
        let fixture = HostFixture::new();
        let mut host = fixture.ready_on(kind).await;
        let reply = host.prompt(None, &FAKE.keywords.checked_call).await;
        let allow = WIRE["replies"]["allow"]["decision"].as_str().unwrap();
        assert_eq!(reply.ok(), FAKE.replies.checked(allow), "{kind}");
        let turns = host.store.turns(&reply.conversation_id).unwrap();
        let called = &FAKE.hook.calls[&kind].tool_call_id;
        assert!(
            turns[0].tool_activity.iter().any(|a| a.id == *called),
            "{kind}: {:?}",
            turns[0].tool_activity
        );
        assert!(matches!(host.snap().runtime.state, RuntimeState::Ready));
        host.shutdown().await;
    }
}

/// A runtime's own question about any command but the one EVY allowed is the owner's.
#[tokio::test]
async fn hooks_a_runtime_question_about_another_command_is_the_owners() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready_on(RuntimeKind::Hermes).await;
    let (p, replies) = (&FAKE.permission, &FAKE.replies);
    let chat = host
        .begin(None, &FAKE.keywords.checked_question_other)
        .await;
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Decline);
    let refused = replies.permission(&replies.permission_selected(&p.reject.id), 1);
    assert_eq!(host.finish(&chat).await.ok(), refused);
    host.shutdown().await;
}

/// A runtime question binds to an allow only when it can name no
/// other running call. A question while two commands with the same text run (one of them
/// already questioned), and a question about a command the stream showed ending, are the
/// owner's.
#[tokio::test]
async fn hooks_a_runtime_question_binds_to_an_allow_only_when_unambiguous() {
    let s = &FAKE.hook.steps;
    let (p, replies) = (&FAKE.permission, &FAKE.replies);
    let allowed = replies.permission(&replies.permission_selected(&p.allow.id), 1);
    let refused = replies.permission(&replies.permission_selected(&p.reject.id), 1);
    for (steps, expected) in [
        (
            &[
                &s.check_command,
                &s.ask_command,
                &s.check_command,
                &s.ask_command,
            ][..],
            vec![&allowed, &refused],
        ),
        (
            &[&s.check_command, &s.end_command, &s.ask_command][..],
            vec![&refused],
        ),
    ] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready_on(RuntimeKind::Hermes).await;
        let chat = host.begin(None, &hook_steps(steps)).await;
        let question = host.questions(1).await;
        host.answer(&question, OwnerDecision::Decline);
        let reply = host.finish(&chat).await;
        let expected: Vec<&str> = expected.iter().map(|text| text.as_str()).collect();
        assert_eq!(reply.ok(), expected.join("\n"), "{steps:?}");
        host.shutdown().await;
    }
}

/// The browser's first-time step, its server's texts for "cannot reach the browser" and how a
/// runtime's hook carries a browser step's failure (Hermes inside its envelope).
struct FirstStep {
    text: String,
    marker: String,
}

impl FirstStep {
    /// The step of the browser tried first, as the fake launch has it.
    fn preferred() -> FirstStep {
        let browser: Value =
            serde_json::from_str(include_str!("../../../config/runtimes/browser.json")).unwrap();
        let entry = &browser["browsers"][browser["preference"][0].as_str().unwrap()];
        let server = &browser["servers"][entry["server"].as_str().unwrap()];
        FirstStep {
            text: entry["first_step"].as_str().unwrap().to_owned(),
            marker: server["unreachable"][0].as_str().unwrap().to_owned(),
        }
    }

    fn result(kind: RuntimeKind, failed: bool, text: &str) -> String {
        match &FAKE.streams[&kind].result_envelope {
            None => text.to_owned(),
            Some(envelope) => {
                let key = if failed {
                    &envelope.error
                } else {
                    &envelope.result
                };
                json!({ key: text }).to_string()
            }
        }
    }

    /// Lists the pages under `id` and reports the listing ended as `outcome` with `text`.
    async fn report(&self, hook: &Hook, kind: RuntimeKind, id: &str, outcome: usize, text: &str) {
        let allow = hook.check(id, call("list_pages")).await;
        assert!(allowed(&allow), "{kind} {id}: {allow}");
        assert_eq!(allow["result"], wanted_result(), "{kind} {id}: {allow}");
        let failed = outcome == 1;
        let result = FirstStep::result(kind, failed, text);
        let outcome = json!(PREFLIGHT.outcomes()[outcome]);
        let recorded = hook.report_with(&allow, &outcome, Some(&result)).await;
        assert!(recorded.is_some(), "{kind} {id}");
    }

    /// How often the owner was shown the step so far.
    fn shown(&self, host: &Host) -> usize {
        (host.seen.iter())
            .filter(|e| {
                matches!(e, Event::ToolActivity { activity, .. }
                    if activity.title.as_deref() == Some(self.text.as_str()))
            })
            .count()
    }
}

/// When the browser server cannot reach the browser, the owner is told the one step that fixes
/// it, in the turn's tool activity: once in a turn, for a browser step that failed saying so.
/// A step that completed, or failed for another reason, shows nothing.
#[tokio::test]
async fn hooks_a_browser_that_cannot_be_reached_shows_the_owner_its_first_step_once() {
    let step = FirstStep::preferred();
    let (completed, failed) = (0, 1);
    let unreachable = format!("Error: {}. Is it running?", step.marker);
    let other = &FX.prompts.greeting;
    for kind in RuntimeKind::ALL {
        let fixture = HostFixture::new();
        fixture.fakes.pi.hold_turns().unwrap();
        fixture.fakes.hermes.hold_turns().unwrap();
        let mut host = fixture.ready_on(kind).await;
        // Events reach `seen` as the turn's end is awaited, so each count follows a stop.
        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        step.report(&hook, kind, "completed", completed, &unreachable)
            .await;
        step.report(&hook, kind, "other failure", failed, other)
            .await;
        assert!(host.stop(&chat).await.cancelled);
        assert_eq!(step.shown(&host), 0, "{kind}");

        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        step.report(&hook, kind, "unreachable", failed, &unreachable)
            .await;
        step.report(&hook, kind, "unreachable again", failed, &unreachable)
            .await;
        assert!(host.stop(&chat).await.cancelled);
        assert_eq!(step.shown(&host), 1, "{kind}");

        let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
        step.report(&hook, kind, "next turn", failed, &unreachable)
            .await;
        assert!(host.stop(&chat).await.cancelled);
        assert_eq!(step.shown(&host), 2, "{kind}: once more in the next turn");
        host.shutdown().await;
    }
}

/// A runtime's own question about a command EVY allowed, showing exactly the command EVY sent, is
/// answered by that allow, once; the next one is the owner's.
///
/// What the owner is shown of a command EVY allowed is the command without
/// the text EVY put before it: in a runtime's question (its title and text, as Hermes words
/// them) and in the call's activity (its command argument and text only, and a title that is
/// the command even where the runtime titles it with its own rendering of the prefixed one).
#[tokio::test]
async fn hooks_the_owner_sees_an_allowed_command_without_evys_prefix() {
    let hermes = RuntimeKind::Hermes;
    let s = &FAKE.hook.steps;
    let p = &FAKE.permission;
    let original = FAKE.hook.commands[&hermes].arguments["command"]
        .as_str()
        .unwrap();
    let fixture = HostFixture::new();
    let mut host = fixture.ready_on(hermes).await;
    let steps = hook_steps(&[&s.check_command, &s.ask_command, &s.ask_command]);
    let chat = host.begin(None, &steps).await;
    let question = host.questions(1).await;
    let titled = format!("{}: {original}", p.description);
    assert!(
        question.effect.iter().any(|fact| fact.value == titled),
        "{:?}",
        question.effect
    );
    let text = format!("{}\n$ {original}\n", p.description);
    assert!(question.details.contains(&text), "{}", question.details);
    assert!(
        question
            .choices
            .iter()
            .any(|c| c.decision == OwnerDecision::Approve),
        "{question:?}"
    );
    host.answer(&question, OwnerDecision::Decline);
    let answers = [&p.allow.id, &p.reject.id].map(|id| {
        FAKE.replies
            .permission(&FAKE.replies.permission_selected(id), 1)
    });
    assert_eq!(host.finish(&chat).await.ok(), answers.join("\n"));
    let turns = host.store.turns(&chat).unwrap();
    let activity = &turns[0].tool_activity[0];
    assert_eq!(activity.title.as_deref(), Some(original));
    let input = activity.input.as_ref().unwrap();
    assert_eq!(input["command"], original);
    let echoed = input[&FAKE.hook.echo_field].as_str().unwrap();
    assert!(echoed.ends_with(original) && echoed != original, "{echoed}");
    let output = activity.output.as_ref().unwrap();
    assert_eq!(
        output.pointer("/0/content/text").and_then(Value::as_str),
        Some(format!("$ {original}").as_str()),
        "{output}"
    );
    host.shutdown().await;
}

/// A file tool may not change EVY's own folder, wherever the path points from; reading it is
/// not refused for that.
#[tokio::test]
async fn hooks_file_tools_cannot_change_evys_own_folder() {
    let (fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let mut write = call("workspace_write").clone();
    let name = Path::new(write["arguments"]["path"].as_str().unwrap()).file_name();
    let inside = fixture.dir.join(name.unwrap());
    write["arguments"]["path"] = json!(inside.display().to_string());
    let reply = hook.check("protected", &write).await;
    assert!(denied(&reply, reason("protected")), "{reply}");
    // The refusal is in the audit, outside the workspace.
    let audit = permission_records(&fixture.dir).audit().unwrap();
    let [refused] = audit.as_slice() else {
        panic!("one refusal, not {audit:?}");
    };
    assert_eq!(refused.reason.as_deref(), Some(reason("protected")));
    assert!(refused.outside, "{refused:?}");
    let mut read = call("workspace_read").clone();
    read["arguments"]["path"] = json!(inside.display().to_string());
    assert!(!denied(
        &hook.check("read", &read).await,
        reason("protected")
    ));
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// The chat list is served from the moment the engine starts: while startup is held inside the
/// runtime's prepare, the saved chats of an earlier run on the same data dir are listed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_lists_saved_chats_before_the_runtime_is_ready() {
    let fixture = HostFixture::new();
    let mut earlier = fixture.ready().await;
    let told = earlier.prompt(None, &FX.prompts.greeting).await;
    told.ok();
    earlier.shutdown().await;
    let saved: Vec<ConversationSummary> = earlier
        .store
        .conversations()
        .unwrap()
        .into_iter()
        .map(Into::into)
        .collect();
    assert_eq!(saved.len(), 1);
    drop(earlier);

    let pi = &fixture.fakes.pi;
    let (prepares, starts) = (pi.prepares(), pi.starts());
    let prepare = pi.hold_next_prepare();
    let mut host = Host::start(&fixture.dir, &fixture.fakes, Opts::default());
    host.permissions().await;
    assert_eq!(host.list().await, saved);
    // Asked again while startup is known to be stuck in prepare.
    wait_until("startup reaches prepare", || pi.prepares() == prepares + 1).await;
    assert_eq!(host.list().await, saved);
    assert_ne!(host.snap().runtime.state, RuntimeState::Ready);
    assert_eq!(pi.starts(), starts);

    prepare.notify_one();
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
    fixture.assert_intact();
}

/// A chat whose first turn is still streaming has no saved record yet: opening it is not an
/// error. Neither is opening an id the store has never seen.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_opens_an_unsaved_chat_mid_turn_and_an_unknown_one_as_empty() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let mut host = fixture.ready().await;
    let chat = host.begin(None, &FX.prompts.long).await;
    host.wait_chunk(&chat).await;

    let empty = |id: &str| ConversationHistory {
        conversation_id: id.to_owned(),
        title: None,
        turns: Vec::new(),
    };
    assert_eq!(host.open(&chat).await, empty(&chat));
    assert!(host.list().await.is_empty());
    let unknown = new_id();
    assert_eq!(host.open(&unknown).await, empty(&unknown));

    host.send(Command::CancelTurn);
    assert!(host.finish(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_opens_a_saved_chat_with_its_title_schedule_and_tool_activity() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let me = host.snap().host_id;
    let now = now_ms();
    let schedule = schedule_for(
        &host,
        Frequency::Once,
        now,
        now + FX.history.scheduled_due_in_ms,
    );
    host.pass_ms(FX.history.scheduled_due_in_ms);
    let chat = schedule.conversation_id.clone();
    let ran = host.wait_event(|e| is_turn_end(e, &chat)).await;
    let Event::TurnFinished {
        turn_id: scheduled_id,
        ..
    } = ran
    else {
        panic!("the scheduled run failed: {ran:?}");
    };
    let mine = host.prompt(Some(&chat), &FX.prompts.greeting).await;
    mine.ok();
    let other = key_id(&fixture.dir.with_file_name(&FX.layout.other_host));
    // The engine's clock was moved ahead, so the peer's turn is stamped on that clock too.
    let peer_at = now_ms() + FX.history.scheduled_due_in_ms;
    let mut peer = remote_turn(&chat, &FX.recall.pet.plant, &FX.remote_turn.reply, peer_at);
    peer.tool_activity = FX.history.tool_activity.clone();
    insert_peer_turn(&host, &other, &peer);

    let opened = host.open(&chat).await;
    assert_eq!(opened.conversation_id, chat);
    assert_eq!(opened.title.as_deref(), Some(FX.schedule.title.as_str()));
    assert_eq!(opened.turns, host.saved_turns(&chat));
    let ids: Vec<&str> = opened.turns.iter().map(|t| t.id.as_str()).collect();
    let mine_id = mine.turn_id.clone().unwrap();
    assert_eq!(ids, [scheduled_id.as_str(), &mine_id, &peer.id]);
    let scheduled: Vec<bool> = opened.turns.iter().map(|t| t.scheduled).collect();
    assert_eq!(scheduled, [true, false, false]);
    let origins: Vec<&str> = opened.turns.iter().map(|t| t.origin.as_str()).collect();
    assert_eq!(origins, [me.as_str(), &me, &other]);
    assert_eq!(opened.turns[1].assistant_text, mine.text);
    assert_eq!(opened.turns[2].tool_activity, FX.history.tool_activity);

    let saved = host.store.conversation(&chat).unwrap().unwrap();
    assert_eq!(
        host.list().await,
        [ConversationSummary {
            id: chat,
            title: FX.schedule.title.clone(),
            updated_at_ms: saved.updated_at_ms,
            turn_count: opened.turns.len() as u64,
        }]
    );
    host.shutdown().await;
    fixture.assert_intact();
}

/// A held read delays only the queries behind it: the engine runs a whole turn meanwhile, the
/// held read sees that turn once released, a request whose reply was dropped is never read,
/// and later queries are answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_holds_a_read_skips_a_dropped_reply_and_answers_later_queries() {
    let fixture = HostFixture::new();
    let gate = Gate::new();
    let opts = Opts {
        hooks: gate.hooks(),
        ..Opts::default()
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let mut held = host.ask_list();
    gate.wait_held().await;

    let reply = host.prompt(None, &FX.prompts.greeting).await;
    reply.ok();
    let chat = reply.conversation_id.clone();
    drop(host.ask_list());
    let next = host.ask_open(&chat);
    assert!(matches!(
        held.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));

    // One release per read. The held list sees the turn committed while it waited.
    gate.release_one();
    let listed = answered("the held list", held).await.unwrap().unwrap();
    let listed: Vec<&str> = listed.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(listed, [chat.as_str()]);
    // The dropped request was skipped: had it been read, it would have taken this release.
    gate.release_one();
    let opened = answered("the open after the dropped request", next)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(opened.turns, host.saved_turns(&chat));
    assert_eq!(opened.title.as_deref(), Some(FX.prompts.greeting.as_str()));
    gate.release_one();
    assert_eq!(host.list().await.len(), 1);
    host.shutdown().await;
    fixture.assert_intact();
}

/// Stopping with a read held and another queued: the running read is awaited before the lock
/// goes (and answers), and the queued one is refused unread.
///
/// Startup is held inside the runtime's prepare. Either exit abandons that launch and drops the
/// adapter's gate, which shows the engine began to exit before the test releases the read.
async fn history_exit_with_a_held_read(graceful: bool) {
    let fixture = HostFixture::new();
    let gate = Gate::new();
    let pi = &fixture.fakes.pi;
    let prepare = pi.hold_next_prepare();
    let opts = Opts {
        hooks: gate.hooks(),
        ..Opts::default()
    };
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    let held = host.ask_list();
    gate.wait_held().await;
    let queued = host.ask_list();
    wait_until("startup reaches prepare", || pi.prepares() == 1).await;

    if graceful {
        host.send(Command::Shutdown);
    } else {
        host.commands = None;
    }
    wait_until("the engine abandons the launch", || {
        Arc::strong_count(&prepare) == 1
    })
    .await;
    // The read still runs: the engine keeps its lock and has not finished.
    assert!(
        DataLayout::new(&fixture.dir).lock().is_err(),
        "the lock was released during a read"
    );
    let done = host.done.as_mut().expect("still running");
    assert!(matches!(
        done.try_recv(),
        Err(oneshot::error::TryRecvError::Empty)
    ));

    gate.release_one();
    let answer = answered("the held read", held).await;
    assert_eq!(answer.expect("the running read answers"), Ok(Vec::new()));
    assert!(
        answered("the queued read", queued).await.is_err(),
        "the queued request was refused unread"
    );
    host.wait_done().await;
    lock_released(&fixture.dir, "the lock released after the held read").await;
    // The sender outlived the engine, and nothing more can be queued on it.
    let (reply, _answer) = oneshot::channel();
    let history = host.history.as_ref().expect("kept alive");
    assert!(history.send(HistoryRequest::List { reply }).is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_shutdown_awaits_a_held_read_and_refuses_the_queue() {
    history_exit_with_a_held_read(true).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_abort_awaits_a_held_read_and_refuses_the_queue() {
    history_exit_with_a_held_read(false).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn history_senders_dropped_while_running_leave_prompts_working() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    assert!(host.list().await.is_empty());
    host.history = None;
    let reply = host.prompt(None, &FX.prompts.greeting).await;
    assert_eq!(reply.ok(), FAKE.replies.echo(&FX.prompts.greeting));
    assert_eq!(
        host.turn_ids(&reply.conversation_id),
        [reply.turn_id.clone().unwrap()]
    );
    host.shutdown().await;
    lock_released(&fixture.dir, "the lock released").await;
    fixture.assert_intact();
}

/// Pages are learned from listings in the order their calls were allowed. A
/// listing of an earlier call that arrives late does not replace what a later one taught, even
/// when the later one taught that no page is known.
#[tokio::test]
async fn approval_a_late_listing_does_not_replace_a_newer_one() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let outcome = &WIRE["report"]["outcome"];
    let earlier = hook.check("earlier", call("list_pages")).await;
    let later = hook.check("later", call("list_pages")).await;
    assert!(allowed(&earlier) && allowed(&later));
    let unknown = FAKE.replies.echo(&FX.prompts.greeting);
    assert!(
        hook.report_with(&later, outcome, Some(&unknown))
            .await
            .is_some()
    );
    let open = &FX.approvals.open_pages;
    assert!(
        hook.report_with(&earlier, outcome, Some(open))
            .await
            .is_some()
    );
    // With the mail page known, sending its form would ask; with no page known, it does not.
    assert!(allowed(&hook.check("send", call("mail_send")).await));
    assert!(host.snap().pending_approvals.is_empty());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// Each allowed call has one record until its report, kept per session. A call
/// id whose record still waits is refused in any later turn of its session, while another chat
/// may use the same id; reports are recorded whatever order and turn they come in.
#[tokio::test]
async fn approval_a_call_waiting_for_its_report_holds_its_id_in_its_session_only() {
    let fixture = HostFixture::new();
    let pi = &fixture.fakes.pi;
    let reply = &FX.write_verification.split;
    pi.hold_replies(reply);
    let mut host = fixture.ready().await;
    let write = call("workspace_write");
    let prompt = &FX.approvals.prompt;
    let (chat, hook) = held_write_turn(&mut host, None, prompt).await;
    let first = hook.check("call", write).await;
    assert!(allowed(&first), "{first}");
    pi.release_reply(&hook.session).unwrap();
    assert_eq!(host.finish(&chat).await.ok(), *reply);

    let (other_chat, other) = held_write_turn(&mut host, None, prompt).await;
    assert_ne!(other.session, hook.session);
    let reused = other.check("call", write).await;
    assert!(allowed(&reused), "{reused}");
    pi.release_reply(&other.session).unwrap();
    assert_eq!(host.finish(&other_chat).await.ok(), *reply);

    let (_, again) = held_write_turn(&mut host, Some(&chat), prompt).await;
    assert_eq!(again.session, hook.session);
    let skipped = again.check("call", write).await;
    assert!(denied(&skipped, reason("repeated_call")), "{skipped}");
    let second = again.check("next", write).await;
    assert!(allowed(&second), "{second}");
    // Reported in the reverse order, the earlier turn's last: each report once.
    for allow in [&second, &reused, &first] {
        assert!(again.report(allow).await.is_some(), "{allow}");
        assert!(again.report(allow).await.is_none(), "{allow}");
    }
    pi.release_reply(&again.session).unwrap();
    assert_eq!(host.finish(&chat).await.ok(), *reply);
    host.shutdown().await;
    let records = permission_records(&fixture.dir);
    assert_eq!(in_state(&records, "completed").len(), 3);
    assert!(in_state(&records, "dispatching").is_empty());
}

/// Only a listing's own report says which pages are open. Allowing a listing
/// (a navigation lists the pages too) leaves no page known until its report; another call's
/// report teaches nothing, and a listing whose report is lost or cut leaves no page known.
#[tokio::test]
async fn approval_only_a_listings_own_report_says_which_pages_are_open() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let outcome = &WIRE["report"]["outcome"];
    let open = FX.approvals.open_pages.as_str();
    let send = call("mail_send");
    // Sending the mail form asks only while its page is known.
    let unknown =
        |reply: &Value, host: &Host| allowed(reply) && host.snap().pending_approvals.is_empty();

    hook.list_pages("list").await;
    let navigation = hook.check("navigate", call("public_page")).await;
    assert!(allowed(&navigation), "{navigation}");
    hook.run("read", call("workspace_read")).await;
    assert!(unknown(&hook.check("unknown", send).await, &host));
    let listed = hook.report_with(&navigation, outcome, Some(open)).await;
    assert!(listed.is_some());
    let waiting = hook.ask("known", send);
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Access);
    host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));

    let lost = hook.check("lost", call("list_pages")).await;
    assert!(allowed(&lost), "{lost}");
    assert!(unknown(&hook.check("after-lost", send).await, &host));
    let cut = hook.check("cut", call("list_pages")).await;
    assert!(allowed(&cut), "{cut}");
    let reported = hook
        .send(json!({
            "verb": WIRE["report"]["verb"],
            "operation": cut["operation"],
            "outcome": outcome,
            "result": open,
            "truncated": true,
        }))
        .await;
    assert!(reported.is_some());
    assert!(unknown(&hook.check("after-cut", send).await, &host));
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}
