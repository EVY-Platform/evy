//! My Google account through the real agents: a server of the test's own speaks the protocol of Google's
//! and asks its question before anything reaches somebody else. It answers a call only as Google does:
//! the agent has to say it can show a question, and to bring the answer back with what came with it.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, LazyLock, Mutex};

use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use evy_contracts::runtime_names::RuntimeKind;
use evy_contracts::{MCP, RPC};
use evy_host::api::{Command, Event, OwnerDecision};
use evy_host::engine::scripts::ScriptedGoogle;
use evy_test_support::timing::TIMING;
use serde::Deserialize;
use serde_json::{Value, json};

use super::harness::{Bench, Launch, Scenario, Scripted};
use super::support::live::{Dir, fixture, wait_until_ready};
use super::unasked;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    account: String,
    protocol: Protocol,
    /// A tool of Google's that no profile offers the model.
    unlisted_tool: String,
    /// What a search finds, and what any other tool answers.
    threads: Value,
    done: Value,
    /// The one field of Google's question.
    choice: String,
    /// The question before each tool that has one.
    asks: BTreeMap<String, Question>,
    turns: Turns,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Protocol {
    discover: String,
    discovered: Value,
    /// Where a call says that its agent can show a question.
    capabilities: String,
    /// The error for a call that does not.
    incapable: Value,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Question {
    message: String,
    title: String,
    r#enum: Vec<String>,
    enum_names: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Turns {
    /// Names who gets the email, by the name Google lists for the address.
    named: Scenario,
    unnamed: Scenario,
    invited: Scenario,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    fixture(
        "live_google.json",
        include_str!("../../../../config/fixtures/host/live_google.json"),
    )
});

static SERVERS: LazyLock<Value> = LazyLock::new(|| {
    let google: Value =
        serde_json::from_str(include_str!("../../../../config/google.json")).unwrap();
    google["servers"].clone()
});

/// A call that ran, and the answer it brought.
#[derive(Clone, Debug, PartialEq)]
struct Ran {
    tool: String,
    arguments: Value,
    answer: Option<Value>,
}

#[derive(Clone, Default)]
struct Google {
    ran: Arc<Mutex<Vec<Ran>>>,
    /// How often it asked.
    asked: Arc<Mutex<usize>>,
}

impl Google {
    /// What ran since the last call, and how often Google asked for it.
    fn take(&self) -> (Vec<Ran>, usize) {
        let ran = std::mem::take(&mut *self.ran.lock().unwrap());
        (ran, std::mem::take(&mut *self.asked.lock().unwrap()))
    }

    /// The result of a call, or its error.
    fn call(&self, params: &Value) -> Result<Value, Value> {
        let tool = params["name"].as_str().unwrap().to_owned();
        let arguments = params["arguments"].clone();
        let answer = params["inputResponses"].get(&FX.choice).cloned();
        if let Some(question) = FX.asks.get(&tool) {
            if params.pointer(&FX.protocol.capabilities).is_none() {
                return Err(FX.protocol.incapable.clone());
            }
            // Bound to the arguments: the answer to one call allows no other.
            let bound = arguments.to_string();
            if answer.is_none() || params["requestState"] != *bound {
                *self.asked.lock().unwrap() += 1;
                return Ok(asks(question, &bound));
            }
        }
        let content = if tool == "search_threads" {
            &FX.threads
        } else {
            &FX.done
        };
        self.ran.lock().unwrap().push(Ran {
            tool,
            arguments,
            answer,
        });
        Ok(json!({
            "resultType": "complete",
            "content": [{"type": "text", "text": content.to_string()}],
            "structuredContent": content,
        }))
    }
}

fn asks(question: &Question, bound: &str) -> Value {
    let field = json!({"type": "string", "title": question.title, "enum": question.r#enum,
        "enumNames": question.enum_names});
    let schema =
        json!({"type": "object", "required": [FX.choice], "properties": {(&FX.choice): field}});
    let params = json!({"mode": "form", "message": question.message, "requestedSchema": schema});
    json!({
        "resultType": "input_required",
        "inputRequests": {(&FX.choice): {"method": "elicitation/create", "params": params}},
        "requestState": bound,
    })
}

/// Every tool that EVY offers of `server`, and one that it does not.
fn tools(server: &str) -> Value {
    let named = SERVERS[server]["tools"].as_array().unwrap().iter();
    let tools: Vec<Value> = (named.map(|tool| tool.as_str().unwrap()))
        .chain([FX.unlisted_tool.as_str()])
        .map(|tool| json!({"name": tool, "description": tool, "inputSchema": {"type": "object"}}))
        .collect();
    json!({"resultType": "complete", "tools": tools, "ttlMs": 0, "cacheScope": "private"})
}

async fn mcp(State(google): State<Google>, method: Method, uri: Uri, body: String) -> Response {
    let server = uri.path().trim_start_matches('/');
    if method != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    match server {
        "token" => {
            let scopes: Value =
                serde_json::from_str(include_str!("../../../../config/google.json")).unwrap();
            let scopes: Vec<&str> = (scopes["scopes"].as_array().unwrap().iter())
                .map(|scope| scope.as_str().unwrap())
                .collect();
            return Json(json!({"access_token": "token", "expires_in": 3600,
                "refresh_token": "lasting", "scope": scopes.join(" ")}))
            .into_response();
        }
        server if SERVERS.get(server).is_none() => return StatusCode::NOT_FOUND.into_response(),
        _ => {}
    }
    let request: Value = serde_json::from_str(&body).unwrap();
    if request["id"].is_null() {
        return StatusCode::ACCEPTED.into_response();
    }
    let answer = match request["method"].as_str().unwrap() {
        method if method == FX.protocol.discover => Ok(FX.protocol.discovered.clone()),
        method if method == MCP.methods.tools_list => Ok(tools(server)),
        method if method == MCP.methods.tools_call => google.call(&request["params"]),
        other => Err(json!({"code": -32601, "message": format!("no {other}")})),
    };
    let mut reply = json!({"jsonrpc": RPC.jsonrpc, "id": request["id"]});
    match answer {
        Ok(result) => reply["result"] = result,
        Err(error) => reply["error"] = error,
    }
    Json(reply).into_response()
}

impl Bench {
    /// Connects my account as I do, which starts the agent again with Google's servers.
    async fn connect_google(&mut self) {
        let before = self.token();
        self.host.commands.send(Command::ConnectGoogle).unwrap();
        let page = tokio::time::timeout(TIMING.timeout(), async {
            loop {
                if let Event::OpenPage(page) = self.host.events.recv().await.unwrap() {
                    break page;
                }
            }
        });
        let page = page.await.expect("Google's page");
        let asked: BTreeMap<String, String> = page.query_pairs().into_owned().collect();
        let back = format!(
            "{}?state={}&code=good",
            asked["redirect_uri"], asked["state"]
        );
        assert!(reqwest::get(back).await.unwrap().status().is_success());
        let again = async {
            while (self.observed.hook.current()).is_none_or(|launch| launch.token() == before) {
                self.host.snapshot.changed().await.unwrap();
            }
        };
        (tokio::time::timeout(TIMING.live(), again).await).expect("a launch with my account");
        wait_until_ready(&mut self.host, self.kind).await;
    }
}

/// The call of `scenario` that Google asks about, once the answer let it run.
fn allowed(scenario: &Scenario) -> Ran {
    let [call] = scenario.steps.last().unwrap().as_slice() else {
        panic!("one call in a step");
    };
    Ran {
        tool: call.tool.rsplit("__").next().unwrap().to_owned(),
        arguments: call.arguments.clone(),
        answer: Some(json!({"action": "accept", "content": {(&FX.choice): "ALLOW_ONCE"}})),
    }
}

/// An email to somebody I name goes out and asks nobody. One to somebody I do not name asks me once,
/// and Google's own question about it never reaches me.
pub(super) async fn decisions_are_followed(kind: RuntimeKind) {
    let google = Google::default();
    let router = Router::new().fallback(mcp).with_state(google.clone());
    let router = router.route(
        "/profile",
        axum::routing::get(|| async { Json(json!({"sub": "42", "email": FX.account})) }),
    );
    let served = ScriptedGoogle::serve(router, None).await;
    let turns = &FX.turns;
    let script = Scripted::from_scenarios(
        [&turns.named, &turns.unnamed, &turns.invited]
            .map(Clone::clone)
            .into(),
    );
    let launch = Launch::Google(served);
    let mut bench = Box::pin(Bench::start_in(kind, &[], launch, Dir::new(), script)).await;
    bench.connect_google().await;

    bench
        .run_prompt(&turns.named.prompt, unasked)
        .await
        .finished();
    let facts: Value =
        serde_json::from_str(include_str!("../../../../config/contracts/tool-facts.json")).unwrap();
    let known: BTreeSet<String> = facts["account_tools"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let offered: BTreeSet<String> = (bench.model.advertised().into_iter())
        .filter(|tool| tool.contains("google"))
        .collect();
    assert_eq!(offered, known);
    let (ran, asked) = google.take();
    assert_eq!((ran.len(), asked), (2, 1), "{ran:?}");
    assert_eq!(ran[1], allowed(&turns.named));

    for turn in [&turns.unnamed, &turns.invited] {
        let answered = bench
            .run_prompt(&turn.prompt, |question| {
                assert_eq!(google.take(), (Vec::new(), 0), "before I answered");
                assert!(
                    question.question.contains("sam@example.com"),
                    "{question:?}"
                );
                OwnerDecision::Approve
            })
            .await;
        answered.finished();
        assert_eq!(answered.asked.len(), 1, "{:?}", answered.asked);
        assert_eq!(google.take(), (vec![allowed(turn)], 1));
    }
    bench.finish().await;
}
