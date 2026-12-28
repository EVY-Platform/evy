//! The service against a server that answers as a test says and keeps what it was asked.

mod forward;

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::response::{IntoResponse as _, Response};
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::scripts::ScriptedGoogle;
use super::{Google, NotRead, Revocation};

const ME: &str = "me@example.com";

#[derive(Clone, Debug)]
struct Asked {
    /// The method and the path with its query.
    what: String,
    headers: HeaderMap,
    body: Bytes,
}

impl Asked {
    fn field(&self, name: &str) -> Option<String> {
        (url::form_urlencoded::parse(&self.body))
            .find(|(field, _)| field == name)
            .map(|(_, value)| value.into_owned())
    }

    fn header(&self, name: &str) -> Option<&str> {
        Some(self.headers.get(name)?.to_str().unwrap())
    }
}

/// The answer to the next request whose method and path start with the text.
type Script = (&'static str, BoxFuture<'static, Response>);

fn does(what: &'static str, answer: impl Future<Output = Response> + Send + 'static) -> Script {
    (what, Box::pin(answer))
}

fn says(what: &'static str, status: u16, body: impl std::fmt::Display) -> Script {
    let answer = (StatusCode::from_u16(status).unwrap(), body.to_string());
    does(what, async { answer.into_response() })
}

fn renews(token: &str) -> Script {
    let answer = json!({"access_token": token, "expires_in": 3600});
    says("POST /token", 200, answer)
}

#[derive(Clone, Default)]
struct Server {
    asked: Arc<Mutex<Vec<Asked>>>,
    answers: Arc<Mutex<VecDeque<Script>>>,
}

async fn answer(
    State(server): State<Server>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let what = format!("{method} {uri}");
    server.asked.lock().unwrap().push(Asked {
        what: what.clone(),
        headers,
        body,
    });
    let script = {
        let mut answers = server.answers.lock().unwrap();
        let at = (answers.iter()).position(|(start, _)| what.starts_with(start));
        at.and_then(|at| answers.remove(at))
    };
    match script {
        Some((_, answer)) => answer.await,
        None => (StatusCode::IM_A_TEAPOT, what).into_response(),
    }
}

impl Server {
    fn will(&self, answers: impl IntoIterator<Item = Script>) {
        self.answers.lock().unwrap().extend(answers);
    }

    /// What was asked since the last call.
    fn asked(&self) -> Vec<Asked> {
        std::mem::take(&mut *self.asked.lock().unwrap())
    }

    fn whats(&self) -> Vec<String> {
        self.asked().into_iter().map(|asked| asked.what).collect()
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
    let script = ScriptedGoogle::serve(router, Some(ME)).await;
    let google = script.service();
    google.load().await;
    Fixture {
        server,
        google,
        script,
    }
}

fn email(google: &Google) -> Option<String> {
    google.shown().account.map(|account| account.email)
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

impl Fixture {
    /// Google's answers to a sign-in of the account `id`, whose address is `email`.
    fn signs_in(&self, scopes: &str, id: &str, email: &str) {
        let token = json!({
            "access_token": "first", "expires_in": 3600, "refresh_token": "lasting", "scope": scopes,
        });
        let profile = json!({"sub": id, "email": email});
        (self.server).will([
            says("POST /token", 200, token),
            says("GET /profile", 200, profile),
        ]);
    }

    fn scopes(&self) -> String {
        self.script.settings().scopes.join(" ")
    }

    /// Signs in and comes back from the page with a code.
    async fn sign_in(&self) -> (anyhow::Result<Revocation>, (StatusCode, String)) {
        let sign_in = self.google.sign_in().await.unwrap();
        let page = sign_in.page.clone();
        let stop = CancellationToken::new();
        let back = async {
            // Another page cannot end the sign-in.
            let (status, _) = come_back(&page, "code=evil", Some("guess")).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            come_back(&page, "code=good", None).await
        };
        tokio::join!(self.google.finish(sign_in, &stop), back)
    }
}

#[tokio::test]
async fn a_sign_in_takes_the_place_of_the_account_and_is_kept_in_the_secret_store() {
    let f = connected().await;
    f.signs_in(&f.scopes(), "42", "Work@Example.com");
    f.server.will([says("POST /revoke", 200, "")]);
    let (left, (status, said)) = f.sign_in().await;
    assert_eq!(left.unwrap(), Revocation::Ended);
    assert_eq!(status, StatusCode::OK);
    assert_eq!(said, f.script.settings().redirect.done);
    let [exchange, _, revoke] = &f.server.asked()[..] else {
        panic!("a code, whose account it is, and the end of the other one");
    };
    assert_eq!(exchange.field("code").as_deref(), Some("good"));
    assert!((43..=128).contains(&exchange.field("code_verifier").unwrap().len()));
    assert_eq!(revoke.field("token").as_deref(), Some(ME));

    // The next start has it too.
    let kept = String::from_utf8(f.script.secrets.secret().unwrap()).unwrap();
    assert!(
        kept.contains("lasting") && !kept.contains("first") && !kept.contains(ME),
        "{kept}"
    );
    let again = f.script.service();
    assert_eq!(email(&again), None);
    again.load().await;
    assert_eq!(email(&again).as_deref(), Some("work@example.com"));
}

/// Google ends every sign-in of an account when one is ended.
#[tokio::test]
async fn connecting_the_same_account_again_does_not_end_its_sign_in() {
    let f = connected().await;
    f.signs_in(&f.scopes(), &format!("id of {ME}"), "moved@example.com");
    assert_eq!(f.sign_in().await.0.unwrap(), Revocation::Ended);
    assert_eq!(email(&f.google).as_deref(), Some("moved@example.com"));
    assert_eq!(f.server.whats(), ["POST /token", "GET /profile"]);
}

#[tokio::test]
async fn a_sign_in_that_gives_too_little_changes_nothing() {
    let f = connected().await;
    f.signs_in("openid", "42", "work@example.com");
    let (connected, (status, said)) = f.sign_in().await;
    let failed = connected.unwrap_err().to_string();
    assert!(failed.contains("not every permission"), "{failed}");
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(said, f.script.settings().redirect.failed);
    assert_eq!(email(&f.google).as_deref(), Some(ME));
}

#[tokio::test]
async fn a_sign_in_nobody_finishes_ends() {
    let f = connected().await;
    let mut settings = f.script.settings();
    settings.timing.sign_in = Duration::ZERO;
    let google = f.script.service_with(settings);
    let stop = CancellationToken::new();
    let sign_in = google.sign_in().await.unwrap();
    assert!(google.finish(sign_in, &stop).await.is_err());

    let sign_in = f.google.sign_in().await.unwrap();
    stop.cancel();
    assert!(f.google.finish(sign_in, &stop).await.is_err());
}

#[tokio::test]
async fn without_a_secret_store_no_account_can_be_connected() {
    let f = connected().await;
    let google = f.script.service();
    f.script.lock_secrets(true);
    google.load().await;
    assert!(google.shown().failure.unwrap().contains("locked"));
    assert_eq!(google.usable(), Err(NotRead));
    assert!(google.sign_in().await.is_err());
    // It is read again once I unlocked it.
    f.script.lock_secrets(false);
    google.sign_in().await.unwrap();
    assert_eq!(google.shown().failure, None);
    assert_eq!(google.usable(), Ok(Some(ME.to_owned())));
}

#[tokio::test]
async fn a_removed_account_is_gone_here_even_when_google_does_not_end_it() {
    let f = connected().await;
    f.script.lock_secrets(true);
    assert!(f.google.disconnect().await.is_err());
    assert_eq!(email(&f.google).as_deref(), Some(ME));
    assert!(f.server.asked().is_empty());

    f.script.lock_secrets(false);
    f.server.will([says("POST /revoke", 503, "")]);
    let left = f.google.disconnect().await.unwrap();
    assert_eq!(left, Revocation::StillAtGoogle(ME.to_owned()));
    assert_eq!(f.server.asked()[0].field("token").as_deref(), Some(ME));
    assert_eq!(f.google.usable(), Ok(None));
    assert!(!f.script.keeps_a_sign_in());
}

/// The file Google's console gives, whose content no error repeats.
#[test]
fn a_client_is_read_from_googles_file() {
    use crate::config::google::Client;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("client.json");
    let write = |content: Value| std::fs::write(&file, content.to_string()).unwrap();
    write(json!({"installed": {"client_id": "i", "client_secret": "s", "project_id": "p"}}));
    let want = Client {
        id: "i".to_owned(),
        secret: "s".to_owned(),
    };
    assert_eq!(Client::from_file(&file).unwrap(), want);
    write(json!({"web": {"client_id": "i", "client_secret": "hidden"}}));
    let error = format!("{:#}", Client::from_file(&file).unwrap_err());
    assert!(error.contains("no desktop client file"), "{error}");
    assert!(!error.contains("hidden"), "{error}");
}
