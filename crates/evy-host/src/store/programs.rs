//! The programs EVY uses outside its own folder (`installed_programs`), and who installed each.
//! Local only: they say something about this computer alone.

use std::path::PathBuf;

use anyhow::{Context, Result};
use rusqlite::{OptionalExtension as _, TransactionBehavior, params};

use super::Store;
use crate::deps::provider::Resolved;
use crate::disk::path_text;

impl Store {
    /// The program EVY last used as `tool`.
    pub(crate) fn installed_program(&self, tool: &str) -> Result<Option<Resolved>> {
        program_in(&self.lock(), tool)
    }

    /// Saves the programs EVY uses now, all or none, and returns what is saved of each. Who installed
    /// one is what the look at it says: the owner may have put another one where EVY's was.
    pub(crate) fn remember_programs(&self, mut programs: Vec<Resolved>) -> Result<Vec<Resolved>> {
        let mut conn = self.lock();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        for now in &mut programs {
            remember_in(&tx, now)?;
        }
        tx.commit().context("committing")?;
        Ok(programs)
    }

    /// [`Self::remember_programs`] of one.
    pub(crate) fn remember_program(&self, now: Resolved) -> Result<Resolved> {
        let saved = self.remember_programs(vec![now])?.pop();
        saved.context("what was saved is not known")
    }

    /// EVY removed `tool`.
    pub fn forget_program(&self, tool: &str) -> Result<()> {
        self.lock()
            .execute("DELETE FROM installed_programs WHERE tool = ?1", [tool])
            .with_context(|| format!("forgetting where {tool} was"))?;
        Ok(())
    }
}

/// Saves `now`, unless that is what is saved already. One without a version keeps what is known of it.
fn remember_in(conn: &rusqlite::Connection, now: &mut Resolved) -> Result<()> {
    let before = program_in(conn, &now.tool)?;
    if let Some(before) = &before
        && before.program == now.program
        && now.version.is_none()
    {
        now.version.clone_from(&before.version);
    }
    if before.as_ref() == Some(now) {
        return Ok(());
    }
    conn.execute(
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
    Ok(())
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
