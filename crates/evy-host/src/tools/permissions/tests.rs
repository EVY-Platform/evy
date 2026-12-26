use std::collections::{BTreeMap, BTreeSet};
use std::sync::LazyLock;

use axum::http::header;
use evy_contracts::runtime_names::RuntimeKind;
use evy_contracts::{MCP, RPC};
use serde::de::IgnoredAny;

use super::*;
use crate::config::Settings;
use crate::config::timing::millis;
use crate::log::LogLine;
use crate::runtime::endpoints::HookEndpoint;
use crate::tools::{ToolRequest, ToolServer};

/// `config/fixtures/host/tools.json` (the sections these tests read).
#[derive(Deserialize)]
struct ToolsFixture {
    foreign_origin: String,
    request_id: u64,
    permissions: Fixture,
}

/// Its `permissions` section.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    /// Read by [`HookEndpoint::fixture`].
    #[serde(rename = "url")]
    _url: IgnoredAny,
    #[serde(rename = "token")]
    _token: IgnoredAny,
    /// The launch the harness issues its hook for.
    launch: u64,
    /// The turn the scripted engine is in.
    generation: u64,
    #[serde(rename = "short_wait_ms", deserialize_with = "millis")]
    short_wait: Duration,
    /// A queue that one unanswered call fills.
    small_queue: usize,
    attach: Value,
    /// A browser step: nothing on disk to read.
    check: Value,
    /// A write to a file.
    file_check: Value,
    report: Value,
    failed_report: Value,
    /// The spellings `tests/engine.rs` compares the engine's answers with.
    #[serde(rename = "replies")]
    _replies: IgnoredAny,
    /// Bodies the route refuses, by what is wrong with them. A string is sent as it is.
    malformed: BTreeMap<String, Value>,
}

static TOOLS: LazyLock<ToolsFixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/tools.json"
    ))
    .unwrap()
});

fn fx() -> &'static Fixture {
    &TOOLS.permissions
}

/// `config/fixtures/hooks/wire.json`: the protocol as both hooks speak it.
#[derive(Deserialize)]
struct Wire {
    path: String,
    environment: BTreeMap<String, String>,
    token: String,
    headers: BTreeMap<String, String>,
    structured_content: String,
    cases: Vec<WireCase>,
}

#[derive(Deserialize)]
struct WireCase {
    name: String,
    #[serde(default)]
    steps: Vec<WireStep>,
}

#[derive(Deserialize)]
struct WireStep {
    request: Option<Value>,
    #[serde(default)]
    answer: Value,
    #[serde(default)]
    expect: Value,
}

impl WireStep {
    /// The answer to a check, when it is one the host can give.
    fn host_answer(&self) -> Option<CheckReply> {
        (self.answer["status"] == StatusCode::OK.as_u16())
            .then(|| host_answer(&self.answer["body"]))
            .flatten()
    }
}

static WIRE: LazyLock<Wire> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/hooks/wire.json"
    ))
    .unwrap()
});

struct Harness {
    server: ToolServer,
    tools: mpsc::Receiver<ToolRequest>,
    engine: PermissionReceiver,
    client: reqwest::Client,
    hook: HookEndpoint,
    logs: mpsc::UnboundedReceiver<LogLine>,
}

impl Harness {
    fn start() -> Harness {
        Harness::with(|_| {})
    }

    fn with(adjust: impl FnOnce(&mut ToolSettings)) -> Harness {
        let settings = Settings::defaults();
        let mut tools = settings.tools();
        adjust(&mut tools);
        let (log, logs) = LogSink::channel();
        let (server, tool_requests, engine) =
            ToolServer::bind(settings.host().tool_bind(), tools, log).unwrap();
        let hook = server.issue_hook(fx().launch);
        Harness {
            server,
            tools: tool_requests,
            engine,
            client: reqwest::Client::new(),
            hook,
            logs,
        }
    }

    /// What the route logged since the last call.
    fn logged(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.logs.try_recv().ok())
            .map(|line| line.message)
            .collect()
    }

    fn in_turn(self) -> Harness {
        self.server
            .publish(|stamp| stamp.turn = Some(fx().generation));
        self
    }

    /// What the harness's requests carry in its turn.
    fn stamp() -> Stamp {
        Stamp {
            launch: fx().launch,
            turn: Some(fx().generation),
            open: 0,
        }
    }

    fn post(&self, authorization: &str, body: &Value) -> reqwest::RequestBuilder {
        let text = match body {
            Value::String(raw) => raw.clone(),
            other => other.to_string(),
        };
        self.client
            .post(self.hook.url())
            .header(header::AUTHORIZATION, authorization)
            .body(text)
    }

    async fn send(&self, body: &Value) -> (StatusCode, Value) {
        answer(self.post(&self.hook.authorization(), body)).await
    }
}

/// The one line a refusal with `status` for `why` leaves in a launch.
fn refusal(status: StatusCode, why: &str) -> String {
    format!(
        "the permission route refused a hook's call: {} {why} (logged once per launch)",
        status.as_u16()
    )
}

async fn answer(request: reqwest::RequestBuilder) -> (StatusCode, Value) {
    let response = request.send().await.unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    let body = if text.is_empty() {
        Value::Null
    } else {
        serde_json::from_str(&text).unwrap()
    };
    (status, body)
}

fn denied(reason: &str) -> Value {
    json!({"decision": "deny", "reason": denial(reason)})
}

#[test]
fn the_hooks_speak_this_protocol() {
    assert_eq!(WIRE.path, PREFLIGHT.route);
    let environment = &PREFLIGHT.environment;
    assert_eq!(
        WIRE.environment,
        BTreeMap::from([
            ("url".to_owned(), environment.url.clone()),
            ("token".to_owned(), environment.token.clone()),
        ])
    );
    assert_eq!(
        WIRE.headers,
        BTreeMap::from([
            (
                header::AUTHORIZATION.to_string(),
                format!("{} {}", PREFLIGHT.authorization_scheme, WIRE.token),
            ),
            (
                header::CONTENT_TYPE.to_string(),
                "application/json".to_owned(),
            ),
        ])
    );
    assert_eq!(WIRE.structured_content, PREFLIGHT.report.structured_content);
}

/// Both hook suites compare what their hook sends with these requests, so a word of the contract
/// that no case sends would be one the hooks could spell differently.
#[test]
fn the_wire_fixture_sends_every_word_of_the_contract() {
    let words = |field: &str| -> BTreeSet<&str> {
        (WIRE.cases.iter().flat_map(|case| &case.steps))
            .filter_map(|step| step.request.as_ref()?.get(field)?.as_str())
            .collect()
    };
    assert_eq!(
        words(&PREFLIGHT.envelope.verb),
        Verb::ALL.map(Verb::as_str).into()
    );
    assert_eq!(words("outcome"), Outcome::ALL.map(Outcome::as_str).into());
}

/// A hook blocks with the host's own reason, or with the text for `unavailable` when the answer
/// is none the host can give. Both hook suites hold their hook to the texts checked here.
#[test]
fn the_hooks_block_with_the_contracts_texts() {
    let mut without_an_answer = 0;
    for case in &WIRE.cases {
        for step in &case.steps {
            if step.expect["outcome"] != "block" {
                continue;
            }
            let reason = if let Some(CheckReply::Deny { reason }) = step.host_answer() {
                reason
            } else {
                without_an_answer += 1;
                denial(Denial::Unavailable.as_str())
            };
            assert_eq!(step.expect["message"], reason, "{}", case.name);
        }
    }
    assert!(without_an_answer > 0, "no case blocks without an answer");
}

#[tokio::test]
async fn each_launch_has_its_own_hook_token_and_the_previous_one_stops_at_once() {
    let mut h = Harness::start().in_turn();
    let mcp = h.server.endpoint(RuntimeKind::Pi);
    assert!(h.hook.url().ends_with(PREFLIGHT.route.as_str()));
    assert_ne!(h.hook.url(), mcp.url());
    assert_ne!(h.hook.authorization(), mcp.authorization());
    let loopback = Settings::defaults().host().tool_bind().ip();
    let url = url::Url::parse(h.hook.url()).unwrap();
    assert_eq!(url.host_str(), Some(loopback.to_string().as_str()));

    let launch = fx().launch + 1;
    let next = h.server.issue_hook(launch);
    assert_ne!(next.authorization(), h.hook.authorization());
    let (status, _) = h.send(&fx().attach).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(h.engine.try_recv().is_err());

    // Revoking an older launch leaves the newer one; revoking the newer one ends it.
    h.server.revoke_hook(fx().launch);
    let call = tokio::spawn(answer(h.post(&next.authorization(), &fx().attach)));
    let Some(HookRequest::Attach { stamp, reply, .. }) = h.engine.recv().await else {
        panic!("expected the attach");
    };
    assert_eq!(stamp.launch, launch);
    reply.send(AttachReply::Attached).unwrap();
    assert_eq!(call.await.unwrap(), (StatusCode::OK, json!({})));
    h.server.revoke_hook(launch);
    let (status, _) = answer(h.post(&next.authorization(), &fx().attach)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn only_a_hook_with_its_launch_token_is_heard() {
    let mut h = Harness::start().in_turn();
    let body = fx().attach.to_string();
    let post = || h.client.post(h.hook.url()).body(body.clone());

    let (status, _) = answer(post()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    for kind in RuntimeKind::ALL {
        let mcp = h.server.endpoint(kind).authorization();
        let (status, _) = answer(post().header(header::AUTHORIZATION, mcp)).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _) = answer(
        h.post(&h.hook.authorization(), &fx().attach)
            .header(header::ORIGIN, TOOLS.foreign_origin.as_str()),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(h.engine.try_recv().is_err());

    // Three wrong tokens left one line; another launch starts over.
    let wrong = refusal(StatusCode::UNAUTHORIZED, "wrong_token");
    let foreign = refusal(StatusCode::FORBIDDEN, "browser_origin");
    assert_eq!(h.logged(), [wrong.clone(), foreign]);
    h.server.issue_hook(fx().launch + 1);
    for _ in 0..2 {
        assert_eq!(h.send(&fx().attach).await.0, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(h.logged(), [wrong]);
}

#[tokio::test]
async fn the_hook_token_does_not_open_mcp_and_mcp_does_not_know_the_route() {
    let mut h = Harness::start().in_turn();
    let mcp_url = h.server.endpoint(RuntimeKind::Pi).url().to_owned();
    let list = json!({
        "jsonrpc": RPC.jsonrpc,
        "method": MCP.methods.tools_list,
        "id": TOOLS.request_id,
    });
    let (status, _) = answer(
        h.client
            .post(&mcp_url)
            .header(header::AUTHORIZATION, h.hook.authorization())
            .json(&list),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let mcp = |body: &Value| {
        h.client
            .post(&mcp_url)
            .header(
                header::AUTHORIZATION,
                h.server.endpoint(RuntimeKind::Pi).authorization(),
            )
            .json(body)
    };
    let (_, listed) = answer(mcp(&list)).await;
    let names: Vec<&str> = listed["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    for verb in Verb::ALL.map(Verb::as_str) {
        assert!(!names.contains(&verb));
        let call = json!({
            "jsonrpc": RPC.jsonrpc,
            "method": MCP.methods.tools_call,
            "id": TOOLS.request_id,
            "params": {"name": verb, "arguments": {}},
        });
        let (_, called) = answer(mcp(&call)).await;
        assert_eq!(called["error"]["code"], RPC.codes.invalid_params);
    }
    let (_, misdirected) = answer(mcp(&fx().check)).await;
    assert_eq!(misdirected["error"]["code"], RPC.codes.invalid_request);
    assert!(misdirected.get("decision").is_none());

    assert!(h.engine.try_recv().is_err());
    assert!(h.tools.try_recv().is_err());
}

#[tokio::test]
async fn an_oversized_body_is_refused() {
    let mut h = Harness::start().in_turn();
    let limit = Settings::defaults().tools().limits.max_permission_bytes;
    let mut body = fx().file_check.clone();
    body["arguments"]["content"] = "x".repeat(limit).into();
    let (status, _) = h.send(&body).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(h.logged(), [refusal(status, "oversized")]);
    assert!(h.engine.try_recv().is_err());
}

#[tokio::test]
async fn a_body_that_does_not_arrive_in_time_is_refused() {
    let mut h = Harness::with(|tools| tools.body_wait = fx().short_wait).in_turn();
    let stalled = futures::stream::pending::<std::io::Result<Vec<u8>>>();
    let request =
        (h.post(&h.hook.authorization(), &Value::Null)).body(reqwest::Body::wrap_stream(stalled));
    let (status, _) = answer(request).await;
    assert_eq!(status, StatusCode::REQUEST_TIMEOUT);
    assert_eq!(h.logged(), [refusal(status, "slow_body")]);
    assert!(h.engine.try_recv().is_err());
}

#[tokio::test]
async fn a_malformed_request_is_refused() {
    let mut h = Harness::start().in_turn();
    assert!(!fx().malformed.is_empty());
    for (what, body) in &fx().malformed {
        let (status, answer) = h.send(body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{what}");
        assert_eq!(answer, Value::Null, "{what}");
    }
    assert_eq!(h.logged(), [refusal(StatusCode::BAD_REQUEST, "malformed")]);
    assert!(h.engine.try_recv().is_err());
}

/// The route does not judge the turn: a call outside one reaches the engine stamped with none,
/// and the engine's answer is the hook's.
#[tokio::test]
async fn outside_a_turn_every_call_reaches_the_engine_stamped_with_no_turn() {
    let mut h = Harness::start();
    let call = tokio::spawn(answer_of(&h, &fx().check));
    let Some(HookRequest::Check { stamp, reply, .. }) = h.engine.recv().await else {
        panic!("expected the check");
    };
    assert_eq!(stamp.turn, None);
    let outside = Denial::NoActiveTurn;
    reply.send(CheckReply::denied(outside.as_str())).unwrap();
    assert_eq!(
        call.await.unwrap(),
        (StatusCode::OK, denied(outside.as_str()))
    );

    let call = tokio::spawn(answer_of(&h, &fx().report));
    let Some(HookRequest::Report { reply, request, .. }) = h.engine.recv().await else {
        panic!("expected the report");
    };
    assert_eq!(request.outcome, Outcome::Completed);
    reply.send(ReportReply::Recorded).unwrap();
    assert_eq!(call.await.unwrap(), (StatusCode::OK, json!({})));
}

fn answer_of(h: &Harness, body: &Value) -> impl Future<Output = (StatusCode, Value)> + use<> {
    answer(h.post(&h.hook.authorization(), body))
}

/// A full queue holds a call until the engine makes room; a stopped engine drops what waited
/// (no answer) and takes nothing more (unavailable).
#[tokio::test]
async fn a_full_queue_holds_a_call_and_a_stopped_engine_is_a_refusal() {
    let mut h =
        Harness::with(|tools| tools.limits.pending_permissions = fx().small_queue).in_turn();
    // One call the engine does not take fills the queue; the next waits for room.
    let first = tokio::spawn(answer_of(&h, &fx().check));
    while h.engine.is_empty() {
        tokio::task::yield_now().await;
    }
    let second = tokio::spawn(answer_of(&h, &fx().report));
    let Some(HookRequest::Check { reply, .. }) = h.engine.recv().await else {
        panic!("expected the check");
    };
    let Some(HookRequest::Report {
        reply: recorded, ..
    }) = h.engine.recv().await
    else {
        panic!("expected the report that waited");
    };
    let busy = Denial::Unavailable;
    reply.send(CheckReply::denied(busy.as_str())).unwrap();
    recorded.send(ReportReply::Recorded).unwrap();
    assert_eq!(
        first.await.unwrap(),
        (StatusCode::OK, denied(busy.as_str()))
    );
    assert_eq!(second.await.unwrap(), (StatusCode::OK, json!({})));

    let waiting = tokio::spawn(answer_of(&h, &fx().check));
    while h.engine.is_empty() {
        tokio::task::yield_now().await;
    }
    drop(std::mem::replace(
        &mut h.engine,
        mpsc::channel(fx().small_queue).1,
    ));
    assert_eq!(
        waiting.await.unwrap(),
        (StatusCode::OK, denied(Denial::NoAnswer.as_str()))
    );
    assert_eq!(
        h.send(&fx().check).await,
        (StatusCode::OK, denied(Denial::Unavailable.as_str()))
    );
    assert_eq!(h.send(&fx().attach).await.0, StatusCode::FORBIDDEN);
    let unavailable = Denial::Unavailable.as_str();
    assert_eq!(h.logged(), [refusal(StatusCode::FORBIDDEN, unavailable)]);
    assert_eq!(
        h.send(&fx().report).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}

#[tokio::test]
async fn no_answer_in_time_is_a_denial_and_the_engine_sees_the_hook_leave() {
    let mut h = Harness::with(|tools| tools.check_wait = fx().short_wait).in_turn();
    let call = tokio::spawn(answer_of(&h, &fx().check));
    let Some(HookRequest::Check { mut reply, .. }) = h.engine.recv().await else {
        panic!("expected the check");
    };
    assert_eq!(
        call.await.unwrap(),
        (StatusCode::OK, denied(Denial::NoAnswer.as_str()))
    );
    reply.closed().await;
    assert!(reply.is_closed());
}

#[tokio::test]
async fn the_engine_sees_a_hook_that_hangs_up_while_the_owner_decides() {
    let mut h = Harness::start().in_turn();
    let call = tokio::spawn(answer_of(&h, &fx().check));
    let Some(HookRequest::Check { mut reply, .. }) = h.engine.recv().await else {
        panic!("expected the check");
    };
    assert!(!reply.is_closed());
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());
    tokio::time::timeout(Settings::defaults().tools().tool_wait, reply.closed())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_scripted_engine_attaches_checks_and_records_one_operation() {
    let mut h = Harness::start().in_turn();

    let call = tokio::spawn(answer_of(&h, &fx().attach));
    let Some(HookRequest::Attach {
        stamp,
        session_id,
        reply,
    }) = h.engine.recv().await
    else {
        panic!("expected the attach");
    };
    assert_eq!(stamp, Harness::stamp());
    assert_eq!(session_id, fx().attach["session_id"]);
    reply.send(AttachReply::Attached).unwrap();
    assert_eq!(call.await.unwrap(), (StatusCode::OK, json!({})));

    let call = tokio::spawn(answer_of(&h, &fx().file_check));
    let Some(HookRequest::Check {
        stamp,
        request,
        reply,
        ..
    }) = h.engine.recv().await
    else {
        panic!("expected the check");
    };
    assert_eq!(stamp, Harness::stamp());
    assert_eq!(request.tool, fx().file_check["tool"]);
    assert_eq!(request.arguments, fx().file_check["arguments"]);
    drop(reply);
    call.await.unwrap();

    for (report, recorded, status) in [
        (&fx().report, ReportReply::Recorded, StatusCode::OK),
        (
            &fx().failed_report,
            ReportReply::NotRecorded,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        let call = tokio::spawn(answer_of(&h, report));
        let Some(HookRequest::Report { request, reply, .. }) = h.engine.recv().await else {
            panic!("expected the report");
        };
        assert_eq!(
            request.result.as_ref(),
            report["result"].as_str().map(str::to_owned).as_ref()
        );
        reply.send(recorded).unwrap();
        assert_eq!(call.await.unwrap(), (status, json!({})));
    }

    // A request carries the latest open the engine had published when it was authenticated.
    let open = fx().generation + 1;
    h.server.publish(|stamp| stamp.open = open);
    let call = tokio::spawn(answer_of(&h, &fx().attach));
    let Some(HookRequest::Attach { stamp, reply, .. }) = h.engine.recv().await else {
        panic!("expected the attach");
    };
    assert_eq!(stamp.open, open);
    reply.send(AttachReply::Refused).unwrap();
    assert_eq!(call.await.unwrap().0, StatusCode::FORBIDDEN);
}

/// Every request both hooks send in `config/fixtures/hooks/wire.json` reaches the engine as
/// that call, and every answer the host can give is spelled as the hooks expect it.
#[tokio::test]
async fn the_route_replays_the_hooks_wire_fixture() {
    let mut h = Harness::start().in_turn();
    let mut replayed = 0;
    for case in &WIRE.cases {
        for step in &case.steps {
            let Some(request) = &step.request else {
                continue;
            };
            let name = &case.name;
            let status = step.answer["status"].as_u64();
            let body = &step.answer["body"];
            let call = tokio::spawn(answer_of(&h, request));
            let verb = request[&PREFLIGHT.envelope.verb].as_str().unwrap();
            let expected = match h.engine.recv().await.unwrap() {
                HookRequest::Attach {
                    session_id, reply, ..
                } => {
                    assert_eq!(verb, Verb::Attach.as_str(), "{name}");
                    assert_eq!(session_id, request["session_id"], "{name}");
                    let attached = status == Some(StatusCode::OK.as_u16().into());
                    reply
                        .send(if attached {
                            AttachReply::Attached
                        } else {
                            AttachReply::Refused
                        })
                        .unwrap();
                    Some(if attached {
                        (StatusCode::OK, json!({}))
                    } else {
                        (StatusCode::FORBIDDEN, json!({}))
                    })
                }
                HookRequest::Check {
                    request: check,
                    reply,
                    ..
                } => {
                    assert_eq!(verb, Verb::Check.as_str(), "{name}");
                    assert_eq!(check.tool_call_id, request["tool_call_id"], "{name}");
                    assert_eq!(check.arguments, request["arguments"], "{name}");
                    let answer = step.host_answer();
                    let sent = answer.clone().unwrap_or_else(|| CheckReply::Deny {
                        reason: denial(name),
                    });
                    reply.send(sent).unwrap();
                    answer.map(|_| (StatusCode::OK, body.clone()))
                }
                HookRequest::Report {
                    request: report,
                    reply,
                    ..
                } => {
                    assert_eq!(verb, Verb::Report.as_str(), "{name}");
                    assert_eq!(report.operation, request["operation"], "{name}");
                    assert_eq!(
                        report.result.as_deref(),
                        request["result"].as_str(),
                        "{name}"
                    );
                    assert_eq!(report.truncated, request["truncated"] == true, "{name}");
                    let recorded = status == Some(StatusCode::OK.as_u16().into());
                    reply
                        .send(if recorded {
                            ReportReply::Recorded
                        } else {
                            ReportReply::NotRecorded
                        })
                        .unwrap();
                    Some(if recorded {
                        (StatusCode::OK, json!({}))
                    } else {
                        (StatusCode::SERVICE_UNAVAILABLE, json!({}))
                    })
                }
            };
            let answered = call.await.unwrap();
            if let Some(expected) = expected {
                assert_eq!(answered, expected, "{name}");
                replayed += 1;
            }
        }
    }
    assert!(
        replayed >= WIRE.cases.len() / 2,
        "{replayed} answers replayed"
    );
}

/// `None` when the fixture's check answer is not one the host can give.
fn host_answer(body: &Value) -> Option<CheckReply> {
    match body["decision"].as_str()? {
        "allow" if body.get("arguments").is_none() => Some(CheckReply::Allow {
            operation: body["operation"]
                .as_str()
                .filter(|o| !o.is_empty())?
                .to_owned(),
            result: usize::try_from(body["result"].as_u64()?).ok()?,
        }),
        "deny" => Some(CheckReply::Deny {
            reason: body["reason"]
                .as_str()
                .filter(|r| !r.is_empty())?
                .to_owned(),
        }),
        _ => None,
    }
}

#[test]
fn payloads_stay_out_of_debug_output() {
    let secret = "secret-payload";
    let check = CheckRequest {
        session_id: "s".into(),
        tool_call_id: "c".into(),
        tool: "write".into(),
        arguments: json!({"content": secret}),
    };
    let report = ReportRequest {
        operation: "o".into(),
        outcome: Outcome::Completed,
        result: Some(secret.into()),
        truncated: false,
    };
    for shown in [format!("{check:?}"), format!("{report:?}")] {
        assert!(!shown.contains(secret), "{shown}");
    }
}
