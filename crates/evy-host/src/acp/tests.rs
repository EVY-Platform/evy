use evy_contracts::APP_VERSION;
use serde::Deserialize;
use std::sync::LazyLock;

use super::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    stop_reasons: Vec<StopReasonCase>,
    initialize: InitializeCases,
    wire: WireCases,
    clip: ClipCase,
    permission: PermissionCases,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PermissionCases {
    session: String,
    other_session: String,
    cwd: String,
    /// The same digits as a number and as text: two different request ids.
    ids: WireIds,
    /// The `params` of an ordinary request in `session`.
    request: Value,
    tool_call: String,
    title: String,
    kind: String,
    preview: String,
    /// The id of the allowing option of `request`, and the result that selects it.
    allow: String,
    option_names: Vec<String>,
    selected: Value,
    prompt_done: Value,
    close_reason: String,
    /// A pending limit that lets two requests wait together.
    small_cap: usize,
    tiny_preview_bytes: usize,
    tiny_budget_bytes: usize,
    small_request_bytes: usize,
    cases: Vec<ValidationCase>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireIds {
    number: Value,
    text: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ValidationCase {
    name: String,
    params: Value,
    /// `ok`, `invalid` or `clarification`.
    expect: String,
    preview: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StopReasonCase {
    response: Value,
    /// `end_turn`, `cancelled` or `failed`.
    outcome: String,
    mentions: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct InitializeCases {
    full: Value,
    name: String,
    version: String,
    bare: Value,
    invalid: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WireCases {
    new_session: NewSessionCase,
    prompt: PromptCase,
    permission_id: u64,
    permission_cancelled: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewSessionCase {
    cwd: String,
    expect: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PromptCase {
    session_id: String,
    text: String,
    expect: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClipCase {
    /// A two-byte character, repeated so that `limit` falls inside one.
    char: String,
    repeat: usize,
    limit: usize,
    kept_chars: usize,
    short: String,
}

/// The file also holds the `tests/acp.rs` data under `connection`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    unit: Fixture,
    #[serde(rename = "connection")]
    _connection: serde::de::IgnoredAny,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str::<File>(include_str!("../../../../config/fixtures/host/acp.json"))
        .unwrap()
        .unit
});

#[test]
fn stop_reasons() {
    for case in &FX.stop_reasons {
        let outcome = prompt_outcome(&case.response);
        match (case.outcome.as_str(), &outcome) {
            ("end_turn", TurnOutcome::EndTurn) | ("cancelled", TurnOutcome::Cancelled) => {}
            ("failed", TurnOutcome::Failed(reason)) => {
                if let Some(mentions) = &case.mentions {
                    assert!(reason.contains(mentions.as_str()), "{reason}");
                }
            }
            (want, got) => panic!("{}: want {want}, got {got:?}", case.response),
        }
    }
}

#[test]
fn initialize_parsing_is_lenient() {
    let cases = &FX.initialize;
    let info = parse_initialize(&cases.full).unwrap();
    assert_eq!(info.name, cases.name);
    assert_eq!(info.version, cases.version);
    assert_eq!(info.capabilities["loadSession"], true);
    assert_eq!(info.advertised, [Feature::SessionLoad]);

    let bare = parse_initialize(&cases.bare).unwrap();
    assert_eq!(bare.name, "");
    assert_eq!(bare.capabilities, json!({}));
    assert_eq!(bare.advertised, []);
    assert!(parse_initialize(&cases.invalid).is_err());
}

#[test]
fn requests_match_the_v1_wire_shape() {
    let wire = &FX.wire;
    let new = &wire.new_session;
    let p = to_params(&NewSessionRequest::new(new.cwd.as_str()).mcp_servers(Vec::new())).unwrap();
    assert_eq!(p, new.expect);
    let prompt = &wire.prompt;
    let p = to_params(&PromptRequest::new(
        prompt.session_id.as_str(),
        vec![ContentBlock::Text(TextContent::new(prompt.text.as_str()))],
    ))
    .unwrap();
    assert_eq!(p, prompt.expect);
    let id = json!(wire.permission_id);
    assert_eq!(
        Asks::Permission.cancelled(&id)["result"],
        wire.permission_cancelled
    );
}

#[test]
fn clip_respects_char_boundaries() {
    let case = &FX.clip;
    let s = case.char.repeat(case.repeat);
    let c = clip(&s, case.limit);
    assert!(c.ends_with('…'));
    assert_eq!(c.chars().count(), case.kept_chars);
    assert_eq!(clip(&case.short, case.limit), case.short);
}

#[test]
fn a_tool_payload_is_kept_up_to_its_limit_and_replaced_past_it() {
    let payload = json!({ "text": FX.clip.short, "lines": [FX.clip.char] });
    let size = payload.to_string().len();
    assert_eq!(
        tool_payload(Some(payload.clone()), size),
        Some(payload.clone())
    );
    let replaced = tool_payload(Some(payload), size - 1).unwrap();
    assert!(replaced.is_string(), "{replaced}");
    assert_eq!(tool_payload(Some(Value::Null), size), None);
    assert_eq!(tool_payload(None, size), None);
}

/// A connection without an agent: the test feeds the dispatcher the agent's lines in the
/// order it wants and reads back what the client would have written.
struct Wire {
    conn: AcpConnection,
    dispatcher: Dispatcher,
    written: mpsc::UnboundedReceiver<Outgoing>,
    logs: mpsc::UnboundedReceiver<crate::log::LogLine>,
    closed: watch::Sender<Option<String>>,
}

fn wire() -> Wire {
    wire_with(|_| {})
}

fn wire_with(adjust: impl FnOnce(&mut crate::config::limits::AcpLimits)) -> Wire {
    let settings = crate::config::Settings::defaults_with(|o| adjust(&mut o.limits.acp))
        .unwrap()
        .engine()
        .acp
        .clone();
    let shared = Shared::new(&settings);
    let (out, written) = mpsc::unbounded_channel();
    let (closed, closed_rx) = watch::channel(None);
    let (log, logs) = LogSink::channel();
    let id = ACP.first_connection_id;
    Wire {
        conn: AcpConnection {
            id,
            shared: shared.clone(),
            out: out.clone(),
            closed_rx,
            kill: CancellationToken::new(),
            pid: None,
            features: Feature::ALL.into_iter().collect(),
            log: log.clone(),
        },
        dispatcher: Dispatcher {
            shared,
            out,
            log,
            conn_id: id,
        },
        written,
        logs,
        closed,
    }
}

impl Wire {
    fn feed(&self, message: &Value) {
        self.dispatcher.handle_line(&message.to_string());
    }

    /// Everything the client wrote since the last call.
    fn written(&mut self) -> Vec<Value> {
        let mut lines = Vec::new();
        while let Ok(Outgoing::Line(line)) = self.written.try_recv() {
            lines.push(serde_json::from_str(&line).unwrap());
        }
        lines
    }

    /// What the client answered to the agent's request `id` since the last call.
    fn answers(&mut self, id: &Value) -> Vec<Value> {
        self.written()
            .into_iter()
            .filter(|line| line.get("method").is_none() && line["id"] == *id)
            .map(|line| line["result"].clone())
            .collect()
    }

    fn prompt(&mut self, session: &str) -> (PromptStream, Value) {
        let rx = self.conn.prompt(session, &FX.wire.prompt.text);
        let id = self.written().pop().unwrap()["id"].clone();
        (rx, id)
    }

    fn ask(&self, id: &Value, params: &Value) {
        self.feed(&json!({
            "jsonrpc": RPC.jsonrpc,
            "id": id,
            "method": ACP.methods.request_permission,
            "params": params,
        }));
    }

    fn respond(&self, id: &Value, result: &Value) {
        self.feed(&json!({"jsonrpc": RPC.jsonrpc, "id": id, "result": result}));
    }

    fn log_text(&mut self) -> String {
        let mut text = String::new();
        while let Ok(line) = self.logs.try_recv() {
            text.push_str(&line.to_string());
            text.push('\n');
        }
        text
    }
}

fn seen(rx: &mut PromptStream) -> Vec<TurnEvent> {
    let mut events = Vec::new();
    while let Ok(event) = rx.rx.try_recv() {
        events.push(event);
    }
    events
}

fn asked(rx: &mut PromptStream) -> PermissionRequest {
    match seen(rx).as_slice() {
        [TurnEvent::PermissionRequested(request)] => request.clone(),
        other => panic!("expected one permission request, got {other:?}"),
    }
}

fn cancelled() -> Value {
    FX.wire.permission_cancelled.clone()
}

fn is_cancel_of(line: &Value, session: &str) -> bool {
    line["method"] == *ACP.methods.session_cancel && line["params"]["sessionId"] == session
}

#[test]
fn permission_requests_are_validated() {
    let limits = crate::config::Settings::defaults().engine().acp.limits;
    let p = &FX.permission;
    for case in &p.cases {
        let mut inbound = permission::Inbound::default();
        let id = WireId::from_value(&p.ids.number, limits.clip_bytes).unwrap();
        let key = inbound.next_key(ACP.first_connection_id, id);
        let bytes = case.params.to_string().len();
        let result =
            permission::validate(key.clone(), &case.params, Asks::Permission, bytes, &limits);
        match (case.expect.as_str(), result) {
            ("ok", Ok(request)) => {
                assert_eq!(request.key, key, "{}", case.name);
                assert_eq!(request.session_id, p.session, "{}", case.name);
                assert_eq!(
                    Some(&request.preview),
                    case.preview.as_ref(),
                    "{}",
                    case.name
                );
                assert!(!request.preview_clipped, "{}", case.name);
            }
            ("invalid", Err(permission::Rejection::Invalid(_)))
            | ("clarification", Err(permission::Rejection::Clarification)) => {}
            (want, got) => panic!("{}: want {want}, got {:?}", case.name, got.map(|_| ())),
        }
    }
}

#[test]
fn permission_request_bounds() {
    let limits = crate::config::Settings::defaults().engine().acp.limits;
    let p = &FX.permission;
    let key = || {
        let id = WireId::from_value(&p.ids.text, limits.clip_bytes).unwrap();
        permission::Inbound::default().next_key(ACP.first_connection_id, id)
    };
    // A request over the size limit is refused.
    let over = limits.permission_request_bytes + 1;
    assert!(matches!(
        permission::validate(key(), &p.request, Asks::Permission, over, &limits),
        Err(permission::Rejection::Invalid(_))
    ));
    let kept = permission::validate(key(), &p.request, Asks::Permission, 0, &limits).unwrap();
    assert_eq!(
        kept.raw_input.as_ref(),
        Some(&p.request["toolCall"]["rawInput"])
    );
    assert!(kept.diffs.is_empty());
    let tight = crate::config::limits::AcpLimits {
        permission_preview_bytes: p.tiny_preview_bytes,
        ..limits
    };
    let request = permission::validate(key(), &p.request, Asks::Permission, 0, &tight).unwrap();
    assert!(request.preview_clipped);
    assert!(p.preview.starts_with(request.preview.trim_end_matches('…')));
    assert!(request.preview.len() < p.preview.len() + '…'.len_utf8());

    let whole = permission::validate(key(), &p.request, Asks::Permission, 0, &limits).unwrap();
    let shown = p.title.len()
        + p.preview.len()
        + whole
            .options
            .iter()
            .map(|o| o.id.len() + o.name.len())
            .sum::<usize>();
    assert_eq!(whole.display_bytes(), shown);
    assert_eq!(whole.kind_label(), p.kind);
    assert!(WireId::from_value(&json!([p.ids.number]), limits.clip_bytes).is_none());
    assert!(WireId::from_value(&p.ids.text, 0).is_none());
}

#[tokio::test]
async fn permission_text_stays_out_of_debug_and_logs() {
    let p = &FX.permission;
    let mut w = wire();
    let (mut rx, prompt) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    let request = asked(&mut rx);
    assert_eq!(request.tool_call_id, p.tool_call);
    assert_eq!(request.title.as_deref(), Some(p.title.as_str()));
    assert_eq!(request.preview, p.preview);
    let allow = PermissionReply::Selected(p.allow.clone());
    let debug = format!(
        "{:?} {allow:?}",
        TurnEvent::PermissionRequested(request.clone())
    );
    w.conn.resolve_permission(&request.key, allow).unwrap();
    w.respond(&prompt, &p.prompt_done);
    let logs = w.log_text();
    assert!(logs.contains(&request.key.to_string()), "{logs}");
    assert!(logs.contains(&p.kind), "{logs}");
    for text in [&debug, &logs] {
        for hidden in [&p.title, &p.preview, &p.allow]
            .into_iter()
            .chain(&p.option_names)
        {
            assert!(!text.contains(hidden.as_str()), "{hidden:?} in {text}");
        }
    }
}

/// Two requests wait at once, as when Hermes runs two edits of one step together.
#[tokio::test]
async fn permission_ids_keep_their_type() {
    let p = &FX.permission;
    let mut w = wire();
    let (mut rx, _prompt) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    w.ask(&p.ids.text, &p.request);
    let events = seen(&mut rx);
    let [
        TurnEvent::PermissionRequested(number),
        TurnEvent::PermissionRequested(text),
    ] = events.as_slice()
    else {
        panic!("expected two requests, got {events:?}");
    };
    assert_ne!(number.key, text.key);
    assert!(matches!(number.key.wire_id(), WireId::Number(_)));
    assert!(matches!(text.key.wire_id(), WireId::Text(_)));

    w.conn
        .resolve_permission(&text.key, PermissionReply::Cancelled)
        .unwrap();
    assert_eq!(w.answers(&p.ids.text), [cancelled()]);
    w.conn
        .resolve_permission(&number.key, PermissionReply::Selected(p.allow.clone()))
        .unwrap();
    let written = w.written();
    assert_eq!(written.len(), 1, "{written:?}");
    assert_eq!(written[0]["id"], p.ids.number);
    assert_eq!(written[0]["result"], p.selected);
}

#[test]
fn a_malformed_usage_update_is_logged_cut_short() {
    let mut w = wire();
    let max = w.conn.shared.settings.limits.clip_bytes;
    let (start, end) = (&FX.clip.short, &FX.clip.char);
    let update = json!({
        "sessionUpdate": "usage_update",
        "filler": format!("{start}{}{end}", end.repeat(max)),
    });
    let (mut rx, _prompt) = w.prompt(&FX.wire.prompt.session_id);
    w.feed(&json!({
        "jsonrpc": RPC.jsonrpc,
        "method": ACP.methods.session_update,
        "params": {"sessionId": FX.wire.prompt.session_id, "update": update},
    }));
    assert!(seen(&mut rx).is_empty());
    let logs = w.log_text();
    let line = (logs.lines())
        .find(|line| line.contains("malformed usage_update ignored"))
        .unwrap();
    assert!(
        line.contains(start.as_str()) && line.ends_with('…'),
        "{line}"
    );
    assert!(line.len() < update.to_string().len(), "{line}");
}

/// The decision is made right before the agent's final response is handled: the request is
/// answered as decided, and the prompt's end has nothing left to withdraw.
#[tokio::test]
async fn decision_just_before_the_final_response() {
    let p = &FX.permission;
    let mut w = wire();
    let (mut rx, prompt) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    let request = asked(&mut rx);
    let allow = PermissionReply::Selected(p.allow.clone());
    assert_eq!(
        w.conn.resolve_permission(&request.key, allow.clone()),
        Ok(())
    );
    w.respond(&prompt, &p.prompt_done);
    assert_eq!(seen(&mut rx), [TurnEvent::Done(TurnOutcome::EndTurn)]);
    assert_eq!(w.answers(&p.ids.number), std::slice::from_ref(&p.selected));
    assert_eq!(
        w.conn.resolve_permission(&request.key, allow),
        Err(ResolveError::PromptEnded)
    );
    assert!(w.written().is_empty());
}

/// The agent's final response is handled right before the decision: the request was
/// withdrawn ahead of `Done` and answered `cancelled` once; the decision is refused.
#[tokio::test]
async fn decision_just_after_the_final_response() {
    let p = &FX.permission;
    let mut w = wire();
    let (mut rx, prompt) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    let request = asked(&mut rx);
    w.respond(&prompt, &p.prompt_done);
    assert_eq!(
        w.conn
            .resolve_permission(&request.key, PermissionReply::Selected(p.allow.clone())),
        Err(ResolveError::PromptEnded)
    );
    assert_eq!(
        seen(&mut rx),
        [
            TurnEvent::PermissionWithdrawn(request.key),
            TurnEvent::Done(TurnOutcome::EndTurn)
        ]
    );
    assert_eq!(w.answers(&p.ids.number), [cancelled()]);
}

#[tokio::test]
async fn permission_outside_a_live_prompt_is_cancelled_at_once() {
    let p = &FX.permission;
    let mut w = wire();
    w.ask(&p.ids.number, &p.request);
    assert_eq!(w.answers(&p.ids.number), [cancelled()]);

    let (mut other, _) = w.prompt(&p.other_session);
    w.ask(&p.ids.number, &p.request);
    assert_eq!(w.answers(&p.ids.number), [cancelled()]);
    assert!(seen(&mut other).is_empty());

    let mut w = wire();
    let (mut rx, _) = w.prompt(&p.session);
    w.conn.cancel(&p.session);
    assert!(w.written().iter().any(|l| is_cancel_of(l, &p.session)));
    w.ask(&p.ids.number, &p.request);
    assert_eq!(w.answers(&p.ids.number), [cancelled()]);
    assert!(seen(&mut rx).is_empty());

    let mut w = wire();
    let load = w.conn.load_session(&p.session, &p.cwd);
    assert!(tokio::time::timeout(Duration::ZERO, load).await.is_err());
    w.ask(&p.ids.text, &p.request);
    assert_eq!(w.answers(&p.ids.text), [cancelled()]);
}

#[tokio::test]
async fn reused_wire_id_is_answered_once() {
    let p = &FX.permission;
    let mut w = wire();
    let (mut rx, _) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    let first = asked(&mut rx);
    w.ask(&p.ids.number, &p.request);
    assert_eq!(seen(&mut rx), [TurnEvent::PermissionWithdrawn(first.key)]);
    let written = w.written();
    assert_eq!(written.len(), 2, "{written:?}");
    assert!(is_cancel_of(&written[0], &p.session), "{written:?}");
    assert_eq!(written[1]["id"], p.ids.number);
    assert_eq!(written[1]["result"], cancelled());

    let mut w = wire();
    let (mut rx, _) = w.prompt(&p.session);
    let allow = PermissionReply::Selected(p.allow.clone());
    w.ask(&p.ids.number, &p.request);
    let first = asked(&mut rx);
    w.conn
        .resolve_permission(&first.key, allow.clone())
        .unwrap();
    w.ask(&p.ids.number, &p.request);
    let second = asked(&mut rx);
    assert_ne!(first.key, second.key);
    assert_eq!(first.key.wire_id(), second.key.wire_id());
    assert_eq!(
        w.conn.resolve_permission(&first.key, allow.clone()),
        Err(ResolveError::AlreadyAnswered)
    );
    assert_eq!(w.answers(&p.ids.number), std::slice::from_ref(&p.selected));
    assert_eq!(w.conn.resolve_permission(&second.key, allow), Ok(()));
    assert_eq!(w.answers(&p.ids.number), std::slice::from_ref(&p.selected));
}

/// A second request over the pending limit is signalled before the one already waiting
/// is withdrawn. The new request is answered first, then the prompt is cancelled.
#[tokio::test]
async fn overflow_is_signalled_before_withdrawal() {
    let p = &FX.permission;
    let mut w = wire_with(|limits| limits.pending_permissions = p.small_cap);
    let (mut rx, _) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    let first = asked(&mut rx);
    w.ask(&p.ids.text, &p.request);
    assert_eq!(
        seen(&mut rx),
        [
            TurnEvent::PermissionOverflow,
            TurnEvent::PermissionWithdrawn(first.key),
        ]
    );
    let written = w.written();
    assert_eq!(written.len(), 3, "{written:?}");
    assert_eq!(written[0]["id"], p.ids.text);
    assert_eq!(written[0]["result"], cancelled());
    assert!(is_cancel_of(&written[1], &p.session), "{written:?}");
    assert_eq!(written[2]["id"], p.ids.number);
    assert_eq!(written[2]["result"], cancelled());
}

#[tokio::test]
async fn permission_over_the_byte_bounds_is_refused() {
    let p = &FX.permission;
    let mut w = wire_with(|limits| limits.pending_permission_bytes = p.tiny_budget_bytes);
    let (mut rx, _) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    // Not registered. Core still hears the overflow before the prompt is cancelled.
    assert_eq!(seen(&mut rx), [TurnEvent::PermissionOverflow]);
    let written = w.written();
    assert_eq!(written.len(), 2, "{written:?}");
    assert_eq!(written[0]["result"], cancelled());
    assert!(is_cancel_of(&written[1], &p.session), "{written:?}");

    let mut w = wire_with(|limits| limits.permission_request_bytes = p.small_request_bytes);
    let (mut rx, _) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    assert!(seen(&mut rx).is_empty());
    // The agent has its answer, so the prompt goes on.
    let written = w.written();
    assert_eq!(written.len(), 1, "{written:?}");
    assert_eq!(written[0]["result"], cancelled());
}

/// The one operation of a connection refuses a second one: nothing of it is written, and the
/// prompt in flight goes on with its question.
#[tokio::test]
async fn a_second_operation_during_a_prompt_is_refused() {
    let p = &FX.permission;
    let mut w = wire();
    let (mut rx, prompt) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    let request = asked(&mut rx);

    let refused = w.conn.load_session(&p.other_session, &p.cwd).await;
    let error = refused.unwrap_err().to_string();
    assert!(error.contains(ACP.methods.session_load), "{error}");
    assert!(error.contains(ACP.methods.session_prompt), "{error}");
    let mut second = w.conn.prompt(&p.other_session, &FX.wire.prompt.text);
    assert_refused(&mut second, ACP.methods.session_prompt);
    // The refused stream has no prompt to cancel.
    drop(second);
    assert!(w.written().is_empty());
    assert!(seen(&mut rx).is_empty());

    let allow = PermissionReply::Selected(p.allow.clone());
    assert_eq!(w.conn.resolve_permission(&request.key, allow), Ok(()));
    assert_eq!(w.answers(&p.ids.number), std::slice::from_ref(&p.selected));
    w.respond(&prompt, &p.prompt_done);
    assert_eq!(seen(&mut rx), [TurnEvent::Done(TurnOutcome::EndTurn)]);
    // Answered, so the next one is sent.
    let (_next, _) = w.prompt(&p.other_session);
}

/// A load whose caller stopped waiting is still in flight until the agent answers it.
#[tokio::test]
async fn a_second_operation_during_a_load_is_refused() {
    let p = &FX.permission;
    let mut w = wire();
    let load = w.conn.load_session(&p.session, &p.cwd);
    assert!(tokio::time::timeout(Duration::ZERO, load).await.is_err());
    let id = w.written().pop().unwrap()["id"].clone();

    let refused = w.conn.load_session(&p.other_session, &p.cwd).await;
    let error = refused.unwrap_err().to_string();
    assert!(error.contains(ACP.methods.session_load), "{error}");
    let mut prompt = w.conn.prompt(&p.session, &FX.wire.prompt.text);
    assert_refused(&mut prompt, ACP.methods.session_load);
    assert!(w.written().is_empty());

    w.respond(&id, &Value::Null);
    let (_next, _) = w.prompt(&p.session);
}

fn assert_refused(stream: &mut PromptStream, running: &str) {
    let events = seen(stream);
    assert!(
        matches!(events.as_slice(), [TurnEvent::Done(TurnOutcome::Failed(why))] if why.contains(running)),
        "{events:?}"
    );
}

#[test]
fn dropping_the_stream_with_a_waiting_question_cancels_the_prompt() {
    let p = &FX.permission;
    let mut w = wire();
    let (mut rx, prompt) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    let request = asked(&mut rx);
    drop(rx);
    let written = w.written();
    assert_eq!(written.len(), 2, "{written:?}");
    assert!(is_cancel_of(&written[0], &p.session), "{written:?}");
    assert_eq!(written[1]["id"], p.ids.number);
    assert_eq!(written[1]["result"], cancelled());
    assert_eq!(
        w.conn
            .resolve_permission(&request.key, PermissionReply::Selected(p.allow.clone())),
        Err(ResolveError::PromptEnded)
    );
    // The prompt is in flight until the agent answers it.
    w.respond(&prompt, &p.prompt_done);
    let (_next, _) = w.prompt(&p.session);
}

/// Without a waiting question the prompt runs on unread. The next question finds no reader: it
/// is answered `cancelled` and the prompt is cancelled.
#[test]
fn dropping_the_stream_without_a_question_leaves_the_prompt_running() {
    let p = &FX.permission;
    let mut w = wire();
    let (rx, _prompt) = w.prompt(&p.session);
    drop(rx);
    assert!(w.written().is_empty());
    w.ask(&p.ids.number, &p.request);
    let written = w.written();
    assert_eq!(written.len(), 2, "{written:?}");
    assert_eq!(written[0]["id"], p.ids.number);
    assert_eq!(written[0]["result"], cancelled());
    assert!(is_cancel_of(&written[1], &p.session), "{written:?}");
}

#[test]
fn dropping_the_stream_of_an_ended_prompt_leaves_the_next_one_alone() {
    let p = &FX.permission;
    let mut w = wire();
    let (ended, prompt) = w.prompt(&p.session);
    w.respond(&prompt, &p.prompt_done);
    let (mut rx, _) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    let request = asked(&mut rx);
    drop(ended);
    assert!(w.written().is_empty());
    let allow = PermissionReply::Selected(p.allow.clone());
    assert_eq!(w.conn.resolve_permission(&request.key, allow), Ok(()));
}

/// The connection closes with a request waiting: withdrawn, then the one `Done`.
#[tokio::test]
async fn close_withdraws_waiting_permission_requests() {
    let p = &FX.permission;
    let mut w = wire();
    let (mut rx, _) = w.prompt(&p.session);
    w.ask(&p.ids.number, &p.request);
    let request = asked(&mut rx);
    w.dispatcher.finish(p.close_reason.clone(), &w.closed);
    let events = seen(&mut rx);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(
        events[0],
        TurnEvent::PermissionWithdrawn(request.key.clone())
    );
    assert!(
        matches!(&events[1], TurnEvent::Done(TurnOutcome::Closed(reason)) if *reason == p.close_reason),
        "{events:?}"
    );
    assert_eq!(w.answers(&p.ids.number), [cancelled()]);
    assert_eq!(
        w.conn
            .resolve_permission(&request.key, PermissionReply::Selected(p.allow.clone())),
        Err(ResolveError::PromptEnded)
    );
    assert!(w.written().is_empty());
}

#[test]
fn initialize_names_this_build_and_offers_forms_but_no_files_or_terminal() {
    let params = to_params(&initialize_request()).unwrap();
    assert_eq!(params["clientInfo"]["name"], ACP.client_name);
    assert_eq!(params["clientInfo"]["version"], APP_VERSION);
    let offered = &params["clientCapabilities"];
    assert_eq!(offered["fs"]["readTextFile"], false);
    assert_eq!(offered["fs"]["writeTextFile"], false);
    assert_eq!(offered["terminal"], false);
    assert_eq!(offered["elicitation"], json!({"form": {}}));
}

#[test]
fn a_reply_that_came_too_late_is_no_error_but_a_wrong_one_is() {
    assert!(ResolveError::PromptEnded.is_over() && ResolveError::AlreadyAnswered.is_over());
    assert!(!ResolveError::Unknown.is_over() && !ResolveError::NotOffered.is_over());
}

mod elicitation;
mod steering;
mod text;
