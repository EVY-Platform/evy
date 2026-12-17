//! SQLite's own checks on a database file a test wrote, through a second connection: the
//! `store`, `sync` and `engine` tests call it once they have written records.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::path::Path;

use rusqlite::types::Value;
use rusqlite::{Connection, OpenFlags};

/// Asserts that the database at `db` exists, that `PRAGMA foreign_key_check` finds no row whose
/// reference is missing and that `PRAGMA integrity_check` reports `ok`.
pub fn assert_intact(db: &Path) {
    let flags = OpenFlags::default().difference(OpenFlags::SQLITE_OPEN_CREATE);
    let conn = Connection::open_with_flags(db, flags)
        .unwrap_or_else(|e| panic!("cannot open {}: {e}", db.display()));
    let rows = |pragma: &str| -> Vec<Vec<Value>> {
        let mut statement = conn.prepare(pragma).unwrap();
        let width = statement.column_count();
        statement
            .query_map([], |row| (0..width).map(|i| row.get(i)).collect())
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    };
    let dangling = rows("PRAGMA foreign_key_check");
    assert!(
        dangling.is_empty(),
        "{}: rows with missing references: {dangling:?}",
        db.display()
    );
    assert_eq!(
        rows("PRAGMA integrity_check"),
        [[Value::Text("ok".to_owned())]],
        "{}",
        db.display()
    );
}
