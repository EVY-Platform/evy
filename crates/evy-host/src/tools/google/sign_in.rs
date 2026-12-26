//! Google's sign-in for an installed app: its page opens in the owner's browser, which Google then
//! sends back to a loopback address with a code. Only this sign-in can use the code: it alone knows the
//! `state` and the PKCE verifier.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result, bail, ensure};
use axum::Router;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use data_encoding::BASE64URL_NOPAD;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::account::{Account, Token};
use super::http::{Body, Request, send};
use super::settings::{Client, GoogleSettings};
use crate::channel;
use crate::fresh::secret;
use crate::tools::ingress::same_secret;

/// A sign-in whose page can be opened.
pub(crate) struct SignIn {
    /// Google's page.
    pub page: Url,
    client: Client,
    redirect: String,
    verifier: String,
    code: oneshot::Receiver<Code>,
    /// Ends the loopback server.
    _stop: tokio_util::sync::DropGuard,
}

/// What the browser came back with. The answer is whether the sign-in worked, which it then shows.
struct Code {
    code: Result<String, String>,
    done: oneshot::Sender<bool>,
}

#[derive(Clone)]
struct Callback {
    state: String,
    /// Only the first code counts.
    code: Arc<Mutex<Option<oneshot::Sender<Code>>>>,
    done: String,
    failed: String,
}

impl SignIn {
    pub(super) async fn start(settings: &GoogleSettings, client: Client) -> Result<SignIn> {
        let listener = TcpListener::bind(settings.redirect.bind)
            .await
            .context("opening the address Google sends the browser back to")?;
        let redirect = format!(
            "http://{}{}",
            listener.local_addr()?,
            settings.redirect.path
        );
        let state = secret();
        let verifier = format!("{}{}", secret(), secret());
        let (sender, code) = oneshot::channel();
        let callback = Callback {
            state: state.clone(),
            code: Arc::new(Mutex::new(Some(sender))),
            done: settings.redirect.done.clone(),
            failed: settings.redirect.failed.clone(),
        };
        let router = Router::new()
            .route(&settings.redirect.path, get(came_back))
            .with_state(callback);
        let stop = CancellationToken::new();
        let stopped = stop.clone().cancelled_owned();
        tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(stopped)
                .await
        });
        let mut page = settings.endpoints.authorize.clone();
        page.query_pairs_mut()
            .append_pair("client_id", &client.id)
            .append_pair("redirect_uri", &redirect)
            .append_pair("response_type", "code")
            .append_pair("scope", &settings.scopes.join(" "))
            .append_pair("state", &state)
            .append_pair("code_challenge", &challenge(&verifier))
            .append_pair("code_challenge_method", "S256")
            // A refresh token, also for an account that was connected before.
            .append_pair("access_type", "offline")
            .append_pair("prompt", "consent select_account");
        Ok(SignIn {
            page,
            client,
            redirect,
            verifier,
            code,
            _stop: stop.drop_guard(),
        })
    }

    /// Waits for the browser and exchanges its code. `keep` then saves the account, before the browser
    /// says that it is connected.
    pub(super) async fn finish<T, K: Future<Output = Result<T>>>(
        mut self,
        http: &reqwest::Client,
        settings: &GoogleSettings,
        keep: impl FnOnce(Account, Token) -> K,
    ) -> Result<T> {
        let came = tokio::time::timeout(settings.timing.sign_in, &mut self.code).await;
        let Code { code, done } = came
            .context("nobody finished the sign-in page in time")?
            .context("the sign-in was closed")?;
        let connected = async {
            let code = match code {
                Ok(code) => code,
                Err(why) => bail!("Google did not connect the account: {why}"),
            };
            let (account, token) = self.exchange(http, settings, code).await?;
            keep(account, token).await
        }
        .await;
        channel::answer(done, connected.is_ok());
        connected
    }

    async fn exchange(
        &self,
        http: &reqwest::Client,
        settings: &GoogleSettings,
        code: String,
    ) -> Result<(Account, Token)> {
        let deadline = Instant::now() + settings.timing.request;
        let mut request = Request::new(reqwest::Method::POST, settings.endpoints.token.clone());
        request.body = Body::Form(vec![
            ("client_id", self.client.id.clone()),
            ("client_secret", self.client.secret.clone()),
            ("code", code),
            ("code_verifier", self.verifier.clone()),
            ("grant_type", "authorization_code".to_owned()),
            ("redirect_uri", self.redirect.clone()),
        ]);
        let (status, answer) = asked(http, &request, None, deadline).await?;
        ensure!(
            status.is_success(),
            "Google refused the sign-in: {}",
            answer["error"].as_str().unwrap_or("no reason")
        );
        let granted: Vec<&str> = (answer["scope"].as_str().unwrap_or_default())
            .split(' ')
            .collect();
        // Google writes the short scopes, `openid` and `email`, in its own way.
        let missing = (settings.scopes.iter())
            .any(|scope| scope.starts_with("https:") && !granted.contains(&scope.as_str()));
        ensure!(
            !missing,
            "not every permission EVY asked for was ticked on Google's page"
        );
        let refresh_token = answer["refresh_token"]
            .as_str()
            .context("Google gave no lasting sign-in")?;
        let token = Token::of(&answer).context("Google gave no access")?;

        let profile = Request::get(settings.endpoints.profile.clone());
        let (status, profile) = asked(http, &profile, Some(&token.value), deadline).await?;
        ensure!(
            status.is_success(),
            "Google did not say which account this is"
        );
        let text = |name: &str| profile[name].as_str().filter(|text| !text.is_empty());
        let account = Account {
            id: text("sub").context("the account has no id")?.to_owned(),
            email: (text("email").context("the account has no address")?).to_ascii_lowercase(),
            refresh_token: refresh_token.to_owned(),
        };
        Ok((account, token))
    }
}

async fn asked(
    http: &reqwest::Client,
    request: &Request,
    token: Option<&str>,
    deadline: Instant,
) -> Result<(StatusCode, Value)> {
    let answer = send(http, request, token, deadline).await;
    answer.map_err(|failure| anyhow::anyhow!(failure.text))
}

fn challenge(verifier: &str) -> String {
    BASE64URL_NOPAD.encode(&Sha256::digest(verifier.as_bytes()))
}

async fn came_back(
    State(callback): State<Callback>,
    Query(query): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    // Any page can open this address. Only Google's knows the state.
    let state = query.get("state").map_or("", String::as_str);
    if !same_secret(state, &callback.state) {
        return (StatusCode::BAD_REQUEST, callback.failed);
    }
    let code = match query.get("code") {
        Some(code) => Ok(code.clone()),
        None => Err(query.get("error").cloned().unwrap_or_default()),
    };
    let (done, connected) = oneshot::channel();
    let waiting = callback.code.lock().expect("sign-in lock").take();
    let sent = waiting.is_some_and(|waiting| waiting.send(Code { code, done }).is_ok());
    if sent && connected.await == Ok(true) {
        (StatusCode::OK, callback.done)
    } else {
        (StatusCode::BAD_REQUEST, callback.failed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example of RFC 7636, appendix B.
    #[test]
    fn the_challenge_is_the_hash_of_the_verifier() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }
}
