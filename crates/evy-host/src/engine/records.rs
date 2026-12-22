//! What the permission database recorded, read back by tests: audit lines, an operation's
//! state, the operations in a state, a grant's withdrawal. Read-only, on its own connection, so it also works once the
//! engine has stopped.

use std::path::Path;

use anyhow::{Context as _, Result};
use rusqlite::{Connection, OpenFlags, OptionalExtension as _};

/// One audit line: the operation it concerns (if any) and what was recorded about it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AuditRecord {
    pub operation: Option<String>,
    pub source: String,
    pub reason: Option<String>,
    pub outcome: String,
    /// A file operation outside the runtime's workspace.
    pub outside: bool,
}

#[derive(Debug)]
pub struct PermissionRecords {
    conn: Connection,
}

impl PermissionRecords {
    /// `path` is `DataLayout::permissions_db`.
    pub fn open(path: &Path) -> Result<PermissionRecords> {
        let conn = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
            .with_context(|| format!("opening {}", path.display()))?;
        Ok(PermissionRecords { conn })
    }

    /// Every audit line, oldest first.
    pub fn audit(&self) -> Result<Vec<AuditRecord>> {
        let mut query = self
            .conn
            .prepare("SELECT operation, source, reason, outcome, outside FROM audit ORDER BY id")?;
        let rows = query.query_map([], |row| {
            Ok(AuditRecord {
                operation: row.get(0)?,
                source: row.get(1)?,
                reason: row.get(2)?,
                outcome: row.get(3)?,
                outside: row.get(4)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// The stored state of operation `id`, if it was recorded.
    pub fn operation_state(&self, id: &str) -> Result<Option<String>> {
        Ok(self
            .conn
            .query_row("SELECT state FROM operations WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?)
    }

    /// The operations in `state`, oldest first. A hook never learns these ids: they are the
    /// store's own.
    pub fn operations_in(&self, state: &str) -> Result<Vec<String>> {
        let mut query = self
            .conn
            .prepare("SELECT id FROM operations WHERE state = ?1 ORDER BY created_at_ms, id")?;
        let rows = query.query_map([state], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// When grant `id` was withdrawn (`None`: it is unknown or still in force).
    pub fn grant_revoked_at(&self, id: &str) -> Result<Option<i64>> {
        Ok(self
            .conn
            .query_row(
                "SELECT revoked_at_ms FROM grants WHERE id = ?1",
                [id],
                |row| row.get::<_, Option<i64>>(0),
            )
            .optional()?
            .flatten())
    }
}
