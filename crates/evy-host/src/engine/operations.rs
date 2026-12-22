//! Operation records: check once, dispatch once, and never guess afterwards.
//!
//! 1. **Identify.** The host gives an intended effect one id before asking anything. Identical
//!    content is never taken to be the same effect; a deliberate second send has its own id.
//! 2. **Check and record.** Immediately before acting, the trusted executor calls
//!    [`PermissionStore::dispatch`]. One immediate transaction verifies that the id is new and
//!    that every saved grant the operation relies on still covers it, records the operation as
//!    dispatching with the authority for each kind of check (the owner's current request, an
//!    answered question or a saved grant) and appends the decision and dispatch events. Exactly
//!    one caller wins; the [`DispatchPermit`] exists only after that commit.
//! 3. **Observe.** The executor passes the operation id to providers that accept an idempotency
//!    key and reports what it saw with [`PermissionStore::record_outcome`]. A timeout alone is
//!    [`Outcome::Unknown`], never a failure.
//! 4. **Recover without guessing.** [`PermissionStore::recover`] runs at start-up: every dispatch
//!    without an outcome becomes unknown. Nothing becomes executable again: an id with a record
//!    is never dispatched a second time, whatever its outcome.
//!
//! The audit history records each decision, automatic or the owner's, and each observed
//! outcome by class only: when, which operation and turn (opaque ids), which kind and category,
//! the policy version, where the decision came from, a reason code and the outcome. Never a
//! prompt, address, recipient, amount, body, secret or digest. Pruning it never touches the
//! operation records that prevent a second dispatch.

use std::collections::BTreeMap;

use anyhow::Context;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use super::grants::{
    PermissionStore, StoreUnavailable, approval_kind, from_word, grant_in, unreadable, word,
};
use super::policy::{Category, CheckSource, Kind, Operation, Reason, TaskSource};
use crate::api::{AuditOutcome, AuditView};
use crate::contracts::{PERMISSION_STORE, PERMISSIONS, fill};

/// Where a dispatched operation is in its life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    /// It may have reached the provider.
    Dispatching,
    Completed,
    Failed,
    /// It may have happened; EVY could not confirm either way and will not retry by itself.
    Unknown,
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
    AuthorityExpired,
    GrantRevoked,
    AccountDisconnected,
    AlreadyDispatched,
    Cancelled,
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
    /// The owner's current instruction covers it.
    OwnerRequest,
    /// The owner approved it in answer to a question; void after the expiry.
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
    /// It failed, and may still have had an effect.
    Failed,
    /// It may or may not have happened, including a timeout.
    Unknown,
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
    policy_version: u32,
    state: State,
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
            "SELECT id, generation, kind, category, policy_version, state, outside
             FROM operations WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, u32>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, bool>(6)?,
                ))
            },
        )
        .optional()?;
    let Some((id, generation, kind, category, policy_version, state, outside)) = row else {
        return Ok(None);
    };
    Ok(Some(Record {
        outside,
        id,
        generation,
        kind: from_word("kind", &kind)?,
        category,
        policy_version,
        state: from_word("state", &state)?,
    }))
}

/// Each kind of check `id` passed and what covered it, access first.
fn authorities_in(conn: &Connection, id: &str) -> anyhow::Result<Vec<(Kind, Source)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT kind, source FROM authorities WHERE operation = ?1 ORDER BY kind",
    )?;
    let rows = stmt.query_map([id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (kind, source) = row?;
        out.push((from_word("kind", &kind)?, from_word("source", &source)?));
    }
    Ok(out)
}

/// What covered the check that names `record` as a whole.
fn primary(conn: &Connection, record: &Record) -> anyhow::Result<Source> {
    let held = authorities_in(conn, &record.id)?;
    Ok((held.iter().find(|(kind, _)| *kind == record.kind))
        .or(held.first())
        .map_or(Source::Policy, |(_, source)| *source))
}

fn ids_in(conn: &Connection, state: State) -> anyhow::Result<Vec<String>> {
    let mut stmt = conn
        .prepare_cached("SELECT id FROM operations WHERE state = ?1 ORDER BY created_at_ms, id")?;
    let rows = stmt.query_map([word(&state)], |row| row.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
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

/// `authority` by kind, access first. Refuses what cannot count for `op` at `now_ms` whatever
/// the store holds.
fn admit<'a>(
    op: &Operation,
    authority: &'a [(Kind, Authority)],
    now_ms: i64,
) -> Result<BTreeMap<Kind, &'a Authority>, Code> {
    let held: BTreeMap<Kind, &Authority> = (authority.iter())
        .map(|(kind, authority)| (*kind, authority))
        .collect();
    if held.len() != authority.len() {
        return Err(Code::InvalidAuthority);
    }
    for authority in held.values() {
        match authority {
            Authority::OwnerRequest if op.source() != TaskSource::Interactive => {
                return Err(Code::InvalidAuthority);
            }
            Authority::PromptResponse { expires_at_ms } if *expires_at_ms <= now_ms => {
                return Err(Code::AuthorityExpired);
            }
            _ => {}
        }
    }
    Ok(held)
}

/// Record `op` as dispatching on `held`, with the decision and dispatch events.
fn insert_in(
    tx: &Transaction<'_>,
    op: &Operation,
    category: &Category,
    held: &BTreeMap<Kind, &Authority>,
    checks: &[(Kind, CheckSource)],
    now_ms: i64,
) -> anyhow::Result<()> {
    let record = Record {
        outside: op.outside(),
        id: op.id().to_owned(),
        generation: i64::try_from(op.generation()).context("turn generation")?,
        kind: class(op),
        category: category.as_str().to_owned(),
        policy_version: PERMISSIONS.policy_version,
        state: State::Dispatching,
    };
    tx.execute(
        "INSERT INTO operations(id, owner, host, generation, kind, category, policy_version,
                                state, created_at_ms, updated_at_ms, outside)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10)",
        params![
            record.id,
            op.owner(),
            op.host(),
            record.generation,
            word(&record.kind),
            record.category,
            record.policy_version,
            word(&record.state),
            now_ms,
            record.outside
        ],
    )?;
    for (kind, authority) in held {
        let grant = match authority {
            Authority::Grant(id) => Some(id.as_str()),
            Authority::PromptResponse { .. } | Authority::OwnerRequest => None,
        };
        let check = (checks.iter())
            .find(|(k, _)| k == kind)
            .map(|(_, check)| *check);
        tx.execute(
            "INSERT INTO authorities(operation, kind, source, grant_id, check_source)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![
                record.id,
                word(kind),
                word(&authority.source()),
                grant,
                check.map(|check| word(&check))
            ],
        )?;
        let mut row = record.row(now_ms, authority.source(), AuditOutcome::Allowed);
        row.kind = Some(*kind);
        row.grant = grant;
        row.check = check;
        append(tx, &row)?;
    }
    if held.is_empty() {
        append(
            tx,
            &record.row(now_ms, Source::Policy, AuditOutcome::Allowed),
        )?;
    }
    let source = primary(tx, &record)?;
    append(tx, &record.row(now_ms, source, AuditOutcome::Dispatched))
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

    /// Record `op` as dispatched on `authority` and give the one permit to run it, in one
    /// transaction. `authority` has one entry per kind of check it needed (none for an operation
    /// the policy let proceed by itself), and `checks` which answer required each. `category` is
    /// its assessed subject.
    ///
    /// An id already recorded, or a grant that does not cover `op` now, is refused. A refusal or
    /// a database error records nothing.
    pub(crate) fn dispatch(
        &self,
        op: &Operation,
        category: &Category,
        authority: &[(Kind, Authority)],
        checks: &[(Kind, CheckSource)],
        now_ms: i64,
    ) -> Result<DispatchPermit, Refusal> {
        let held = admit(op, authority, now_ms).map_err(Refusal::Refused)?;
        let outcome = self.audited(|tx| {
            if record_in(tx, op.id())?.is_some() {
                return Ok(Err(Code::AlreadyDispatched));
            }
            for (kind, authority) in &held {
                let Authority::Grant(id) = authority else {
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
            insert_in(tx, op, category, &held, checks, now_ms)?;
            Ok(Ok(()))
        })?;
        outcome.map_err(Refusal::Refused)?;
        Ok(DispatchPermit {
            operation: op.id().to_owned(),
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
            }
            let (state, provider_ref, audit) = match &outcome {
                Outcome::Completed { provider_ref } => (
                    State::Completed,
                    provider_ref.as_deref(),
                    AuditOutcome::Completed,
                ),
                Outcome::Failed => (State::Failed, None, AuditOutcome::Failed),
                Outcome::Unknown => (State::Unknown, None, AuditOutcome::Unknown),
            };
            tx.execute(
                "UPDATE operations SET state = ?2, provider_ref = ?3, updated_at_ms = ?4
                 WHERE id = ?1",
                params![id, word(&state), provider_ref, now_ms],
            )?;
            let source = primary(tx, &record)?;
            append(tx, &record.row(now_ms, source, audit))?;
            Ok(Ok(()))
        })?;
        result.map_err(Refusal::Refused)
    }

    /// After a restart: mark every dispatch without a recorded outcome unknown. Nothing is made
    /// executable. Returns how many were marked.
    pub(crate) fn recover(&self, now_ms: i64) -> Result<usize, StoreUnavailable> {
        self.audited(|tx| {
            let ids = ids_in(tx, State::Dispatching)?;
            for id in &ids {
                let record = record_in(tx, id)?.context("a listed operation is missing")?;
                tx.execute(
                    "UPDATE operations SET state = ?2, updated_at_ms = ?3 WHERE id = ?1",
                    params![id, word(&State::Unknown), now_ms],
                )?;
                let mut row = record.row(now_ms, Source::Recovery, AuditOutcome::Unknown);
                row.reason = Some(AuditReason::Store(Code::Restart));
                append(tx, &row)?;
            }
            Ok(ids.len())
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
                    policy_version: PERMISSIONS.policy_version,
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
            let kind: Option<Kind> = kind
                .as_deref()
                .map(|kind| from_word("kind", kind))
                .transpose()?;
            let source: Source = from_word("source", &source)?;
            let outcome: AuditOutcome = from_word("outcome", &outcome)?;
            let check: Option<CheckSource> = check
                .as_deref()
                .map(|check| from_word("check_source", check))
                .transpose()?;
            out.push(AuditView {
                ts_ms,
                kind: kind.map(approval_kind),
                summary: sentence(outcome, source, kind, check, &category)?,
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
) -> anyhow::Result<String> {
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
    let subject = (history.subjects.get(category)).ok_or_else(|| unreadable("category"))?;
    Ok(fill(text, &[("subject", subject)]))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier};
    use std::time::Duration;

    use evy_test_support::faults::{self, Write, WriteFault};

    use super::*;
    use crate::engine::grants::GrantId;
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

    fn dispatch(
        store: &PermissionStore,
        op: &Operation,
        authority: &[(Kind, Authority)],
        now_ms: i64,
    ) -> Result<DispatchPermit, Refusal> {
        store.dispatch(op, &category(op), authority, &[], now_ms)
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
    fn operations_dispatch_once_and_record_the_outcome() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let send = op("send-1", "send");
        let authority = [(Kind::Action, prompt())];
        let checks = [(Kind::Action, CheckSource::Classifier)];
        let permit = store
            .dispatch(&send, &category(&send), &authority, &checks, FX.now_ms)
            .unwrap();
        assert_eq!(permit.idempotency_key(), send.id());
        let added: Vec<_> = (store.history(usize::MAX).unwrap().into_iter())
            .map(|view| (view.outcome, view.added_by_evy))
            .collect();
        assert_eq!(
            added,
            [
                (AuditOutcome::Dispatched, false),
                (AuditOutcome::Allowed, true)
            ]
        );
        assert_eq!(store.state(send.id()).unwrap(), Some(State::Dispatching));
        assert_eq!(
            authorities_in(&store.lock(), send.id()).unwrap(),
            [(Kind::Action, Source::Prompt)]
        );
        let audit = audit_dump(&store);
        assert_eq!(
            code(dispatch(&store, &send, &authority, FX.now_ms)),
            Code::AlreadyDispatched
        );
        assert_eq!(store.state(send.id()).unwrap(), Some(State::Dispatching));
        assert_eq!(audit_dump(&store), audit);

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
            code(store.record_outcome("never-dispatched", &Outcome::Unknown, FX.now_ms)),
            Code::UnknownOperation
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

    /// Every refusal at the store: a withdrawn, disconnected or expired grant, one that covers
    /// something else and one that never existed.
    #[test]
    fn operations_refused_dispatch_leaves_no_record() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let life = i64::try_from(settings().grant_lifetime.as_millis()).unwrap();
        let action = new_grant("email_action");
        let disconnected = store.grant(&action, FX.now_ms).unwrap();
        let account = action.account.as_deref().unwrap();
        assert_eq!(store.disconnect(account, FX.now_ms).unwrap(), 1);
        let revoked = store.grant(&action, FX.now_ms).unwrap();
        assert!(store.revoke(&revoked, FX.now_ms).unwrap());
        let kept = store.grant(&action, FX.now_ms).unwrap();
        let elsewhere = store
            .grant(&new_grant("documents_edit"), FX.now_ms)
            .unwrap();
        let unknown = GrantId::from("never-saved".to_owned());
        let audit = audit_dump(&store);

        let send = op("send-1", "send");
        for (grant, now_ms, expected) in [
            (revoked, FX.now_ms, Code::GrantRevoked),
            (disconnected, FX.now_ms, Code::AccountDisconnected),
            (kept.clone(), FX.now_ms + life, Code::AuthorityExpired),
            (elsewhere, FX.now_ms, Code::GrantMismatch),
            (unknown, FX.now_ms, Code::UnknownGrant),
        ] {
            let authority = [(Kind::Action, Authority::Grant(grant))];
            assert_eq!(code(dispatch(&store, &send, &authority, now_ms)), expected);
            assert_eq!(store.state(send.id()).unwrap(), None, "{expected:?}");
            assert_eq!(audit_dump(&store), audit, "{expected:?}");
        }
        let authority = [(Kind::Action, Authority::Grant(kept))];
        assert!(dispatch(&store, &send, &authority, FX.now_ms + life - 1).is_ok());
    }

    #[test]
    fn operations_failed_dispatch_records_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let send = op("send-1", "send");
        let authority = [(Kind::Action, prompt())];
        for table in ["operations", "authorities", "audit"] {
            let fault = WriteFault::on(store.path(), table, &[Write::Insert]);
            let Err(Refusal::Unavailable(error)) = dispatch(&store, &send, &authority, FX.now_ms)
            else {
                panic!("the {table} insert did not fail the dispatch");
            };
            assert!(error.to_string().contains(faults::MESSAGE), "{error}");
            drop(fault);
            assert_eq!(store.state(send.id()).unwrap(), None, "{table}");
            let held = authorities_in(&store.lock(), send.id()).unwrap();
            assert!(held.is_empty(), "{table}");
            assert!(outcomes(&store).is_empty(), "{table}");
        }
        assert!(dispatch(&store, &send, &authority, FX.now_ms).is_ok());
    }

    #[test]
    fn operations_double_dispatch_gives_one_permit() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(open(tmp.path()));
        let other = Arc::new(open(tmp.path()));
        let send = Arc::new(op("send-1", "send"));
        let barrier = Arc::new(Barrier::new(4));
        let threads: Vec<_> = [&store, &store, &other, &other]
            .into_iter()
            .map(|s| {
                let (s, send, barrier) = (Arc::clone(s), Arc::clone(&send), Arc::clone(&barrier));
                std::thread::spawn(move || {
                    barrier.wait();
                    dispatch(&s, &send, &[(Kind::Action, prompt())], FX.now_ms)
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
    fn operations_concurrent_revoke_and_dispatch() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(open(tmp.path()));
        let mut dispatched = 0;
        let mut refused = 0;
        for round in 0..FX.race_rounds {
            let grant = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
            let send = Arc::new(op(&format!("send-{round}"), "send"));
            let authority = [(Kind::Action, Authority::Grant(grant.clone()))];
            let barrier = Arc::new(Barrier::new(2));
            let dispatcher = {
                let (store, send, barrier) =
                    (Arc::clone(&store), Arc::clone(&send), Arc::clone(&barrier));
                let authority = authority.clone();
                std::thread::spawn(move || {
                    barrier.wait();
                    dispatch(&store, &send, &authority, FX.now_ms)
                })
            };
            let revoker = {
                let (store, barrier) = (Arc::clone(&store), Arc::clone(&barrier));
                std::thread::spawn(move || {
                    barrier.wait();
                    store.revoke(&grant, FX.now_ms).unwrap()
                })
            };
            let permit = dispatcher.join().unwrap();
            assert!(revoker.join().unwrap());
            match permit {
                Ok(_) => {
                    dispatched += 1;
                    assert_eq!(store.state(send.id()).unwrap(), Some(State::Dispatching));
                }
                Err(e) => {
                    refused += 1;
                    assert_eq!(e.code(), Some(Code::GrantRevoked));
                    assert_eq!(store.state(send.id()).unwrap(), None);
                }
            }
            assert!(dispatch(&store, &send, &authority, FX.now_ms).is_err());
        }
        assert_eq!(dispatched + refused, FX.race_rounds);
    }

    #[test]
    fn operations_expired_prompt_response_is_refused() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let send = op("send-1", "send");
        let authority = [(Kind::Action, prompt())];
        let late = FX.now_ms + FX.answer_ms;
        assert_eq!(
            code(dispatch(&store, &send, &authority, late)),
            Code::AuthorityExpired
        );
        assert_eq!(store.state(send.id()).unwrap(), None);
        assert!(outcomes(&store).is_empty());
        assert!(dispatch(&store, &send, &authority, late - 1).is_ok());
    }

    #[test]
    fn operations_reissue_does_not_resurrect_expired_authority() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let life = i64::try_from(settings().grant_lifetime.as_millis()).unwrap();
        let old = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
        let later = FX.now_ms + life;
        let renewed = store.grant(&new_grant("email_action"), later).unwrap();
        assert_ne!(old, renewed);
        let send = op("send-1", "send");
        let on = |grant| [(Kind::Action, Authority::Grant(grant))];
        assert_eq!(
            code(dispatch(&store, &send, &on(old), later)),
            Code::AuthorityExpired
        );
        assert_eq!(store.state(send.id()).unwrap(), None);
        assert!(dispatch(&store, &send, &on(renewed), later).is_ok());
    }

    #[test]
    fn operations_owner_request_counts_once_and_never_scheduled() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let send = op("send-1", "send");
        let request = [(Kind::Action, Authority::OwnerRequest)];
        assert!(dispatch(&store, &send, &request, FX.now_ms).is_ok());
        assert_eq!(
            code(dispatch(&store, &send, &request, FX.now_ms)),
            Code::AlreadyDispatched
        );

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
        assert_eq!(
            code(dispatch(&store, &scheduled, &request, FX.now_ms)),
            Code::InvalidAuthority
        );
        assert_eq!(store.state(scheduled.id()).unwrap(), None);
        let twice = op("send-3", "send");
        let both = [
            (Kind::Action, Authority::OwnerRequest),
            (Kind::Action, prompt()),
        ];
        assert_eq!(
            code(dispatch(&store, &twice, &both, FX.now_ms)),
            Code::InvalidAuthority
        );
        assert_eq!(store.state(twice.id()).unwrap(), None);
    }

    #[test]
    fn operations_no_automatic_retry() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let provider = Provider::default();
        let send = op("send-1", "send");
        let authority = [(Kind::Action, prompt())];
        provider.send(&dispatch(&store, &send, &authority, FX.now_ms).unwrap());
        store
            .record_outcome(send.id(), &Outcome::Failed, FX.now_ms)
            .unwrap();
        assert_eq!(store.recover(FX.now_ms).unwrap(), 0);
        assert_eq!(store.state(send.id()).unwrap(), Some(State::Failed));
        assert_eq!(
            code(dispatch(&store, &send, &authority, FX.now_ms)),
            Code::AlreadyDispatched
        );
        assert_eq!(provider.count(), 1);
    }

    #[test]
    fn operations_restart_recovers_without_guessing() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let grant = store.grant(&new_grant("email_action"), FX.now_ms).unwrap();
        let sent = op("send-1", "send");
        let on_grant = op("send-2", "send");
        let done = op("send-3", "send");
        let request = [(Kind::Action, Authority::OwnerRequest)];
        let granted = [(Kind::Action, Authority::Grant(grant))];
        dispatch(&store, &sent, &request, FX.now_ms).unwrap();
        dispatch(&store, &on_grant, &granted, FX.now_ms).unwrap();
        dispatch(&store, &done, &request, FX.now_ms).unwrap();
        let completed = Outcome::Completed { provider_ref: None };
        store
            .record_outcome(done.id(), &completed, FX.now_ms)
            .unwrap();
        drop(store);

        let store = open(tmp.path());
        assert_eq!(store.recover(FX.now_ms).unwrap(), 2);
        for (interrupted, authority) in [(&sent, &request), (&on_grant, &granted)] {
            assert_eq!(store.state(interrupted.id()).unwrap(), Some(State::Unknown));
            assert_eq!(
                code(dispatch(&store, interrupted, authority, FX.now_ms)),
                Code::AlreadyDispatched
            );
        }
        assert_eq!(store.state(done.id()).unwrap(), Some(State::Completed));
        assert_eq!(store.unresolved().unwrap(), [sent.id(), on_grant.id()]);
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
                AuditOutcome::Unknown,
                AuditOutcome::Completed
            ]
        );
        assert_eq!(store.recover(FX.now_ms).unwrap(), 0);
    }

    #[test]
    fn operations_crash_at_each_boundary() {
        #[derive(Clone, Copy, Debug)]
        /// The step the process dies just before.
        enum Crash {
            Dispatch,
            Provider,
            Recording,
        }
        for crash in [Crash::Dispatch, Crash::Provider, Crash::Recording] {
            let tmp = tempfile::tempdir().unwrap();
            let provider = Provider::default();
            let send = op("send-1", "send");
            let authority = [(Kind::Action, prompt())];
            {
                let store = open(tmp.path());
                match crash {
                    Crash::Dispatch => {}
                    Crash::Provider => {
                        dispatch(&store, &send, &authority, FX.now_ms).unwrap();
                    }
                    Crash::Recording => {
                        provider.send(&dispatch(&store, &send, &authority, FX.now_ms).unwrap());
                    }
                }
            }
            let store = open(tmp.path());
            store.recover(FX.now_ms).unwrap();
            let recovered = store.state(send.id()).unwrap();
            let unresolved = store.unresolved().unwrap();
            let again = dispatch(&store, &send, &authority, FX.now_ms);
            if let Ok(permit) = &again {
                provider.send(permit);
            }
            assert!(provider.count() <= 1, "{crash:?}");
            match crash {
                Crash::Dispatch => {
                    assert_eq!(recovered, None);
                    assert!(unresolved.is_empty());
                    assert!(again.is_ok());
                }
                Crash::Provider | Crash::Recording => {
                    assert_eq!(recovered, Some(State::Unknown), "{crash:?}");
                    assert_eq!(code(again), Code::AlreadyDispatched, "{crash:?}");
                    assert_eq!(unresolved, [send.id()], "{crash:?}");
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
        dispatch(&store, &send, &[(Kind::Action, prompt())], FX.now_ms).unwrap();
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
            code(store.record_outcome(send.id(), &Outcome::Failed, FX.now_ms)),
            Code::NotRecordable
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
        dispatch(&store, &send, &[(Kind::Action, prompt())], FX.now_ms).unwrap();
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
                        let text =
                            sentence(*outcome, source, kind, check, category.as_str()).unwrap();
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
    fn operations_history_names_only_categories_evy_writes() {
        let tmp = tempfile::tempdir().unwrap();
        let store = open(tmp.path());
        let id = store.grant(&new_grant("email_access"), FX.now_ms).unwrap();
        assert!(store.revoke(&id, FX.now_ms).unwrap());
        let write = |category: &str| {
            store
                .lock()
                .execute("UPDATE audit SET category = ?1", [category])
                .unwrap()
        };
        let unknown = &PERMISSIONS.vocabulary.unknown_category;
        write(unknown);
        let subject = &PERMISSION_STORE.history.subjects[unknown];
        assert!(store.history(1).unwrap()[0].summary.contains(subject));
        write("borrowed");
        let error = store.history(1).unwrap_err().to_string();
        assert!(error.contains("category"), "{error}");
        assert!(!error.contains("borrowed"), "{error}");
    }

    #[test]
    fn operations_pruning_keeps_duplicate_prevention() {
        let tmp = tempfile::tempdir().unwrap();
        let mut limited = settings();
        limited.limits.audit_rows = FX.audit_rows;
        let store =
            PermissionStore::open(&crate::config::DataLayout::new(tmp.path()), &limited).unwrap();
        let send = op("send-1", "send");
        dispatch(&store, &send, &[(Kind::Action, prompt())], FX.now_ms).unwrap();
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
        assert_eq!(
            code(dispatch(
                &store,
                &send,
                &[(Kind::Action, prompt())],
                FX.now_ms
            )),
            Code::AlreadyDispatched
        );
    }

    #[test]
    fn operations_unavailable_storage_pauses_protected_work() {
        let tmp = tempfile::tempdir().unwrap();
        let mut impatient = settings();
        impatient.busy_timeout = Duration::ZERO;
        let store =
            PermissionStore::open(&crate::config::DataLayout::new(tmp.path()), &impatient).unwrap();
        let send = op("send-1", "send");
        let authority = [(Kind::Action, prompt())];

        let blocker = Connection::open(store.path()).unwrap();
        blocker.execute_batch("BEGIN EXCLUSIVE").unwrap();
        assert!(matches!(
            dispatch(&store, &send, &authority, FX.now_ms),
            Err(Refusal::Unavailable(_))
        ));
        assert!(matches!(
            store.grant(&new_grant("email_access"), FX.now_ms),
            Err(Refusal::Unavailable(_))
        ));
        assert!(store.recover(FX.now_ms).is_err());
        blocker.execute_batch("ROLLBACK").unwrap();

        assert_eq!(store.state(send.id()).unwrap(), None);
        assert!(dispatch(&store, &send, &authority, FX.now_ms).is_ok());
    }
}
