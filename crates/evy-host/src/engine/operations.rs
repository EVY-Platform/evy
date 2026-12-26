//! Operation records: check once, dispatch once, and never guess afterwards.
//!
//! The host gives an intended effect one id before asking anything. Identical content is never
//! taken to be the same effect; a deliberate second send has its own id. Immediately before acting,
//! the trusted executor calls [`PermissionStore::dispatch`], and it reports what it saw with
//! [`PermissionStore::record_outcome`]. An id with a record is never dispatched a second time,
//! whatever its outcome.
//!
//! The audit history records each decision and observed outcome by class only ([`Row`]).

use std::collections::BTreeMap;

use anyhow::Context;
use evy_contracts::fill;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use super::audit::{AuditReason, Code, Row, Source, append, from_word, unreadable, word};
use super::grants::{PermissionStore, Refusal, StoreUnavailable, approval_kind, grant_in};
use super::policy::{Category, Check, Operation, TaskSource};
use crate::api::{AuditOutcome, AuditView};
use crate::engine::grants::PERMISSION_STORE;
use crate::engine::policy::table::{CheckSource, Kind, PERMISSIONS, Reason};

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

/// Permission to dispatch one operation once. Only the store makes one, after the
/// transaction that dispatches the operation has committed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct DispatchPermit {
    operation: String,
}

impl DispatchPermit {
    pub(crate) fn operation(&self) -> &str {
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
    /// It may or may not have happened. A timeout alone is this, never a failure.
    Unknown,
}

impl From<evy_contracts::Outcome> for Outcome {
    fn from(reported: evy_contracts::Outcome) -> Outcome {
        match reported {
            evy_contracts::Outcome::Completed => Outcome::Completed { provider_ref: None },
            evy_contracts::Outcome::Failed => Outcome::Failed,
            evy_contracts::Outcome::Unknown => Outcome::Unknown,
        }
    }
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

impl Event {
    pub(super) fn decided(
        category: Category,
        source: Source,
        verdict: Verdict,
        reason: AuditReason,
    ) -> Event {
        Event {
            kind: None,
            category,
            source,
            verdict,
            reason: Some(reason),
            check: None,
        }
    }

    /// A denial without a question: by the owner's own words when they prohibited it, else by
    /// policy.
    pub(super) fn denied(category: Category, reason: AuditReason) -> Event {
        let source = match reason {
            AuditReason::Policy(Reason::OwnerProhibited) => Source::OwnerRequest,
            _ => Source::Policy,
        };
        Event::decided(category, source, Verdict::Denied, reason)
    }

    pub(super) fn prompted(check: &Check, verdict: Verdict) -> Event {
        Event {
            kind: Some(check.kind),
            category: check.category.clone(),
            source: Source::Prompt,
            verdict,
            reason: Some(AuditReason::Policy(check.reason)),
            check: Some(check.source),
        }
    }
}

struct Record {
    outside: bool,
    id: String,
    generation: i64,
    kind: Kind,
    category: String,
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
            "SELECT id, generation, kind, category, state, outside
             FROM operations WHERE id = ?1",
            [id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, bool>(5)?,
                ))
            },
        )
        .optional()?;
    let Some((id, generation, kind, category, state, outside)) = row else {
        return Ok(None);
    };
    Ok(Some(Record {
        outside,
        id,
        generation,
        kind: from_word("kind", &kind)?,
        category,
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
    if only_reads(op) {
        Kind::Access
    } else {
        Kind::Action
    }
}

/// Whether `op` changes nothing: its effect is the one an access request asks for.
pub(super) fn only_reads(op: &Operation) -> bool {
    op.effect().kind() == PERMISSIONS.intent.access_effect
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
        state: State::Dispatching,
    };
    tx.execute(
        "INSERT INTO operations(id, owner, host, generation, kind, category,
                                state, created_at_ms, updated_at_ms, outside)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, ?9)",
        params![
            record.id,
            op.owner(),
            op.host(),
            record.generation,
            word(&record.kind),
            record.category,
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
    /// Record `op` as dispatched on `authority` and give the one permit to run it, in one
    /// transaction. `authority` has one entry per kind of check it needed (none for an operation
    /// the policy let proceed by itself), and `checks` which answer required each. `category` is
    /// its assessed subject.
    ///
    /// An id already recorded, or a grant that does not cover `op` now, is refused. A refusal or
    /// a database error records nothing.
    ///
    /// The transaction is immediate, so exactly one caller wins, and the permit exists only after
    /// its commit.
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
                    source: event.source,
                    reason: event.reason,
                    outcome: event.verdict.outcome(),
                    check: event.check,
                    outside: op.outside(),
                },
            )
        })
    }

    /// `None`: it was never dispatched.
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
mod tests;
