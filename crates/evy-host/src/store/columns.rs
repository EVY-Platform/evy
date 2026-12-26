//! Reads a column that holds more than SQLite's own types.

use rusqlite::types::Type;
use serde::de::DeserializeOwned;

/// Reads what a row holds as JSON. One that does not read is a failure of the database.
pub(super) fn stored<T: DeserializeOwned>(json: &str) -> rusqlite::Result<T> {
    serde_json::from_str(json).map_err(|e| unreadable(e.into()))
}

/// A row holds something EVY never writes: that is a failure of the database.
pub(super) fn unreadable(error: anyhow::Error) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(0, Type::Text, error.into())
}
