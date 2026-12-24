//! Steering with a second prompt: the order of what the client learns.

use super::*;

const COMMAND: &str = "/steer use the blue one";
const NOTICE: &str = "Steer queued: ";

/// A steer sent while the prompt of `stream` runs, with its request id.
struct Sent {
    wire: Wire,
    stream: PromptStream,
    prompt: Value,
    steer: Value,
}

/// Steers with `by`, which writes one request of `method`.
fn sent(method: &str, by: impl FnOnce(&AcpConnection, &str) -> bool) -> Sent {
    let session = FX.permission.session.as_str();
    let mut wire = wire();
    let (stream, prompt) = wire.prompt(session);
    assert!(by(&wire.conn, session));
    let [line] = <[Value; 1]>::try_from(wire.written()).unwrap();
    assert_eq!(line["method"], method);
    assert_eq!(line["params"]["prompt"][0]["text"], COMMAND);
    Sent {
        wire,
        stream,
        prompt,
        steer: line["id"].clone(),
    }
}

fn by_command() -> Sent {
    sent(ACP.methods.session_prompt, |conn, session| {
        conn.steer_by_command(session, COMMAND, NOTICE)
    })
}

fn by_method() -> Sent {
    sent(ACP.methods.session_steering, |conn, session| {
        conn.steer_by_method(session, COMMAND)
    })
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

    fn seen(&mut self) -> Vec<TurnEvent> {
        seen(&mut self.stream)
    }

    /// The steered prompt ended, and the agent runs the message next, on the stream returned.
    fn held(&mut self) -> PromptStream {
        let events = <[TurnEvent; 2]>::try_from(self.seen()).unwrap();
        let [TurnEvent::Steered(Steered::Held(held)), DONE] = events else {
            panic!("the message was not held: {events:?}");
        };
        held
    }
}

fn said(text: &str) -> TurnEvent {
    TurnEvent::MessageChunk(text.to_owned())
}

const DONE: TurnEvent = TurnEvent::Done(TurnOutcome::EndTurn);
const TAKEN: TurnEvent = TurnEvent::Steered(Steered::Taken);
const REFUSED: TurnEvent = TurnEvent::Steered(Steered::Refused);

/// The notice answers at once, so the next steer need not wait for the response to this one.
#[test]
fn a_steer_is_taken_on_its_notice() {
    let mut s = by_command();
    s.says("one ");
    s.says(&format!("{NOTICE}use the blue one\n"));
    assert_eq!(s.seen(), [said("one "), TAKEN]);
    let session = &FX.permission.session;
    assert!(s.wire.conn.steer_by_command(session, COMMAND, NOTICE));
    assert_eq!(s.seen(), []);

    s.ends(&s.steer);
    s.says("two");
    s.says(&format!("{NOTICE}use the blue one\n"));
    s.ends(&s.prompt);
    assert_eq!(s.seen(), [said("two"), TAKEN, DONE]);
}

#[test]
fn one_message_steers_at_a_time() {
    let mut s = by_command();
    let session = &FX.permission.session;
    assert!(s.wire.conn.steer_by_command(session, COMMAND, NOTICE));
    assert_eq!(s.seen(), [REFUSED]);
    assert!(s.wire.written().is_empty());
}

/// The agent runs a message without its notice as its next prompt: a permission question in it can
/// be answered, and no other prompt is sent meanwhile.
#[test]
fn a_message_the_agent_kept_has_a_stream_of_its_own() {
    let p = &FX.permission;
    let mut s = by_command();
    s.ends(&s.prompt);
    let mut held = s.held();
    let mut next = s.wire.conn.prompt(&p.session, &FX.wire.prompt.text);
    assert_refused(&mut next, ACP.methods.session_prompt);

    s.says("its own reply");
    s.wire.ask(&p.ids.number, &p.request);
    s.ends(&s.steer);
    let events = seen(&mut held);
    assert_eq!(events.first(), Some(&said("its own reply")));
    assert!(matches!(events[1], TurnEvent::PermissionRequested(_)));
    assert_eq!(events.last(), Some(&DONE));
}

/// A stopped turn can end before the notice of the message it had taken arrives.
#[test]
fn a_notice_after_the_turn_ended_ends_the_stream_of_the_message() {
    let mut s = by_command();
    s.ends(&s.prompt);
    let mut held = s.held();
    s.says(&format!("{NOTICE}use the blue one\n"));
    let taken = TurnEvent::Done(TurnOutcome::TakenBefore);
    assert_eq!(seen(&mut held), [taken]);
    // The empty response to the message is not the end of the prompt after it.
    let (mut next, id) = s.wire.prompt(&FX.permission.session);
    s.ends(&s.steer);
    assert_eq!(seen(&mut next), []);
    s.ends(&id);
    assert_eq!(seen(&mut next), [DONE]);
}

/// The answer of the method decides whose reply the end is, so it comes first even when the agent
/// sends it last.
#[test]
fn the_end_of_a_prompt_waits_for_the_answer_to_its_steer() {
    for (outcome, became) in [("injected", TAKEN), ("promptRequired", REFUSED)] {
        let mut s = by_method();
        s.ends(&s.prompt);
        assert_eq!(s.seen(), []);
        s.wire.respond(&s.steer, &json!({"outcome": outcome}));
        assert_eq!(s.seen(), [became, DONE]);
    }
}

#[test]
fn a_steer_is_refused_when_the_connection_closes() {
    let reason = &FX.permission.close_reason;
    for mut s in [by_command(), by_method()] {
        s.wire.dispatcher.finish(reason.clone(), &s.wire.closed);
        let closed = TurnEvent::Done(TurnOutcome::Closed(reason.clone()));
        assert_eq!(s.seen(), [REFUSED, closed]);
    }
}

/// The agent would run the message as a prompt of its own.
#[test]
fn a_turn_being_cancelled_is_not_steered() {
    let session = &FX.permission.session;
    let mut w = wire();
    let (mut stream, _) = w.prompt(session);
    w.conn.cancel(session);
    w.written();
    assert!(!w.conn.steer_by_command(session, COMMAND, NOTICE));
    assert!(w.written().is_empty());
    assert_eq!(seen(&mut stream), []);
}
