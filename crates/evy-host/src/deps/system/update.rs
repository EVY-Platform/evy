//! Brings a copy that is there up to date and goes back to its earlier version when the new one does
//! not work, or when the host ended before it knew. Also removes a copy EVY installed.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use evy_contracts::installs::Source;
use evy_contracts::{fill, version};

use super::kept::{self, Brew, Kept, KeptBy};
use super::spec::{Evidence, HOMEBREW, Step};
use super::{Setting, SystemTool, ask_version, ownership, runnable};
use crate::deps::elevate::Refused;
use crate::deps::installs::MESSAGES;
use crate::deps::progress::ProgressSink;
use crate::deps::provider::{
    AfterFailure, FailedUpdate, Provider as _, Resolved, UpdateProgress, UpdateWay,
};
use crate::disk::{blocking, path_text, remove_if_present, remove_path};

/// What updates a copy.
enum Updater {
    Official,
    Homebrew(Brew),
    /// Nothing EVY has, for this reason.
    Nobody(String),
}

fn unchanged(error: anyhow::Error) -> FailedUpdate {
    FailedUpdate {
        error,
        after: AfterFailure::Unchanged,
    }
}

/// `error`, and what went wrong after it.
fn and_then(error: anyhow::Error, after: Result<()>) -> anyhow::Error {
    let Err(after) = after else {
        return error;
    };
    let both = format!("{error}; {after:#}");
    error.context(both)
}

fn about(message: &str, program: &Path) -> String {
    fill(message, &[("program", &program.display().to_string())])
}

impl SystemTool {
    /// Holds a copy of the files an update replaces.
    fn kept_folder(&self) -> PathBuf {
        self.place.work.with_extension("kept")
    }

    /// Beside [`Self::kept_folder`]: a [`Kept`].
    fn kept_path(&self) -> PathBuf {
        self.place.work.with_extension("kept.json")
    }

    pub(super) fn way(&self, current: &Resolved) -> Result<UpdateWay> {
        Ok(match self.updater(&current.program)? {
            Updater::Official => UpdateWay::Official,
            Updater::Homebrew(_) => UpdateWay::Homebrew,
            Updater::Nobody(reason) => UpdateWay::NotByEvy(reason),
        })
    }

    fn updater(&self, program: &Path) -> Result<Updater> {
        if let Some(named) = &self.place.named {
            let reason = about(&MESSAGES.named_update, program);
            let reason = fill(&reason, &[("variable", &named.variable)]);
            return Ok(Updater::Nobody(reason));
        }
        let reading = || format!("reading {}", program.display());
        let file = std::fs::canonicalize(program).with_context(reading)?;
        if self.is_official(&file)? {
            return Ok(Updater::Official);
        }
        Ok(match self.brew_of(&file) {
            Some(brew) => Updater::Homebrew(brew),
            None => Updater::Nobody(about(&MESSAGES.not_by_evy, program)),
        })
    }

    /// Whether the program's own `file` is where the official installer puts it. A link in that place
    /// to a file elsewhere is another installer's.
    fn is_official(&self, file: &Path) -> Result<bool> {
        let update = &self.steps().update;
        for path in &update.with {
            if !Path::new(&self.fill(path, &[])?).exists() {
                return Ok(false);
            }
        }
        for place in &update.inside {
            let place = PathBuf::from(self.fill(place, &[])?);
            let (Some(folder), Some(name)) = (place.parent(), place.file_name()) else {
                bail!("{} is in no folder", place.display());
            };
            // The home itself may be reached through a link.
            if let Ok(folder) = folder.canonicalize()
                && file.starts_with(folder.join(name))
            {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The Homebrew that installed `file`, if it did with the formula the spec names.
    fn brew_of(&self, file: &Path) -> Option<Brew> {
        let formula = self.steps().update.homebrew.as_deref()?;
        let folder = file.ancestors().find(|folder| {
            let cellar = folder.parent().and_then(Path::file_name);
            folder.ends_with(formula) && cellar.is_some_and(|name| name == HOMEBREW.cellar.as_str())
        })?;
        let program = folder.parent()?.parent()?.join(&HOMEBREW.program);
        runnable(&program).then(|| Brew {
            program,
            formula: formula.to_owned(),
            folder: folder.to_owned(),
        })
    }

    pub(super) async fn bring_up_to_date(
        &self,
        current: &Resolved,
        needs: &[PathBuf],
        progress: &UpdateProgress,
    ) -> Result<Resolved, FailedUpdate> {
        let before = self.begin(current, needs).await.map_err(unchanged)?;
        self.prepare_work().await.map_err(unchanged)?;
        match self.replace(before, needs, progress).await {
            Ok(updated) => Ok(updated),
            Err(FailedUpdate { error, after }) => Err(FailedUpdate {
                error: and_then(error, self.clear_work().await),
                after,
            }),
        }
    }

    /// What is there and what updates it. The error says why nothing does.
    async fn begin(&self, current: &Resolved, needs: &[PathBuf]) -> Result<(Resolved, Updater)> {
        let found = self.locate(needs).await?;
        let found = found.filter(|found| found.program == current.program);
        let mut before = found.with_context(|| about(&MESSAGES.not_in_use, &current.program))?;
        let updater = self.updater(&before.program)?;
        if let Evidence::Server { url, version } = &self.spec.check.by {
            before.version = match &updater {
                Updater::Homebrew(brew) => Some(self.brewed_version(brew, &before.program)?),
                Updater::Official => {
                    let url = self.fill(url, &[])?;
                    match ask_version(&self.server_client()?, &url, version).await {
                        Ok(version) => Some(version),
                        // It need not run.
                        Err(_) => current.version.clone(),
                    }
                }
                Updater::Nobody(_) => None,
            };
        }
        match &updater {
            Updater::Nobody(reason) => bail!(reason.clone()),
            Updater::Official => ensure!(
                before.version.is_some() || !self.steps().update.goes_back_by_version(),
                MESSAGES.version_unknown.clone()
            ),
            Updater::Homebrew(_) => {}
        }
        Ok((before, updater))
    }

    fn brewed_version(&self, brew: &Brew, program: &Path) -> Result<String> {
        let reading = || format!("reading {}", program.display());
        brew.version_of(&program.canonicalize().with_context(reading)?)
    }

    /// The values and the environment of the steps that update `kept`, or go back to it.
    fn setting<'a>(
        &self,
        before: &Resolved,
        updater: &Updater,
        needs: &'a [PathBuf],
    ) -> Result<Setting<'a>> {
        let mut env = self.environment(needs)?;
        let values = match updater {
            Updater::Homebrew(brew) => {
                env.extend(HOMEBREW.set.iter().map(|(k, v)| (k.into(), v.into())));
                vec![
                    ("brew", path_text(&brew.program)?.to_owned()),
                    ("formula", brew.formula.clone()),
                ]
            }
            Updater::Official | Updater::Nobody(_) => vec![
                ("kept", path_text(&self.kept_folder())?.to_owned()),
                ("version", before.version.clone().unwrap_or_default()),
            ],
        };
        Ok(Setting { env, needs, values })
    }

    async fn replace(
        &self,
        (before, updater): (Resolved, Updater),
        needs: &[PathBuf],
        progress: &UpdateProgress,
    ) -> Result<Resolved, FailedUpdate> {
        let setting = self.setting(&before, &updater, needs).map_err(unchanged)?;
        let steps: &[Step] = match &updater {
            Updater::Homebrew(_) => &HOMEBREW.update,
            Updater::Official | Updater::Nobody(_) => self.steps().update_steps(),
        };
        let first = steps.iter().take_while(|step| step.prepares).count();
        let (preparing, changing) = steps.split_at(first);
        let prepared = self.steps_in(preparing, &setting, &progress.updating).await;
        prepared.map_err(unchanged)?;
        let kept = self.keep(before, &updater, &progress.updating).await;
        let kept = kept.map_err(unchanged)?;
        let error = match self
            .change(&kept, changing, &setting, &progress.updating)
            .await
        {
            Ok(updated) => return Ok(updated),
            Err(Stopped::Refused(error)) => {
                return Err(unchanged(and_then(error, self.forget().await)));
            }
            Err(Stopped::Failed(error)) => error,
        };
        let after = match self.go_back(kept, needs, &progress.going_back).await {
            Ok(()) => AfterFailure::WentBack,
            Err(why) => AfterFailure::Lost(why),
        };
        Err(FailedUpdate { error, after })
    }

    /// Keeps what the update replaces and saves that it did. Nothing has changed until then.
    async fn keep(
        &self,
        program: Resolved,
        updater: &Updater,
        progress: &ProgressSink,
    ) -> Result<Kept> {
        let by = match updater {
            Updater::Homebrew(brew) => KeptBy::Homebrew {
                brew: brew.clone(),
                versions: brew.versions()?,
            },
            Updater::Official | Updater::Nobody(_) => {
                progress.report(&MESSAGES.keeping);
                let places = self.steps().keep().iter();
                let places: Vec<PathBuf> = places
                    .map(|place| Ok(self.fill(place, &[])?.into()))
                    .collect::<Result<_>>()?;
                let (copied, folder) = (places.clone(), self.kept_folder());
                blocking("keeping a version", move || kept::keep(&copied, &folder)).await?;
                KeptBy::Files(places)
            }
        };
        let kept = Kept {
            program,
            by,
            failed: false,
        };
        ownership::write(&self.kept_path(), &kept)?;
        Ok(kept)
    }

    /// Runs the steps that change the tool and checks what they left. From its last line on, the host
    /// goes on with the new version whenever it ends.
    async fn change(
        &self,
        kept: &Kept,
        steps: &[Step],
        setting: &Setting<'_>,
        progress: &ProgressSink,
    ) -> Result<Resolved, Stopped> {
        for (done, step) in steps.iter().enumerate() {
            let ended = self.step(step, setting, progress).await;
            ended.map_err(|error| {
                if done == 0 && error.is::<Refused>() {
                    Stopped::Refused(error)
                } else {
                    Stopped::Failed(error)
                }
            })?;
        }
        let updated = async {
            let updated = self.accepted(kept, setting.needs, progress).await?;
            if updated.source == Source::InstalledByEvy {
                self.settle(updated.version.clone())?;
            }
            self.clear_work().await?;
            remove_if_present(&self.kept_path())?;
            Ok(updated)
        };
        updated.await.map_err(Stopped::Failed)
    }

    /// The new version, which passed the check, is in the place of the one before it and is newer.
    async fn accepted(
        &self,
        kept: &Kept,
        needs: &[PathBuf],
        progress: &ProgressSink,
    ) -> Result<Resolved> {
        let before = &kept.program;
        let updated = match &kept.by {
            KeptBy::Files(_) => {
                let updated = self.checked(needs, progress).await?;
                let file = updated.program.canonicalize()?;
                ensure!(
                    self.is_official(&file)?,
                    about(&MESSAGES.not_by_evy, &updated.program)
                );
                updated
            }
            KeptBy::Homebrew { brew, .. } => {
                progress.report(&self.spec.check.name);
                let env = self.environment(needs)?;
                let checked = self.version_of(&before.program, &env).await;
                let version = match checked.with_context(|| self.spec.check.failure.clone())? {
                    Some(version) => version,
                    // The server that runs is the one before the update until it is started again.
                    None => self.brewed_version(brew, &before.program)?,
                };
                Resolved {
                    version: Some(version),
                    ..before.clone()
                }
            }
        };
        if let (Some(old), Some(new)) = (&before.version, &updated.version) {
            ensure!(
                version::parts(new)? > version::parts(old)?,
                fill(&MESSAGES.not_newer, &[("version", new)])
            );
        }
        Ok(Resolved {
            source: before.source,
            ..updated
        })
    }

    /// Puts the version of `kept` back and checks it. When that fails, what is kept stays.
    async fn go_back(&self, kept: Kept, needs: &[PathBuf], progress: &ProgressSink) -> Result<()> {
        let ended = self.put_back(&kept, needs, progress).await;
        let Err(error) = ended else {
            return self.forget().await;
        };
        let failed = Kept {
            failed: true,
            ..kept
        };
        Err(and_then(
            error,
            ownership::write(&self.kept_path(), &failed),
        ))
    }

    async fn put_back(
        &self,
        kept: &Kept,
        needs: &[PathBuf],
        progress: &ProgressSink,
    ) -> Result<()> {
        progress.report(&MESSAGES.going_back);
        let before = &kept.program;
        let back = &self.steps().update.back;
        match &kept.by {
            KeptBy::Homebrew { brew, versions } => {
                let setting = self.setting(before, &Updater::Homebrew(brew.clone()), needs)?;
                self.steps_in(&HOMEBREW.unlink, &setting, progress).await?;
                for version in brew.versions()? {
                    if !versions.contains(&version) {
                        blocking("removing a version", move || remove_path(&version)).await?;
                    }
                }
                self.steps_in(&HOMEBREW.link, &setting, progress).await?;
            }
            KeptBy::Files(places) if back.is_empty() => {
                let (places, folder) = (places.clone(), self.kept_folder());
                blocking("putting a version back", move || {
                    kept::put_back(&places, &folder)
                })
                .await?;
            }
            KeptBy::Files(_) => {
                let setting = self.setting(before, &Updater::Official, needs)?;
                self.steps_in(back, &setting, progress).await?;
            }
        }
        let version = match (&self.spec.check.by, &kept.by) {
            (Evidence::Server { url, version }, KeptBy::Files(_)) => {
                Some(self.server_version(url, version).await?)
            }
            (Evidence::Server { .. }, KeptBy::Homebrew { brew, .. }) => {
                Some(self.brewed_version(brew, &before.program)?)
            }
            _ => {
                let env = self.environment(needs)?;
                self.version_of(&before.program, &env).await?
            }
        };
        if let (Some(old), Some(now)) = (&before.version, &version) {
            ensure!(now == old, "version {now} is there and not {old}");
        }
        if before.source == Source::InstalledByEvy {
            self.settle(version.or_else(|| before.version.clone()))?;
        }
        Ok(())
    }

    /// Ends what a host that ended during an update left: it goes back, unless that failed before and
    /// there is a copy that works since.
    pub(super) async fn recover(&self, needs: &[PathBuf]) -> Result<()> {
        let Some(kept) = ownership::read::<Kept>(&self.kept_path())? else {
            return self.clear_kept().await;
        };
        if kept.failed && self.search(needs).await?.found.is_some() {
            return self.forget().await;
        }
        self.prepare_work().await?;
        let back = self.go_back(kept, needs, &ProgressSink::discard()).await;
        let cleared = self.clear_work().await;
        match back {
            Ok(()) => cleared,
            Err(error) => Err(and_then(error, cleared)),
        }
    }

    async fn forget(&self) -> Result<()> {
        remove_if_present(&self.kept_path())?;
        self.clear_kept().await
    }

    async fn clear_kept(&self) -> Result<()> {
        let folder = self.kept_folder();
        blocking("removing a kept version", move || remove_path(&folder)).await
    }

    pub(super) async fn take_away(&self, program: &Resolved) -> Result<()> {
        let named = self.place.named.is_some();
        let installed = self.installed()?;
        ensure!(
            !named && installed.is(program)?,
            about(&MESSAGES.not_removed, &program.program)
        );
        let extra = (self.steps().remove.as_ref())
            .with_context(|| about(&MESSAGES.not_removable, &program.program))?;
        let mut places: Vec<PathBuf> = (extra.iter())
            .map(|place| Ok(self.fill(place, &[])?.into()))
            .collect::<Result<_>>()?;
        places.extend(installed.left()?);
        self.forget().await?;
        blocking("removing a tool", move || {
            places.iter().try_for_each(|place| remove_path(place))
        })
        .await?;
        remove_if_present(&self.condemned_path())?;
        remove_if_present(&self.installed_path())
    }
}

/// Why an update ended before its last step.
enum Stopped {
    /// Its first change needed a password it did not get, so nothing changed. Going back might ask for
    /// the password again.
    Refused(anyhow::Error),
    Failed(anyhow::Error),
}
