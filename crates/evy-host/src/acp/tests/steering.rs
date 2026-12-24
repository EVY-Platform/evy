//! Steering with a second prompt: the order of what the client learns.

use evy_test_support::timing::TIMING;
use tokio::task::JoinHandle;
use tokio::time::timeout;

use super::*;

const COMMAND: &str = "/steer use the blue one";
const NOTICE: &str = "Steer queued: ";

/// A steer sent while the prompt of `stream` runs, with its request id.
struct Sent {
    wire: Arc<Wire>,
    stream: PromptStream,
    prompt: Value,
    steer: Value,
    answer: JoinHandle<Steered>,
}

/// Returns once the steer is written.
async fn sent() -> Sent {
    let session = FX.permission.session.as_str();
    let mut wire = wire();
    let (stream, prompt) = wire.prompt(session);
    let mut written = std::mem::replace(&mut wire.written, mpsc::unbounded_channel().1);
    let wire = Arc::new(wire);
    let asking = wire.clone();
    let answer =
        tokio::spawn(async move { asking.conn.steer_by_command(session, COMMAND, NOTICE).await });
    let Some(Outgoing::Line(line)) = written.recv().await else {
        panic!("the steer was not written");
    };
    let line: Value = serde_json::from_str(&line).unwrap();
    assert_eq!(line["method"], ACP.methods.session_prompt);
    assert_eq!(line["params"]["prompt"][0]["text"], COMMAND);
    Sent {
        wire,
        stream,
        prompt,
        steer: line["id"].clone(),
        answer,
    }
}

async fn answered(answer: JoinHandle<Steered>) -> Steered {
    timeout(TIMING.timeout(), answer).await.unwrap().unwrap()
}

impl Sent {
    fn says(&self, text: &str) {
        self.wire.feed(&json!({
            "jsonrpc": RPC.jsonrpc,
            "method": ACP.methods.session_update,
            "params": {"sessionId": FX.permission.session, "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": text},
            }},
        }));
    }

    fn ends(&self, id: &Value) {
        self.wire.respond(id, &FX.permission.prompt_done);
    }
}

fn said(text: &str) -> TurnEvent {
    TurnEvent::MessageChunk(text.to_owned())
}

const DONE: TurnEvent = TurnEvent::Done(TurnOutcome::EndTurn);

/// The notice answers at once, so the next steer need not wait for the response to this one.
#[tokio::test]
async fn a_steer_is_taken_on_its_notice() {
    let mut s = sent().await;
    s.says("one ");
    s.says(&format!("{NOTICE}use the blue one\n"));
    assert!(matches!(answered(s.answer).await, Steered::Taken));
    let session = &FX.permission.session;
    let second = s.wire.conn.steer_by_command(session, COMMAND, NOTICE);
    assert!(timeout(Duration::ZERO, second).await.is_err());

    s.wire.respond(&s.steer, &FX.permission.prompt_done);
    s.wire.feed(
        &json!({"jsonrpc": RPC.jsonrpc, "method": ACP.methods.session_update,
        "params": {"sessionId": session, "update": {"sessionUpdate": "agent_message_chunk",
            "content": {"type": "text", "text": "two"}}}}),
    );
    s.wire.respond(&s.prompt, &FX.permission.prompt_done);
    assert_eq!(seen(&mut s.stream), [said("one "), said("two"), DONE]);
}

/// The message of a steer without its notice is the prompt in flight before the reader of the
/// ended turn sees `Done`, and a permission question in it can be answered.
#[tokio::test]
async fn a_held_message_is_known_before_the_steered_turn_is_done() {
    let p = &FX.permission;
    let mut s = sent().await;
    s.ends(&s.prompt);
    assert_eq!(seen(&mut s.stream), [DONE]);
    let mut next = s.wire.conn.prompt(&p.session, &FX.wire.prompt.text);
    assert_refused(&mut next, ACP.methods.session_prompt);

    s.says("its own reply");
    s.wire.ask(&p.ids.number, &p.request);
    s.ends(&s.steer);
    let Steered::Held(mut held) = answered(s.answer).await else {
        panic!("the message was not held");
    };
    let events = seen(&mut held);
    assert_eq!(events.first(), Some(&said("its own reply")));
    assert!(matches!(events[1], TurnEvent::PermissionRequested(_)));
    assert_eq!(events.last(), Some(&DONE));
}

/// A stopped turn can end before the notice of the message it had taken arrives.
#[tokio::test]
async fn a_notice_after_the_turn_ended_is_not_shown() {
    let s = sent().await;
    s.ends(&s.prompt);
    s.says(&format!("{NOTICE}use the blue one\n"));
    s.ends(&s.steer);
    let Steered::Held(mut held) = answered(s.answer).await else {
        panic!("the message was not held");
    };
    assert_eq!(seen(&mut held), [DONE]);
}

#[tokio::test]
async fn a_steer_is_refused_when_the_connection_closes() {
    let mut s = sent().await;
    s.wire
        .dispatcher
        .finish(FX.permission.close_reason.clone(), &s.wire.closed);
    assert!(matches!(answered(s.answer).await, Steered::Refused));
    assert!(matches!(
        seen(&mut s.stream).as_slice(),
        [TurnEvent::Done(TurnOutcome::Failed(_))]
    ));
}

/// The agent would run the message as a prompt of its own.
#[tokio::test]
async fn a_turn_being_cancelled_is_not_steered() {
    let session = &FX.permission.session;
    let mut w = wire();
    let (_stream, _) = w.prompt(session);
    w.conn.cancel(session);
    w.written();
    let steer = w.conn.steer_by_command(session, COMMAND, NOTICE);
    let steered = timeout(TIMING.timeout(), steer).await.unwrap();
    assert!(matches!(steered, Steered::NotRunning));
    assert!(w.written().is_empty());
}
