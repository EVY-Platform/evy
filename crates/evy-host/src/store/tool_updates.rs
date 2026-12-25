//! What EVY knows of the newer versions of each tool (`tool_updates`), so that a version whose update
//! failed is not tried again after a restart. Local only, like the programs themselves.

use anyhow::{Context, Result};
use rusqlite::params;

use super::Store;
use crate::deps::manager::ToolUpdate;

impl Store {
    pub fn tool_updates(&self) -> Result<Vec<ToolUpdate>> {
        let conn = self.lock();
        let mut rows = conn.prepare(
            "SELECT tool, latest, checked_at_ms, failed_version, failure FROM tool_updates",
        )?;
        let updates = rows.query_map([], |row| {
            Ok(ToolUpdate {
                tool: row.get(0)?,
                latest: row.get(1)?,
                checked_at_ms: row.get(2)?,
                failed_version: row.get(3)?,
                failure: row.get(4)?,
            })
        })?;
        (updates.collect::<rusqlite::Result<_>>()).context("reading the updates of the tools")
    }

    /// Saves all of `updates` or none.
    pub fn save_tool_updates(&self, updates: &[ToolUpdate]) -> Result<()> {
        let mut conn = self.lock();
        let tx = conn.transaction()?;
        for update in updates {
            tx.execute(
                "INSERT INTO tool_updates(tool, latest, checked_at_ms, failed_version, failure)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(tool) DO UPDATE SET
                    latest = excluded.latest, checked_at_ms = excluded.checked_at_ms,
                    failed_version = excluded.failed_version, failure = excluded.failure",
                params![
                    update.tool,
                    update.latest,
                    update.checked_at_ms,
                    update.failed_version,
                    update.failure
                ],
            )
            .with_context(|| format!("saving the updates of {}", update.tool))?;
        }
        tx.commit().context("committing")
    }
}

#[cfg(test)]
mod tests {
    use evy_contracts::installs::Source;

    use super::*;
    use crate::config::{DataLayout, Settings};
    use crate::deps::provider::Resolved;

    #[test]
    fn what_is_known_of_an_update_outlives_the_host_and_a_removed_tool_is_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::defaults();
        let open =
            || Store::open(&DataLayout::new(dir.path()).db(), &settings.engine().store).unwrap();
        let failed = ToolUpdate {
            tool: "pi".to_owned(),
            latest: Some("1.11.0".to_owned()),
            checked_at_ms: Some(1),
            failed_version: Some("1.11.0".to_owned()),
            failure: Some("it broke".to_owned()),
        };
        (open().save_tool_updates(std::slice::from_ref(&failed))).unwrap();
        assert_eq!(
            open().tool_updates().unwrap(),
            std::slice::from_ref(&failed)
        );
        let updated = ToolUpdate {
            failed_version: None,
            failure: None,
            ..failed
        };
        (open().save_tool_updates(std::slice::from_ref(&updated))).unwrap();
        assert_eq!(open().tool_updates().unwrap(), [updated]);

        let program = Resolved {
            tool: "pi".to_owned(),
            program: "/pi".into(),
            version: None,
            source: Source::InstalledByEvy,
        };
        open().remember_program(program).unwrap();
        open().forget_program("pi").unwrap();
        assert_eq!(open().installed_program("pi").unwrap(), None);
    }
}
