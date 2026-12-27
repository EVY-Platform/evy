use super::*;

/// What an extension of Pi tells the user is not part of the reply it arrives in.
#[test]
fn a_notice_of_an_extension_is_logged_and_not_added_to_the_reply() {
    let mut w = wire();
    let session = &FX.wire.prompt.session_id;
    let (mut rx, _prompt) = w.prompt(session);
    for (text, meta) in [
        (
            "tools refreshed",
            json!({"piAcp": {"notify": {"level": "info"}}}),
        ),
        (
            "cannot connect",
            json!({"piAcp": {"notify": {"level": "error"}}}),
        ),
        ("the reply", json!({"piAcp": {}})),
    ] {
        w.feed(&json!({
            "jsonrpc": RPC.jsonrpc,
            "method": ACP.methods.session_update,
            "params": {"sessionId": session, "update": {
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": text},
                "_meta": meta,
            }},
        }));
    }
    assert_eq!(seen(&mut rx), [TurnEvent::MessageChunk("the reply".into())]);
    let logs = w.log_text();
    for (level, notice) in [
        (" info ", "info from an extension of Pi: tools refreshed"),
        (" warn ", "error from an extension of Pi: cannot connect"),
    ] {
        let line = logs.lines().find(|line| line.contains(notice));
        assert!(line.is_some_and(|line| line.contains(level)), "{logs}");
    }
}
