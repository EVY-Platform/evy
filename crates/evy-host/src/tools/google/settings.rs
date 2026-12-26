//! `config/google.json`: where Google answers, what EVY asks it for, and EVY's own OAuth client.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context as _, Result, ensure};
use evy_contracts::load;
use serde::Deserialize;
use url::Url;

use crate::config::timing::millis;

const GOOGLE_JSON: &str = include_str!("../../../../../config/google.json");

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
    /// The Gmail label Apple's Notes app keeps its notes under.
    pub notes_label: String,
    /// Labels `email_organize` leaves alone: deleting is `email_trash`, the others are Gmail's own.
    pub kept_labels: Vec<String>,
    pub notes_app: NotesApp,
    pub timing: Timing,
    pub limits: Limits,
}

/// An installed app's client. Google does not treat its secret as one: every copy of EVY has it.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub(crate) struct Client {
    #[serde(rename = "client_id")]
    pub id: String,
    #[serde(rename = "client_secret")]
    pub secret: String,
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
    /// Ends in `/`, as `calendar` does: paths are added below it.
    pub gmail: Url,
    pub calendar: Url,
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

/// How EVY drives Apple's Notes app.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NotesApp {
    pub program: PathBuf,
    /// What comes before the script itself.
    pub arguments: Vec<String>,
    /// What a saved permission calls the app's account `{name}`.
    pub account: String,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Timing {
    #[serde(rename = "connect_ms", deserialize_with = "millis")]
    pub connect: Duration,
    /// One tool call. Below `tools.tool_wait`, so the runtime gets EVY's own answer.
    #[serde(rename = "request_ms", deserialize_with = "millis")]
    pub request: Duration,
    /// How long the sign-in page may stay open.
    #[serde(rename = "sign_in_ms", deserialize_with = "millis")]
    pub sign_in: Duration,
    /// An access token is renewed this long before it ends.
    #[serde(rename = "refresh_margin_ms", deserialize_with = "millis")]
    pub refresh_margin: Duration,
    #[serde(rename = "notes_app_ms", deserialize_with = "millis")]
    pub notes_app: Duration,
}

#[derive(Clone, Copy, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Limits {
    /// Results of one search.
    pub results: usize,
    /// Emails one call may change.
    pub ids: usize,
    pub recipients: usize,
    /// Text of one email, note or description given to the model.
    pub text_bytes: usize,
    /// The largest answer EVY reads from Google.
    pub response_bytes: usize,
    pub notes_found: usize,
    /// How many emails, notes, calendars and events EVY remembers it listed.
    pub listed: usize,
    /// What EVY repeats of an error Google gives.
    pub error_bytes: usize,
}

impl GoogleSettings {
    fn validate(&self) -> Result<()> {
        let e = &self.endpoints;
        for url in [
            &e.authorize,
            &e.token,
            &e.revoke,
            &e.profile,
            &e.gmail,
            &e.calendar,
        ] {
            ensure!(url.scheme() == "https", "{url} is not https");
        }
        for base in [&e.gmail, &e.calendar] {
            ensure!(base.path().ends_with('/'), "{base} must end in /");
        }
        ensure!(
            self.redirect.bind.ip().is_loopback() && self.redirect.path.starts_with('/'),
            "the sign-in must come back to a path on a loopback address"
        );
        ensure!(!self.scopes.is_empty(), "no scopes");
        Ok(())
    }
}
