//! Write failures for a store under test.
//!
//! A [`WriteFault`] makes the chosen writes to one table fail, through triggers added over a
//! second connection to the database file. The store under test keeps its own connection and
//! its real SQL, so a test sees the failure exactly where a full disk or a broken row would
//! raise it. Dropping the fault removes the triggers.

use std::path::Path;

use evy_host::store::settings_keys;
use rusqlite::Connection;

/// The error text a failed write carries.
pub const MESSAGE: &str = "injected failure";

/// A kind of write to a table.
#[derive(Debug, Clone, Copy)]
pub enum Write<'a> {
    Insert,
    Update,
    /// An update that sets this column.
    UpdateOf(&'a str),
    Delete,
}

impl Write<'_> {
    fn event(self) -> String {
        match self {
            Write::Insert => "INSERT".into(),
            Write::Update => "UPDATE".into(),
            Write::UpdateOf(column) => format!("UPDATE OF {column}"),
            Write::Delete => "DELETE".into(),
        }
    }
}

/// Failing writes on one table, for as long as the value lives.
#[derive(Debug)]
#[must_use = "the writes fail only while the fault is alive"]
pub struct WriteFault {
    db: Connection,
    triggers: Vec<String>,
}

impl WriteFault {
    /// Every one of `writes` to `table` fails.
    pub fn on(db: &Path, table: &str, writes: &[Write<'_>]) -> WriteFault {
        Self::add(db, table, writes, "")
    }

    /// Those of `writes` (inserts, updates) that save the selected runtime fail. Other
    /// settings are still written.
    pub fn on_selected_runtime(db: &Path, writes: &[Write<'_>]) -> WriteFault {
        let key = settings_keys::selected_runtime().replace('\'', "''");
        Self::add(db, "settings", writes, &format!("WHEN NEW.key = '{key}'"))
    }

    fn add(db: &Path, table: &str, writes: &[Write<'_>], when: &str) -> WriteFault {
        let db = Connection::open(db).expect("open the database for fault injection");
        let mut triggers = Vec::new();
        for (n, write) in writes.iter().enumerate() {
            let name = format!("fault_{table}_{n}");
            let event = write.event();
            db.execute_batch(&format!(
                "CREATE TRIGGER {name} BEFORE {event} ON {table} {when} \
                 BEGIN SELECT RAISE(ABORT, '{MESSAGE}'); END;"
            ))
            .expect("add the failing trigger");
            triggers.push(name);
        }
        WriteFault { db, triggers }
    }
}

impl Drop for WriteFault {
    fn drop(&mut self) {
        for name in &self.triggers {
            let dropped = self.db.execute_batch(&format!("DROP TRIGGER {name}"));
            // A second panic would abort the test before it reports the first.
            if !std::thread::panicking() {
                dropped.expect("remove the failing trigger");
            }
        }
    }
}
