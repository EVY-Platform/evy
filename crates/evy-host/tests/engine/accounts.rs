//! My Google account, against a server in Google's place: what connecting and removing it does to the
//! agents, and what the app is told.

use axum::Router;
use axum::extract::State;
use axum::http::{Method, StatusCode, Uri};
use evy_host::engine::scripts::ScriptedGoogle;

use super::*;

pub(super) const ME: &str = "me@example.com";
const MAIL: &str = "google-mail";

/// What Google refuses.
#[derive(Clone, Default)]
pub(super) struct Refused(Arc<Mutex<Vec<&'static str>>>);

impl Refused {
    fn also(&self, path: &'static str) {
        self.0.lock().unwrap().push(path);
    }
}

async fn answer(State(refused): State<Refused>, method: Method, uri: Uri) -> (StatusCode, String) {
    if refused.0.lock().unwrap().contains(&uri.path()) {
        let why = json!({"error": "invalid_grant"});
        return (StatusCode::BAD_REQUEST, why.to_string());
    }
    let scopes: Value =
        serde_json::from_str(include_str!("../../../../config/google.json")).unwrap();
    let scopes: Vec<&str> = (scopes["scopes"].as_array().unwrap().iter())
        .map(|scope| scope.as_str().unwrap())
        .collect();
    let body = match (method, uri.path()) {
        (Method::POST, "/token") => json!({
            "access_token": "token",
            "expires_in": 3600,
            "refresh_token": "lasting",
            "scope": scopes.join(" "),
        }),
        (Method::GET, "/profile") => json!({"sub": "42", "email": ME}),
        (Method::POST, "/revoke") => json!({}),
        (Method::POST, "/google-mail") => json!({"google": "answered"}),
        _ => return (StatusCode::NOT_FOUND, String::new()),
    };
    (StatusCode::OK, body.to_string())
}

/// Google with `account` connected, and what it is told to refuse.
pub(super) async fn google(account: Option<&str>) -> (ScriptedGoogle, Refused) {
    let refused = Refused::default();
    let server = Router::new().fallback(answer).with_state(refused.clone());
    (ScriptedGoogle::serve(server, account).await, refused)
}

pub(super) fn with(google: &ScriptedGoogle) -> Opts {
    Opts {
        hooks: EngineHooks {
            google: Some(google.clone()),
            ..agents::one_agent()
        },
        ..Opts::default()
    }
}

impl HostFixture {
    async fn start_with_google(&self, google: &ScriptedGoogle) -> Host {
        Box::pin(Host::ready(&self.dir, &self.fakes, with(google))).await
    }

    /// Whether each agent has Google's servers, and how often its profile was changed for them.
    fn google(&self) -> [(bool, usize); 2] {
        [self.fakes.pi.google(), self.fakes.hermes.google()]
    }

    async fn until_given(&self, want: (bool, usize)) {
        waits::until("both profiles", TIMING.timeout(), || {
            self.google() == [want; 2]
        })
        .await;
    }
}

impl Host {
    /// Presses the button, and comes back from the page Google shows with `answer`.
    async fn connect(&mut self, answer: &str) -> StatusCode {
        self.send(Command::ConnectGoogle);
        let opened = |event: &Event| matches!(event, Event::OpenPage(_));
        let Event::OpenPage(page) = self.wait_event(opened).await else {
            unreachable!()
        };
        assert!(self.snap().google.signing_in);
        let asked: BTreeMap<String, String> = page.query_pairs().into_owned().collect();
        let back = format!(
            "{}?state={}&{answer}",
            asked["redirect_uri"], asked["state"]
        );
        reqwest::get(back).await.unwrap().status()
    }

    /// What the running launch gets of Google's mail server for a list of its tools.
    async fn list_mail_tools(&self) -> Value {
        let endpoint = (self.observed.hook.tools()).expect("a launch holds a token");
        let list = json!({"jsonrpc": RPC.jsonrpc, "id": 1, "method": MCP.methods.tools_list});
        let reply = reqwest::Client::new()
            .post(format!("{}/{MAIL}", endpoint.url()))
            .header(reqwest::header::AUTHORIZATION, endpoint.authorization())
            .json(&list)
            .send();
        reply.await.unwrap().json().await.unwrap()
    }
}

#[tokio::test]
async fn both_agents_get_the_account_i_connect_and_the_one_that_runs_starts_again() {
    let fixture = HostFixture::new();
    let (google, _) = google(None).await;
    let mut host = fixture.start_with_google(&google).await;
    let shown = host.snap().google;
    assert!(shown.set_up && shown.account.is_none() && !shown.signing_in);
    assert_eq!(fixture.google(), [(false, 0); 2]);

    assert_eq!(host.connect("code=good").await, StatusCode::OK);
    fixture.until_given((true, 1)).await;
    waits::until("the restart", TIMING.timeout(), || {
        fixture.fakes.pi.starts() == 2
    })
    .await;
    let shown = host.wait_ready(RuntimeKind::Pi).await.google;
    assert!(!shown.signing_in, "{shown:?}");
    assert_eq!(shown.account.unwrap().email, ME);
    assert_eq!(shown.failure, None);
    assert_eq!(host.list_mail_tools().await, json!({"google": "answered"}));
    host.shutdown().await;

    // The next start has it, before the secret store said a word and with nothing to change.
    google.lock_secrets(true);
    let next = HostFixture::new();
    std::fs::rename(&fixture.dir, &next.dir).unwrap();
    let mut host = next.start_with_google(&google).await;
    let locked = host
        .wait_snap("the locked store", |s| s.google.failure.is_some())
        .await;
    assert_eq!(locked.google.account, None);
    assert_eq!(next.google(), [(true, 0); 2]);
    assert_eq!(next.fakes.pi.starts(), 1);
    host.shutdown().await;
}

#[tokio::test]
async fn removing_the_account_waits_for_the_task_before_the_agent_starts_again() {
    let (google, refused) = google(Some(ME)).await;
    let fixture = HostFixture::new();
    let mut host = fixture.start_with_google(&google).await;
    fixture.until_given((true, 1)).await;
    waits::until("the restart", TIMING.timeout(), || {
        fixture.fakes.pi.starts() == 2
    })
    .await;
    host.wait_ready(RuntimeKind::Pi).await;

    refused.also("/revoke");
    fixture.fakes.pi.hold_turns().unwrap();
    let (chat, _hook) = host.streaming(&FX.approvals.prompt).await;
    host.send(Command::DisconnectGoogle);
    let removed = host
        .wait_snap("the removal", |s| s.google.failure.is_some())
        .await;
    assert_eq!(removed.google.account, None);
    let told = removed.google.failure.unwrap();
    assert!(
        told.contains(ME) && told.contains("could not tell Google"),
        "{told}"
    );
    assert!(!google.keeps_a_sign_in());
    let refusal = host.list_mail_tools().await["error"]["message"].to_string();
    assert!(refusal.contains("No Google account"), "{refusal}");
    let changed = || fixture.google() != [(true, 1); 2] || fixture.fakes.pi.starts() != 2;
    waits::never("a change during the task", changed).await;

    assert!(host.stop(&chat).await.cancelled);
    fixture.until_given((false, 2)).await;
    waits::until("the restart", TIMING.timeout(), || {
        fixture.fakes.pi.starts() == 3
    })
    .await;
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;

    let next = HostFixture::new();
    std::fs::rename(&fixture.dir, &next.dir).unwrap();
    let mut host = next.start_with_google(&google).await;
    assert_eq!(next.google(), [(false, 0); 2]);
    host.shutdown().await;
}

/// The agent of a task that runs has what it read of the other account, and EVY judged its steps by it.
#[tokio::test]
async fn an_account_i_connect_during_a_task_is_not_used_before_the_agent_starts_again() {
    let (google, _) = google(Some("old@example.com")).await;
    let fixture = HostFixture::new();
    let mut host = fixture.start_with_google(&google).await;
    waits::until("the restart", TIMING.timeout(), || {
        fixture.fakes.pi.starts() == 2
    })
    .await;
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(host.list_mail_tools().await, json!({"google": "answered"}));

    fixture.fakes.pi.hold_turns().unwrap();
    let (chat, _hook) = host.streaming(&FX.approvals.prompt).await;
    assert_eq!(host.connect("code=good").await, StatusCode::OK);
    let mine = |s: &HostSnapshot| s.google.account.as_ref().is_some_and(|a| a.email == ME);
    host.wait_snap("the other account", mine).await;
    let refusal = host.list_mail_tools().await["error"]["message"].to_string();
    assert!(refusal.contains("another Google account"), "{refusal}");

    assert!(host.stop(&chat).await.cancelled);
    waits::until("the restart", TIMING.timeout(), || {
        fixture.fakes.pi.starts() == 3
    })
    .await;
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(host.list_mail_tools().await, json!({"google": "answered"}));
    host.shutdown().await;
}

#[tokio::test]
async fn i_am_told_why_an_account_was_not_connected_and_can_open_the_page_again() {
    let (google, _) = google(None).await;
    let fixture = HostFixture::new();
    let mut host = fixture.start_with_google(&google).await;
    host.send(Command::ConnectGoogle);
    let opened = |event: &Event| matches!(event, Event::OpenPage(_));
    host.wait_event(opened).await;
    // I open the page again, and close the door on that one: the first says nothing.
    let status = host.connect("error=access_denied").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let ended = host
        .wait_snap("the end of the sign-in", |s| !s.google.signing_in)
        .await;
    let why = ended.google.failure.unwrap();
    assert!(why.contains("access_denied"), "{why}");
    assert_eq!(ended.google.account, None);
    host.shutdown().await;
}

#[tokio::test]
async fn the_app_shows_when_google_ends_the_sign_in() {
    let (google, refused) = google(Some(ME)).await;
    let fixture = HostFixture::new();
    let mut host = fixture.start_with_google(&google).await;
    fixture.until_given((true, 1)).await;
    waits::until("the restart", TIMING.timeout(), || {
        fixture.fakes.pi.starts() == 2
    })
    .await;
    host.wait_ready(RuntimeKind::Pi).await;
    refused.also("/token");
    host.list_mail_tools().await;
    let ended = |s: &HostSnapshot| s.google.account.as_ref().is_some_and(|a| a.signed_out);
    host.wait_snap("the signed-out account", ended).await;
    // The agents keep the servers, which say what I have to do.
    assert_eq!(fixture.google(), [(true, 1); 2]);
    host.shutdown().await;
}

#[tokio::test]
async fn an_agent_whose_profile_cannot_be_written_is_told_and_goes_on() {
    for broken in RuntimeKind::ALL {
        let (google, _) = google(None).await;
        let fixture = HostFixture::new();
        let mut host = fixture.start_with_google(&google).await;
        let agent = match broken {
            RuntimeKind::Pi => &fixture.fakes.pi,
            RuntimeKind::Hermes => &fixture.fakes.hermes,
        };
        agent.fail_next_write();
        host.connect("code=good").await;
        let told = host
            .wait_snap("the reason", |s| s.google.failure.is_some())
            .await;
        let why = told.google.failure.unwrap();
        assert!(why.contains(broken.display_name()), "{why}");
        let restarted = || fixture.fakes.pi.starts() > 1;
        if broken == RuntimeKind::Pi {
            waits::never("a restart on that profile", restarted).await;
        } else {
            waits::until("the restart", TIMING.timeout(), restarted).await;
        }
        host.shutdown().await;
    }
}

/// A copy of EVY without a Google client leaves the secret store alone.
#[tokio::test]
async fn without_a_client_there_is_nothing_to_connect() {
    let google = ScriptedGoogle::default();
    google.lock_secrets(true);
    let fixture = HostFixture::new();
    let mut host = fixture.start_with_google(&google).await;
    host.send(Command::ConnectGoogle);
    let refused = host
        .wait_snap("the reason", |s| s.google.failure.is_some())
        .await;
    assert!(!refused.google.set_up);
    let why = refused.google.failure.unwrap();
    assert!(why.contains("no Google client"), "{why}");
    host.shutdown().await;
}
