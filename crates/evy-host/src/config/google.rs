//! `config/google.json`: how the owner's Google account is connected, EVY's own OAuth client, and
//! Google's MCP servers with the tools of each that the agents get.

use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use evy_contracts::load;
use serde::Deserialize;
use url::Url;

use super::timing::millis;

const GOOGLE_JSON: &str = include_str!("../../../../config/google.json");

pub(crate) static GOOGLE: LazyLock<GoogleSettings> = LazyLock::new(|| {
    load(
        ("config/google.json", GOOGLE_JSON),
        GoogleSettings::validate,
    )
});

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GoogleSettings {
    /// EVY's OAuth client. `None` until the owner of EVY registered one: nobody can sign in.
    pub client: Option<Client>,
    pub endpoints: Endpoints,
    pub scopes: Vec<String>,
    pub redirect: Redirect,
    pub keychain: KeychainEntry,
    /// The version of MCP in which Google's servers ask their questions.
    pub protocol: String,
    /// By the name each has in the agents' profiles, and in EVY's address for it.
    pub servers: BTreeMap<String, Server>,
    pub timing: Timing,
    pub limits: Limits,
}

/// An installed app's client. Google does not treat its secret as one: every copy of EVY has it.
#[derive(Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Client {
    #[serde(rename = "client_id")]
    pub id: String,
    #[serde(rename = "client_secret")]
    pub secret: String,
}

impl fmt::Debug for Client {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (f.debug_struct("Client").field("id", &self.id)).finish_non_exhaustive()
    }
}

/// The file Google's console gives for a desktop client.
#[derive(Deserialize)]
struct ClientFile {
    installed: Client,
}

impl Client {
    pub(crate) fn from_file(path: &Path) -> Result<Client> {
        let read = || -> Result<Client> {
            let text = std::fs::read_to_string(path)?;
            // Its content stays out of the error.
            let file = serde_json::from_str::<ClientFile>(&text);
            let file = file.ok().context("it is no desktop client file")?;
            Ok(file.installed)
        };
        read().with_context(|| format!("reading the Google client in {}", path.display()))
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Endpoints {
    pub authorize: Url,
    pub token: Url,
    pub revoke: Url,
    pub profile: Url,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Redirect {
    /// The loopback address Google sends the browser back to, with a port of the system's choice.
    pub bind: std::net::SocketAddr,
    pub path: String,
    /// What the browser then shows.
    pub done: String,
    pub failed: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct KeychainEntry {
    pub service: String,
    pub entry: String,
}

/// One of Google's MCP servers.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Server {
    pub url: Url,
    /// Those the model sees.
    pub tools: Vec<String>,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Timing {
    #[serde(rename = "connect_ms", deserialize_with = "millis")]
    pub connect: Duration,
    /// One request of EVY's own about the sign-in.
    #[serde(rename = "request_ms", deserialize_with = "millis")]
    pub request: Duration,
    /// How long one of Google's MCP servers may take to begin its reply.
    #[serde(rename = "reply_ms", deserialize_with = "millis")]
    pub reply: Duration,
    /// How long the sign-in page may stay open.
    #[serde(rename = "sign_in_ms", deserialize_with = "millis")]
    pub sign_in: Duration,
    /// An access token is renewed this long before it ends.
    #[serde(rename = "refresh_margin_ms", deserialize_with = "millis")]
    pub refresh_margin: Duration,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Limits {
    /// The largest answer about the sign-in that EVY reads.
    pub response_bytes: usize,
    /// How much EVY repeats of the reason Google gave for a refusal.
    pub reason_bytes: usize,
}

impl GoogleSettings {
    fn validate(&self) -> Result<()> {
        let e = &self.endpoints;
        let servers = self.servers.values().map(|server| &server.url);
        for url in [&e.authorize, &e.token, &e.revoke, &e.profile]
            .into_iter()
            .chain(servers)
        {
            ensure!(url.scheme() == "https", "{url} is not https");
        }
        ensure!(
            self.redirect.bind.ip().is_loopback() && self.redirect.path.starts_with('/'),
            "the sign-in must come back to a path on a loopback address"
        );
        ensure!(!self.scopes.is_empty(), "no scopes");
        for (name, server) in &self.servers {
            let plain = |c: char| c.is_ascii_lowercase() || c == '-';
            ensure!(
                !name.is_empty() && name.chars().all(plain),
                "{name:?} is no part of an address"
            );
            ensure!(!server.tools.is_empty(), "{name} has no tools");
        }
        Ok(())
    }
}
