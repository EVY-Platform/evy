//! A sign-in as EVY keeps it, and the short-lived token Google gives for it.

use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::time::Instant;

/// One connected account, as the secret store keeps it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Account {
    /// Google's id of it, which stays when its address changes.
    pub id: String,
    pub email: String,
    pub refresh_token: String,
}

/// The entry of the secret store.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Kept {
    pub accounts: Vec<Account>,
}

/// An access token. It is only in memory.
#[derive(Clone)]
pub(super) struct Token {
    pub value: String,
    pub until: Instant,
}

impl Token {
    /// The token of an answer of Google's token endpoint.
    pub(super) fn of(answer: &Value) -> Option<Token> {
        let lasts = Duration::from_secs(answer["expires_in"].as_u64()?);
        Some(Token {
            value: answer["access_token"].as_str()?.to_owned(),
            until: Instant::now() + lasts,
        })
    }
}
