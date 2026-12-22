//! Operation records: check once, consume once, dispatch once, and never guess afterwards.
//!
//! 1. **Identify.** The host gives an intended effect one id before asking anything, and keeps
//!    it across duplicate requests, retries and restarts. Identical content is never taken to be
//!    the same effect; a deliberate second send has its own id.
//! 2. **Record, check and consume.** Immediately before acting, the trusted executor calls
//!    [`PermissionStore::dispatch`]. One immediate transaction records the operation with the
//!    digest of its final parameters, the policy version it was decided under and, for each kind
//!    of check, the authority it relies on: the owner's current request, an answered question
//!    with its expiry, or a saved grant. It verifies every authority is still valid, the digest
//!    matches and the policy has not changed, moves the operation to dispatching, spends every
//!    one-time authority and appends the decision and dispatch events. Exactly one caller wins;
//!    the [`DispatchPermit`] exists only after that commit.
//! 3. **Observe.** The executor passes the operation id to providers that accept an idempotency
//!    key and reports what it saw with [`PermissionStore::record_outcome`]. A timeout alone is
//!    [`Outcome::Unknown`], never a failure.
//! 4. **Recover without guessing.** [`PermissionStore::recover`] runs at start-up: every pending
//!    operation expires, every one-time authority is spent and every dispatch without an outcome
//!    becomes unknown. Nothing becomes executable again: an unknown or dispatched operation is
//!    never re-armed, and only a confirmed failure with no effect, or one that never reached
//!    dispatch, can be begun again, with fresh authority.
//!
//! The audit history records each decision, automatic or the owner's, and each observed
//! outcome by class only: when, which operation and turn (opaque ids), which kind and category,
//! the policy version, where the decision came from, a reason code and the outcome. Never a
//! prompt, address, recipient, amount, body, secret or digest. Pruning it never touches the
//! operation records that prevent a second dispatch.

use std::collections::BTreeSet;

use anyhow::Context;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use super::grants::{PermissionStore, StoreUnavailable, approval_kind, from_word, grant_in, word};
use super::policy::{Category, CheckSource, Kind, Operation, Reason, TaskSource};
use crate::api::{AuditOutcome, AuditView};
use crate::contracts::{PERMISSION_STORE, PERMISSIONS, fill};

/// Where an operation is in its life. Only `pending` can be claimed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    Pending,
    /// Claimed: it may have reached the provider.
    Dispatching,
    Completed,
    Failed,
    /// It may have happened; EVY could not confirm either way and will not retry by itself.
    Unknown,
    Expired,
    Cancelled,
    /// A grant it relied on was withdrawn before dispatch.
    Revoked,
}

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

impl Source {
    #[cfg(test)]
    pub(crate) const ALL: [Source; 5] = [
        Source::OwnerRequest,
        Source::Prompt,
        Source::Grant,
        Source::Policy,
        Source::Recovery,
    ];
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
    DigestChanged,
    PolicyChanged,
    AuthorityExpired,
    AuthorityConsumed,
    GrantRevoked,
    AccountDisconnected,
    AlreadyDispatched,
    Cancelled,
    NotDispatched,
    /// The outcome is already recorded.
    NotRecordable,
    Restart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AuditReason {
    Policy(Reason),
    Store(Code),
    /// A change to EVY's own folder, which never runs.
    Protected,
}

impl AuditReason {
    fn word(self) -> String {
        match self {
            AuditReason::Policy(reason) => word(&reason),
            AuditReason::Store(code) => word(&code),
            AuditReason::Protected => crate::tools::permissions::Denial::Protected
                .as_str()
                .to_owned(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Authority {
    /// The owner's current instruction covers it. Spent at dispatch.
    OwnerRequest,
    /// The owner approved it in answer to a question. Spent at dispatch; void after the expiry.
    PromptResponse { expires_at_ms: i64 },
    /// A saved grant covers it, for as long as the grant is in force.
    Grant(super::grants::GrantId),
}

impl Authority {
    fn source(&self) -> Source {
        match self {
            Authority::OwnerRequest => Source::OwnerRequest,
            Authority::PromptResponse { .. } => Source::Prompt,
            Authority::Grant(_) => Source::Grant,
        }
    }
}

#[derive(Debug)]
pub(crate) enum Refusal {
    Refused(Code),
    /// Pause protected work.
    Unavailable(StoreUnavailable),
}

impl Refusal {
    #[cfg(test)]
    pub(crate) fn code(&self) -> Option<Code> {
        match self {
            Refusal::Refused(code) => Some(*code),
            Refusal::Unavailable(_) => None,
        }
    }
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Refused(code) => write!(f, "refused: {}", word(code)),
            Refusal::Unavailable(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Refusal {}

impl From<StoreUnavailable> for Refusal {
    fn from(e: StoreUnavailable) -> Refusal {
        Refusal::Unavailable(e)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Begun {
    pub id: String,
    /// `false` when this repeats a request already pending with the same digest.
    pub fresh: bool,
}

/// Permission to dispatch one operation once. Only the store makes one, after the
/// transaction that dispatches the operation has committed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DispatchPermit {
    operation: String,
}

impl DispatchPermit {
    #[cfg(test)]
    pub(crate) fn operation(&self) -> &str {
        &self.operation
    }

    pub(crate) fn idempotency_key(&self) -> &str {
        &self.operation
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Completed {
        provider_ref: Option<String>,
    },
    /// The provider confirmed a failure. `no_effect`: it confirmed nothing happened, so a fresh
    /// begin with fresh authority may try again.
    Failed {
        no_effect: bool,
    },
    /// It may or may not have happened, including a timeout.
    Unknown,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Recovered {
    pub expired: usize,
    pub unknown: usize,
}

/// A decision recorded without a dispatch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Verdict {
    /// EVY asked the owner.
    Requested,
    /// Allowed without a dispatch record, such as a routine operation.
    Allowed,
    Denied,
}

impl Verdict {
    fn outcome(self) -> AuditOutcome {
        match self {
            Verdict::Requested => AuditOutcome::Requested,
            Verdict::Allowed => AuditOutcome::Allowed,
            Verdict::Denied => AuditOutcome::Denied,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Event {
    pub kind: Option<Kind>,
    pub category: Category,
    pub source: Source,
    pub verdict: Verdict,
    pub reason: Option<AuditReason>,
    pub check: Option<CheckSource>,
}

pub(super) struct Row<'a> {
    pub ts_ms: i64,
    pub operation: Option<&'a str>,
    pub grant: Option<&'a str>,
    pub generation: Option<i64>,
    pub kind: Option<Kind>,
    pub category: &'a str,
    pub policy_version: u32,
    pub source: Source,
    pub reason: Option<AuditReason>,
    pub outcome: AuditOutcome,
    pub check: Option<CheckSource>,
    pub outside: bool,
}

/// Append an audit event, in a transaction that [`PermissionStore::audited`] prunes.
pub(super) fn append(conn: &Connection, row: &Row<'_>) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO audit(ts_ms, operation, grant_id, generation, kind, category,
                           policy_version, source, reason, outcome, check_source, outside)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
        params![
            row.ts_ms,
            row.operation,
            row.grant,
            row.generation,
            row.kind.map(|kind| word(&kind)),
            row.category,
            row.policy_version,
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

struct Record {
    outside: bool,
    id: String,
    generation: i64,
    kind: Kind,
    category: String,
    digest: String,
    policy_version: u32,
    state: State,
    no_effect: bool,
}

impl Record {
    fn row(&self, ts_ms: i64, source: Source, outcome: AuditOutcome) -> Row<'_> {
        Row {
            ts_ms,
            operation: Some(&self.id),
            grant: None,
            generation: Some(self.generation),
            kind: Some(self.kind),
            category: &self.category,
            policy_version: self.policy_version,
            source,
            reason: None,
            outcome,
            check: None,
            outside: self.outside,
        }
    }
}

fn record_in(conn: &Connection, id: &str) -> anyhow::Result<Option<Record>> {
    let row = conn
        .query_row(
            "SELECT id, generation, kind, category, digest, policy_version, state, no_effect,
                    outside
             FROM operations WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, u32>(5)?,
                    row.get::<_, String>(6)?,
                    row.get::<_, bool>(7)?,
                    row.get::<_, bool>(8)?,
                ))
            },
        )
        .optional()?;
    let Some((id, generation, kind, category, digest, policy_version, state, no_effect, outside)) =
        row
    else {
        return Ok(None);
    };
    Ok(Some(Record {
        outside,
        id,
        generation,
        kind: from_word(&kind)?,
        category,
        digest,
        policy_version,
        state: from_word(&state)?,
        no_effect,
    }))
}

struct Held {
    kind: Kind,
    source: Source,
    grant: Option<String>,
    expires_at_ms: Option<i64>,
    spent: bool,
    check: Option<CheckSource>,
}

fn authorities_in(conn: &Connection, id: &str) -> anyhow::Result<Vec<Held>> {
    let mut stmt = conn.prepare_cached(
        "SELECT kind, source, grant_id, expires_at_ms, spent, check_source FROM authorities
         WHERE operation = ?1 ORDER BY kind",
    )?;
    let rows = stmt.query_map([id], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<String>>(2)?,
            row.get::<_, Option<i64>>(3)?,
            row.get::<_, bool>(4)?,
            row.get::<_, Option<String>>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (kind, source, grant, expires_at_ms, spent, check) = row?;
        out.push(Held {
            kind: from_word(&kind)?,
            source: from_word(&source)?,
            grant,
            expires_at_ms,
            spent,
            check: check.as_deref().map(from_word).transpose()?,
        });
    }
    Ok(out)
}

fn primary(held: &[Held], kind: Kind) -> Source {
    (held.iter().find(|h| h.kind == kind))
        .or(held.first())
        .map_or(Source::Policy, |h| h.source)
}

fn set_state(conn: &Connection, id: &str, state: State, now_ms: i64) -> anyhow::Result<()> {
    conn.execute(
        "UPDATE operations SET state = ?2, updated_at_ms = ?3 WHERE id = ?1",
        params![id, word(&state), now_ms],
    )?;
    Ok(())
}

fn ids_in(conn: &Connection, state: State) -> anyhow::Result<Vec<String>> {
    let mut stmt = conn
        .prepare_cached("SELECT id FROM operations WHERE state = ?1 ORDER BY created_at_ms, id")?;
    let rows = stmt.query_map([word(&state)], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(super) fn invalidate_by_grant(
    tx: &Transaction<'_>,
    grant: &str,
    code: Code,
    now_ms: i64,
) -> anyhow::Result<()> {
    let ids: Vec<String> = {
        let mut stmt = tx.prepare_cached(
            "SELECT DISTINCT o.id FROM authorities a JOIN operations o ON o.id = a.operation
             WHERE a.grant_id = ?1 AND o.state = ?2",
        )?;
        let rows = stmt.query_map(params![grant, word(&State::Pending)], |row| row.get(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for id in ids {
        let record = record_in(tx, &id)?.context("a listed operation is missing")?;
        set_state(tx, &id, State::Revoked, now_ms)?;
        let mut row = record.row(now_ms, Source::Grant, AuditOutcome::Revoked);
        row.grant = Some(grant);
        row.reason = Some(AuditReason::Store(code));
        append(tx, &row)?;
    }
    Ok(())
}

/// The kind of check that names an operation as a whole: access for the effect an access
/// request asks for (reading), action for everything else.
fn class(op: &Operation) -> Kind {
    if op.effect().kind() == PERMISSIONS.intent.access_effect {
        Kind::Access
    } else {
        Kind::Action
    }
}

/// What [`begin_in`] may do with a row that already has this id.
enum Prior {
    /// Same digest, still pending: leave the recorded authority in place.
    Pending,
    /// Retired, or a failure confirmed to have had no effect: begin again.
    Restart,
}

fn prior(record: &Record, digest: &str) -> Result<Prior, Code> {
    if record.digest != digest {
        return Err(Code::DigestChanged);
    }
    match record.state {
        State::Pending => Ok(Prior::Pending),
        State::Expired | State::Cancelled | State::Revoked => Ok(Prior::Restart),
        State::Failed if record.no_effect => Ok(Prior::Restart),
        _ => Err(Code::AlreadyDispatched),
    }
}

/// Record `op` as pending on `authority`, unless a grant it relies on does not count now or
/// [`prior`] refuses the row it already has. A refusal is `Ok(Err)`: the transaction commits,
/// including any audit it wrote. A database error is `Err` and rolls the transaction back.
fn begin_in(
    tx: &Transaction<'_>,
    op: &Operation,
    category: &Category,
    authority: &[(Kind, Authority)],
    checks: &[(Kind, CheckSource)],
    policy_version: u32,
    now_ms: i64,
) -> anyhow::Result<Result<Begun, Code>> {
    let generation = i64::try_from(op.generation()).context("turn generation")?;
    for (kind, held) in authority {
        let Authority::Grant(id) = held else {
            continue;
        };
        match grant_in(tx, id.as_str(), now_ms)? {
            Err(code) => return Ok(Err(code)),
            Ok(grant) if !grant.covers(op, category, *kind) => {
                return Ok(Err(Code::GrantMismatch));
            }
            Ok(_) => {}
        }
    }
    match record_in(tx, op.id())? {
        None => {
            tx.execute(
                "INSERT INTO operations(id, owner, host, generation, kind, category,
                                        digest, policy_version, state, no_effect,
                                        created_at_ms, updated_at_ms, outside)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, 0, ?10, ?10, ?11)",
                params![
                    op.id(),
                    op.owner(),
                    op.host(),
                    generation,
                    word(&class(op)),
                    category.as_str(),
                    op.digest(),
                    policy_version,
                    word(&State::Pending),
                    now_ms,
                    op.outside()
                ],
            )?;
        }
        Some(record) => match prior(&record, op.digest()) {
            Ok(Prior::Pending) => {
                return Ok(Ok(Begun {
                    id: record.id,
                    fresh: false,
                }));
            }
            Ok(Prior::Restart) => {
                tx.execute(
                    "UPDATE operations SET generation = ?2, category = ?3,
                        policy_version = ?4, state = ?5, no_effect = 0, provider_ref = NULL,
                        updated_at_ms = ?6
                     WHERE id = ?1",
                    params![
                        op.id(),
                        generation,
                        category.as_str(),
                        policy_version,
                        word(&State::Pending),
                        now_ms
                    ],
                )?;
                tx.execute("DELETE FROM authorities WHERE operation = ?1", [op.id()])?;
            }
            Err(code) => return Ok(Err(code)),
        },
    }
    for (kind, held) in authority {
        let (grant, expires_at_ms) = match held {
            Authority::Grant(id) => (Some(id.as_str()), None),
            Authority::PromptResponse { expires_at_ms } => (None, Some(*expires_at_ms)),
            Authority::OwnerRequest => (None, None),
        };
        let check = (checks.iter())
            .find(|(k, _)| k == kind)
            .map(|(_, check)| word(check));
        tx.execute(
            "INSERT INTO authorities(operation, kind, source, grant_id, expires_at_ms,
                                     spent, check_source)
             VALUES (?1, ?2, ?3, ?4, ?5, 0, ?6)",
            params![
                op.id(),
                word(kind),
                word(&held.source()),
                grant,
                expires_at_ms,
                check
            ],
        )?;
    }
    Ok(Ok(Begun {
        id: op.id().to_owned(),
        fresh: true,
    }))
}

/// Verify every authority the pending operation `id` relies on is still valid, `digest` is the
/// one it was begun with and it was decided under the `current` policy; move it to dispatching;
/// spend its one-time authority; and append the decision and dispatch events. Refusals are
/// returned as in [`begin_in`].
fn claim_in(
    tx: &Transaction<'_>,
    id: &str,
    digest: &str,
    current: u32,
    now_ms: i64,
) -> anyhow::Result<Result<(), Code>> {
    let Some(record) = record_in(tx, id)? else {
        return Ok(Err(Code::UnknownOperation));
    };
    match record.state {
        State::Pending => {}
        State::Cancelled => return Ok(Err(Code::Cancelled)),
        State::Expired => return Ok(Err(Code::AuthorityExpired)),
        State::Revoked => return Ok(Err(Code::GrantRevoked)),
        State::Dispatching | State::Completed | State::Failed | State::Unknown => {
            return Ok(Err(Code::AlreadyDispatched));
        }
    }
    let stop = |state: Option<State>,
                source: Source,
                outcome: AuditOutcome,
                code: Code|
     -> anyhow::Result<Result<(), Code>> {
        if let Some(state) = state {
            set_state(tx, id, state, now_ms)?;
        }
        let mut row = record.row(now_ms, source, outcome);
        row.reason = Some(AuditReason::Store(code));
        append(tx, &row)?;
        Ok(Err(code))
    };
    if record.digest != digest {
        return stop(
            None,
            Source::Policy,
            AuditOutcome::Denied,
            Code::DigestChanged,
        );
    }
    if record.policy_version != current {
        return stop(
            Some(State::Expired),
            Source::Policy,
            AuditOutcome::Expired,
            Code::PolicyChanged,
        );
    }
    let held = authorities_in(tx, id)?;
    for h in &held {
        let failed = match (h.source, &h.grant) {
            (Source::Grant, Some(grant)) => grant_in(tx, grant, now_ms)?.err(),
            (Source::Grant, None) => Some(Code::UnknownGrant),
            _ if h.spent => Some(Code::AuthorityConsumed),
            _ if h.expires_at_ms.is_some_and(|at| at <= now_ms) => Some(Code::AuthorityExpired),
            _ => None,
        };
        let Some(code) = failed else {
            continue;
        };
        let expired = code == Code::AuthorityExpired;
        return if h.source == Source::Grant && !expired {
            stop(Some(State::Revoked), h.source, AuditOutcome::Revoked, code)
        } else {
            stop(Some(State::Expired), h.source, AuditOutcome::Expired, code)
        };
    }
    let moved = tx.execute(
        "UPDATE operations SET state = ?2, updated_at_ms = ?4 WHERE id = ?1 AND state = ?3",
        params![id, word(&State::Dispatching), word(&State::Pending), now_ms],
    )?;
    if moved != 1 {
        return Ok(Err(Code::AlreadyDispatched));
    }
    tx.execute(
        "UPDATE authorities SET spent = 1 WHERE operation = ?1 AND source IN (?2, ?3)",
        params![id, word(&Source::OwnerRequest), word(&Source::Prompt)],
    )?;
    for h in &held {
        let mut row = record.row(now_ms, h.source, AuditOutcome::Allowed);
        row.kind = Some(h.kind);
        row.grant = h.grant.as_deref();
        row.check = h.check;
        append(tx, &row)?;
    }
    if held.is_empty() {
        append(
            tx,
            &record.row(now_ms, Source::Policy, AuditOutcome::Allowed),
        )?;
    }
    let source = primary(&held, record.kind);
    append(tx, &record.row(now_ms, source, AuditOutcome::Dispatched))?;
    Ok(Ok(()))
}

impl PermissionStore {
    /// [`PermissionStore::transact`] for work that appends audit events: the oldest beyond the
    /// newest `audit_rows` are dropped once, just before the commit.
    pub(super) fn audited<T>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> anyhow::Result<T>,
    ) -> Result<T, StoreUnavailable> {
        let keep = i64::try_from(self.settings().limits.audit_rows).unwrap_or(i64::MAX);
        self.transact(|tx| {
            let value = f(tx)?;
            tx.execute(
                "DELETE FROM audit WHERE id <= (SELECT MAX(id) FROM audit) - ?1",
                [keep],
            )?;
            Ok(value)
        })
    }

    /// [`PermissionStore::begin_checked`] with no record of which answer required each check.
    #[cfg(test)]
    pub(crate) fn begin(
        &self,
        op: &Operation,
        category: &Category,
        authority: &[(Kind, Authority)],
        policy_version: u32,
        now_ms: i64,
    ) -> Result<Begun, Refusal> {
        self.begin_checked(op, category, authority, &[], policy_version, now_ms)
    }

    /// Record `op` as dispatched on `authority` and give the one permit to run it, in one
    /// transaction. `authority` has one entry per kind of check it needed (none for an operation
    /// the policy let proceed by itself), and `checks` which answer required each. `category` is
    /// its assessed subject and `policy_version` the decision table it was decided under.
    ///
    /// An operation that never reached dispatch, or failed with no effect, is recorded again with
    /// this fresh authority. One still pending is checked on the authority it was recorded with.
    /// One that was dispatched is refused. A database error records nothing.
    pub(crate) fn dispatch(
        &self,
        op: &Operation,
        category: &Category,
        authority: &[(Kind, Authority)],
        checks: &[(Kind, CheckSource)],
        policy_version: u32,
        now_ms: i64,
    ) -> Result<DispatchPermit, Refusal> {
        self.admit(op, authority, policy_version, now_ms)?;
        let outcome = self.audited(|tx| {
            match begin_in(tx, op, category, authority, checks, policy_version, now_ms)? {
                Ok(_) => claim_in(tx, op.id(), op.digest(), policy_version, now_ms),
                Err(code) => Ok(Err(code)),
            }
        })?;
        outcome.map_err(Refusal::Refused)?;
        Ok(DispatchPermit {
            operation: op.id().to_owned(),
        })
    }

    /// The first half of [`PermissionStore::dispatch`] alone: `op` stays pending. Repeating the
    /// request for a pending operation with the same digest changes nothing.
    #[cfg(test)]
    pub(crate) fn begin_checked(
        &self,
        op: &Operation,
        category: &Category,
        authority: &[(Kind, Authority)],
        checks: &[(Kind, CheckSource)],
        policy_version: u32,
        now_ms: i64,
    ) -> Result<Begun, Refusal> {
        self.admit(op, authority, policy_version, now_ms)?;
        let outcome = self
            .transact(|tx| begin_in(tx, op, category, authority, checks, policy_version, now_ms))?;
        outcome.map_err(Refusal::Refused)
    }

    /// Refuse what needs no look at the store: another policy version, or `authority` that
    /// cannot count for `op` at `now_ms`.
    fn admit(
        &self,
        op: &Operation,
        authority: &[(Kind, Authority)],
        policy_version: u32,
        now_ms: i64,
    ) -> Result<(), Refusal> {
        if policy_version != self.policy_version() {
            return Err(Refusal::Refused(Code::PolicyChanged));
        }
        let kinds: BTreeSet<Kind> = authority.iter().map(|(kind, _)| *kind).collect();
        if kinds.len() != authority.len() {
            return Err(Refusal::Refused(Code::InvalidAuthority));
        }
        for (_, held) in authority {
            match held {
                Authority::OwnerRequest if op.source() != TaskSource::Interactive => {
                    return Err(Refusal::Refused(Code::InvalidAuthority));
                }
                Authority::PromptResponse { expires_at_ms } if *expires_at_ms <= now_ms => {
                    return Err(Refusal::Refused(Code::AuthorityExpired));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// The second half of [`PermissionStore::dispatch`] alone, for an operation left pending.
    #[cfg(test)]
    pub(crate) fn claim_dispatch(
        &self,
        id: &str,
        digest: &str,
        now_ms: i64,
    ) -> Result<DispatchPermit, Refusal> {
        let current = self.policy_version();
        let outcome = self.audited(|tx| claim_in(tx, id, digest, current, now_ms))?;
        outcome.map_err(Refusal::Refused)?;
        Ok(DispatchPermit {
            operation: id.to_owned(),
        })
    }

    /// Record what the executor observed after dispatching `id`. An unknown result may later be
    /// settled once the provider's status is known; a settled one never changes.
    pub(crate) fn record_outcome(
        &self,
        id: &str,
        outcome: &Outcome,
        now_ms: i64,
    ) -> Result<(), Refusal> {
        let result = self.audited(|tx| -> anyhow::Result<Result<(), Code>> {
            let Some(record) = record_in(tx, id)? else {
                return Ok(Err(Code::UnknownOperation));
            };
            match record.state {
                State::Unknown if *outcome == Outcome::Unknown => return Ok(Ok(())),
                State::Dispatching | State::Unknown => {}
                State::Completed | State::Failed => return Ok(Err(Code::NotRecordable)),
                _ => return Ok(Err(Code::NotDispatched)),
            }
            let (state, no_effect, provider_ref, audit) = match &outcome {
                Outcome::Completed { provider_ref } => (
                    State::Completed,
                    false,
                    provider_ref.as_deref(),
                    AuditOutcome::Completed,
                ),
                Outcome::Failed { no_effect } => {
                    (State::Failed, *no_effect, None, AuditOutcome::Failed)
                }
                Outcome::Unknown => (State::Unknown, false, None, AuditOutcome::Unknown),
            };
            tx.execute(
                "UPDATE operations SET state = ?2, no_effect = ?3, provider_ref = ?4,
                    updated_at_ms = ?5
                 WHERE id = ?1",
                params![id, word(&state), no_effect, provider_ref, now_ms],
            )?;
            let source = primary(&authorities_in(tx, id)?, record.kind);
            append(tx, &record.row(now_ms, source, audit))?;
            Ok(Ok(()))
        })?;
        result.map_err(Refusal::Refused)
    }

    /// After a restart: expire every pending operation, spend every one-time authority and mark
    /// every dispatch without a recorded outcome unknown. Nothing is made executable.
    pub(crate) fn recover(&self, now_ms: i64) -> Result<Recovered, StoreUnavailable> {
        self.audited(|tx| {
            let mut recovered = Recovered::default();
            for (from, to, outcome) in [
                (State::Pending, State::Expired, AuditOutcome::Expired),
                (State::Dispatching, State::Unknown, AuditOutcome::Unknown),
            ] {
                for id in ids_in(tx, from)? {
                    let record = record_in(tx, &id)?.context("a listed operation is missing")?;
                    set_state(tx, &id, to, now_ms)?;
                    let mut row = record.row(now_ms, Source::Recovery, outcome);
                    row.reason = Some(AuditReason::Store(Code::Restart));
                    append(tx, &row)?;
                    match to {
                        State::Expired => recovered.expired += 1,
                        _ => recovered.unknown += 1,
                    }
                }
            }
            tx.execute(
                "UPDATE authorities SET spent = 1 WHERE spent = 0 AND source IN (?1, ?2)",
                params![word(&Source::OwnerRequest), word(&Source::Prompt)],
            )?;
            Ok(recovered)
        })
    }

    /// Cancel `id` before dispatch. Returns whether it was pending.
    #[cfg(test)]
    pub(crate) fn cancel(&self, id: &str, now_ms: i64) -> Result<bool, StoreUnavailable> {
        self.retire(id, State::Cancelled, Code::Cancelled, now_ms)
    }

    /// Its question or authority ran out before dispatch. Returns whether it was pending.
    #[cfg(test)]
    pub(crate) fn expire(&self, id: &str, now_ms: i64) -> Result<bool, StoreUnavailable> {
        self.retire(id, State::Expired, Code::AuthorityExpired, now_ms)
    }

    #[cfg(test)]
    fn retire(
        &self,
        id: &str,
        state: State,
        code: Code,
        now_ms: i64,
    ) -> Result<bool, StoreUnavailable> {
        self.audited(|tx| {
            let Some(record) = record_in(tx, id)?.filter(|r| r.state == State::Pending) else {
                return Ok(false);
            };
            set_state(tx, id, state, now_ms)?;
            let outcome = match state {
                State::Cancelled => AuditOutcome::Cancelled,
                _ => AuditOutcome::Expired,
            };
            let mut row = record.row(now_ms, Source::Policy, outcome);
            row.reason = Some(AuditReason::Store(code));
            append(tx, &row)?;
            Ok(true)
        })
    }

    /// Record a decision about `op` that dispatches nothing by itself: a question asked, an
    /// owner's refusal, a denial or pause by the policy, or a routine operation let through.
    pub(crate) fn record_decision(
        &self,
        op: &Operation,
        event: &Event,
        now_ms: i64,
    ) -> Result<(), StoreUnavailable> {
        let generation = i64::try_from(op.generation()).context("turn generation")?;
        let policy_version = self.policy_version();
        self.audited(|tx| {
            append(
                tx,
                &Row {
                    ts_ms: now_ms,
                    operation: Some(op.id()),
                    grant: None,
                    generation: Some(generation),
                    kind: event.kind,
                    category: event.category.as_str(),
                    policy_version,
                    source: event.source,
                    reason: event.reason,
                    outcome: event.verdict.outcome(),
                    check: event.check,
                    outside: op.outside(),
                },
            )
        })
    }

    #[cfg(test)]
    pub(crate) fn state(&self, id: &str) -> Result<Option<State>, StoreUnavailable> {
        Ok(record_in(&self.lock(), id)?.map(|record| record.state))
    }

    /// Operations whose result is still unknown, oldest first: the owner must be told.
    #[cfg(test)]
    pub(crate) fn unresolved(&self) -> Result<Vec<String>, StoreUnavailable> {
        Ok(ids_in(&self.lock(), State::Unknown)?)
    }

    #[cfg(test)]
    /// The newest audit events, newest first, each as one plain sentence. At most `limit`, and
    /// never more than the configured history page.
    pub(crate) fn history(&self, limit: usize) -> Result<Vec<AuditView>, StoreUnavailable> {
        let limit = limit.min(self.settings().limits.history_rows);
        Self::history_from(&self.lock(), limit)
    }

    pub(super) fn history_from(
        conn: &Connection,
        limit: usize,
    ) -> Result<Vec<AuditView>, StoreUnavailable> {
        let mut stmt = conn.prepare_cached(
            "SELECT ts_ms, kind, category, source, outcome, check_source FROM audit
             ORDER BY id DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map([i64::try_from(limit).unwrap_or(i64::MAX)], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (ts_ms, kind, category, source, outcome, check) = row?;
            let kind: Option<Kind> = kind.as_deref().map(from_word).transpose()?;
            let source: Source = from_word(&source)?;
            let outcome: AuditOutcome = from_word(&outcome)?;
            let check: Option<CheckSource> = check.as_deref().map(from_word).transpose()?;
            out.push(AuditView {
                ts_ms,
                kind: kind.map(approval_kind),
                summary: sentence(outcome, source, kind, check, &category),
                category,
                outcome,
                added_by_evy: check == Some(CheckSource::Classifier),
            });
        }
        Ok(out)
    }

    /// Delete audit events older than `before_ms`. Operation records stay, so a pruned history
    /// never lets an operation run again. Returns how many events were deleted. The row limit
    /// is separate and runs on every audited commit.
    #[cfg(test)]
    pub(crate) fn prune_audit(&self, before_ms: i64) -> Result<usize, StoreUnavailable> {
        self.transact(|tx| Ok(tx.execute("DELETE FROM audit WHERE ts_ms < ?1", [before_ms])?))
    }
}

fn sentence(
    outcome: AuditOutcome,
    source: Source,
    kind: Option<Kind>,
    check: Option<CheckSource>,
    category: &str,
) -> String {
    let history = &PERMISSION_STORE.history;
    let text = (history.sentences.iter())
        .find(|s| {
            s.outcome == outcome
                && s.source.is_none_or(|wanted| wanted == source)
                && s.kind.is_none_or(|wanted| Some(wanted) == kind)
                && s.check.is_none_or(|wanted| Some(wanted) == check)
        })
        .map(|s| s.text.as_str())
        .expect("every outcome has a sentence for any source and kind");
    let subject = (history.subjects.get(category))
        .or_else(|| {
            history
                .subjects
                .get(&PERMISSIONS.vocabulary.unknown_category)
        })
        .expect("the unknown category has a subject");
    fill(text, &[("subject", subject)])
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    use evy_test_support::faults::{Write, WriteFault};

    use super::*;
    use crate::engine::grants::tests::{FX, new_grant, op, open, settings};
    use crate::engine::policy::{Destination, Operation, Place, assess};

    /// A provider that counts every effect it receives, whatever the key.
    #[derive(Default)]
    struct Provider {
        effects: AtomicUsize,
    }

    impl Provider {
        fn send(&self, permit: &DispatchPermit) {
            assert!(!permit.idempotency_key().is_empty());
            self.effects.fetch_add(1, Ordering::SeqCst);
        }

        fn count(&self) -> usize {
            self.effects.load(Ordering::SeqCst)
        }
    }

    fn category(op: &Operation) -> Category {
        assess(op).category
    }

    fn prompt() -> Authority {
        Authority::PromptResponse {
            expires_at_ms: FX.now_ms + FX.answer_ms,
        }
    }

    fn begin(store: &PermissionStore, op: &Operation, authority: &[(Kind, Authority)]) -> Begun {
        store
            .begin(
                op,
                &category(op),
                authority,
                store.policy_version(),
                FX.now_ms,
            )
            .unwrap()
    }

    fn claim(store: &PermissionStore, op: &Operation) -> Result<DispatchPermit, Refusal> {
        store.claim_dispatch(op.id(), op.digest(), FX.now_ms)
    }

    fn code<T: std::fmt::Debug>(result: Result<T, Refusal>) -> Code {
        match result {
            Err(Refusal::Refused(code)) => code,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    fn outcomes(store: &PermissionStore) -> Vec<AuditOutcome> {
        let mut views = store.history(usize::MAX).unwrap();
        views.reverse();
        views.into_iter().map(|v| v.outcome).collect()
    }

    fn audit_dump(store: &PermissionStore) -> String {
        let conn = store.lock();
        let mut stmt = conn
            .prepare(
                "SELECT quote(ts_ms) || quote(operation) || quote(grant_id) || quote(generation)
                     || quote(kind) || quote(category) || quote(policy_version) || quote(source)
                     || quote(reason) || quote(outcome) || quote(check_source)
                 FROM audit",
            )
            .unwrap();
        let rows = stmt.query_map([], |row| row.get::<_, String>(0)).unwrap();
        rows.collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
            .join("\n")
    }

    #[test]
    fn operations_claim_once_and_record_the_outcome() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let send = op("send-1", "send");
        let begun = begin(&store, &send, &[(Kind::Action, prompt())]);
        assert!(begun.fresh);
        assert!(!begin(&store, &send, &[(Kind::Action, prompt())]).fresh);
        assert_eq!(store.state(send.id()).unwrap(), Some(State::Pending));

        let permit = claim(&store, &send).unwrap();
        assert_eq!(permit.idempotency_key(), send.id());
        assert_eq!(code(claim(&store, &send)), Code::AlreadyDispatched);
        store
            .record_outcome(
                send.id(),
                &Outcome::Completed {
                    provider_ref: Some(FX.secret_marker.clone()),
                },
                FX.now_ms,
            )
            .unwrap();
        assert_eq!(store.state(send.id()).unwrap(), Some(State::Completed));
        assert_eq!(
            code(store.record_outcome(send.id(), &Outcome::Unknown, FX.now_ms)),
            Code::NotRecordable
        );
        assert_eq!(
            outcomes(&store),
            [
                AuditOutcome::Allowed,
                AuditOutcome::Dispatched,
                AuditOutcome::Completed
            ]
        );
    }

    fn dispatch(
        store: &PermissionStore,
        op: &Operation,
        authority: &[(Kind, Authority)],
        now_ms: i64,
    ) -> Result<DispatchPermit, Refusal> {
        store.dispatch(
            op,
            &category(op),
            authority,
            &[],
            store.policy_version(),
            now_ms,
        )
    }

    #[test]
    fn operations_dispatch_is_begin_and_claim_in_one_step() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (store, stepped) = (open(one.path()), open(two.path()));
        let send = op("send-1", "send");
        let authority = [(Kind::Action, prompt())];
        let checks = [(Kind::Action, CheckSource::Table)];
        let permit = store
            .dispatch(
                &send,
                &category(&send),
                &authority,
                &checks,
                store.policy_version(),
                FX.now_ms,
            )
            .unwrap();
        stepped
            .begin_checked(
                &send,
                &category(&send),
                &authority,
                &checks,
                stepped.policy_version(),
                FX.now_ms,
            )
            .unwrap();
        assert_eq!(permit, claim(&stepped, &send).unwrap());
        assert_eq!(permit.idempotency_key(), send.id());
        assert_eq!(store.state(send.id()).unwrap(), Some(State::Dispatching));
        assert_eq!(
            outcomes(&store),
            [AuditOutcome::Allowed, AuditOutcome::Dispatched]
        );
        let audit = audit_dump(&store);
        assert_eq!(audit, audit_dump(&stepped));

        assert_eq!(
            code(dispatch(&store, &send, &authority, FX.now_ms)),
            Code::AlreadyDispatched
        );
        assert_eq!(store.state(send.id()).unwrap(), Some(State::Dispatching));
        assert_eq!(audit_dump(&store), audit);
    }

    /// An operation already pending keeps the authority it was recorded with, so the claim can
    /// refuse what the new request alone would allow.
    #[test]
    fn operations_refused_dispatch_leaves_nothing_pending() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let late = FX.now_ms + FX.answer_ms;
        let answered = op("send-1", "send");
        begin(&store, &answered, &[(Kind::Action, prompt())]);
        let renewed = Authority::PromptResponse {
            expires_at_ms: late + FX.answer_ms,
        };
        assert_eq!(
            code(dispatch(
                &store,
                &answered,
                &[(Kind::Action, renewed)],
                late
            )),
            Code::AuthorityExpired
        );
        assert_eq!(store.state(answered.id()).unwrap(), Some(State::Expired));
        assert_eq!(outcomes(&store), [AuditOutcome::Expired]);

        let grant = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
        assert!(store.revoke(&grant, FX.now_ms).unwrap());
        let on_grant = op("send-2", "send");
        let authority = [(Kind::Action, Authority::Grant(grant))];
        assert_eq!(
            code(dispatch(&store, &on_grant, &authority, FX.now_ms)),
            Code::GrantRevoked
        );
        assert_eq!(store.state(on_grant.id()).unwrap(), None);
        assert!(ids_in(&store.lock(), State::Pending).unwrap().is_empty());
    }

    #[test]
    fn operations_failed_dispatch_records_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let send = op("send-1", "send");
        let authority = [(Kind::Action, prompt())];
        for (table, write) in [
            ("operations", Write::UpdateOf("state")),
            ("authorities", Write::UpdateOf("spent")),
            ("audit", Write::Insert),
        ] {
            let fault = WriteFault::on(store.path(), table, &[write]);
            assert!(
                matches!(
                    dispatch(&store, &send, &authority, FX.now_ms),
                    Err(Refusal::Unavailable(_))
                ),
                "{table}"
            );
            drop(fault);
            assert_eq!(store.state(send.id()).unwrap(), None, "{table}");
            let held = authorities_in(&store.lock(), send.id()).unwrap();
            assert!(held.is_empty(), "{table}");
            assert!(outcomes(&store).is_empty(), "{table}");
        }
        assert!(dispatch(&store, &send, &authority, FX.now_ms).is_ok());
    }

    #[test]
    fn operations_double_claim_gives_one_permit() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(open(tmp.path()));
        let other = Arc::new(open(tmp.path()));
        let send = Arc::new(op("send-1", "send"));
        begin(&store, &send, &[(Kind::Action, prompt())]);
        let barrier = Arc::new(Barrier::new(4));
        let threads: Vec<_> = [&store, &store, &other, &other]
            .into_iter()
            .map(|s| {
                let (s, send, barrier) = (Arc::clone(s), Arc::clone(&send), Arc::clone(&barrier));
                std::thread::spawn(move || {
                    barrier.wait();
                    claim(&s, &send)
                })
            })
            .collect();
        let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        for result in results.into_iter().filter(Result::is_err) {
            assert_eq!(code(result), Code::AlreadyDispatched);
        }
    }

    #[test]
    fn operations_concurrent_revoke_and_claim() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(open(tmp.path()));
        let mut dispatched = 0;
        let mut refused = 0;
        for round in 0..FX.race_rounds {
            let grant = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
            let send = Arc::new(op(&format!("send-{round}"), "send"));
            begin(
                &store,
                &send,
                &[(Kind::Action, Authority::Grant(grant.clone()))],
            );
            let barrier = Arc::new(Barrier::new(2));
            let claimer = {
                let (store, send, barrier) =
                    (Arc::clone(&store), Arc::clone(&send), Arc::clone(&barrier));
                std::thread::spawn(move || {
                    barrier.wait();
                    claim(&store, &send)
                })
            };
            let revoker = {
                let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
                std::thread::spawn(move || {
                    barrier.wait();
                    store.revoke(&grant, FX.now_ms).unwrap()
                })
            };
            let claimed = claimer.join().unwrap();
            assert!(revoker.join().unwrap());
            match claimed {
                Ok(_) => {
                    dispatched += 1;
                    assert_eq!(store.state(send.id()).unwrap(), Some(State::Dispatching));
                }
                Err(e) => {
                    refused += 1;
                    assert_eq!(e.code(), Some(Code::GrantRevoked));
                    assert_eq!(store.state(send.id()).unwrap(), Some(State::Revoked));
                }
            }
            assert!(claim(&store, &send).is_err());
        }
        assert_eq!(dispatched + refused, FX.race_rounds);
    }

    #[test]
    fn operations_revocation_invalidates_pending_operations() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let grant = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
        let send = op("send-1", "send");
        begin(
            &store,
            &send,
            &[(Kind::Action, Authority::Grant(grant.clone()))],
        );
        assert!(store.revoke(&grant, FX.now_ms).unwrap());
        assert_eq!(store.state(send.id()).unwrap(), Some(State::Revoked));
        assert_eq!(code(claim(&store, &send)), Code::GrantRevoked);
        let again = store.begin(
            &op("send-2", "send"),
            &category(&send),
            &[(Kind::Action, Authority::Grant(grant))],
            store.policy_version(),
            FX.now_ms,
        );
        assert_eq!(code(again), Code::GrantRevoked);

        let action = new_grant("email_action");
        let grant = store.grant(&action, FX.now_ms).unwrap();
        let other = op("send-3", "send");
        begin(&store, &other, &[(Kind::Action, Authority::Grant(grant))]);
        store
            .disconnect(action.account.as_deref().unwrap(), FX.now_ms)
            .unwrap();
        assert_eq!(store.state(other.id()).unwrap(), Some(State::Revoked));
        assert_eq!(code(claim(&store, &other)), Code::GrantRevoked);
    }

    #[test]
    fn operations_changed_digest_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let send = op("send-1", "send");
        let changed = op("send-1", "send_changed");
        assert_ne!(send.digest(), changed.digest());
        begin(&store, &send, &[(Kind::Action, prompt())]);
        let claimed = store.claim_dispatch(send.id(), changed.digest(), FX.now_ms);
        assert_eq!(code(claimed), Code::DigestChanged);
        let rebegun = store.begin(
            &changed,
            &category(&changed),
            &[(Kind::Action, prompt())],
            store.policy_version(),
            FX.now_ms,
        );
        assert_eq!(code(rebegun), Code::DigestChanged);
        assert!(claim(&store, &send).is_ok());
    }

    #[test]
    fn operations_expired_prompt_response_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let send = op("send-1", "send");
        begin(&store, &send, &[(Kind::Action, prompt())]);
        let late = FX.now_ms + FX.answer_ms;
        assert_eq!(
            code(store.claim_dispatch(send.id(), send.digest(), late)),
            Code::AuthorityExpired
        );
        assert_eq!(store.state(send.id()).unwrap(), Some(State::Expired));
        let stale = store.begin(
            &op("send-2", "send"),
            &category(&send),
            &[(Kind::Action, prompt())],
            store.policy_version(),
            late,
        );
        assert_eq!(code(stale), Code::AuthorityExpired);
    }

    /// A saved grant that still counts when the operation is prepared has expired by the claim.
    /// The same id cannot be begun again after that. The clock is the timestamp each call is
    /// given.
    #[test]
    fn operations_grant_expires_between_begin_and_claim() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let life = i64::try_from(settings().grant_lifetime.as_millis()).unwrap();
        let grant = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
        let early = op("send-1", "send");
        store
            .begin(
                &early,
                &category(&early),
                &[(Kind::Action, Authority::Grant(grant.clone()))],
                store.policy_version(),
                FX.now_ms,
            )
            .unwrap();
        let still = FX.now_ms + life - 1;
        store
            .claim_dispatch(early.id(), early.digest(), still)
            .unwrap();

        let late = op("send-2", "send");
        store
            .begin(
                &late,
                &category(&late),
                &[(Kind::Action, Authority::Grant(grant.clone()))],
                store.policy_version(),
                still,
            )
            .unwrap();
        let expired_at = FX.now_ms + life;
        assert_eq!(
            code(store.claim_dispatch(late.id(), late.digest(), expired_at)),
            Code::AuthorityExpired
        );
        assert_eq!(store.state(late.id()).unwrap(), Some(State::Expired));
        let stale = store.begin(
            &op("send-3", "send"),
            &category(&late),
            &[(Kind::Action, Authority::Grant(grant))],
            store.policy_version(),
            expired_at,
        );
        assert_eq!(code(stale), Code::AuthorityExpired);
    }

    #[test]
    fn operations_reissue_does_not_resurrect_expired_authority() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let life = i64::try_from(settings().grant_lifetime.as_millis()).unwrap();
        let old = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
        let send = op("send-1", "send");
        store
            .begin(
                &send,
                &category(&send),
                &[(Kind::Action, Authority::Grant(old.clone()))],
                store.policy_version(),
                FX.now_ms,
            )
            .unwrap();
        let later = FX.now_ms + life;
        let renewed = store.grant(&new_grant("email_action"), later).unwrap();
        assert_ne!(old, renewed);
        assert_eq!(
            code(store.claim_dispatch(send.id(), send.digest(), later)),
            Code::AuthorityExpired
        );
        assert_eq!(store.state(send.id()).unwrap(), Some(State::Expired));
        let on_old = store.begin(
            &op("send-2", "send"),
            &category(&send),
            &[(Kind::Action, Authority::Grant(old))],
            store.policy_version(),
            later,
        );
        assert_eq!(code(on_old), Code::AuthorityExpired);
        let fresh = op("send-3", "send");
        store
            .begin(
                &fresh,
                &category(&fresh),
                &[(Kind::Action, Authority::Grant(renewed))],
                store.policy_version(),
                later,
            )
            .unwrap();
        store
            .claim_dispatch(fresh.id(), fresh.digest(), later)
            .unwrap();
    }

    #[test]
    fn operations_policy_version_change_invalidates() {
        let tmp = tempfile::tempdir().unwrap();
        let mut store = open(tmp.path());
        let send = op("send-1", "send");
        let current = store.policy_version();
        let stale = store.begin(
            &send,
            &category(&send),
            &[(Kind::Action, prompt())],
            current + 1,
            FX.now_ms,
        );
        assert_eq!(code(stale), Code::PolicyChanged);
        begin(&store, &send, &[(Kind::Action, prompt())]);
        store.set_policy_version(current + 1);
        assert_eq!(code(claim(&store, &send)), Code::PolicyChanged);
        assert_eq!(store.state(send.id()).unwrap(), Some(State::Expired));
    }

    #[test]
    fn operations_owner_request_is_spent_once_and_never_scheduled() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let send = op("send-1", "send");
        begin(&store, &send, &[(Kind::Action, Authority::OwnerRequest)]);
        assert!(claim(&store, &send).is_ok());
        assert_eq!(code(claim(&store, &send)), Code::AlreadyDispatched);

        let mut turn = FX.turn.clone();
        turn.source = TaskSource::Scheduled;
        let example = &FX.operations["send"];
        let scheduled = Operation::new(
            "send-2",
            turn,
            example.facts.clone(),
            example.parameters.clone(),
        )
        .unwrap();
        let refused = store.begin(
            &scheduled,
            &category(&scheduled),
            &[(Kind::Action, Authority::OwnerRequest)],
            store.policy_version(),
            FX.now_ms,
        );
        assert_eq!(code(refused), Code::InvalidAuthority);
        let twice = store.begin(
            &op("send-3", "send"),
            &category(&send),
            &[
                (Kind::Action, Authority::OwnerRequest),
                (Kind::Action, prompt()),
            ],
            store.policy_version(),
            FX.now_ms,
        );
        assert_eq!(code(twice), Code::InvalidAuthority);
    }

    #[test]
    fn operations_no_automatic_retry() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let provider = Provider::default();
        let send = op("send-1", "send");
        begin(&store, &send, &[(Kind::Action, prompt())]);
        provider.send(&claim(&store, &send).unwrap());
        store
            .record_outcome(send.id(), &Outcome::Failed { no_effect: true }, FX.now_ms)
            .unwrap();
        assert_eq!(code(claim(&store, &send)), Code::AlreadyDispatched);
        assert_eq!(store.recover(FX.now_ms).unwrap(), Recovered::default());
        assert_eq!(provider.count(), 1);

        assert!(begin(&store, &send, &[(Kind::Action, prompt())]).fresh);
        provider.send(&claim(&store, &send).unwrap());
        store
            .record_outcome(send.id(), &Outcome::Failed { no_effect: false }, FX.now_ms)
            .unwrap();
        let again = store.begin(
            &send,
            &category(&send),
            &[(Kind::Action, prompt())],
            store.policy_version(),
            FX.now_ms,
        );
        assert_eq!(code(again), Code::AlreadyDispatched);
        assert_eq!(provider.count(), 2);
    }

    #[test]
    fn operations_cancel_and_expire() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let first = op("send-1", "send");
        let second = op("send-2", "send");
        begin(&store, &first, &[(Kind::Action, prompt())]);
        begin(&store, &second, &[(Kind::Action, prompt())]);
        assert!(store.cancel(first.id(), FX.now_ms).unwrap());
        assert!(!store.cancel(first.id(), FX.now_ms).unwrap());
        assert_eq!(code(claim(&store, &first)), Code::Cancelled);
        assert!(store.expire(second.id(), FX.now_ms).unwrap());
        assert_eq!(code(claim(&store, &second)), Code::AuthorityExpired);
        assert!(!store.cancel("never-begun", FX.now_ms).unwrap());
        assert_eq!(
            code(store.claim_dispatch("never-begun", first.digest(), FX.now_ms)),
            Code::UnknownOperation
        );
    }

    #[test]
    fn operations_restart_recovers_without_guessing() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let grant = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
        let waiting = op("send-1", "send");
        let sent = op("send-2", "send");
        let on_grant = op("send-3", "send");
        begin(&store, &waiting, &[(Kind::Action, prompt())]);
        begin(&store, &sent, &[(Kind::Action, Authority::OwnerRequest)]);
        begin(
            &store,
            &on_grant,
            &[(Kind::Action, Authority::Grant(grant))],
        );
        claim(&store, &sent).unwrap();
        drop(store);

        let store = open(tmp.path());
        let recovered = store.recover(FX.now_ms).unwrap();
        assert_eq!(
            recovered,
            Recovered {
                expired: 2,
                unknown: 1
            }
        );
        for pending in [&waiting, &on_grant] {
            assert_eq!(store.state(pending.id()).unwrap(), Some(State::Expired));
            assert_eq!(code(claim(&store, pending)), Code::AuthorityExpired);
        }
        assert_eq!(store.state(sent.id()).unwrap(), Some(State::Unknown));
        assert_eq!(code(claim(&store, &sent)), Code::AlreadyDispatched);
        assert_eq!(store.unresolved().unwrap(), [sent.id()]);
        assert_eq!(
            store
                .lookup(&FX.turn.owner, &FX.turn.host, FX.now_ms)
                .unwrap()
                .len(),
            1
        );
        let recent: Vec<_> = (store.history(usize::MAX).unwrap().into_iter())
            .take(3)
            .map(|v| v.outcome)
            .collect();
        assert_eq!(
            recent,
            [
                AuditOutcome::Unknown,
                AuditOutcome::Expired,
                AuditOutcome::Expired
            ]
        );
        assert_eq!(store.recover(FX.now_ms).unwrap(), Recovered::default());
    }

    #[test]
    fn operations_crash_at_each_boundary() {
        #[derive(Clone, Copy, Debug)]
        /// The step the process dies just before.
        enum Crash {
            Claim,
            Provider,
            Recording,
        }
        for crash in [Crash::Claim, Crash::Provider, Crash::Recording] {
            let tmp = tempfile::tempdir().unwrap();
            let provider = Provider::default();
            let send = op("send-1", "send");
            {
                let store = open(tmp.path());
                begin(&store, &send, &[(Kind::Action, prompt())]);
                match crash {
                    Crash::Claim => {}
                    Crash::Provider => {
                        claim(&store, &send).unwrap();
                    }
                    Crash::Recording => provider.send(&claim(&store, &send).unwrap()),
                }
            }
            let store = open(tmp.path());
            store.recover(FX.now_ms).unwrap();
            let recovered = store.state(send.id()).unwrap();
            if let Ok(permit) = claim(&store, &send) {
                provider.send(&permit);
            }
            let rebegun = store.begin(
                &send,
                &category(&send),
                &[(Kind::Action, prompt())],
                store.policy_version(),
                FX.now_ms,
            );
            assert!(provider.count() <= 1, "{crash:?}");
            match crash {
                Crash::Claim => {
                    assert_eq!(recovered, Some(State::Expired));
                    assert!(store.unresolved().unwrap().is_empty());
                    assert!(rebegun.is_ok(), "{crash:?}");
                    assert_eq!(provider.count(), 0);
                }
                Crash::Provider | Crash::Recording => {
                    assert_eq!(recovered, Some(State::Unknown), "{crash:?}");
                    assert_eq!(code(rebegun), Code::AlreadyDispatched, "{crash:?}");
                    assert_eq!(store.unresolved().unwrap(), [send.id()], "{crash:?}");
                    let views = store.history(usize::MAX).unwrap();
                    assert_eq!(views[0].outcome, AuditOutcome::Unknown, "{crash:?}");
                }
            }
        }
    }

    #[test]
    fn operations_unknown_result_can_be_reconciled() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let send = op("send-1", "send");
        begin(&store, &send, &[(Kind::Action, prompt())]);
        claim(&store, &send).unwrap();
        store
            .record_outcome(send.id(), &Outcome::Unknown, FX.now_ms)
            .unwrap();
        assert_eq!(store.unresolved().unwrap(), [send.id()]);
        store
            .record_outcome(
                send.id(),
                &Outcome::Completed { provider_ref: None },
                FX.now_ms,
            )
            .unwrap();
        assert!(store.unresolved().unwrap().is_empty());
        assert_eq!(
            code(store.record_outcome(send.id(), &Outcome::Failed { no_effect: true }, FX.now_ms)),
            Code::NotRecordable
        );
        let pending = op("send-2", "send");
        begin(&store, &pending, &[(Kind::Action, prompt())]);
        assert_eq!(
            code(store.record_outcome(pending.id(), &Outcome::Unknown, FX.now_ms)),
            Code::NotDispatched
        );
    }

    #[test]
    fn operations_audit_keeps_no_content() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let secrets: Vec<String> = (0..4)
            .map(|_| format!("{}{}", FX.secret_marker, uuid::Uuid::new_v4().simple()))
            .collect();
        let example = &FX.operations["send"];
        let mut facts = example.facts.clone();
        facts.destination = Destination::new(Place::External, Some(secrets[0].clone())).unwrap();
        facts.resource.document = Some(secrets[1].clone());
        facts.target_version = Some(secrets[2].clone());
        let mut parameters = example.parameters.clone();
        parameters[FX.secret_marker.as_str()] = serde_json::Value::String(secrets[3].clone());
        let send = Operation::new("send-1", FX.turn.clone(), facts, parameters).unwrap();
        let category = category(&send);

        store
            .record_decision(
                &send,
                &Event {
                    kind: Some(Kind::Action),
                    category,
                    source: Source::Policy,
                    verdict: Verdict::Requested,
                    reason: Some(AuditReason::Policy(Reason::ConsequentialAction)),
                    check: Some(CheckSource::Classifier),
                },
                FX.now_ms,
            )
            .unwrap();
        begin(&store, &send, &[(Kind::Action, prompt())]);
        let changed = store.claim_dispatch(send.id(), &secrets[0], FX.now_ms);
        assert_eq!(code(changed), Code::DigestChanged);
        claim(&store, &send).unwrap();
        store
            .record_outcome(
                send.id(),
                &Outcome::Completed {
                    provider_ref: Some(secrets[3].clone()),
                },
                FX.now_ms,
            )
            .unwrap();

        let dump = audit_dump(&store);
        let history = format!("{:?}", store.history(usize::MAX).unwrap());
        assert!(!dump.is_empty());
        for text in [&dump, &history] {
            for secret in &secrets {
                assert!(!text.contains(secret.as_str()), "{secret} leaked");
            }
            assert!(!text.contains(send.digest()), "the digest leaked");
            assert!(!text.contains(&FX.secret_marker), "a secret leaked");
        }
    }

    #[test]
    fn operations_history_reads_as_plain_sentences() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        for (n, said) in FX.history.iter().enumerate() {
            let operation = op(&format!("op-{n}"), &said.operation);
            store
                .record_decision(
                    &operation,
                    &Event {
                        kind: said.kind,
                        category: category(&operation),
                        source: said.source,
                        verdict: said.verdict,
                        reason: None,
                        check: said.check,
                    },
                    FX.now_ms,
                )
                .unwrap();
            let latest = &store.history(1).unwrap()[0];
            assert_eq!(latest.summary, said.text);
            assert_eq!(
                latest.added_by_evy,
                said.check == Some(CheckSource::Classifier)
            );
            assert_eq!(latest.kind, said.kind.map(approval_kind));
            assert_eq!(latest.outcome, said.verdict.outcome());
        }
        let subject = &PERMISSION_STORE.history.subjects[category(&op("x", "send")).as_str()];
        for outcome in &crate::contracts::AUDIT_OUTCOMES {
            for source in Source::ALL {
                for kind in [None, Some(Kind::Access), Some(Kind::Action)] {
                    let checks = CheckSource::ALL.map(Some);
                    for check in std::iter::once(None).chain(checks) {
                        let category = category(&op("x", "send"));
                        let text = sentence(*outcome, source, kind, check, category.as_str());
                        assert!(text.contains(subject.as_str()), "{text}");
                    }
                }
            }
        }
        assert_eq!(
            store.history(usize::MAX).unwrap().len(),
            FX.history.len().min(settings().limits.history_rows)
        );
    }

    #[test]
    fn operations_pruning_keeps_duplicate_prevention() {
        let tmp = tempfile::tempdir().unwrap();
        let mut limited = settings();
        limited.limits.audit_rows = FX.audit_rows;
        let store =
            PermissionStore::open(&crate::config::DataLayout::new(tmp.path()), &limited).unwrap();
        let send = op("send-1", "send");
        begin(&store, &send, &[(Kind::Action, prompt())]);
        claim(&store, &send).unwrap();
        store
            .record_outcome(
                send.id(),
                &Outcome::Completed { provider_ref: None },
                FX.now_ms,
            )
            .unwrap();
        // Three events (allowed, dispatched, completed): only the newest two are kept.
        assert_eq!(store.history(usize::MAX).unwrap().len(), FX.audit_rows);
        store.prune_audit(i64::MAX).unwrap();
        assert!(store.history(usize::MAX).unwrap().is_empty());
        assert_eq!(code(claim(&store, &send)), Code::AlreadyDispatched);
        let again = store.begin(
            &send,
            &category(&send),
            &[(Kind::Action, prompt())],
            store.policy_version(),
            FX.now_ms,
        );
        assert_eq!(code(again), Code::AlreadyDispatched);
    }

    #[test]
    fn operations_unavailable_storage_pauses_protected_work() {
        let tmp = tempfile::tempdir().unwrap();
        let mut impatient = settings();
        impatient.busy_timeout = Duration::ZERO;
        let store =
            PermissionStore::open(&crate::config::DataLayout::new(tmp.path()), &impatient).unwrap();
        let send = op("send-1", "send");
        begin(&store, &send, &[(Kind::Action, prompt())]);

        let blocker = Connection::open(store.path()).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        assert!(matches!(claim(&store, &send), Err(Refusal::Unavailable(_))));
        assert!(matches!(
            store.grant(&new_grant("email_access"), FX.now_ms),
            Err(Refusal::Unavailable(_))
        ));
        assert!(store.recover(FX.now_ms).is_err());
        blocker.execute_batch("ROLLBACK").unwrap();

        assert_eq!(store.state(send.id()).unwrap(), Some(State::Pending));
        assert!(claim(&store, &send).is_ok());
    }
}
