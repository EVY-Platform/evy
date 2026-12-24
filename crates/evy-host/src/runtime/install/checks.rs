//! What makes an install one EVY starts from: the checks run on it, and marking one that turned out
//! not to be for a rebuild.

use std::ffi::OsString;
use std::path::Path;

use anyhow::{Context as _, Error, Result, anyhow, ensure};
use evy_contracts::runtime_names::RuntimeKind;

use super::{
    Installer, MinimumCheck, Plan, TOOLCHAIN, Values, command_output, lock, packaged, remove_path,
};
use crate::acp::MissingFeature;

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
        let output = command_output(&argv, cwd, env, self.settings.check_timeout).await?;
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

    /// Marks the install of `plan` for a rebuild: without its marker the next
    /// [`Installer::ensure`] builds it again.
    pub(super) async fn condemn(&self, plan: &Plan) -> Result<()> {
        let this = self.absolute()?;
        let _lock = lock(&this.installs.join(&TOOLCHAIN.layout.lock)).await?;
        remove_path(&plan.dir(&this.installs).join(&TOOLCHAIN.layout.marker))
            .with_context(|| format!("marking {}'s install for a rebuild", plan.label))
    }

    /// The `error` a start of `kind` failed with. If its agent lacks a feature EVY needs, the
    /// install is marked for a rebuild first; [`MissingFeature`] stays in the answer only if that
    /// worked, so it always means that preparing `kind` again reinstalls it.
    pub(crate) async fn after_failed_start(&self, kind: RuntimeKind, error: Error) -> Error {
        if error.downcast_ref::<MissingFeature>().is_none() {
            return error;
        }
        let condemned = match packaged(kind) {
            Ok(plan) => self.condemn(plan).await,
            Err(e) => Err(e),
        };
        match condemned {
            Ok(()) => error,
            Err(e) => anyhow!("{error:#}; {e:#}"),
        }
    }
}

pub(super) fn version_at_least(found: &str, minimum: &str) -> Result<bool> {
    let parse = |text: &str| -> Result<Vec<u64>> {
        text.split('.')
            .map(|part| {
                part.parse::<u64>()
                    .with_context(|| format!("{text:?} is not a dotted version"))
            })
            .collect()
    };
    Ok(parse(found)? >= parse(minimum)?)
}
