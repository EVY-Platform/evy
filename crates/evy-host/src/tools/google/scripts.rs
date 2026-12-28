//! Google for tests: a sign-in kept in memory, and a server of the test's own in Google's place.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use axum::Router;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use url::Url;

use super::Google;
use super::account::Account;
use super::keychain::Secrets;
use crate::config::google::{Client, GOOGLE, GoogleSettings};

/// A secret store in memory. A clone is the same store.
#[derive(Clone, Default)]
pub(super) struct Memory(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    secret: Option<Vec<u8>>,
    locked: bool,
    /// How often it was asked for the secret.
    reads: usize,
}

impl Memory {
    pub(super) fn secret(&self) -> Option<Vec<u8>> {
        self.0.lock().expect("secrets lock").secret.clone()
    }

    #[cfg(test)]
    pub(super) fn reads(&self) -> usize {
        self.0.lock().expect("secrets lock").reads
    }

    fn lock(&self, locked: bool) {
        self.0.lock().expect("secrets lock").locked = locked;
    }

    /// `change`s what is kept, unless it is locked.
    fn with<T>(&self, change: impl FnOnce(&mut Option<Vec<u8>>) -> T) -> Result<T> {
        let mut inner = self.0.lock().expect("secrets lock");
        if inner.locked {
            bail!("the keyring is locked");
        }
        Ok(change(&mut inner.secret))
    }
}

impl Secrets for Memory {
    fn read(&self) -> BoxFuture<'_, Result<Option<Vec<u8>>>> {
        self.0.lock().expect("secrets lock").reads += 1;
        Box::pin(async { self.with(|secret| secret.clone()) })
    }

    fn write(&self, secret: Vec<u8>) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { self.with(|kept| *kept = Some(secret)) })
    }

    fn delete(&self) -> BoxFuture<'_, Result<()>> {
        Box::pin(async { self.with(|secret| *secret = None) })
    }
}

/// What a test's Google is like. The default has no client, no account and no server. A clone has the
/// same secret store.
#[derive(Clone, Default)]
pub struct ScriptedGoogle {
    /// Answers for every address of Google's: the token endpoint is `token` below it, and so on, and
    /// each MCP server is its name.
    server: Option<Url>,
    pub(super) secrets: Memory,
}

impl std::fmt::Debug for ScriptedGoogle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptedGoogle").finish_non_exhaustive()
    }
}

impl ScriptedGoogle {
    /// `router` in Google's place, with `account` connected.
    ///
    /// # Panics
    ///
    /// When it cannot listen on this computer.
    pub async fn serve(router: Router, account: Option<&str>) -> ScriptedGoogle {
        let listener = tokio::net::TcpListener::bind(GOOGLE.redirect.bind).await;
        let listener = listener.expect("an address of this computer");
        let at: SocketAddr = listener.local_addr().expect("the address it listens on");
        tokio::spawn(async move { axum::serve(listener, router).await });
        let google = ScriptedGoogle {
            server: Some(format!("http://{at}/").parse().expect("an address")),
            ..ScriptedGoogle::default()
        };
        if let Some(email) = account {
            google.keep(email);
        }
        google
    }

    /// Connects `email`, whose refresh token is the address too, before the service reads the store.
    fn keep(&self, email: &str) {
        let account = Account {
            id: format!("id of {email}"),
            email: email.to_owned(),
            refresh_token: email.to_owned(),
        };
        let secret = serde_json::to_vec(&account).expect("a sign-in is JSON");
        (self.secrets.with(|kept| *kept = Some(secret))).expect("a store that is open");
    }

    /// What Google's token endpoint answers to a sign-in to which I allowed everything EVY asks for.
    pub fn token_answer() -> Value {
        json!({
            "access_token": "token",
            "expires_in": 3600,
            "refresh_token": "lasting",
            "scope": GOOGLE.scopes.join(" "),
        })
    }

    /// Where Google's `page` sends the browser back to with `answer`, and with `state` in place of the
    /// page's own.
    ///
    /// # Panics
    ///
    /// When it is no page of a sign-in.
    pub fn callback_url(page: &Url, answer: &str, state: Option<&str>) -> String {
        let asked = |name: &str| {
            let mut pairs = page.query_pairs();
            let found = pairs.find_map(|(key, value)| (key == name).then(|| value.into_owned()));
            found.unwrap_or_else(|| panic!("the page has no {name}"))
        };
        let state = state.map_or_else(|| asked("state"), str::to_owned);
        format!("{}?state={state}&{answer}", asked("redirect_uri"))
    }

    /// From now on the secret store answers nothing, or it does again.
    pub fn lock_secrets(&self, locked: bool) {
        self.secrets.lock(locked);
    }

    /// Whether the secret store has a sign-in.
    pub fn keeps_a_sign_in(&self) -> bool {
        self.secrets.secret().is_some()
    }

    pub(super) fn settings(&self) -> GoogleSettings {
        let mut settings = GOOGLE.clone();
        if let Some(server) = &self.server {
            let at = |path: &str| server.join(path).expect("a path of the test's server");
            let endpoints = &mut settings.endpoints;
            endpoints.authorize = at("authorize");
            endpoints.token = at("token");
            endpoints.revoke = at("revoke");
            endpoints.profile = at("profile");
            for (name, server) in &mut settings.servers {
                server.url = at(name);
            }
            settings.client = Some(Client {
                id: "client".to_owned(),
                secret: "secret".to_owned(),
            });
        }
        settings
    }

    /// The service, which has yet to read its sign-in.
    pub(crate) fn service(&self) -> Arc<Google> {
        self.service_with(self.settings())
    }

    pub(super) fn service_with(&self, settings: GoogleSettings) -> Arc<Google> {
        let google = Google::new(settings, Arc::new(self.secrets.clone()));
        Arc::new(google.expect("a client for the test's server"))
    }
}
