//! What makes an install one EVY starts from: the checks run on it.

use std::ffi::OsString;
use std::path::Path;

use anyhow::{Result, ensure};

use super::{Installer, MinimumCheck, Plan, Values};
use crate::deps::command;
use crate::text::version_at_least;

impl Installer {
    /// Runs `plan`'s `install_checks` on the install in `dir`.
    pub(super) async fn install_checks(
        &self,
        plan: &Plan,
        values: &Values,
        dir: &Path,
    ) -> Result<()> {
        let env = self.step_environment(plan, values)?;
        for check in &plan.recipe.install_checks {
            self.install_check(plan, values, check, &env, dir).await?;
        }
        Ok(())
    }

    async fn install_check(
        &self,
        plan: &Plan,
        values: &Values,
        check: &MinimumCheck,
        env: &[(OsString, OsString)],
        cwd: &Path,
    ) -> Result<()> {
        let label = &plan.label;
        let argv = check
            .minimum
            .iter()
            .map(|a| values.fill(a))
            .collect::<Result<Vec<_>>>()?;
        let output = command::output(&argv, cwd, env, self.settings.check_timeout).await?;
        ensure!(
            output.status.success(),
            "{label}: checking {} failed ({})",
            check.what,
            output.status
        );
        let found = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        let at_least = values.fill(&check.at_least)?;
        ensure!(
            version_at_least(&found, &at_least)?,
            "{label}: {} is {found}, EVY needs at least {at_least}",
            check.what
        );
        Ok(())
    }
}
