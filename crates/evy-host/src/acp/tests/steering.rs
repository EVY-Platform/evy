//! Steering: the order of what the client learns.

use super::*;

const TEXT: &str = "use the blue one";

/// A steer sent while the prompt of `stream` runs, with its request id.
struct Sent {
    wire: Wire,
    stream: PromptStream,
    prompt: Value,
    steer: Value,
}

fn sent() -> Sent {
    let session = FX.permission.session.as_str();
    let mut wire = wire();
    let (stream, prompt) = wire.prompt(session);
    assert!(wire.conn.steer(session, TEXT));
    let [line] = <[Value; 1]>::try_from(wire.written()).unwrap();
    assert_eq!(line["method"], ACP.methods.session_steering);
    assert_eq!(line["params"]["prompt"][0]["text"], TEXT);
    Sent {
        wire,
        stream,
        prompt,
        steer: line["id"].clone(),
    }
}

impl Sent {
    fn seen(&mut self) -> Vec<TurnEvent> {
        seen(&mut self.stream)
    }
}

const DONE: TurnEvent = TurnEvent::Done(TurnOutcome::EndTurn);
const TAKEN: TurnEvent = TurnEvent::Steered(Steered::Taken);
const REFUSED: TurnEvent = TurnEvent::Steered(Steered::Refused);

#[test]
fn one_message_steers_at_a_time() {
    let mut s = sent();
    assert!(s.wire.conn.steer(&FX.permission.session, TEXT));
    assert_eq!(s.seen(), [REFUSED]);
    assert!(s.wire.written().is_empty());
}

/// The answer decides whose reply the end is, so it comes first even when the agent sends it last.
#[test]
fn the_end_of_a_prompt_waits_for_the_answer_to_its_steer() {
    for (outcome, became) in [("injected", TAKEN), ("promptRequired", REFUSED)] {
        let mut s = sent();
        s.wire.respond(&s.prompt, &FX.permission.prompt_done);
        assert_eq!(s.seen(), []);
        s.wire.respond(&s.steer, &json!({"outcome": outcome}));
        assert_eq!(s.seen(), [became, DONE]);
    }
}

#[test]
fn an_agent_whose_version_has_no_steering_is_not_steered() {
    let session = &FX.permission.session;
    let mut w = wire();
    w.conn.features = [Feature::SessionLoad].into_iter().collect();
    let (mut stream, _) = w.prompt(session);
    assert!(!w.conn.steer(session, TEXT));
    assert!(w.written().is_empty());
    assert_eq!(seen(&mut stream), []);
}

#[test]
fn a_steer_is_refused_when_the_connection_closes() {
    let reason = &FX.permission.close_reason;
    let mut s = sent();
    s.wire.dispatcher.finish(reason.clone(), &s.wire.closed);
    let closed = TurnEvent::Done(TurnOutcome::Closed(reason.clone()));
    assert_eq!(s.seen(), [REFUSED, closed]);
}

#[test]
fn a_turn_being_cancelled_is_not_steered() {
    let session = &FX.permission.session;
    let mut w = wire();
    let (mut stream, _) = w.prompt(session);
    w.conn.cancel(session);
    w.written();
    assert!(!w.conn.steer(session, TEXT));
    assert!(w.written().is_empty());
    assert_eq!(seen(&mut stream), []);
}
