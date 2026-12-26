//! Looks up the latest version and brings a copy that is there up to date. The version before it is
//! kept until the new one is accepted. EVY goes back to it when the new one does not work, or when the
//! host ended during the update. Also removes a copy EVY installed.

use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use async_trait::async_trait;
use evy_contracts::installs::Source;
use evy_contracts::{fill, version};

use super::kept::{self, Brew, Kept, KeptBy, KeptState};
use super::published::Asking;
use super::spec::{Change, Evidence, HOMEBREW, Step};
use super::{Setting, SystemTool, ask_version, ownership, runnable};
use crate::deps::elevate::Refused;
use crate::deps::installs::MESSAGES;
use crate::deps::progress::ProgressSink;
use crate::deps::provider::{
    AfterFailure, FailedUpdate, Maintained, Pending, Resolved, UpdateProgress, UpdateWay, WentBack,
};
use crate::disk::{blocking, path_text, remove_if_present, remove_path};
use crate::fresh::new_id;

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

#[async_trait]
impl Maintained for SystemTool {
    async fn newest(&self) -> Result<String> {
        let asking = Asking {
            tool: &self.tool,
            transport: self.spec.transport,
            settings: &self.place.settings,
            index: self.steps().index(),
        };
        self.spec.newest.version(&asking).await
    }

    fn update_way(&self, current: &Resolved) -> Result<UpdateWay> {
        Ok(match self.updater(&current.program)? {
            Updater::Official => UpdateWay::Official(self.steps().update.servers),
            Updater::Homebrew(_) => UpdateWay::Homebrew(HOMEBREW.servers),
            Updater::Nobody(reason) => UpdateWay::NotByEvy(reason),
        })
    }

    async fn update(
        &self,
        current: &Resolved,
        needs: &[PathBuf],
        progress: &UpdateProgress,
    ) -> Result<Resolved, FailedUpdate> {
        let (before, brew) = self.begin(current).await.map_err(unchanged)?;
        self.prepare_work().await.map_err(unchanged)?;
        match self.replace(before, brew, needs, progress).await {
            Ok(updated) => Ok(updated),
            Err(FailedUpdate { error, after }) => Err(FailedUpdate {
                error: and_then(error, self.clear_work().await),
                after,
            }),
        }
    }

    fn pending(&self, current: Option<&Resolved>) -> Result<Option<Pending>> {
        if self.place.named.is_some() {
            return Ok(None);
        }
        let kept = ownership::read::<Kept>(&self.kept_path())?;
        let ours = |kept: &Kept| current.is_none_or(|it| it.program == kept.program.program);
        Ok(kept.filter(ours).and_then(|kept| kept.pending()))
    }

    async fn accept(&self, id: &str) -> Result<()> {
        match self.kept_pending(id)?.map(|(kept, _)| kept.state) {
            Some(KeptState::Pending { .. }) => self.forget().await,
            _ => Ok(()),
        }
    }

    async fn put_back(
        &self,
        id: &str,
        needs: &[PathBuf],
        progress: &ProgressSink,
    ) -> Result<Option<WentBack>> {
        let Some((mut kept, new)) = self.kept_pending(id)? else {
            return Ok(None);
        };
        // From here on whoever looks takes it to its end.
        kept.state = KeptState::GoingBack {
            version: new.clone(),
        };
        ownership::write(&self.kept_path(), &kept)?;
        self.prepare_work().await?;
        let back = self.go_back(kept, needs, progress).await;
        let cleared = self.clear_work().await;
        match back {
            Ok(old) => cleared.map(|()| Some(WentBack { new, old })),
            Err(error) => Err(and_then(error, cleared)),
        }
    }

    async fn remove(&self, program: &Resolved) -> Result<()> {
        let named = self.place.named.is_some();
        let installed = self.installed()?;
        ensure!(
            !named && installed.is(program)?,
            about(&MESSAGES.not_removed, &program.program)
        );
        ensure!(
            self.steps().removable,
            about(&MESSAGES.not_removable, &program.program)
        );
        let mut places = self.filled(&self.steps().remove)?;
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

impl SystemTool {
    /// Beside [`Place::kept`](super::Place::kept), the copy of the files an update replaces: a [`Kept`].
    fn kept_path(&self) -> PathBuf {
        self.place.kept.with_extension("json")
    }

    /// The record of the pending update `id`, and the version it brought.
    fn kept_pending(&self, id: &str) -> Result<Option<(Kept, String)>> {
        let kept = ownership::read::<Kept>(&self.kept_path())?;
        Ok(kept.and_then(|kept| {
            let pending = kept.pending().filter(|pending| pending.id == id)?;
            Some((kept, pending.version))
        }))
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
        let beside = self.filled(&self.steps().update.with)?;
        if !beside.iter().all(|path| path.exists()) {
            return Ok(false);
        }
        for place in self.filled(self.steps().inside())? {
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

    /// What is there, with its version as far as it is known, and the Homebrew that updates it. `None`:
    /// the official installer does. The error says why nothing does.
    async fn begin(&self, current: &Resolved) -> Result<(Resolved, Option<Brew>)> {
        let brew = match self.updater(&current.program)? {
            Updater::Official => None,
            Updater::Homebrew(brew) => Some(brew),
            Updater::Nobody(reason) => bail!(reason),
        };
        let mut before = current.clone();
        if let Evidence::Server { url, version } = &self.spec.check.by {
            if let Some(brew) = &brew {
                before.version = Some(self.brewed_version(brew, &before.program)?);
            } else {
                let url = self.fill(url, &[])?;
                // It need not run.
                if let Ok(version) = ask_version(&self.server_client()?, &url, version).await {
                    before.version = Some(version);
                }
            }
        }
        ensure!(
            brew.is_some() || before.version.is_some() || !self.steps().goes_back_by_version(),
            MESSAGES.version_unknown.clone()
        );
        Ok((before, brew))
    }

    fn brewed_version(&self, brew: &Brew, program: &Path) -> Result<String> {
        let reading = || format!("reading {}", program.display());
        brew.version_of(&program.canonicalize().with_context(reading)?)
    }

    /// What the steps run with that update `before`, or go back to it.
    fn setting<'a>(
        &self,
        change: Change,
        before: &Resolved,
        brew: Option<&Brew>,
        needs: &'a [PathBuf],
    ) -> Result<Setting<'a>> {
        let mut env = self.environment(needs)?;
        let values = match brew {
            Some(brew) => {
                env.extend(HOMEBREW.set.iter().map(|(k, v)| (k.into(), v.into())));
                vec![
                    ("brew", path_text(&brew.program)?.to_owned()),
                    ("formula", brew.formula.clone()),
                ]
            }
            None => vec![
                ("kept", path_text(&self.place.kept)?.to_owned()),
                ("version", before.version.clone().unwrap_or_default()),
            ],
        };
        Ok(Setting {
            change,
            env,
            needs,
            values,
        })
    }

    async fn replace(
        &self,
        before: Resolved,
        brew: Option<Brew>,
        needs: &[PathBuf],
        progress: &UpdateProgress,
    ) -> Result<Resolved, FailedUpdate> {
        let setting = self.setting(Change::Update, &before, brew.as_ref(), needs);
        let setting = setting.map_err(unchanged)?;
        let steps = match &brew {
            Some(_) => HOMEBREW.update.iter().collect(),
            None => self.steps().steps_of(Change::Update),
        };
        let (preparing, changing): (Vec<&Step>, Vec<&Step>) =
            steps.into_iter().partition(|step| step.prepares);
        let updating = &progress.updating;
        let prepared = self.steps_in(preparing, &setting, updating).await;
        prepared.map_err(unchanged)?;
        let kept = self.keep(before, brew, updating).await;
        let mut kept = kept.map_err(unchanged)?;
        let error = match self.change(&mut kept, &changing, &setting, updating).await {
            Ok(updated) => return Ok(updated),
            Err(Stopped::Refused(error)) => {
                return Err(unchanged(and_then(error, self.forget().await)));
            }
            Err(Stopped::Failed(error)) => error,
        };
        let after = match self.go_back(kept, needs, &progress.going_back).await {
            Ok(_) => AfterFailure::WentBack,
            Err(why) => AfterFailure::Lost(why),
        };
        Err(FailedUpdate { error, after })
    }

    /// Keeps what the update replaces and saves that it did. Nothing has changed until then.
    async fn keep(
        &self,
        program: Resolved,
        brew: Option<Brew>,
        progress: &ProgressSink,
    ) -> Result<Kept> {
        let by = if let Some(brew) = brew {
            let versions = brew.versions()?;
            KeptBy::Homebrew { versions, brew }
        } else {
            progress.report(&MESSAGES.keeping);
            // One may be there of another copy, which has nothing to do with what is kept now.
            remove_if_present(&self.kept_path())?;
            let places = self.filled(self.steps().keep())?;
            let (copied, folder) = (places.clone(), self.place.kept.clone());
            blocking("keeping a version", move || kept::keep(&copied, &folder)).await?;
            KeptBy::Files(places)
        };
        let kept = Kept {
            id: new_id(),
            program,
            by,
            host: self.place.data.clone(),
            state: KeptState::Changing,
        };
        ownership::write(&self.kept_path(), &kept)?;
        Ok(kept)
    }

    /// Runs the steps that change the tool and checks what they left. From its last line on the update
    /// is pending, whenever the host ends.
    async fn change(
        &self,
        kept: &mut Kept,
        steps: &[&Step],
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
            let version = updated.version.clone();
            let version = version.context("the new program says no version")?;
            kept.state = KeptState::Pending { version };
            ownership::write(&self.kept_path(), kept)?;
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

    /// Puts the version of `kept` back, checks it and returns it. When that fails, what is kept stays.
    async fn go_back(
        &self,
        kept: Kept,
        needs: &[PathBuf],
        progress: &ProgressSink,
    ) -> Result<String> {
        let error = match self.restore(&kept, needs, progress).await {
            Ok(version) => return self.forget().await.map(|()| version),
            Err(error) => error,
        };
        let version = match &kept.state {
            KeptState::Changing => None,
            KeptState::Pending { version } | KeptState::GoingBack { version } => {
                Some(version.clone())
            }
            KeptState::Failed { version } => version.clone(),
        };
        let failed = Kept {
            state: KeptState::Failed { version },
            ..kept
        };
        Err(and_then(
            error,
            ownership::write(&self.kept_path(), &failed),
        ))
    }

    async fn restore(
        &self,
        kept: &Kept,
        needs: &[PathBuf],
        progress: &ProgressSink,
    ) -> Result<String> {
        progress.report(&MESSAGES.going_back);
        let before = &kept.program;
        let back = self.steps().steps_of(Change::Back);
        match &kept.by {
            KeptBy::Homebrew { brew, versions } => {
                let setting = self.setting(Change::Back, before, Some(brew), needs)?;
                self.steps_in(&HOMEBREW.unlink, &setting, progress).await?;
                for version in brew.versions()? {
                    if !versions.contains(&version) {
                        blocking("removing a version", move || remove_path(&version)).await?;
                    }
                }
                self.steps_in(&HOMEBREW.link, &setting, progress).await?;
            }
            KeptBy::Files(places) if back.is_empty() => {
                let (places, folder) = (places.clone(), self.place.kept.clone());
                blocking("putting a version back", move || {
                    kept::put_back(&places, &folder)
                })
                .await?;
            }
            KeptBy::Files(_) => {
                let setting = self.setting(Change::Back, before, None, needs)?;
                self.steps_in(back, &setting, progress).await?;
            }
        }
        self.verify_restored(kept, needs).await
    }

    /// The version that was kept is the one there again. It then is EVY's if that one was, which only
    /// the host that installed it can tell.
    async fn verify_restored(&self, kept: &Kept, needs: &[PathBuf]) -> Result<String> {
        let before = &kept.program;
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
        let version = version.or_else(|| before.version.clone());
        if before.source == Source::InstalledByEvy && kept.host == self.place.data {
            self.settle(version.clone())?;
        }
        version.context("the earlier program says no version")
    }

    /// Ends what a host that ended during an update or the way back from one left: it goes back, unless that
    /// failed before and there is a copy that works since. A pending update stays, unless another version took the place
    /// of the one it brought.
    pub(super) async fn recover(&self, needs: &[PathBuf]) -> Result<()> {
        let Some(kept) = ownership::read::<Kept>(&self.kept_path())? else {
            return self.clear_kept().await;
        };
        match &kept.state {
            KeptState::Changing | KeptState::GoingBack { .. } => {}
            KeptState::Pending { version } => {
                let env = self.environment(needs)?;
                let there = self.version_of(&kept.program.program, &env).await;
                return match there {
                    Ok(Some(there)) if there != *version => self.forget().await,
                    // One that does not run is put back by whoever judges it.
                    _ => Ok(()),
                };
            }
            KeptState::Failed { version } => {
                let found = self.search(needs).await?.found;
                if found.is_some_and(|found| version.is_none() || found.version != *version) {
                    return self.forget().await;
                }
            }
        }
        self.prepare_work().await?;
        let back = self.go_back(kept, needs, &ProgressSink::discard()).await;
        let cleared = self.clear_work().await;
        match back {
            Ok(_) => cleared,
            Err(error) => Err(and_then(error, cleared)),
        }
    }

    async fn forget(&self) -> Result<()> {
        remove_if_present(&self.kept_path())?;
        self.clear_kept().await
    }

    async fn clear_kept(&self) -> Result<()> {
        let folder = self.place.kept.clone();
        // Every look comes here, and there is almost never one.
        if folder
            .symlink_metadata()
            .is_err_and(|e| e.kind() == ErrorKind::NotFound)
        {
            return Ok(());
        }
        blocking("removing a kept version", move || remove_path(&folder)).await
    }
}

/// Why an update ended before its last step.
enum Stopped {
    /// Its first change needed a password it did not get, so nothing changed. Going back might ask for
    /// the password again.
    Refused(anyhow::Error),
    Failed(anyhow::Error),
}
