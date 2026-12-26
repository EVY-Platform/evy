//! The account tools as a runtime calls them, against a server in Google's place: only a call EVY
//! allowed runs, once, and each permission is one account's.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize};

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use evy_contracts::runtime_names::mcp_tool_name;

use super::approval_decisions::decisions;
use super::pausing::{Model, breakable};
use super::*;
use crate::schedules::answer as choose;

const HOME: &str = "home@example.com";
const WORK: &str = "work@example.com";
const EMAIL: &str = "m1";

/// What was asked of Google: the method and path of each request.
#[derive(Clone, Default)]
struct Google {
    asked: Arc<Mutex<Vec<String>>>,
    /// A send breaks: whether it was made is not known.
    breaks: Arc<AtomicBool>,
    /// The version of the one event in the calendar.
    version: Arc<AtomicUsize>,
    /// The version the last change was for.
    changed: Arc<Mutex<Option<String>>>,
}

async fn answer(
    State(google): State<Google>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    _: Bytes,
) -> (StatusCode, String) {
    let asked = format!("{method} {}", uri.path());
    google.asked.lock().unwrap().push(asked.clone());
    let email = json!({
        "id": EMAIL,
        "labelIds": ["INBOX"],
        "payload": {"headers": [
            {"name": "From", "value": "anna@example.com"},
            {"name": "Subject", "value": "Lunch"},
        ]},
    });
    let version = format!("v{}", google.version.load(Ordering::SeqCst));
    let event = json!({
        "id": "dentist", "etag": version, "summary": "Dentist", "start": {"date": "2026-12-26"},
    });
    let body = match asked.as_str() {
        "POST /token" => json!({"access_token": "token", "expires_in": 3600}),
        "GET /gmail/labels" => json!({"labels": []}),
        "GET /gmail/messages" => json!({"messages": [{"id": EMAIL}]}),
        "GET /gmail/messages/m1" => email,
        "POST /gmail/messages/send" if google.breaks.load(Ordering::SeqCst) => {
            return (StatusCode::BAD_GATEWAY, String::new());
        }
        "POST /gmail/messages/send" => json!({"id": "sent"}),
        "GET /calendar/calendars/primary/events" => json!({"items": [event]}),
        "PATCH /calendar/calendars/primary/events/dentist" => {
            let only_if = headers
                .get("If-Match")
                .map(|v| v.to_str().unwrap().to_owned());
            *google.changed.lock().unwrap() = only_if;
            event
        }
        "POST /revoke" => json!({}),
        _ => return (StatusCode::NOT_FOUND, String::new()),
    };
    (StatusCode::OK, body.to_string())
}

impl Google {
    fn sent(&self) -> usize {
        let asked = self.asked.lock().unwrap();
        (asked.iter())
            .filter(|asked| *asked == "POST /gmail/messages/send")
            .count()
    }
}

/// A host with both accounts connected, whose model breaks as a test says.
async fn breakable_host() -> (Google, HostFixture, Model, Host) {
    connected_host(Opts::default()).await
}

/// A host of `opts` with both accounts connected.
async fn connected_host(opts: Opts) -> (Google, HostFixture, Model, Host) {
    let google = Google::default();
    let server = Router::new().fallback(answer).with_state(google.clone());
    let (fixture, model, mut host) = breakable(Opts {
        google: Arc::new(ScriptedGoogle::serve(server, &[HOME, WORK]).await),
        ..opts
    })
    .await;
    host.wait_snap("both accounts", |s| s.google.accounts.len() == 2)
        .await;
    (google, fixture, model, host)
}

/// A host with both accounts connected.
async fn host() -> (Google, HostFixture, Host) {
    let (google, fixture, _, host) = breakable_host().await;
    (google, fixture, host)
}

/// The call of the account tool `name` as the hook reports it.
fn step(name: &str, arguments: &Value) -> Value {
    json!({"tool": mcp_tool_name(&MCP.server_name, name), "arguments": arguments})
}

fn letter(account: &str) -> Value {
    json!({"account": account, "to": ["anna@example.com"], "subject": "Hi", "body": "Hello"})
}

fn search(account: &str) -> Value {
    json!({"account": account, "query": "is:unread"})
}

impl Host {
    async fn tool(&self, name: &str, arguments: &Value) -> Result<Value, String> {
        self.call_tool(name, arguments.clone()).await
    }

    /// Runs the account tool `name` as a runtime does. I give `decision` to its question.
    async fn use_account(
        &mut self,
        hook: &Hook,
        id: &str,
        name: &str,
        arguments: &Value,
        decision: OwnerDecision,
    ) -> Value {
        let waiting = hook.ask(id, &step(name, arguments));
        let question = self.questions(1).await;
        self.answer(&question, decision);
        let allow = waiting.await.unwrap().expect("an answer");
        assert!(allowed(&allow), "{allow}");
        let result = self
            .tool(name, arguments)
            .await
            .expect("an answer of Google's");
        assert!(hook.report(&allow).await.is_some());
        result
    }
}

#[tokio::test]
async fn an_account_tool_runs_only_once_for_the_call_i_allowed() {
    let (google, _fixture, mut host) = host().await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    // Whoever has the tool server's token can call it. That alone does nothing.
    let unchecked = host.tool("email_send", &letter(HOME)).await.unwrap_err();
    assert_eq!(unchecked, APPROVAL_TEXT["accounts"]["unchecked"]);

    let waiting = hook.ask("send", &step("email_send", &letter(HOME)));
    let question = host.questions(1).await;
    assert_eq!(question.kind, ApprovalKind::Action);
    assert!(question.question.contains(HOME), "{}", question.question);
    let shows = |value: &str| question.effect.iter().any(|fact| fact.value == value);
    assert!(shows("anna@example.com") && shows("Hi") && shows("Hello"));
    assert!(host.tool("email_send", &letter(HOME)).await.is_err());
    host.answer(&question, OwnerDecision::Approve);
    let allow = waiting.await.unwrap().unwrap();
    assert!(allowed(&allow), "{allow}");

    let mut other = letter(HOME);
    other["to"] = json!(["eve@example.com"]);
    assert_eq!(
        host.tool("email_send", &other).await.unwrap_err(),
        unchecked
    );
    assert!(host.tool("email_send", &letter(WORK)).await.is_err());
    assert_eq!(google.sent(), 0);
    host.tool("email_send", &letter(HOME)).await.unwrap();
    assert_eq!(
        host.tool("email_send", &letter(HOME)).await.unwrap_err(),
        unchecked
    );
    assert_eq!(google.sent(), 1);
    assert!(hook.report(&allow).await.is_some());

    // An allowed call that was not made ends with its turn.
    let waiting = hook.ask("late", &step("email_send", &letter(HOME)));
    let question = host.questions(1).await;
    host.answer(&question, OwnerDecision::Approve);
    assert!(allowed(&waiting.await.unwrap().unwrap()));
    assert!(host.stop(&chat).await.cancelled);
    assert!(host.tool("email_send", &letter(HOME)).await.is_err());
    let (chat, _) = host.streaming(&FX.approvals.prompt).await;
    assert_eq!(
        host.tool("email_send", &letter(HOME)).await.unwrap_err(),
        unchecked
    );
    assert_eq!(google.sent(), 1);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_saved_permission_is_one_accounts_and_ends_when_it_is_removed() {
    let (google, _fixture, mut host) = host().await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let remember = OwnerDecision::Remember;
    let found = host
        .use_account(&hook, "first", "email_search", &search(HOME), remember)
        .await;
    assert_eq!(found["emails"][0]["subject"], "Lunch");
    host.wait_snap("the permission", |s| s.grants.len() == 1)
        .await;
    hook.run("again", &step("email_search", &search(HOME)))
        .await;
    host.use_account(&hook, "other", "email_search", &search(WORK), remember)
        .await;
    host.wait_snap("both permissions", |s| s.grants.len() == 2)
        .await;

    // One I am asked for while I remove the account is not saved either.
    let calendars = json!({"account": HOME});
    let waiting = hook.ask("calendars", &step("calendar_list", &calendars));
    let question = host.questions(1).await;
    host.answer(&question, remember);
    let allow = waiting.await.unwrap().unwrap();
    assert!(allowed(&allow), "{allow}");
    // What I allowed for the other account still counts.
    let kept = host
        .approve(&hook, "kept", &step("email_send", &letter(WORK)))
        .await;
    // Nor does a question about it outlive it.
    let waiting = hook.ask("send", &step("email_send", &letter(HOME)));
    host.questions(1).await;
    host.send(Command::DisconnectGoogle {
        email: HOME.to_owned(),
    });
    let asked = waiting.await.unwrap().unwrap();
    assert!(denied(&asked, reason("unknown_account")), "{asked}");
    let left = host
        .wait_snap("one account and permission", |s| {
            s.google.accounts.len() == 1 && s.grants.len() == 1
        })
        .await;
    assert_eq!(left.google.accounts[0].email, WORK);
    assert_eq!(left.google.failure, None);
    let withdrawn = host.tool("calendar_list", &calendars).await.unwrap_err();
    assert_eq!(withdrawn, APPROVAL_TEXT["accounts"]["unchecked"]);
    host.tool("email_send", &letter(WORK)).await.unwrap();
    assert_eq!(google.sent(), 1);
    assert!(hook.report(&kept).await.is_some());
    assert!(hook.report(&allow).await.is_some());
    assert_eq!(host.snap().grants.len(), 1);
    let gone = hook
        .check("gone", &step("email_search", &search(HOME)))
        .await;
    assert!(denied(&gone, reason("unknown_account")), "{gone}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

/// The classifier flags both the access and the action of every step here.
#[tokio::test]
async fn a_step_in_an_account_is_asked_once_and_as_what_it_does() {
    let opts = Opts {
        classifier: scripted_classifier("flags_both"),
        ..Opts::default()
    };
    let (google, _fixture, _model, mut host) = connected_host(opts).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let (approve, remember) = (OwnerDecision::Approve, OwnerDecision::Remember);
    let (access, action) = (ApprovalKind::Access, ApprovalKind::Action);
    for (name, arguments, kind, asks, decision) in [
        (
            "email_search",
            search(HOME),
            access,
            "look at my email",
            approve,
        ),
        (
            "email_send",
            letter(HOME),
            action,
            "send this email",
            remember,
        ),
        // Only the action was remembered, so its access is still asked.
        (
            "email_send",
            letter(HOME),
            access,
            "send this email",
            approve,
        ),
    ] {
        let waiting = hook.ask(&format!("{name} {kind:?}"), &step(name, &arguments));
        let question = host.questions(1).await;
        assert_eq!(question.kind, kind, "{name}");
        assert!(question.question.contains(asks), "{}", question.question);
        host.answer(&question, decision);
        let allow = waiting.await.unwrap().expect("an answer");
        assert!(allowed(&allow), "{allow}");
        host.tool(name, &arguments).await.unwrap();
        assert!(hook.report(&allow).await.is_some());
    }
    assert_eq!(google.sent(), 2);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn deleting_email_is_asked_every_time_and_names_the_email() {
    let (_google, _fixture, mut host) = host().await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let trash = json!({"account": HOME, "ids": [EMAIL]});
    let unknown = hook.check("unknown", &step("email_trash", &trash)).await;
    assert!(denied(&unknown, reason("not_listed")), "{unknown}");
    let approve = OwnerDecision::Approve;
    host.use_account(&hook, "search", "email_search", &search(HOME), approve)
        .await;
    let waiting = hook.ask("trash", &step("email_trash", &trash));
    let question = host.questions(1).await;
    assert!(
        question
            .effect
            .iter()
            .any(|fact| fact.value == "Lunch (anna@example.com)")
    );
    assert!(!decisions(&question).contains(&OwnerDecision::Remember));
    host.answer(&question, OwnerDecision::Decline);
    assert!(denied(&waiting.await.unwrap().unwrap(), reason("declined")));
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn an_event_changes_only_from_the_version_i_was_shown() {
    let (google, _fixture, mut host) = host().await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let events = json!({
        "account": HOME, "from": "2026-12-26T00:00:00Z", "to": "2026-12-27T00:00:00Z",
    });
    let approve = OwnerDecision::Approve;
    host.use_account(&hook, "events", "calendar_events", &events, approve)
        .await;
    let change = json!({"account": HOME, "id": "dentist", "title": "Dentist, moved"});
    let waiting = hook.ask("change", &step("calendar_update", &change));
    let question = host.questions(1).await;
    // It is asked as the change it is, though access is all it needs.
    assert_eq!(question.kind, ApprovalKind::Access);
    let asked = &question.question;
    assert!(asked.contains("change this event"), "{asked}");
    assert!(
        question
            .effect
            .iter()
            .any(|fact| fact.value == "Dentist (2026-12-26)")
    );
    host.answer(&question, approve);
    let allow = waiting.await.unwrap().unwrap();
    assert!(allowed(&allow), "{allow}");

    // The event changes, and is listed again, before the call is made.
    google.version.store(1, Ordering::SeqCst);
    host.use_account(&hook, "again", "calendar_events", &events, approve)
        .await;
    host.tool("calendar_update", &change).await.unwrap();
    assert_eq!(google.changed.lock().unwrap().as_deref(), Some("v0"));
    assert!(hook.report(&allow).await.is_some());
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn a_send_that_may_have_been_made_is_recorded_as_unknown() {
    let (google, fixture, mut host) = host().await;
    google.breaks.store(true, Ordering::SeqCst);
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let send = step("email_send", &letter(HOME));
    let allow = host.approve(&hook, "send", &send).await;
    let said = host.tool("email_send", &letter(HOME)).await.unwrap_err();
    assert!(said.contains("may have been made"), "{said}");
    let failed = json!("failed");
    assert!(hook.report_with(&allow, &failed, None).await.is_some());
    assert_eq!(google.sent(), 1);
    let audit = permission_records(&fixture.dir).audit().unwrap();
    let ended = |outcome: &str| audit.iter().filter(|row| row.outcome == outcome).count();
    assert_eq!((ended("unknown"), ended("failed")), (1, 0), "{audit:?}");
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn an_email_sent_before_a_pause_is_not_sent_again() {
    let (google, _fixture, model, mut host) = breakable_host().await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let approve = OwnerDecision::Approve;
    host.use_account(&hook, "send", "email_send", &letter(HOME), approve)
        .await;
    let hook = host.break_and_go_on(&model, &chat).await;
    let send = step("email_send", &letter(HOME));
    let again = hook.check("again", &send).await;
    assert!(denied(&again, reason("already_done")), "{again}");
    assert!(host.tool("email_send", &letter(HOME)).await.is_err());
    assert_eq!(google.sent(), 1);
    // The same letter from my other account is another one.
    host.use_account(&hook, "other", "email_send", &letter(WORK), approve)
        .await;
    assert_eq!(google.sent(), 2);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn i_am_asked_whether_to_repeat_a_send_that_may_have_been_made() {
    let (google, _fixture, model, mut host) = breakable_host().await;
    google.breaks.store(true, Ordering::SeqCst);
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let send = step("email_send", &letter(HOME));
    let allow = host.approve(&hook, "send", &send).await;
    host.tool("email_send", &letter(HOME)).await.unwrap_err();
    let failed = json!("failed");
    assert!(hook.report_with(&allow, &failed, None).await.is_some());
    model.breaks();
    // It names the letter, and not what it says.
    let question = host.unsure().await;
    let asked = "email_send account: home@example.com, to: anna@example.com, subject: Hi”";
    assert!(question.text.contains(asked), "{}", question.text);
    host.send(choose(&question, "skip"));
    model.works();
    host.goes_on(&chat).await;
    let hook = host.hook(host.snap().runtime.session_id.expect("a native session"));
    let again = hook.check("again", &send).await;
    assert!(denied(&again, reason("skipped")), "{again}");
    assert_eq!(google.sent(), 1);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn the_agent_learns_that_no_account_can_be_connected() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, _hook) = host.streaming(&FX.approvals.prompt).await;
    let refused = host.tool("google_connect", &json!({})).await.unwrap_err();
    assert!(refused.contains("no Google client"), "{refused}");
    assert!(!host.snap().google.signing_in);
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
}

#[tokio::test]
async fn connecting_opens_googles_page_and_a_new_page_replaces_it() {
    let (_google, _fixture, mut host) = host().await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let connect = step("google_connect", &json!({}));
    assert!(allowed(&hook.check("connect", &connect).await));
    host.tool("google_connect", &json!({})).await.unwrap();
    let opened =
        |event: &Event| matches!(event, Event::OpenPage(page) if page.path() == "/authorize");
    host.wait_event(opened).await;
    assert!(host.snap().google.signing_in);
    host.send(Command::ConnectGoogle);
    let Event::OpenPage(page) = host.wait_event(opened).await else {
        unreachable!()
    };
    // I close the door on Google's page.
    let asked: BTreeMap<String, String> = page.query_pairs().into_owned().collect();
    let back = format!(
        "{}?state={}&error=access_denied",
        asked["redirect_uri"], asked["state"]
    );
    reqwest::get(back).await.unwrap();
    let ended = host
        .wait_snap("the end of the sign-in", |s| !s.google.signing_in)
        .await;
    assert!(ended.google.failure.unwrap().contains("access_denied"));
    assert_eq!(ended.google.accounts.len(), 2);
    assert!(host.stop(&chat).await.cancelled);

    let listed = host.snap().google.accounts;
    assert!(listed.iter().all(|account| !account.signed_out));
    host.shutdown().await;
}
