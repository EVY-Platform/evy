//! The owner's accounts as the app shows them.

use serde::Serialize;

/// The Google account, and how connecting one goes.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize)]
pub struct GoogleAccounts {
    /// This copy of EVY has a Google client, so an account can be connected.
    pub set_up: bool,
    pub account: Option<GoogleAccount>,
    /// A sign-in is under way.
    pub signing_in: bool,
    /// Why the last sign-in or removal failed, or why the account cannot be read.
    pub failure: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GoogleAccount {
    pub email: String,
    /// Google ended the sign-in: the account must be connected again.
    pub signed_out: bool,
}
