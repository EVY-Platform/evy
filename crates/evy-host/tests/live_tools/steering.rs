//! Steering the real Pi and Hermes through their adapters, in the middle of a reply the scripted
//! model holds and with no turn running.

use evy_contracts::HERMES_SESSION;
use evy_host::acp::{AcpConnection, PromptStream, Steered, TurnEvent, TurnOutcome};
use evy_host::config::HostConfig;
use evy_host::runtime::RuntimeAdapter;
use evy_host::runtime::hermes::HermesAdapter;
use evy_host::runtime::pi::PiAdapter;
use evy_test_support::timing::TIMING;

use super::sessions::Harness;
use super::support::live::{LIVE, refuse_approval};

const CORRECTION: &str = "Make it a steamboat instead.";

/// The next piece of the reply, or `None` once the turn ended well.
async fn next_chunk(stream: &mut PromptStream) -> Option<String> {
    loop {
        let event = tokio::time::timeout(TIMING.live(), stream.recv()).await;
        match event.expect("the turn went silent").unwrap() {
            TurnEvent::MessageChunk(text) => return Some(text),
            TurnEvent::Done(outcome) => {
                assert_eq!(outcome, TurnOutcome::EndTurn);
                return None;
            }
            other => refuse_approval(&other),
        }
    }
}

async fn steer<A: RuntimeAdapter>(h: &Harness<A>, conn: &AcpConnection, session: &str) -> Steered {
    let steer = h.adapter.steer(conn, session, CORRECTION);
    (tokio::time::timeout(TIMING.live(), steer).await).expect("the steer was not answered")
}

/// The turn takes the message and goes on: what the model said stays, the model gets the
/// correction in the same turn, and no text of the agent's bridge appears.
async fn a_reply_is_steered<A: RuntimeAdapter>(adapter: fn(&HostConfig) -> A) {
    let h = Harness::new(adapter).await;
    let conn = h.start().await;
    let session = h.route.open(&conn, &h.cwd()).await;

    let mut stream = conn.prompt(&session, &LIVE.held.prompt);
    let mut reply = String::new();
    while reply.trim().is_empty() {
        reply += &next_chunk(&mut stream)
            .await
            .expect("ended before the steer");
    }
    let steered = steer(&h, &conn, &session).await;
    assert!(matches!(steered, Steered::Taken), "{steered:?}");
    assert_eq!(h.hold.open(), 1, "the reply was not restarted");
    h.hold.release();
    while let Some(text) = next_chunk(&mut stream).await {
        reply += &text;
    }
    let after = (reply.strip_prefix(&LIVE.held.whole()))
        .unwrap_or_else(|| panic!("the reply under way was changed: {reply:?}"));
    // Hermes sends the reply to a correction twice when the turn calls no more tools
    // (docs/upstream/hermes-structured-steering.md).
    let mut answers = after.split("\n\n").map(str::trim);
    assert!(
        answers.all(|answer| answer == LIVE.other_answer),
        "{reply:?}"
    );
    assert!(!reply.contains(HERMES_SESSION.steer.taken.trim()));
    assert_eq!(h.model.messages_for(CORRECTION).len(), 1);

    let steered = steer(&h, &conn, &session).await;
    assert!(matches!(steered, Steered::NotRunning), "{steered:?}");
    assert_eq!(h.model.messages_for(CORRECTION).len(), 1);
    h.stop(conn).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Pi; CI job: EVY Live (scripted model)"]
async fn pi_a_reply_is_steered() {
    a_reply_is_steered(PiAdapter::new).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "installs Hermes; CI job: EVY Live (scripted model)"]
async fn hermes_a_reply_is_steered() {
    a_reply_is_steered(HermesAdapter::new).await;
}
