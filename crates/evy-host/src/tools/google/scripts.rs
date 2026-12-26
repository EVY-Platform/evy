//! Google accounts for tests: sign-ins kept in memory, and a server of the test's own in Google's place.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Result, bail};
use axum::Router;
use futures::future::BoxFuture;
use url::Url;

use super::Google;
use super::account::{Account, Kept};
use super::keychain::Secrets;
use super::settings::{Client, GOOGLE, GoogleSettings};

/// A secret store in memory. A clone is the same store.
#[derive(Clone, Default)]
pub(crate) struct Memory(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    secret: Option<Vec<u8>>,
    locked: bool,
}

#[cfg(test)]
impl Memory {
    pub(crate) fn secret(&self) -> Option<Vec<u8>> {
        self.0.lock().expect("secrets lock").secret.clone()
    }

    pub(crate) fn lock(&self, locked: bool) {
        self.0.lock().expect("secrets lock").locked = locked;
    }
}

impl Secrets for Memory {
    fn read(&self) -> BoxFuture<'_, Result<Option<Vec<u8>>>> {
        Box::pin(async {
            let inner = self.0.lock().expect("secrets lock");
            if inner.locked {
                bail!("the keyring is locked");
            }
            Ok(inner.secret.clone())
        })
    }

    fn write(&self, secret: Vec<u8>) -> BoxFuture<'_, Result<()>> {
        Box::pin(async {
            let mut inner = self.0.lock().expect("secrets lock");
            if inner.locked {
                bail!("the keyring is locked");
            }
            inner.secret = Some(secret);
            Ok(())
        })
    }
}

/// What a test's Google is like. The default has no client, no account and no server.
#[derive(Clone, Default)]
pub struct ScriptedGoogle {
    /// Answers for every address of Google's: the token endpoint is `token` below it, and so on.
    pub(crate) server: Option<Url>,
    /// The addresses connected from the start. The refresh token of each is its address.
    pub(crate) accounts: Vec<String>,
    /// Runs in place of `osascript`.
    pub notes_app: Option<PathBuf>,
    pub(crate) secrets: Memory,
}

impl std::fmt::Debug for ScriptedGoogle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ScriptedGoogle").finish_non_exhaustive()
    }
}

impl ScriptedGoogle {
    /// `router` in Google's place, with `accounts` connected.
    ///
    /// # Panics
    ///
    /// When it cannot listen on this computer.
    pub async fn serve(router: Router, accounts: &[&str]) -> ScriptedGoogle {
        let listener = tokio::net::TcpListener::bind(GOOGLE.redirect.bind).await;
        let listener = listener.expect("an address of this computer");
        let at = listener.local_addr().expect("the address it listens on");
        tokio::spawn(async move { axum::serve(listener, router).await });
        ScriptedGoogle::at(at, accounts)
    }

    /// Nobody answers in Google's place.
    #[cfg(test)]
    pub(crate) fn silent(accounts: &[&str]) -> ScriptedGoogle {
        ScriptedGoogle::at(GOOGLE.redirect.bind, accounts)
    }

    fn at(server: SocketAddr, accounts: &[&str]) -> ScriptedGoogle {
        ScriptedGoogle {
            server: Some(format!("http://{server}/").parse().expect("an address")),
            accounts: accounts.iter().map(ToString::to_string).collect(),
            ..ScriptedGoogle::default()
        }
    }

    pub(crate) fn settings(&self) -> GoogleSettings {
        let mut settings = GOOGLE.clone();
        if let Some(server) = &self.server {
            let at = |path: &str| server.join(path).expect("a path of the test's server");
            let endpoints = &mut settings.endpoints;
            endpoints.authorize = at("authorize");
            endpoints.token = at("token");
            endpoints.revoke = at("revoke");
            endpoints.profile = at("profile");
            endpoints.gmail = at("gmail/");
            endpoints.calendar = at("calendar/");
            settings.client = Some(Client {
                id: "client".to_owned(),
                secret: "secret".to_owned(),
            });
        }
        if let Some(program) = &self.notes_app {
            settings.notes_app.program.clone_from(program);
            settings.notes_app.arguments.clear();
        }
        settings
    }

    /// The service, which has yet to read its sign-ins.
    pub(crate) fn service(&self) -> Arc<Google> {
        self.service_with(self.settings())
    }

    pub(crate) fn service_with(&self, settings: GoogleSettings) -> Arc<Google> {
        if !self.accounts.is_empty() {
            let accounts = (self.accounts.iter()).map(|email| Account {
                id: format!("id of {email}"),
                email: email.clone(),
                refresh_token: email.clone(),
            });
            let kept = Kept {
                accounts: accounts.collect(),
            };
            let secret = serde_json::to_vec(&kept).expect("sign-ins are JSON");
            self.secrets.0.lock().expect("secrets lock").secret = Some(secret);
        }
        let google = Google::new(settings, Arc::new(self.secrets.clone()));
        Arc::new(google.expect("a client for the test's server"))
    }
}
