//! The routes to Google's servers, called as an agent does.

use std::sync::LazyLock;

use axum::body::Body;
use axum::http::header;
use evy_test_support::timing::TIMING;
use futures::StreamExt as _;
use futures::channel::mpsc;
use serde::Deserialize;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::oneshot;

use super::*;
use crate::config::Settings;
use crate::config::google::{GOOGLE, GoogleSettings};
use crate::config::timing::millis;
use crate::log::{LogLine, LogSink};
use crate::runtime::endpoints::ToolEndpoint;
use crate::tools::ToolServer;

const MAIL: &str = "google-mail";
const TURN: u64 = 7;
/// As a client may write it: EVY passes on the bytes, not what they mean.
const CALL: &str = r#"{ "jsonrpc":"2.0", "id" : 3,"method":"tools/call",
  "params":{"name":"send_message","arguments":{"to":["Zo\u00eb"]},"requestState":"a==","n":1.0} }"#;
const LIST: &str = r#"{"jsonrpc":"2.0","id":"l","method":"tools/list","params":{}}"#;

/// What these tests read of `config/fixtures/host/tools.json`.
#[derive(Deserialize)]
struct Tools {
    /// Of a web page.
    foreign_origin: String,
    permissions: Permissions,
}

#[derive(Deserialize)]
struct Permissions {
    #[serde(rename = "short_wait_ms", deserialize_with = "millis")]
    short_wait: Duration,
}

static TOOLS: LazyLock<Tools> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../../config/fixtures/host/tools.json"
    ))
    .unwrap()
});

/// The listener of EVY's tools, which passes on to the scripted Google.
struct Route {
    f: Fixture,
    tools: ToolServer,
    endpoint: ToolEndpoint,
    client: reqwest::Client,
    log: UnboundedReceiver<LogLine>,
}

/// An agent in a live turn, with [`ME`] connected and no access token yet.
async fn route() -> Route {
    route_with(|_| {}).await
}

async fn route_with(change: impl FnOnce(&mut GoogleSettings)) -> Route {
    let mut f = connected().await;
    let mut settings = f.script.settings();
    change(&mut settings);
    f.google = f.script.service_with(settings);
    let (log, lines) = LogSink::channel();
    let (tools, _, _) = ToolServer::start(&Settings::defaults(), log).unwrap();
    tools.use_google(f.google.clone());
    let endpoint = tools.issue_launch(1, Some(ME.to_owned())).tools.unwrap();
    tools.publish(|stamp| stamp.turn = Some(TURN));
    Route {
        f,
        tools,
        endpoint,
        client: reqwest::Client::new(),
        log: lines,
    }
}

impl Route {
    fn post(&self, body: impl Into<reqwest::Body>) -> reqwest::RequestBuilder {
        (self.client.post(self.endpoint.server_url(MAIL)))
            .header(header::AUTHORIZATION, self.endpoint.authorization())
            .body(body)
    }

    async fn send(&self, body: &'static str) -> reqwest::Response {
        self.post(body).send().await.unwrap()
    }

    /// The error EVY itself answers a request with.
    async fn refusal(&self, body: &'static str) -> String {
        let reply: Value = self.send(body).await.json().await.unwrap();
        reply["error"]["message"].as_str().unwrap().to_owned()
    }

    fn will(&self, answers: impl IntoIterator<Item = Script>) {
        self.f.server.will(answers);
    }

    /// What was logged since the last call.
    fn logged(&mut self) -> Vec<String> {
        std::iter::from_fn(|| self.log.try_recv().ok())
            .map(|line| line.message)
            .collect()
    }

    fn tokens(&self) -> Vec<String> {
        let asked = self.f.server.asked().into_iter();
        (asked.filter(|asked| asked.what.contains(MAIL)))
            .map(|asked| asked.header("authorization").unwrap().to_owned())
            .collect()
    }
}

/// Google asks the owner in its reply, and the agent answers with what the reply holds.
#[tokio::test]
async fn a_request_and_the_question_in_its_reply_pass_unchanged() {
    const ASKS: &str = r#"{"jsonrpc":"2.0","id":3, "result":{"resultType":"input_required",
 "inputRequests":{"approval_choice":{"method":"elicitation/create"}},"requestState":"b\u002f=="}}"#;
    let r = route().await;
    let asks = async {
        let headers = [
            ("content-type", "application/json; charset=utf-8"),
            ("mcp-session-id", "s"),
            ("set-cookie", "c=1"),
            ("x-google", "g"),
        ];
        (StatusCode::ACCEPTED, headers, ASKS).into_response()
    };
    r.will([renews("fresh"), does("POST /google-mail", asks)]);
    let sent = (r.post(CALL))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("accept-language", "de")
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", "tools/call")
        .header("cookie", "c=2")
        .header("x-agent", "a");
    let reply = sent.send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::ACCEPTED);
    let headers = reply.headers().clone();
    assert_eq!(headers["content-type"], "application/json; charset=utf-8");
    assert_eq!(headers["mcp-session-id"], "s");
    assert!(!headers.contains_key("set-cookie") && !headers.contains_key("x-google"));
    assert_eq!(reply.text().await.unwrap(), ASKS);

    let asked = r.f.server.asked().pop().unwrap();
    assert_eq!(asked.body, CALL.as_bytes());
    for (name, value) in [
        ("authorization", Some("Bearer fresh")),
        ("content-type", Some("application/json")),
        ("accept", Some("application/json, text/event-stream")),
        ("accept-language", Some("de")),
        ("mcp-protocol-version", Some("2026-07-28")),
        ("mcp-method", Some("tools/call")),
        ("cookie", None),
        ("x-agent", None),
    ] {
        assert_eq!(asked.header(name), value, "{name}");
    }
}

#[tokio::test]
async fn a_reply_that_streams_arrives_as_it_comes() {
    let r = route().await;
    let (events, stream) = mpsc::unbounded::<Result<&str, std::io::Error>>();
    let streams = async {
        let body = Body::from_stream(stream);
        ([("content-type", "text/event-stream")], body).into_response()
    };
    r.will([renews("fresh"), does("POST /google-mail", streams)]);
    let reply = r.send(CALL).await;
    assert_eq!(reply.headers()["content-type"], "text/event-stream");
    let mut chunks = reply.bytes_stream();
    // The second is sent only once the first is here.
    for event in ["event: message\ndata: 1\n\n", "data: 2\n\n"] {
        events.unbounded_send(Ok(event)).unwrap();
        let came = tokio::time::timeout(TIMING.timeout(), chunks.next()).await;
        let came = came.expect("the event, before the reply ends");
        assert_eq!(came.unwrap().unwrap(), event);
    }
    drop(events);
    assert!(chunks.next().await.is_none());
}

#[tokio::test]
async fn a_token_is_shared_until_shortly_before_it_ends() {
    let r = route().await;
    let margin = r.f.google.settings.timing.refresh_margin.as_secs();
    let short = json!({"access_token": "short", "expires_in": margin});
    let done = || says("POST /google-mail", 200, "{}");
    r.will([
        says("POST /token", 200, short),
        renews("long"),
        done(),
        done(),
        done(),
    ]);
    r.send(LIST).await;
    let [renewal, _] = &r.f.server.asked()[..] else {
        panic!("a renewal and the request");
    };
    assert_eq!(renewal.field("refresh_token").as_deref(), Some(ME));
    assert_eq!(
        renewal.field("grant_type").as_deref(),
        Some("refresh_token")
    );
    tokio::join!(r.send(LIST), r.send(LIST));
    let asked = r.f.server.whats();
    let renewals = asked.iter().filter(|what| *what == "POST /token").count();
    assert_eq!((renewals, asked.len()), (1, 3), "{asked:?}");
}

#[tokio::test]
async fn a_refused_token_is_renewed_once_and_the_request_repeated_once() {
    let r = route().await;
    let refuses = || says("POST /google-mail", 401, "{}");
    let done = says("POST /google-mail", 200, "{}");
    r.will([renews("old"), refuses(), renews("new"), done]);
    let reply = r.send(CALL).await;
    assert_eq!(reply.status(), StatusCode::OK);
    assert_eq!(r.tokens(), ["Bearer old", "Bearer new"]);

    // The agent never sees the 401, which would be about its own token.
    r.will([refuses(), renews("newer"), refuses()]);
    let said = r.refusal(CALL).await;
    assert!(said.contains("refused EVY's access"), "{said}");
    assert_eq!(r.tokens(), ["Bearer new", "Bearer newer"]);
}

/// The steps of a launch are judged by the account it has.
#[tokio::test]
async fn a_launch_never_reaches_another_account_than_its_own() {
    let r = route().await;
    r.will([renews("fresh")]);
    // Another account is connected while Google refuses the token of the first.
    let sign_in = r.f.google.sign_in().await.unwrap();
    let page = sign_in.page.clone();
    let (asked, was_asked) = oneshot::channel();
    let (go, wait) = oneshot::channel();
    let refuses = async {
        asked.send(()).unwrap();
        wait.await.unwrap();
        StatusCode::UNAUTHORIZED.into_response()
    };
    r.will([does("POST /google-mail", refuses)]);
    let connects = async {
        was_asked.await.unwrap();
        r.f.signs_in(&r.f.scopes(), "42", "work@example.com");
        r.will([says("POST /revoke", 200, "")]);
        let stop = CancellationToken::new();
        let back = come_back(&page, "code=good", None);
        let (connected, _) = tokio::join!(r.f.google.finish(sign_in, &stop), back);
        connected.unwrap();
        go.send(()).unwrap();
    };
    let (said, ()) = tokio::join!(r.refusal(CALL), connects);
    assert!(said.contains("another Google account"), "{said}");
    assert_eq!(r.tokens(), ["Bearer fresh"]);
    for body in [CALL, LIST] {
        assert_eq!(r.refusal(body).await, said);
    }
    assert!(r.tokens().is_empty());

    // The next launch has the new one.
    let new = Some("work@example.com".to_owned());
    let endpoint = r.tools.issue_launch(2, new).tools.unwrap();
    r.will([says("POST /google-mail", 200, "{}")]);
    let list = (r.client.post(endpoint.server_url(MAIL)))
        .header(header::AUTHORIZATION, endpoint.authorization())
        .body(LIST);
    assert_eq!(list.send().await.unwrap().text().await.unwrap(), "{}");
    assert_eq!(r.tokens(), ["Bearer first"]);
}

#[tokio::test]
async fn a_refused_renewal_signs_the_account_out() {
    let mut r = route().await;
    let (ended, told) = std::sync::mpsc::channel();
    r.f.google.when_changed(move || ended.send(()).unwrap());
    let refuses = |status, error: &str| says("POST /token", status, json!({"error": error}));
    let long = "x".repeat(GOOGLE.limits.reason_bytes + 1);
    r.will([refuses(503, &long), refuses(503, &long)]);
    let said = r.refusal(LIST).await;
    assert!(said.contains("did not renew"), "{said}");
    // The log says why, once in a launch, and repeats only the start of what Google wrote.
    assert_eq!(r.refusal(LIST).await, said);
    let logged = r.logged();
    let [line] = &logged[..] else {
        panic!("{logged:?}");
    };
    assert!(line.contains("(503)") && !line.contains(&long), "{line}");
    assert!(!r.f.google.shown().account.unwrap().signed_out);
    assert!(told.try_recv().is_err());

    r.will([refuses(400, "invalid_grant")]);
    let said = r.refusal(LIST).await;
    assert!(said.contains("connect it again"), "{said}");
    assert!(r.f.google.shown().account.unwrap().signed_out);
    told.try_recv().unwrap();
    // Google is not asked again until I signed in.
    r.f.server.asked();
    assert_eq!(r.refusal(LIST).await, said);
    assert!(r.f.server.asked().is_empty());
}

#[tokio::test]
async fn a_caller_without_the_launchs_token_reaches_nothing() {
    let r = route().await;
    let url = r.endpoint.server_url(MAIL);
    let token = r.endpoint.authorization();
    let post = |token: &str| (r.client.post(&url)).header(header::AUTHORIZATION, token);
    let status =
        async |request: reqwest::RequestBuilder| request.body(LIST).send().await.unwrap().status();
    assert_eq!(status(r.client.post(&url)).await, StatusCode::UNAUTHORIZED);
    assert_eq!(status(post("Bearer guess")).await, StatusCode::UNAUTHORIZED);
    let page = post(&token).header(header::ORIGIN, TOOLS.foreign_origin.as_str());
    assert_eq!(status(page).await, StatusCode::FORBIDDEN);
    let get = (r.client.get(&url)).header(header::AUTHORIZATION, &token);
    assert_eq!(status(get).await, StatusCode::METHOD_NOT_ALLOWED);
    let limit = Settings::defaults().tools().limits.max_request_bytes;
    let large = r.post(vec![b' '; limit + 1]).send().await.unwrap();
    assert_eq!(large.status(), StatusCode::PAYLOAD_TOO_LARGE);
    let other = r.endpoint.server_url("google-photos");
    assert_eq!(status(r.client.post(other)).await, StatusCode::NOT_FOUND);
    r.tools.issue_launch(2, None);
    assert_eq!(status(post(&token)).await, StatusCode::UNAUTHORIZED);
    assert!(r.f.server.asked().is_empty());
}

#[tokio::test]
async fn a_tool_is_called_only_in_the_live_turn_it_was_called_in() {
    let r = route().await;
    r.tools.publish(|stamp| stamp.turn = None);
    r.will([renews("fresh"), says("POST /google-mail", 200, "{}")]);
    assert_eq!(r.send(LIST).await.text().await.unwrap(), "{}");
    let refused = r.refusal(CALL).await;
    assert!(refused.contains("active EVY turn"), "{refused}");
    assert_eq!(r.f.server.asked().len(), 2);

    // The turn ends, and another begins, while Google is asked for a token.
    let r = route().await;
    let [(asked, was_asked), (go, wait)] = [(); 2].map(|()| oneshot::channel());
    let slow = async {
        asked.send(()).unwrap();
        wait.await.unwrap();
        renews("fresh").1.await
    };
    r.will([does("POST /token", slow)]);
    let next_turn = async {
        was_asked.await.unwrap();
        r.tools.publish(|stamp| stamp.turn = Some(TURN + 1));
        go.send(()).unwrap();
    };
    let (refused, ()) = tokio::join!(r.refusal(CALL), next_turn);
    assert!(refused.contains("active EVY turn"), "{refused}");
    assert_eq!(r.f.server.whats(), ["POST /token"]);
}

/// What Google could read as a call and EVY not is refused.
#[tokio::test]
async fn a_body_that_is_not_one_request_is_refused() {
    let r = route().await;
    r.tools.publish(|stamp| stamp.turn = None);
    for body in [
        "no json",
        r#"{"jsonrpc":"2.0","id":1}"#,
        r#"{"method":"tools/list","id":1,"method":"tools/call"}"#,
        r#"[{"method":"tools/call","id":1}]"#,
        r#"["tools/list",{"method":"tools/call"}]"#,
    ] {
        assert_eq!(r.refusal(body).await, "Invalid request", "{body}");
    }
    assert!(r.f.server.asked().is_empty());
}

/// Google cannot ask me anything in it, and would refuse each email and event.
#[tokio::test]
async fn an_agent_cannot_settle_on_the_old_protocol() {
    let r = route().await;
    let old = r#"{"jsonrpc":"2.0","id":0,"method":"initialize","params":{}}"#;
    let refused = r.refusal(old).await;
    assert!(refused.contains(&GOOGLE.protocol), "{refused}");
    assert!(r.f.server.asked().is_empty());
}

#[tokio::test]
async fn a_call_whose_reply_never_comes_may_have_been_made() {
    let r = route_with(|settings| settings.timing.reply = TOOLS.permissions.short_wait).await;
    let silent = || does("POST /google-mail", std::future::pending());
    r.will([renews("fresh"), silent(), silent()]);
    let said = r.refusal(CALL).await;
    assert!(said.contains("may have been made"), "{said}");
    let said = r.refusal(LIST).await;
    assert_eq!(said, "Google did not answer in time.");
}

/// The owner may unlock the secret store late. EVY looks again once for each task, as each look may ask
/// them.
#[tokio::test]
async fn a_secret_store_that_was_locked_is_read_again_once_in_a_task() {
    let r = route().await;
    let (changed, told) = std::sync::mpsc::channel();
    r.f.google.when_changed(move || changed.send(()).unwrap());
    r.f.script.lock_secrets(true);
    r.f.google.load().await;
    let reads = || r.f.script.secrets.reads();
    let before = reads();
    for _ in 0..3 {
        let said = r.refusal(CALL).await;
        assert!(said.contains("locked"), "{said}");
    }
    assert_eq!(reads(), before + 1);
    r.f.script.lock_secrets(false);
    r.refusal(CALL).await;
    r.tools.publish(|stamp| stamp.turn = None);
    r.refusal(LIST).await;
    assert_eq!(reads(), before + 1, "not before the next task");
    assert!(told.try_recv().is_err());

    r.tools.publish(|stamp| stamp.turn = Some(TURN + 1));
    r.will([renews("fresh"), says("POST /google-mail", 200, "{}")]);
    assert_eq!(r.send(CALL).await.text().await.unwrap(), "{}");
    assert_eq!(reads(), before + 2);
    told.try_recv().unwrap();
}
