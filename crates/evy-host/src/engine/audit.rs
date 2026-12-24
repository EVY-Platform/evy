//! The audit history's rows and the words the permission store writes. A row holds classes only:
//! see [`Row`].

use anyhow::{Context, anyhow};
use evy_contracts::{Denial, wire_name};
use rusqlite::{Connection, params};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::api::AuditOutcome;
use crate::engine::policy::table::{CheckSource, Kind, Reason};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Source {
    OwnerRequest,
    /// The owner's answer to a question.
    Prompt,
    Grant,
    Policy,
    Recovery,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Code {
    UnknownOperation,
    UnknownGrant,
    /// A high-risk approval is never remembered.
    HighRisk,
    InvalidGrant,
    GrantMismatch,
    /// The authority cannot apply: a repeated kind, or an owner request on a scheduled run.
    InvalidAuthority,
    AuthorityExpired,
    GrantRevoked,
    AccountDisconnected,
    AlreadyDispatched,
    Cancelled,
    /// The outcome is already recorded.
    NotRecordable,
    Restart,
}

/// Why a check was asked or denied: a rule of the decision table, the store's refusal to record
/// the operation, or a reason of EVY's own. The audit and the hook's answer both use its word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuditReason {
    Policy(Reason),
    Store(Code),
    /// Refused before any rule, or closed without one.
    Refused(Denial),
}

impl AuditReason {
    pub(crate) fn word(self) -> String {
        match self {
            AuditReason::Policy(reason) => word(&reason),
            AuditReason::Store(code) => word(&code),
            AuditReason::Refused(denial) => denial.as_str().to_owned(),
        }
    }
}

impl From<Reason> for AuditReason {
    fn from(reason: Reason) -> AuditReason {
        AuditReason::Policy(reason)
    }
}

impl From<Code> for AuditReason {
    fn from(code: Code) -> AuditReason {
        AuditReason::Store(code)
    }
}

impl From<Denial> for AuditReason {
    fn from(denial: Denial) -> AuditReason {
        AuditReason::Refused(denial)
    }
}

/// One decision, automatic or the owner's, or one observed outcome: when, which operation and turn
/// (opaque ids), which kind and category, where the decision came from, a reason code and the
/// outcome. Never a prompt, address, recipient, amount, body or secret.
pub(super) struct Row<'a> {
    pub ts_ms: i64,
    pub operation: Option<&'a str>,
    pub grant: Option<&'a str>,
    pub generation: Option<i64>,
    pub kind: Option<Kind>,
    pub category: &'a str,
    pub source: Source,
    pub reason: Option<AuditReason>,
    pub outcome: AuditOutcome,
    pub check: Option<CheckSource>,
    pub outside: bool,
}

/// Append an audit event, in a transaction that `PermissionStore::audited` prunes.
pub(super) fn append(conn: &Connection, row: &Row<'_>) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO audit(ts_ms, operation, grant_id, generation, kind, category,
                           source, reason, outcome, check_source, outside)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            row.ts_ms,
            row.operation,
            row.grant,
            row.generation,
            row.kind.map(|kind| word(&kind)),
            row.category,
            word(&row.source),
            row.reason.map(AuditReason::word),
            word(&row.outcome),
            row.check.map(|check| word(&check)),
            row.outside
        ],
    )
    .context("appending an audit event")?;
    Ok(())
}

/// The stored word of a unit variant.
pub(super) fn word<T: Serialize>(value: &T) -> String {
    wire_name(value)
}

/// What the word stored in `column` names.
pub(super) fn from_word<T: DeserializeOwned>(column: &str, word: &str) -> anyhow::Result<T> {
    serde_json::from_value(serde_json::Value::String(word.to_owned()))
        .map_err(|_error| unreadable(column))
}

/// The stored value itself is left out: it may be anything, and errors are logged.
pub(super) fn unreadable(column: &str) -> anyhow::Error {
    anyhow!("the permission store holds a {column} EVY does not write")
}
