use std::collections::BTreeMap;
use std::sync::LazyLock;

use axum::http::header;
use serde::de::IgnoredAny;

use super::*;
use crate::config::Settings;
use crate::config::operational::millis;
use crate::contracts::{MCP, RPC};
use crate::engine::Clock;
use crate::engine::facts::PathContext;
use crate::tools::{ToolRequest, ToolServer};

/// `config/fixtures/host/tools.json`.
#[derive(Deserialize)]
struct ToolsFixture {
    foreign_origin: String,
    request_id: u64,
    permissions: Fixture,
}

/// Its `permissions` section (`url` and `tokens` feed [`PermissionEndpoint::fixture`]).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    url: String,
    tokens: FixtureTokens,
    /// The turn the scripted engine is in.
    generation: u64,
    #[serde(rename = "short_wait_ms", deserialize_with = "millis")]
    short_wait: Duration,
    /// A queue that one unanswered call fills.
    small_queue: usize,
    attach: Value,
    /// A browser step: nothing on disk to read.
    check: Value,
    /// A write to a file of the launch's workspace.
    file_check: Value,
    report: Value,
    failed_report: Value,
    replies: Replies,
    /// Bodies the route refuses, by what is wrong with them. A string is sent as it is.
    malformed: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FixtureTokens {
    current: String,
    rotated: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Replies {
    allow: Value,
    deny: Value,
}

static TOOLS: LazyLock<ToolsFixture> = LazyLock::new(|| {
    #[derive(Deserialize)]
    struct Checked {
        #[serde(flatten)]
        fixture: ToolsFixture,
        #[serde(flatten)]
        #[expect(
            clippy::zero_sized_map_values,
            reason = "serde flatten sink that accepts the fixture's other keys"
        )]
        _rest: BTreeMap<String, IgnoredAny>,
    }
    let checked: Checked = serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/tools.json"
    ))
    .unwrap();
    checked.fixture
});

fn fx() -> &'static Fixture {
    &TOOLS.permissions
}

/// `config/fixtures/hooks/wire.json`: the protocol as both hooks speak it.
#[derive(Deserialize)]
struct Wire {
    version: u32,
    path: String,
    environment: BTreeMap<String, String>,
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
    hook: PermissionEndpoint,
    launch: u64,
    workspace: tempfile::TempDir,
}

impl Harness {
    fn start() -> Harness {
        Harness::with(|_| {})
    }

    fn with(adjust: impl FnOnce(&mut ToolSettings)) -> Harness {
        let settings = Settings::defaults();
        let mut tools = settings.tools();
        adjust(&mut tools);
        let (server, tool_requests, engine) =
            ToolServer::bind(settings.host().tool_bind(), tools).unwrap();
        let workspace = tempfile::tempdir().unwrap();
        let (launch, hook) = server.issue_hook(paths(workspace.path()), Clock::default());
        Harness {
            server,
            tools: tool_requests,
            engine,
            client: reqwest::Client::new(),
            hook,
            launch,
            workspace,
        }
    }

    fn in_turn(self) -> Harness {
        self.server.set_turn(Some(fx().generation));
        self
    }

    fn caller(&self) -> Caller {
        Caller {
            runtime: RuntimeKind::Pi,
            launch: self.launch,
            opens: 0,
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

fn paths(workspace: &std::path::Path) -> PathContext {
    let workspace = std::fs::canonicalize(workspace).unwrap();
    PathContext {
        runtime: RuntimeKind::Pi,
        cwd: workspace.clone(),
        data: workspace.join("data"),
        workspace,
        home: None,
        max_bytes: u64::try_from(Settings::defaults().tools().limits.max_observed_bytes).unwrap(),
    }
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
fn the_fixture_endpoint_is_on_the_private_route_with_its_own_credential() {
    let current = PermissionEndpoint::fixture();
    let rotated = PermissionEndpoint::rotated_fixture();
    assert_eq!(current.url(), fx().url);
    assert!(current.url().ends_with(PREFLIGHT.route.as_str()));
    assert_ne!(current.url(), crate::tools::ToolEndpoint::fixture().url());
    let scheme = &PREFLIGHT.authorization_scheme;
    assert_eq!(
        current.authorization(),
        format!("{scheme} {}", fx().tokens.current)
    );
    assert_eq!(
        rotated.authorization(),
        format!("{scheme} {}", fx().tokens.rotated)
    );
    assert_ne!(
        current.authorization(),
        crate::tools::ToolEndpoint::fixture().authorization()
    );
}

#[test]
fn the_hooks_speak_this_protocol() {
    assert_eq!(WIRE.version, PREFLIGHT.version);
    assert_eq!(WIRE.path, PREFLIGHT.route);
    let environment = &PREFLIGHT.environment;
    assert_eq!(
        WIRE.environment,
        BTreeMap::from([
            ("url".to_owned(), environment.url.clone()),
            ("token".to_owned(), environment.token.clone()),
        ])
    );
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

    let (launch, next) = h
        .server
        .issue_hook(paths(h.workspace.path()), Clock::default());
    assert_ne!(launch, h.launch);
    assert_ne!(next.authorization(), h.hook.authorization());
    let (status, _) = h.send(&fx().attach).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert!(h.engine.try_recv().is_err());

    // Revoking an older launch leaves the newer one; revoking the newer one ends it.
    h.server.revoke_hook(h.launch);
    let call = tokio::spawn(answer(h.post(&next.authorization(), &fx().attach)));
    let Some(ExecutorRequest::Attach { caller, reply, .. }) = h.engine.recv().await else {
        panic!("expected the attach");
    };
    assert_eq!(caller.launch, launch);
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
    assert!(h.engine.try_recv().is_err());
}

#[tokio::test]
async fn a_malformed_request_or_another_version_is_refused() {
    let mut h = Harness::start().in_turn();
    assert!(!fx().malformed.is_empty());
    for (what, body) in &fx().malformed {
        let (status, answer) = h.send(body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{what}");
        assert_eq!(answer, Value::Null, "{what}");
    }
    assert!(h.engine.try_recv().is_err());
}

#[tokio::test]
async fn outside_a_turn_a_check_is_denied_and_attach_and_report_still_reach_the_engine() {
    let mut h = Harness::start();
    let (status, answer) = h.send(&fx().check).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer, denied(&PREFLIGHT.reasons.no_active_turn));
    assert!(h.engine.try_recv().is_err());

    let call = tokio::spawn(answer_of(&h, &fx().report));
    let Some(ExecutorRequest::Report { reply, request, .. }) = h.engine.recv().await else {
        panic!("expected the report");
    };
    assert_eq!(request.outcome, Outcome::Completed);
    reply.send(ReportReply::Recorded).unwrap();
    assert_eq!(call.await.unwrap(), (StatusCode::OK, json!({})));
}

fn answer_of(h: &Harness, body: &Value) -> impl Future<Output = (StatusCode, Value)> + use<> {
    answer(h.post(&h.hook.authorization(), body))
}

#[tokio::test]
async fn a_full_queue_or_a_stopped_engine_is_a_refusal() {
    let mut h =
        Harness::with(|tools| tools.limits.pending_permissions = fx().small_queue).in_turn();
    // One call the engine does not take fills the queue.
    let waiting = tokio::spawn(answer_of(&h, &fx().check));
    while h.engine.is_empty() {
        tokio::task::yield_now().await;
    }
    assert_eq!(
        h.send(&fx().check).await,
        (StatusCode::OK, denied(&PREFLIGHT.reasons.unavailable))
    );
    assert_eq!(h.send(&fx().attach).await.0, StatusCode::FORBIDDEN);
    assert_eq!(
        h.send(&fx().report).await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    // A stopped engine drops what waited, and takes nothing more.
    drop(std::mem::replace(
        &mut h.engine,
        mpsc::channel(fx().small_queue).1,
    ));
    let (status, body) = waiting.await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body, denied(&PREFLIGHT.reasons.no_answer));
    assert_eq!(
        h.send(&fx().check).await,
        (StatusCode::OK, denied(&PREFLIGHT.reasons.unavailable))
    );
}

/// Review finding 8: a check whose file EVY could not look at in time still reaches the engine,
/// which counts it for the call before refusing it.
#[tokio::test]
async fn a_check_whose_file_could_not_be_read_in_time_still_reaches_the_engine() {
    let mut h = Harness::with(|tools| tools.observe_wait = Duration::ZERO).in_turn();
    let max = Settings::defaults().tools().limits.max_observed_bytes;
    std::fs::write(h.workspace.path().join("notes.txt"), vec![0; max]).unwrap();
    let call = tokio::spawn(answer_of(&h, &fx().file_check));
    let Some(ExecutorRequest::Check {
        request,
        observed,
        reply,
        ..
    }) = h.engine.recv().await
    else {
        panic!("expected the check");
    };
    assert_eq!(request.tool_call_id, fx().file_check["tool_call_id"]);
    assert_eq!(observed, None);
    let unavailable = CheckReply::denied(&PREFLIGHT.reasons.unavailable);
    reply.send(unavailable).unwrap();
    assert_eq!(
        call.await.unwrap(),
        (StatusCode::OK, denied(&PREFLIGHT.reasons.unavailable))
    );
}

#[tokio::test]
async fn no_answer_in_time_is_a_denial_and_the_engine_sees_the_hook_leave() {
    let mut h = Harness::with(|tools| tools.check_wait = fx().short_wait).in_turn();
    let call = tokio::spawn(answer_of(&h, &fx().check));
    let Some(ExecutorRequest::Check { mut reply, .. }) = h.engine.recv().await else {
        panic!("expected the check");
    };
    assert_eq!(
        call.await.unwrap(),
        (StatusCode::OK, denied(&PREFLIGHT.reasons.no_answer))
    );
    reply.closed().await;
    assert!(reply.is_closed());
}

#[tokio::test]
async fn the_engine_sees_a_hook_that_hangs_up_while_the_owner_decides() {
    let mut h = Harness::start().in_turn();
    let call = tokio::spawn(answer_of(&h, &fx().check));
    let Some(ExecutorRequest::Check { mut reply, .. }) = h.engine.recv().await else {
        panic!("expected the check");
    };
    assert!(!reply.is_closed());
    call.abort();
    let _ = call.await;
    tokio::time::timeout(Settings::defaults().tools().tool_wait, reply.closed())
        .await
        .unwrap();
}

#[tokio::test]
async fn a_scripted_engine_attaches_checks_and_records_one_operation() {
    let mut h = Harness::start().in_turn();
    let replies = &fx().replies;
    std::fs::write(h.workspace.path().join("notes.txt"), "old\n").unwrap();

    let call = tokio::spawn(answer_of(&h, &fx().attach));
    let Some(ExecutorRequest::Attach {
        caller,
        session_id,
        reply,
    }) = h.engine.recv().await
    else {
        panic!("expected the attach");
    };
    assert_eq!(caller, h.caller());
    assert_eq!(session_id, fx().attach["session_id"]);
    reply.send(AttachReply::Attached).unwrap();
    assert_eq!(call.await.unwrap(), (StatusCode::OK, json!({})));

    let call = tokio::spawn(answer_of(&h, &fx().file_check));
    let Some(ExecutorRequest::Check {
        caller,
        generation,
        request,
        observed,
        reply,
        ..
    }) = h.engine.recv().await
    else {
        panic!("expected the check");
    };
    assert_eq!((caller, generation), (h.caller(), fx().generation));
    assert_eq!(request.arguments, fx().file_check["arguments"]);
    let target = (observed.as_ref().and_then(Observation::target))
        .expect("the host read the workspace file");
    let notes = std::fs::canonicalize(h.workspace.path().join("notes.txt")).unwrap();
    assert_eq!(target.path, notes.to_string_lossy());
    assert!(matches!(
        target.version,
        Some(crate::engine::facts::Version::Sha256(_))
    ));
    let allow: CheckReply = CheckReply::Allow {
        operation: replies.allow["operation"].as_str().unwrap().to_owned(),
        arguments: replies.allow["arguments"].as_object().cloned(),
        result: usize::try_from(replies.allow["result"].as_u64().unwrap()).unwrap(),
    };
    reply.send(allow).unwrap();
    assert_eq!(call.await.unwrap(), (StatusCode::OK, replies.allow.clone()));

    let call = tokio::spawn(answer_of(&h, &fx().check));
    let Some(ExecutorRequest::Check {
        observed, reply, ..
    }) = h.engine.recv().await
    else {
        panic!("expected the check");
    };
    assert_eq!(observed, Some(Observation::NotFile));
    reply
        .send(CheckReply::denied(replies.deny["reason"].as_str().unwrap()))
        .unwrap();
    let (status, body) = call.await.unwrap();
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["decision"], replies.deny["decision"]);
    assert_eq!(
        body["reason"],
        denial(replies.deny["reason"].as_str().unwrap())
    );

    for (report, recorded, status) in [
        (&fx().report, ReportReply::Recorded, StatusCode::OK),
        (
            &fx().failed_report,
            ReportReply::NotRecorded,
            StatusCode::SERVICE_UNAVAILABLE,
        ),
    ] {
        let call = tokio::spawn(answer_of(&h, report));
        let Some(ExecutorRequest::Report { request, reply, .. }) = h.engine.recv().await else {
            panic!("expected the report");
        };
        assert_eq!(
            request.result.as_ref(),
            report["result"].as_str().map(str::to_owned).as_ref()
        );
        reply.send(recorded).unwrap();
        assert_eq!(call.await.unwrap(), (status, json!({})));
    }

    // Review finding 8: a request carries the open attempts of its launch as authenticated.
    assert_eq!(h.server.open_attempt(h.launch), 1);
    let call = tokio::spawn(answer_of(&h, &fx().attach));
    let Some(ExecutorRequest::Attach { caller, reply, .. }) = h.engine.recv().await else {
        panic!("expected the attach");
    };
    assert_eq!(caller.opens, 1);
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
                ExecutorRequest::Attach {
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
                ExecutorRequest::Check {
                    request: check,
                    reply,
                    ..
                } => {
                    assert_eq!(verb, Verb::Check.as_str(), "{name}");
                    assert_eq!(check.tool_call_id, request["tool_call_id"], "{name}");
                    assert_eq!(check.arguments, request["arguments"], "{name}");
                    let answer = (status == Some(StatusCode::OK.as_u16().into()))
                        .then(|| host_answer(body))
                        .flatten();
                    let sent = answer.clone().unwrap_or_else(|| CheckReply::denied(name));
                    reply.send(sent).unwrap();
                    answer.map(|_| (StatusCode::OK, body.clone()))
                }
                ExecutorRequest::Report {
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

/// The fixture's check answer, when it is one the host can give: an allow with a key, the
/// result length and object arguments, or a denial with a reason.
fn host_answer(body: &Value) -> Option<CheckReply> {
    match body["decision"].as_str()? {
        "allow" => Some(CheckReply::Allow {
            operation: body["operation"]
                .as_str()
                .filter(|o| !o.is_empty())?
                .to_owned(),
            arguments: match body.get("arguments") {
                None => None,
                Some(Value::Object(map)) => Some(map.clone()),
                Some(_) => return None,
            },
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
    let allow = CheckReply::Allow {
        operation: "o".into(),
        arguments: json!({"command": secret}).as_object().cloned(),
        result: 0,
    };
    for shown in [
        format!("{check:?}"),
        format!("{report:?}"),
        format!("{allow:?}"),
    ] {
        assert!(!shown.contains(secret), "{shown}");
    }
}
