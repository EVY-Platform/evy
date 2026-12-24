//! The programs EVY uses outside its own folder (`installed_programs`), and who installed each.
//! Local only: they say something about this computer alone.

use std::path::PathBuf;

use anyhow::{Context, Result};
use evy_contracts::installs::Source;
use rusqlite::{OptionalExtension as _, TransactionBehavior, params};

use super::Store;
use crate::deps::provider::Resolved;
use crate::disk::path_text;

impl Store {
    /// The program EVY last used as `tool`.
    pub(crate) fn installed_program(&self, tool: &str) -> Result<Option<Resolved>> {
        program_in(&self.lock(), tool)
    }

    /// Saves the program EVY uses as `tool` now, and returns what is saved: a program found where
    /// EVY once installed it is still EVY's.
    pub(crate) fn remember_program(&self, now: Resolved) -> Result<Resolved> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut now = now;
        if let Some(before) = program_in(&tx, &now.tool)?
            && before.program == now.program
        {
            now.version = now.version.or(before.version);
            if before.source == Source::InstalledByEvy {
                now.source = before.source;
            }
        }
        tx.execute(
            "INSERT INTO installed_programs(tool, program, version, source) VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(tool) DO UPDATE SET
                program = excluded.program, version = excluded.version, source = excluded.source",
            params![
                now.tool,
                path_text(&now.program)?,
                now.version,
                now.source.as_str()
            ],
        )
        .with_context(|| format!("saving where {} is", now.tool))?;
        tx.commit().context("committing")?;
        Ok(now)
    }
}

fn program_in(conn: &rusqlite::Connection, tool: &str) -> Result<Option<Resolved>> {
    let row = conn
        .query_row(
            "SELECT program, version, source FROM installed_programs WHERE tool = ?1",
            [tool],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()
        .with_context(|| format!("reading where {tool} is"))?;
    let Some((program, version, source)) = row else {
        return Ok(None);
    };
    Ok(Some(Resolved {
        tool: tool.to_owned(),
        program: PathBuf::from(program),
        version,
        source: serde_json::from_value(serde_json::Value::String(source))
            .with_context(|| format!("who installed {tool}"))?,
    }))
}
