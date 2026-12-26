//! The service against a server that answers as a test says and keeps what it was asked.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
use data_encoding::BASE64URL;
use evy_contracts::accounts::AccountAction;
use serde_json::{Value, json};

use super::call::{Call, Holder};
use super::listed::{Item, Key};
use super::scripts::ScriptedGoogle;
use super::{Connected, Failure, GOOGLE, Google};

const ME: &str = "me@example.com";

#[derive(Clone, Debug)]
struct Asked {
    /// The method and the path with its query.
    what: String,
    token: String,
    etag: Option<String>,
    body: String,
}

impl Asked {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap()
    }

    fn field(&self, name: &str) -> Option<String> {
        (url::form_urlencoded::parse(self.body.as_bytes()))
            .find(|(field, _)| field == name)
            .map(|(_, value)| value.into_owned())
    }
}

/// The answer to the next request whose method and path start with the text.
type Script = (&'static str, u16, Value);

#[derive(Clone, Default)]
struct Server {
    asked: Arc<Mutex<Vec<Asked>>>,
    answers: Arc<Mutex<VecDeque<Script>>>,
}

/// The status of an answer that never comes.
const SILENT: u16 = 0;

async fn answer(
    State(server): State<Server>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let header = |name: &str| Some(headers.get(name)?.to_str().unwrap().to_owned());
    let what = format!("{method} {uri}");
    server.asked.lock().unwrap().push(Asked {
        what: what.clone(),
        token: header("authorization").unwrap_or_default(),
        etag: header("if-match"),
        body: String::from_utf8(body.to_vec()).unwrap(),
    });
    let script = {
        let mut answers = server.answers.lock().unwrap();
        let at = answers
            .iter()
            .position(|(start, ..)| what.starts_with(start));
        at.and_then(|at| answers.remove(at))
    };
    match script {
        Some((_, SILENT, _)) => std::future::pending().await,
        Some((_, status, body)) => {
            let body = match body {
                Value::String(raw) => raw,
                json => json.to_string(),
            };
            (StatusCode::from_u16(status).unwrap(), body).into_response()
        }
        None if what.starts_with("POST /token") => {
            let fresh = json!({"access_token": "fresh", "expires_in": 3600});
            fresh.to_string().into_response()
        }
        None => (StatusCode::IM_A_TEAPOT, what).into_response(),
    }
}

impl Server {
    fn will(&self, answers: impl IntoIterator<Item = Script>) {
        self.answers.lock().unwrap().extend(answers);
    }

    /// What was asked since the last call, without the renewals of the token.
    fn asked(&self) -> Vec<Asked> {
        let all = std::mem::take(&mut *self.asked.lock().unwrap());
        (all.into_iter())
            .filter(|asked| !asked.what.starts_with("POST /token"))
            .collect()
    }

    fn renewals(&self) -> usize {
        let asked = self.asked.lock().unwrap();
        let renewal = |asked: &&Asked| asked.what.starts_with("POST /token");
        asked.iter().filter(renewal).count()
    }
}

struct Fixture {
    server: Server,
    google: Arc<Google>,
    script: ScriptedGoogle,
}

/// A server, and the service with [`ME`] connected.
async fn connected() -> Fixture {
    let server = Server::default();
    let router = Router::new().fallback(answer).with_state(server.clone());
    let script = ScriptedGoogle::serve(router, &[ME]).await;
    let google = script.service();
    google.load().await;
    Fixture {
        server,
        google,
        script,
    }
}

impl Fixture {
    async fn call(&self, action: AccountAction, arguments: Value) -> Result<Value, Failure> {
        self.call_for(action, arguments, None).await
    }

    /// A call that was allowed for the `version` of an event.
    async fn call_for(
        &self,
        action: AccountAction,
        arguments: Value,
        version: Option<&str>,
    ) -> Result<Value, Failure> {
        let call = Call::parse(action, &arguments).expect("arguments that fit the tool");
        self.google.call(&call, version).await
    }
}

fn labels() -> Script {
    let labels = json!({"labels": [
        {"id": "INBOX", "name": "INBOX"},
        {"id": "UNREAD", "name": "UNREAD"},
        {"id": "Label_7", "name": "Notes"},
        {"id": "Label_8", "name": "Work"},
    ]});
    ("GET /gmail/labels", 200, labels)
}

fn message(id: &str, labels: &[&str], subject: &str) -> Value {
    json!({
        "id": id,
        "threadId": "thread",
        "labelIds": labels,
        "internalDate": "1798280107999",
        "snippet": "Fish &amp; chips",
        "payload": {"headers": [
            {"name": "From", "value": "Anna <anna@example.com>"},
            {"name": "Subject", "value": subject},
            {"name": "Message-ID", "value": "<one@example.com>"},
            {"name": "References", "value": "<zero@example.com>"},
        ]},
    })
}

fn letter() -> Value {
    json!({"account": ME, "to": ["anna@example.com"], "subject": "Hi", "body": "Hello"})
}

#[tokio::test]
async fn a_search_leaves_the_notes_out_and_remembers_the_emails() {
    let f = connected().await;
    f.server.will([
        labels(),
        (
            "GET /gmail/messages?",
            200,
            json!({"messages": [{"id": "a"}, {"id": "b"}], "nextPageToken": "more"}),
        ),
        (
            "GET /gmail/messages/a",
            200,
            message("a", &["INBOX", "UNREAD"], "Lunch"),
        ),
        (
            "GET /gmail/messages/b",
            200,
            message("b", &["Label_7"], "A note"),
        ),
    ]);
    let search = json!({"account": "ME@example.com", "query": "from:anna OR label:notes"});
    let found = f.call(AccountAction::EmailSearch, search).await.unwrap();
    assert_eq!(found["next_page"], "more");
    let emails = found["emails"].as_array().unwrap();
    assert_eq!(emails.len(), 1);
    assert_eq!(emails[0]["subject"], "Lunch");
    assert_eq!(emails[0]["first_words"], "Fish & chips");
    assert_eq!(emails[0]["unread"], true);
    let asked = f.server.asked();
    let list = asked.iter().find(|a| a.what.contains("messages?")).unwrap();
    let query: String =
        (url::form_urlencoded::parse(list.what.split_once('?').unwrap().1.as_bytes()))
            .find_map(|(name, value)| (name == "q").then(|| value.into_owned()))
            .unwrap();
    assert_eq!(query, "(from:anna OR label:notes) -label:Notes");
    assert_eq!(list.token, "Bearer fresh");
    assert!(f.google.listed(&Key::of(ME, "a")).is_some());
    assert!(f.google.listed(&Key::of(ME, "b")).is_none());
}

/// The label can go between the search and the read of what it found.
#[tokio::test]
async fn a_note_search_leaves_out_what_is_no_note() {
    let f = connected().await;
    f.server.will([
        labels(),
        (
            "GET /gmail/messages?",
            200,
            json!({"messages": [{"id": "a"}, {"id": "b"}]}),
        ),
        (
            "GET /gmail/messages/a",
            200,
            message("a", &["INBOX"], "Lunch"),
        ),
        (
            "GET /gmail/messages/b",
            200,
            message("b", &["Label_7"], "A note"),
        ),
    ]);
    let found = f
        .call(AccountAction::NotesSearch, json!({"account": ME}))
        .await
        .unwrap();
    let notes = found["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0]["title"], "A note");
    assert!(f.google.listed(&Key::of(ME, "a")).is_none());
}

#[tokio::test]
async fn an_email_and_a_note_are_each_read_only_by_their_own_tool() {
    let f = connected().await;
    let one = || json!({"account": ME, "id": "a"});
    f.server.will([
        labels(),
        (
            "GET /gmail/messages/a",
            200,
            message("a", &["Label_7"], "Secret"),
        ),
    ]);
    let refused = f.call(AccountAction::EmailRead, one()).await.unwrap_err();
    assert!(!refused.text.contains("Secret"), "{}", refused.text);
    f.server.will([
        labels(),
        (
            "GET /gmail/messages/a",
            200,
            message("a", &["INBOX"], "Secret"),
        ),
    ]);
    let refused = f.call(AccountAction::NotesRead, one()).await.unwrap_err();
    assert!(!refused.text.contains("Secret"), "{}", refused.text);
    let mut note = message("a", &["Label_7"], "Shopping");
    note["payload"]["mimeType"] = json!("text/html");
    let html = "<div>Milk</div><div><br></div><div>Eggs &amp; ham</div>";
    note["payload"]["body"] = json!({"data": BASE64URL.encode(html.as_bytes())});
    f.server
        .will([labels(), ("GET /gmail/messages/a", 200, note)]);
    let read = f.call(AccountAction::NotesRead, one()).await.unwrap();
    assert_eq!(read["title"], "Shopping");
    assert_eq!(read["text"], "Milk\n\nEggs & ham");
    assert_eq!(read["text_is_whole"], true);
}

#[tokio::test]
async fn a_reply_goes_to_the_named_people_in_the_thread_of_the_email() {
    let f = connected().await;
    f.server.will([
        (
            "GET /gmail/messages/a",
            200,
            message("a", &["INBOX"], "Lunch"),
        ),
        ("POST /gmail/messages/send", 200, json!({"id": "sent"})),
    ]);
    let mut reply = letter();
    reply["bcc"] = json!(["ben@example.com"]);
    reply["subject"] = json!("Café à midi");
    reply["reply_to"] = json!("a");
    f.call(AccountAction::EmailSend, reply).await.unwrap();
    let asked = f.server.asked();
    let sent = asked.last().unwrap().json();
    assert_eq!(sent["threadId"], "thread");
    let raw = BASE64URL
        .decode(sent["raw"].as_str().unwrap().as_bytes())
        .unwrap();
    let raw = String::from_utf8(raw).unwrap();
    let (head, body) = raw.split_once("\r\n\r\n").unwrap();
    let head: Vec<&str> = head.split("\r\n").collect();
    for line in [
        "From: me@example.com",
        "To: anna@example.com",
        "Bcc: ben@example.com",
        "Subject: =?UTF-8?B?Q2Fmw6kgw6AgbWlkaQ==?=",
        "In-Reply-To: <one@example.com>",
        "References: <zero@example.com>",
        " <one@example.com>",
    ] {
        assert!(head.contains(&line), "{line} is not in {head:?}");
    }
    assert_eq!(body.trim(), "SGVsbG8=");
}

#[tokio::test]
async fn a_send_without_an_answer_is_unsure_and_not_repeated() {
    let mut f = connected().await;
    let mut settings = f.script.settings();
    settings.timing.request /= 25;
    f.google = f.script.service_with(settings);
    f.google.load().await;
    let sends: [Script; 2] = [
        ("POST /gmail/messages/send", SILENT, Value::Null),
        ("POST /gmail/messages/send", 503, Value::Null),
    ];
    for send in sends {
        f.server.will([send]);
        let failed = f
            .call(AccountAction::EmailSend, letter())
            .await
            .unwrap_err();
        assert!(failed.unsure, "{}", failed.text);
        assert_eq!(f.server.asked().len(), 1);
    }
    // A read changes nothing, and a refusal is an answer.
    f.server.will([("GET /calendar/users", 503, Value::Null)]);
    let list = json!({"account": ME});
    let read = f.call(AccountAction::CalendarList, list).await.unwrap_err();
    assert!(!read.unsure);
    let why = json!({"error": {"message": "Recipient address required"}});
    f.server.will([("POST /gmail/messages/send", 400, why)]);
    let refused = f
        .call(AccountAction::EmailSend, letter())
        .await
        .unwrap_err();
    assert!(!refused.unsure);
    assert!(
        refused.text.contains("Recipient address required"),
        "{}",
        refused.text
    );
}

#[tokio::test]
async fn an_expired_token_is_renewed_once_and_an_ended_sign_in_says_so() {
    let f = connected().await;
    let list = || json!({"account": ME});
    f.server.will([
        ("GET /calendar/users", 401, Value::Null),
        ("GET /calendar/users", 200, json!({"items": []})),
    ]);
    f.call(AccountAction::CalendarList, list()).await.unwrap();
    assert_eq!(f.server.renewals(), 2);
    assert_eq!(f.server.asked().len(), 2);
    // A good token is used again.
    f.server
        .will([("GET /calendar/users", 200, json!({"items": []}))]);
    f.call(AccountAction::CalendarList, list()).await.unwrap();
    assert_eq!(f.server.renewals(), 0);

    f.server.will([
        ("GET /calendar/users", 401, Value::Null),
        ("POST /token", 400, json!({"error": "invalid_grant"})),
    ]);
    let ended = f
        .call(AccountAction::CalendarList, list())
        .await
        .unwrap_err();
    assert!(ended.text.contains("google_connect"), "{}", ended.text);
    assert!(f.google.shown().accounts[0].signed_out);
}

#[tokio::test]
async fn an_event_changes_only_as_it_was_listed_and_guests_get_mail_only_when_told_to() {
    let f = connected().await;
    let update = json!({"account": ME, "id": "e", "title": "Tea"});
    let unlisted = f.call(AccountAction::CalendarUpdate, update.clone()).await;
    assert!(unlisted.unwrap_err().text.contains("calendar_events"));
    let event = json!({
        "id": "e",
        "etag": "\"1\"",
        "summary": "Lunch",
        "start": {"dateTime": "2026-12-26T12:00:00+01:00"},
        "organizer": {"email": "anna@example.com"},
        "attendees": [
            {"email": "anna@example.com", "responseStatus": "accepted"},
            {"email": ME, "self": true, "responseStatus": "needsAction"},
        ],
    });
    f.server.will([(
        "GET /calendar/calendars/primary/events?",
        200,
        json!({"items": [event]}),
    )]);
    let day = json!({
        "account": ME, "from": "2026-12-26T00:00:00Z", "to": "2026-12-27T00:00:00Z",
    });
    let listed = f.call(AccountAction::CalendarEvents, day).await.unwrap();
    assert_eq!(listed["events"][0]["my_answer"], "needsAction");
    // The main calendar has the address of the account as its other name.
    let known = f.google.listed(&Key::event(ME, Some(&ME.to_owned()), "e"));
    let Some(Item::Event {
        start,
        guests,
        organizer,
        ..
    }) = known
    else {
        panic!("the event is not known");
    };
    assert_eq!(start.as_deref(), Some("2026-12-26T12:00:00+01:00"));
    assert_eq!(guests, ["anna@example.com"]);
    assert_eq!(organizer.as_deref(), Some("anna@example.com"));
    f.server.asked();

    f.server.will([(
        "PATCH /calendar/calendars/primary/events/e",
        412,
        Value::Null,
    )]);
    let moved = f
        .call_for(AccountAction::CalendarUpdate, update, Some("\"1\""))
        .await
        .unwrap_err();
    assert!(moved.text.contains("List it again"), "{}", moved.text);
    let asked = f.server.asked();
    assert_eq!(asked[0].etag.as_deref(), Some("\"1\""));
    assert!(
        asked[0].what.ends_with("sendUpdates=none"),
        "{}",
        asked[0].what
    );

    f.server.will([(
        "DELETE /calendar/calendars/primary/events/e",
        204,
        Value::Null,
    )]);
    let delete = json!({"account": ME, "id": "e", "notify_guests": true});
    let version = Some("\"1\"");
    f.call_for(AccountAction::CalendarDelete, delete, version)
        .await
        .unwrap();
    assert!(f.server.asked()[0].what.ends_with("sendUpdates=all"));

    f.server.will([
        (
            "GET /calendar/calendars/primary/events/e",
            200,
            event.clone(),
        ),
        ("PATCH /calendar/calendars/primary/events/e", 200, event),
    ]);
    let answer = json!({"account": ME, "id": "e", "answer": "accepted"});
    f.call_for(AccountAction::CalendarRespond, answer, version)
        .await
        .unwrap();
    let guests = f.server.asked()[1].json()["attendees"].clone();
    assert_eq!(guests[0]["responseStatus"], "accepted");
    assert_eq!(guests[1]["responseStatus"], "accepted");
    assert_eq!(guests[1]["email"], ME);
}

#[tokio::test]
async fn labels_are_named_and_all_emails_change_together() {
    let f = connected().await;
    f.server.will([
        labels(),
        ("POST /gmail/messages/batchModify", 204, Value::Null),
    ]);
    let file = json!({"account": ME, "ids": ["a", "b"], "add": ["work"], "remove": ["INBOX"]});
    f.call(AccountAction::EmailOrganize, file).await.unwrap();
    let change = f.server.asked().last().unwrap().json();
    let want = json!({"ids": ["a", "b"], "addLabelIds": ["Label_8"], "removeLabelIds": ["INBOX"]});
    assert_eq!(change, want);
    f.server.will([labels()]);
    let unknown = json!({"account": ME, "ids": ["a"], "add": ["Nowhere"]});
    let failed = f
        .call(AccountAction::EmailOrganize, unknown)
        .await
        .unwrap_err();
    assert!(failed.text.contains("Work"), "{}", failed.text);
}

#[test]
fn arguments_that_could_do_something_else_are_refused() {
    let with = |change: &dyn Fn(&mut Value)| {
        let mut arguments = letter();
        change(&mut arguments);
        Call::parse(AccountAction::EmailSend, &arguments)
    };
    with(&|_| {}).unwrap();
    for address in [
        "Bank <anna@example.com>",
        "anna@example.com\r\nBcc: eve@example.com",
        "anna@example.com, eve@example.com",
        "anna",
        "anna@localhost",
        "a@b@example.com",
    ] {
        assert!(with(&|a| a["to"] = json!([address])).is_none(), "{address}");
        assert!(with(&|a| a["cc"] = json!([address])).is_none(), "{address}");
    }
    assert!(with(&|a| a["subject"] = json!("Hi\nBcc: eve@example.com")).is_none());
    assert!(with(&|a| a["to"] = json!([])).is_none());
    assert!(with(&|a| a["attachment"] = json!("/etc/passwd")).is_none());

    // Deleting is asked about as such, and notes are not emails.
    for label in ["TRASH", "trash ", "SPAM", "Notes"] {
        let labels = json!({"account": ME, "ids": ["a"], "add": [label]});
        assert!(
            Call::parse(AccountAction::EmailOrganize, &labels).is_none(),
            "{label}"
        );
    }
    let event = |start: &str, end: &str| {
        let event = json!({"account": ME, "title": "Lunch", "start": start, "end": end});
        Call::parse(AccountAction::CalendarCreate, &event)
    };
    event("2026-12-26", "2026-12-27").unwrap();
    event("2026-12-26T12:00:00+11:00", "2026-12-26T13:00:00+11:00").unwrap();
    for (start, end) in [
        ("2026-12-26T12:00:00", "2026-12-26T13:00:00"),
        ("2026-12-26", "2026-12-26"),
        ("2026-12-26", "2026-12-26T13:00:00Z"),
        ("2026-12-26T12:00:00Z", "2026-12-26T11:00:00Z"),
        ("tomorrow", "2026-12-27"),
    ] {
        assert!(event(start, end).is_none(), "{start} to {end}");
    }
    let change = |change: Value| {
        let mut arguments = json!({"account": ME, "id": "lunch"});
        (arguments.as_object_mut().unwrap()).extend(change.as_object().unwrap().clone());
        Call::parse(AccountAction::CalendarUpdate, &arguments)
    };
    change(json!({"location": "Home"})).unwrap();
    for nothing in [
        json!({}),
        json!({"notify_guests": true}),
        json!({"start": "2026-12-26"}),
    ] {
        assert!(change(nothing.clone()).is_none(), "{nothing}");
    }
}

/// Opens Google's page as the browser would, which then comes back with `answer` and `state`.
async fn come_back(page: &url::Url, answer: &str, state: Option<&str>) -> (StatusCode, String) {
    let asked = |name: &str| {
        (page.query_pairs())
            .find_map(|(n, value)| (n == name).then(|| value.into_owned()))
            .unwrap()
    };
    let state = state.map_or_else(|| asked("state"), str::to_owned);
    let back = format!("{}?state={state}&{answer}", asked("redirect_uri"));
    let response = reqwest::get(back).await.unwrap();
    (response.status(), response.text().await.unwrap())
}

fn signed_in(scopes: &str) -> [Script; 2] {
    let token = json!({
        "access_token": "first", "expires_in": 3600, "refresh_token": "lasting", "scope": scopes,
    });
    let profile = json!({"sub": "42", "email": "Work@Example.com"});
    [("POST /token", 200, token), ("GET /profile", 200, profile)]
}

#[tokio::test]
async fn a_sign_in_connects_the_account_and_keeps_it_in_the_secret_store() {
    let f = connected().await;
    let scopes = f.script.settings().scopes.join(" ");
    f.server.will(signed_in(&scopes));
    let sign_in = f.google.sign_in().await.unwrap();
    let page = sign_in.page.clone();
    let browser = async {
        // Another page cannot end the sign-in.
        assert_eq!(
            come_back(&page, "code=evil", Some("guess")).await.0,
            StatusCode::BAD_REQUEST
        );
        come_back(&page, "code=good", None).await
    };
    let (connected, (status, said)) = tokio::join!(f.google.finish(sign_in), browser);
    let want = Connected {
        email: "work@example.com".to_owned(),
        new: true,
    };
    assert_eq!(connected.unwrap(), want);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(said, f.script.settings().redirect.done);
    let exchange = f.server.asked.lock().unwrap()[0].clone();
    assert_eq!(exchange.field("code").as_deref(), Some("good"));
    assert!((43..=128).contains(&exchange.field("code_verifier").unwrap().len()));

    // The next start has it too.
    let kept = String::from_utf8(f.script.secrets.secret().unwrap()).unwrap();
    assert!(
        kept.contains("lasting") && !kept.contains("first"),
        "{kept}"
    );
    let mut again = f.script.clone();
    again.accounts.clear();
    let again = again.service();
    assert!(again.connected().is_empty());
    again.load().await;
    assert_eq!(again.connected(), [ME, "work@example.com"]);
}

#[tokio::test]
async fn a_sign_in_that_gives_too_little_connects_nothing() {
    let f = connected().await;
    let too_few: [Script; 1] = [signed_in("openid")[0].clone()];
    let none: [Script; 0] = [];
    for (answer, scripts, why) in [
        ("code=good", &too_few[..], "not every permission"),
        ("error=access_denied", &none[..], "access_denied"),
    ] {
        f.server.will(scripts.iter().cloned());
        let sign_in = f.google.sign_in().await.unwrap();
        let page = sign_in.page.clone();
        let (connected, (status, _)) =
            tokio::join!(f.google.finish(sign_in), come_back(&page, answer, None));
        let failed = connected.unwrap_err().to_string();
        assert!(failed.contains(why), "{answer}: {failed}");
        assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
        assert_eq!(f.google.connected(), [ME]);
    }
}

/// What was allowed for an address counts for the account that had it, and for no other.
#[tokio::test]
async fn only_the_same_account_under_the_same_address_is_not_new() {
    const MOVED: &str = "moved@example.com";
    let f = connected().await;
    let scopes = f.script.settings().scopes.join(" ");
    let same = format!("id of {ME}");
    for (id, email, new, left) in [
        (same.as_str(), ME, false, vec![ME]),
        // The account gets another address, and another account the one it had.
        (same.as_str(), MOVED, true, vec![MOVED]),
        ("other", ME, true, vec![MOVED, ME]),
        ("third", ME, true, vec![MOVED, ME]),
    ] {
        let title = "n".to_owned();
        f.google.list(Key::of(email, "a"), Item::Note { title });
        let [token, _] = signed_in(&scopes);
        let profile = json!({"sub": id, "email": email});
        f.server.will([token, ("GET /profile", 200, profile)]);
        let sign_in = f.google.sign_in().await.unwrap();
        let page = sign_in.page.clone();
        let (connected, _) =
            tokio::join!(f.google.finish(sign_in), come_back(&page, "code=a", None));
        assert_eq!(connected.unwrap().new, new, "{id} {email}");
        assert_eq!(f.google.connected(), left, "{id} {email}");
        let known = f.google.listed(&Key::of(email, "a")).is_some();
        assert_eq!(known, !new, "{id} {email}");
    }
}

/// "Nothing is there" and "Google said something else" are not the same.
#[tokio::test]
async fn an_answer_that_cannot_be_read_is_not_an_empty_one() {
    let f = connected().await;
    f.server
        .will([("GET /calendar/users", 200, json!("<html>Sorry"))]);
    let list = json!({"account": ME});
    let failed = f.call(AccountAction::CalendarList, list).await.unwrap_err();
    assert!(failed.text.contains("no answer EVY can read"), "{failed:?}");
}

/// Google leaves the address out of some guests. They still see a change.
#[tokio::test]
async fn a_guest_without_an_address_is_still_a_guest() {
    let f = connected().await;
    let event = json!({"id": "e", "etag": "1", "attendees": [{"displayName": "Anna"}]});
    let events = json!({"items": [event]});
    f.server.will([("GET /calendar/calendars", 200, events)]);
    let day = json!({
        "account": ME, "from": "2026-12-26T00:00:00Z", "to": "2026-12-27T00:00:00Z",
    });
    f.call(AccountAction::CalendarEvents, day).await.unwrap();
    let Some(Item::Event { guests, .. }) = f.google.listed(&Key::event(ME, None, "e")) else {
        panic!("the event is not known");
    };
    assert_eq!(guests, ["a guest without an address"]);
}

#[tokio::test]
async fn without_a_client_or_a_secret_store_no_account_can_be_connected() {
    let mut script = ScriptedGoogle::default();
    let google = script.service();
    google.load().await;
    assert!(!google.shown().set_up);
    assert!(google.sign_in().await.is_err());

    script = ScriptedGoogle::silent(&[]);
    script.secrets.lock(true);
    let google = script.service();
    google.load().await;
    assert!(google.shown().failure.unwrap().contains("locked"));
    assert!(google.sign_in().await.is_err());
    // It is read again once I unlocked it.
    script.secrets.lock(false);
    google.sign_in().await.unwrap();
    assert_eq!(google.shown().failure, None);
}

#[tokio::test]
async fn a_removed_account_is_gone_here_even_when_google_does_not_answer() {
    let f = connected().await;
    f.google.list(
        Key::of(ME, "a"),
        Item::Note {
            title: "n".to_owned(),
        },
    );
    f.script.secrets.lock(true);
    assert!(f.google.disconnect(ME).await.is_err());
    assert_eq!(f.google.connected(), [ME]);
    f.script.secrets.lock(false);
    f.server.will([("POST /revoke", 503, Value::Null)]);
    assert!(!f.google.disconnect(ME).await.unwrap());
    assert_eq!(f.server.asked()[0].field("token").as_deref(), Some(ME));
    assert!(f.google.connected().is_empty());
    assert!(f.google.listed(&Key::of(ME, "a")).is_none());
    let kept = String::from_utf8(f.script.secrets.secret().unwrap()).unwrap();
    assert!(!kept.contains(ME), "{kept}");
    let gone = f
        .call(AccountAction::CalendarList, json!({"account": ME}))
        .await;
    assert!(gone.unwrap_err().text.contains("not connected"));
}

/// A program that answers in place of `osascript`, with the request it was given in the title.
fn notes_app(dir: &std::path::Path, script: &str) -> ScriptedGoogle {
    use std::os::unix::fs::PermissionsExt as _;
    let program = dir.join("notes");
    std::fs::write(&program, format!("#!/bin/sh\n{script}\n")).unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    ScriptedGoogle {
        notes_app: Some(program),
        ..ScriptedGoogle::default()
    }
}

#[tokio::test]
async fn a_note_is_written_by_the_notes_app_and_can_then_be_named() {
    let dir = tempfile::tempdir().unwrap();
    let asked = dir.path().join("asked");
    let answer = r#"{"id":"n1","title":"Shopping"}"#;
    let script = format!("cat > '{}'; echo '{answer}'", asked.display());
    let google = notes_app(dir.path(), &script).service();
    let note = json!({"notes_account": "iCloud", "title": "Shopping", "body": "Milk"});
    let call = Call::parse(AccountAction::NotesCreate, &note).unwrap();
    google.call(&call, None).await.unwrap();
    let asked: Value = serde_json::from_slice(&std::fs::read(asked).unwrap()).unwrap();
    let want =
        json!({"action": "create", "account": "iCloud", "title": "Shopping", "body": "Milk"});
    assert_eq!(asked, want);
    let holder = google.holder(Holder::NotesApp("iCloud")).unwrap();
    assert!(google.listed(&Key::of(&holder, "n1")).is_some());

    let find = json!({"notes_account": "iCloud", "query": "Shop"});
    let find = Call::parse(AccountAction::NotesAppFind, &find).unwrap();
    for (script, changes, says) in [
        (
            "cat > /dev/null; echo '(-1743)' >&2; exit 1",
            false,
            "Automation",
        ),
        ("cat > /dev/null; exit 1", true, "Do not repeat it"),
        (
            r#"cat > /dev/null; echo '{"error":"locked"}'"#,
            false,
            "locked",
        ),
    ] {
        let google = notes_app(dir.path(), script).service();
        let failed = google.call(&call, None).await.unwrap_err();
        assert!(failed.text.contains(says), "{}", failed.text);
        assert_eq!(failed.unsure, changes, "{script}");
        assert!(
            !google.call(&find, None).await.unwrap_err().unsure,
            "{script}"
        );
    }
}

#[tokio::test]
async fn a_note_the_notes_app_found_can_be_read() {
    let dir = tempfile::tempdir().unwrap();
    let asked = dir.path().join("asked");
    let long = "a".repeat(GOOGLE.limits.text_bytes + 1);
    for (action, arguments, request, answer) in [
        (
            AccountAction::NotesAppFind,
            json!({"query": " soup  carrots"}),
            json!({"action": "find", "words": ["soup", "carrots"], "max": GOOGLE.limits.notes_found}),
            json!({"notes": [{"id": "n1", "title": "Recipes"}], "more": false}),
        ),
        (
            AccountAction::NotesAppFind,
            json!({}),
            json!({"action": "find", "words": [], "max": GOOGLE.limits.notes_found}),
            json!({"notes": [], "more": false}),
        ),
        (
            AccountAction::NotesAppRead,
            json!({"id": "n1"}),
            json!({"action": "read", "id": "n1"}),
            json!({"id": "n1", "title": "Recipes", "text": long, "attachments": 1}),
        ),
    ] {
        let told = dir.path().join("answer");
        std::fs::write(&told, answer.to_string()).unwrap();
        let script = format!("cat > '{}'; cat '{}'", asked.display(), told.display());
        let google = notes_app(dir.path(), &script).service();
        let with_account = |mut value: Value, name: &str| {
            value[name] = json!("iCloud");
            value
        };
        let call = Call::parse(action, &with_account(arguments, "notes_account")).unwrap();
        let result = google.call(&call, None).await.unwrap();
        let sent: Value = serde_json::from_slice(&std::fs::read(&asked).unwrap()).unwrap();
        assert_eq!(sent, with_account(request, "account"));
        if action == AccountAction::NotesAppRead {
            let text = result["text"].as_str().unwrap();
            assert_eq!(text.len(), GOOGLE.limits.text_bytes);
            assert_eq!(result["text_is_whole"], false);
            assert_eq!(result["attachments"], 1);
        } else if result["notes"][0].is_object() {
            let holder = google.holder(Holder::NotesApp("iCloud")).unwrap();
            assert!(google.listed(&Key::of(&holder, "n1")).is_some());
        }
    }
}

#[tokio::test]
async fn a_sign_in_nobody_finishes_ends() {
    let f = connected().await;
    let mut settings = f.script.settings();
    settings.timing.sign_in = Duration::ZERO;
    let google = f.script.service_with(settings);
    google.load().await;
    let sign_in = google.sign_in().await.unwrap();
    assert!(google.finish(sign_in).await.is_err());
}

#[tokio::test]
async fn every_page_of_the_calendars_is_listed() {
    let f = connected().await;
    let list = "GET /calendar/users/me/calendarList";
    let page = |id: &str, next: Value| json!({"items": [{"id": id, "summary": id, "accessRole": "writer"}], "nextPageToken": next});
    f.server.will([
        (list, 200, page("family", json!("more"))),
        (list, 200, page("work", Value::Null)),
    ]);
    let account = json!({"account": ME});
    let found = f.call(AccountAction::CalendarList, account).await.unwrap();
    let names: Vec<&str> = (found["calendars"].as_array().unwrap().iter())
        .map(|calendar| calendar["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["family", "work"]);
    assert!(f.server.asked()[1].what.ends_with("?pageToken=more"));
    assert!(f.google.listed(&Key::of(ME, "work")).is_some());
}
