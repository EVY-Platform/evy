//! What the engine keeps of my Google account: the service, the sign-in under way, what the agents were
//! given and what the app is told.

use std::sync::Arc;

use anyhow::Result;
use evy_contracts::accounts::GoogleAccounts;
use tokio_util::sync::DropGuard;
use url::Url;

use super::parts::EngineParts;
use crate::store::{Store, settings_keys};
use crate::tools::google::{Google, Revocation};

pub(super) struct Accounts {
    pub google: Arc<Google>,
    pub signing_in: Option<SigningIn>,
    /// The address of the account whose servers the agents have. It is saved, so that a launch does not
    /// wait for the secret store, which may ask me first.
    pub given: Option<String>,
    /// What went wrong last.
    pub failure: Option<String>,
}

/// The sign-in under way.
pub(super) struct SigningIn {
    pub op: u64,
    /// Ends the wait for me to come back from Google's page, and nothing after it.
    pub _wait: DropGuard,
}

pub(super) enum AccountsMsg {
    /// The secret store was read after all, or Google ended the sign-in.
    Changed,
    /// The secret store was asked as the engine started. `failure`: why it did not answer.
    Read {
        failure: Option<String>,
    },
    PageReady {
        op: u64,
        page: Url,
    },
    /// What became of the account before it.
    SignedIn {
        op: u64,
        result: Result<Revocation, String>,
    },
    /// `Err`: EVY still has the account.
    Removed(Result<Revocation, String>),
}

impl Accounts {
    /// The agents have what the last run gave them, until the secret store says otherwise.
    pub(super) fn open(parts: &EngineParts, store: &Store) -> Result<Accounts> {
        let given = store.get_setting(settings_keys::google_account())?;
        for adapter in parts.adapters.values() {
            adapter.use_google(given.is_some());
        }
        Ok(Accounts {
            google: parts.google(),
            signing_in: None,
            given,
            failure: None,
        })
    }

    pub(super) fn shown(&self) -> GoogleAccounts {
        let shown = self.google.shown();
        GoogleAccounts {
            signing_in: self.signing_in.is_some(),
            failure: shown.failure.or_else(|| self.failure.clone()),
            ..shown
        }
    }
}
