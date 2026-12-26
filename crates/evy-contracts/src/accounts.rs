//! The tools of the owner's accounts (`config/contracts/accounts.json`): email and calendar of a
//! Google account, and Apple's notes. EVY's own MCP server lists them beside the schedule tools.

use std::sync::LazyLock;

use anyhow::Result;
use serde::{Deserialize, Serialize};

use crate::{each_bound_once, load};

const ACCOUNTS_JSON: &str = include_str!("../../../config/contracts/accounts.json");

pub static ACCOUNTS: LazyLock<AccountsContract> = LazyLock::new(|| {
    load(
        ("config/contracts/accounts.json", ACCOUNTS_JSON),
        AccountsContract::validate,
    )
});

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountsContract {
    pub tools: Vec<AccountTool>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountTool {
    pub name: String,
    pub description: String,
    pub action: AccountAction,
    /// It drives an app that only a Mac has, so no other computer lists it.
    #[serde(default)]
    pub mac_only: bool,
    pub input_schema: serde_json::Value,
}

crate::wire_enum! {
    /// What an account tool does. Each is declared exactly once in `accounts.json`.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
    pub enum AccountAction {
        Accounts => "accounts",
        Connect => "connect",
        EmailSearch => "email_search",
        EmailRead => "email_read",
        EmailDraft => "email_draft",
        EmailSend => "email_send",
        EmailOrganize => "email_organize",
        EmailTrash => "email_trash",
        CalendarList => "calendar_list",
        CalendarEvents => "calendar_events",
        CalendarCreate => "calendar_create",
        CalendarUpdate => "calendar_update",
        CalendarDelete => "calendar_delete",
        CalendarRespond => "calendar_respond",
        NotesSearch => "notes_search",
        NotesRead => "notes_read",
        NotesAppAccounts => "notes_app_accounts",
        NotesAppFind => "notes_app_find",
        NotesAppRead => "notes_app_read",
        NotesCreate => "notes_create",
        NotesAppend => "notes_append",
    }
}

impl AccountAction {
    /// It touches no account's content, so it runs without a question, as the schedule tools do.
    pub fn is_own(self) -> bool {
        matches!(
            self,
            AccountAction::Accounts | AccountAction::Connect | AccountAction::NotesAppAccounts
        )
    }
}

/// The Google accounts EVY can use.
#[derive(Clone, Debug, PartialEq, Eq, Default, Serialize)]
pub struct GoogleAccounts {
    /// This copy of EVY has a Google client, so an account can be connected.
    pub set_up: bool,
    pub accounts: Vec<GoogleAccount>,
    /// Google's page is open.
    pub signing_in: bool,
    /// Why the last sign-in or removal failed, or why the sign-ins cannot be read.
    pub failure: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GoogleAccount {
    pub email: String,
    /// Google ended the sign-in: the account must be connected again.
    pub signed_out: bool,
}

impl AccountsContract {
    /// The tools this computer has.
    pub fn here(&self) -> impl Iterator<Item = &AccountTool> {
        (self.tools.iter()).filter(|tool| cfg!(target_os = "macos") || !tool.mac_only)
    }

    pub fn tool(&self, name: &str) -> Option<&AccountTool> {
        self.here().find(|tool| tool.name == name)
    }

    fn validate(&self) -> Result<()> {
        let tools = self.tools.iter();
        each_bound_once(
            tools.map(|tool| (tool.name.as_str(), tool.action, &tool.input_schema)),
            &AccountAction::ALL,
        )
    }
}
