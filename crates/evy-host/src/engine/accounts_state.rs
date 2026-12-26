//! What the engine keeps of my accounts: the service, the sign-in whose page is open and what the app is
//! told of both.

use std::sync::Arc;

use evy_contracts::accounts::GoogleAccounts;
use serde_json::Value;
use tokio::sync::oneshot;
use url::Url;

use super::turn_state::AbortOnDrop;
use crate::tools::google::{Connected, Google};

pub(super) struct Accounts {
    pub google: Arc<Google>,
    pub signing_in: Option<SigningIn>,
    /// Why the last sign-in or removal failed.
    pub failure: Option<String>,
}

/// The sign-in whose page is open.
pub(super) struct SigningIn {
    pub op: u64,
    /// Where to say how it ended, when it was asked for in a chat.
    pub asked: Option<Asked>,
    pub _task: AbortOnDrop,
}

/// A chat that asked for a sign-in.
pub(super) struct Asked {
    pub conversation: String,
    /// The tool call, until the page is open.
    pub reply: Option<oneshot::Sender<Result<Value, String>>>,
}

pub(super) enum AccountsMsg {
    /// The secret store was read, or a call changed what the app shows.
    Changed,
    PageReady {
        op: u64,
        page: Url,
    },
    SignedIn {
        op: u64,
        result: Result<Connected, String>,
    },
    Removed {
        email: String,
        /// Whether Google ended the sign-in too. `Err`: EVY still has the account.
        result: Result<bool, String>,
    },
    /// The change of the allowed call `key` may have been made.
    Unsure {
        key: String,
    },
}

impl Accounts {
    pub(super) fn new(google: Arc<Google>) -> Accounts {
        Accounts {
            google,
            signing_in: None,
            failure: None,
        }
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
