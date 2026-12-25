//! Steering the real Pi, in the middle of a reply the scripted model holds and with no turn running,
//! and that no newest agent has more than `config/contracts/runtimes.json` says.

use evy_host::acp::{PromptStream, Steered, TurnEvent, TurnOutcome};
use evy_host::runtime::RuntimeAdapter;
use evy_host::runtime::hermes::HermesAdapter;
use evy_host::runtime::pi::PiAdapter;
use evy_test_support::timing::TIMING;

use super::sessions::Harness;
use super::support::live::{LIVE, assert_steered, refuse_approval};

/// What a stream says.
enum Next {
    Text(String),
    Steered(Steered),
}

/// The next piece of the reply or the answer to the steer, or `None` once the turn ended well.
async fn next(stream: &mut PromptStream) -> Option<Next> {
    loop {
        let event = tokio::time::timeout(TIMING.live(), stream.recv()).await;
        match event.expect("the turn went silent").unwrap() {
            TurnEvent::MessageChunk(text) => return Some(Next::Text(text)),
            TurnEvent::Steered(steered) => return Some(Next::Steered(steered)),
            TurnEvent::Done(outcome) => {
                assert_eq!(outcome, TurnOutcome::EndTurn);
                return None;
            }
            other => refuse_approval(&other),
        }
    }
}

/// The turn takes the message and goes on: what the model said stays, the model gets the
/// correction in the same turn, and no text of the agent's bridge appears.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Pi; run by scripts/pre-push.sh --live"]
async fn pi_a_reply_is_steered() {
    let h = Harness::new(PiAdapter::new).await;
    let conn = h.start().await;
    let session = h.route.open(&conn, &h.cwd()).await;

    let mut stream = conn.prompt(&session, &LIVE.held.prompt);
    let mut reply = String::new();
    while reply.trim().is_empty() {
        let Some(Next::Text(text)) = next(&mut stream).await else {
            panic!("no reply before the steer");
        };
        reply += &text;
    }
    let steers = || conn.steer(&session, &LIVE.correction);
    assert!(steers(), "no turn runs");
    let steered = loop {
        match next(&mut stream).await.expect("ended before its answer") {
            Next::Text(text) => reply += &text,
            Next::Steered(steered) => break steered,
        }
    };
    assert_eq!(steered, Steered::Taken);
    assert_eq!(h.hold.open(), 1, "the reply was not restarted");
    h.hold.release();
    while let Some(event) = next(&mut stream).await {
        let Next::Text(text) = event else {
            panic!("a second answer to the steer");
        };
        reply += &text;
    }
    assert_steered(&reply);
    assert!(!steers(), "a turn runs");
    assert_eq!(h.model.messages_for(&LIVE.correction).len(), 1);
    h.stop(conn).await;
}

/// EVY uses what the table gives a version and never asks the agent, so a feature that a release
/// brings stays off until the table has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs the runtimes; run by scripts/pre-push.sh --live"]
async fn the_newest_hermes_is_no_newer_than_the_feature_table() {
    in_the_table(Harness::new(PiAdapter::new).await).await;
    in_the_table(Harness::new(HermesAdapter::new).await).await;
}

/// The runtime of `h` advertises nothing that the table says no release has.
async fn in_the_table<A: RuntimeAdapter>(h: Harness<A>) {
    let kind = h.adapter.kind();
    let started = h.launch().await;
    let advertised = started.info.advertised.iter();
    let unknown: Vec<_> = (advertised.copied())
        .filter(|feature| kind.first_with(*feature).is_none())
        .collect();
    assert!(
        unknown.is_empty(),
        "{kind} {} advertises {unknown:?}: give each its first version in \
         config/contracts/runtimes.json, after \"Upstream work to come back to\" in \
         docs/phase_1_specs.md",
        started.info.version
    );
    h.stop(started.conn).await;
}
