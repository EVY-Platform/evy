//! Steering the real Pi, in the middle of a reply the scripted model holds and with no turn running,
//! and that the real Hermes does not offer it.

use evy_contracts::runtime_names::Feature;
use evy_host::acp::{PromptStream, Steered, TurnEvent, TurnOutcome};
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
#[ignore = "installs Pi; CI job: EVY Live (scripted model)"]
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

/// EVY only queues a message during a Hermes task because the pinned Hermes cannot take one.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes; CI job: EVY Live (scripted model)"]
async fn hermes_does_not_advertise_steering_yet() {
    let h = Harness::new(HermesAdapter::new).await;
    let started = h.launch().await;
    let advertised = &started.info.advertised;
    assert!(
        !advertised.contains(&Feature::Steering),
        "Hermes advertises steering now ({advertised:?}): follow \"Upstream work to come back to\" \
         in docs/phase_1_specs.md"
    );
    h.stop(started.conn).await;
}
