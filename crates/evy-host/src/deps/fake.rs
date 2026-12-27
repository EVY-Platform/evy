//! A tool for tests: what it does is set on it, and what was asked of it is counted.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::{Result, anyhow, bail};
use async_trait::async_trait;
use evy_contracts::installs::Source;
use tokio::sync::Notify;

use super::elevate::Refused;
use super::installs::InstallLock;
use super::manager::ToolManager;
use super::progress::ProgressSink;
use super::provider::{
    AfterFailure, FailedUpdate, Maintained, Pending, Provider, Resolved, Servers, UpdateProgress,
    UpdateWay, WentBack,
};
use crate::config::Settings;
use crate::fresh::new_id;

/// How the updates of a [`FakeTool`] fail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FakeFailure {
    WentBack,
    /// I close the password prompt.
    Closed,
}

/// What a [`FakeTool`] calls when it is changed.
type OnChange = Arc<dyn Fn() + Send + Sync>;

/// How the pending updates of a [`FakeTool`] were settled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FakeSettled {
    Accepted(String),
    PutBack(WentBack),
}

struct State {
    found: Option<Resolved>,
    /// Only its running server says its version.
    is_server: bool,
    newest: Option<String>,
    way: UpdateWay,
    fails: Option<FakeFailure>,
    held: Option<Arc<Notify>>,
    on_update: Option<OnChange>,
    on_install: Option<OnChange>,
    /// With the copy that was there before.
    pending: Option<(Pending, Resolved)>,
    /// The one before is there, and nothing told yet that it is.
    going_back: bool,
    settled: Vec<FakeSettled>,
    hold_put_back: Option<Arc<Notify>>,
    fail_put_back: Option<String>,
    newest_asked: usize,
    hold_newest: Option<Arc<Notify>>,
    updates: usize,
    installs: usize,
    hold_install: Option<Arc<Notify>>,
    fail_install: Option<String>,
    /// This version does not run.
    broken: Option<String>,
    /// Why no look finds anything out.
    unreadable: Option<String>,
    /// The looks that may change something.
    locates: usize,
    hold_locate: Option<Arc<Notify>>,
}

impl State {
    fn pend(&mut self, new: &str, old: Resolved) {
        let pending = Pending {
            id: new_id(),
            version: new.to_owned(),
        };
        self.pending = Some((pending, old));
    }

    fn end_going_back(&mut self) -> Option<WentBack> {
        if !std::mem::take(&mut self.going_back) {
            return None;
        }
        let (pending, old) = self.pending.take()?;
        let back = WentBack {
            new: pending.version,
            old: old.version.unwrap_or_default(),
        };
        self.settled.push(FakeSettled::PutBack(back.clone()));
        Some(back)
    }

    fn take_pending(&mut self, id: &str) -> Option<(Pending, Resolved)> {
        self.pending.take_if(|(pending, _)| pending.id == id)
    }
}

/// One tool of the [`ToolManager`] that [`FakeTool::manager`] makes.
pub struct FakeTool {
    name: String,
    state: Mutex<State>,
}

impl fmt::Debug for FakeTool {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FakeTool")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl FakeTool {
    /// One that is not installed, and of which nothing is published.
    pub fn new(name: &str) -> Arc<FakeTool> {
        Arc::new(FakeTool {
            name: name.to_owned(),
            state: Mutex::new(State {
                found: None,
                is_server: false,
                newest: None,
                way: UpdateWay::Official(Some(Servers::EndBefore)),
                fails: None,
                held: None,
                on_update: None,
                on_install: None,
                pending: None,
                going_back: false,
                settled: Vec::new(),
                hold_put_back: None,
                fail_put_back: None,
                newest_asked: 0,
                hold_newest: None,
                updates: 0,
                installs: 0,
                hold_install: None,
                fail_install: None,
                broken: None,
                unreadable: None,
                locates: 0,
                hold_locate: None,
            }),
        })
    }

    /// The manager of `tools`, whose hosts share the folder `dir`.
    pub fn manager(dir: &Path, tools: &[Arc<FakeTool>]) -> Result<ToolManager> {
        let settings = Settings::defaults();
        let lock = InstallLock::new(dir.join("tools.lock"), settings.install());
        ToolManager::new(super::registry()?, lock, |name| {
            let Some(tool) = tools.iter().find(|tool| tool.name == name) else {
                return Ok(None);
            };
            let tool: Arc<dyn Maintained> = tool.clone();
            Ok(Some(tool))
        })
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn at(&self, version: &str, source: Source) -> Resolved {
        Resolved {
            tool: self.name.clone(),
            program: PathBuf::from("/fake").join(&self.name),
            version: Some(version.to_owned()),
            source,
        }
    }

    /// `version` is there.
    pub fn put(&self, version: &str, source: Source) {
        self.state().found = Some(self.at(version, source));
    }

    /// It is not there any more.
    pub fn vanish(&self) {
        self.state().found = None;
    }

    /// The program that is there is at `program`.
    pub fn move_to(&self, program: PathBuf) {
        if let Some(found) = &mut self.state().found {
            found.program = program;
        }
    }

    /// The program does not say its version itself.
    pub fn is_server(&self) {
        self.state().is_server = true;
    }

    /// Its makers published `version`.
    pub fn publish(&self, version: &str) {
        self.state().newest = Some(version.to_owned());
    }

    pub fn publish_nothing(&self) {
        self.state().newest = None;
    }

    pub fn updated_by(&self, way: UpdateWay) {
        self.state().way = way;
    }

    /// Every update from now on fails this way (`None`: none does).
    pub fn fail_updates(&self, how: Option<FakeFailure>) {
        self.state().fails = how;
    }

    /// Every update waits until the returned gate is notified.
    pub fn hold_updates(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        self.state().held = Some(gate.clone());
        gate
    }

    /// Called as each update begins.
    pub fn on_update(&self, f: impl Fn() + Send + Sync + 'static) {
        self.state().on_update = Some(Arc::new(f));
    }

    /// Called as each install that does not fail puts the tool there.
    pub fn on_install(&self, f: impl Fn() + Send + Sync + 'static) {
        self.state().on_install = Some(Arc::new(f));
    }

    /// The next version before an update is there again, and the way back goes on once the returned gate
    /// is notified.
    pub fn hold_next_put_back(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        self.state().hold_put_back = Some(gate.clone());
        gate
    }

    /// The next version before an update cannot be put back, for `why`.
    pub fn fail_next_put_back(&self, why: &str) {
        self.state().fail_put_back = Some(why.to_owned());
    }

    /// An update from `old` to `new` is not judged yet, as another host or an earlier start left it.
    pub fn leave_pending(&self, old: &str, new: &str, source: Source) {
        let old = self.at(old, source);
        self.put(new, source);
        self.state().pend(new, old);
    }

    pub fn pending_version(&self) -> Option<String> {
        let state = self.state();
        (state.pending.as_ref()).map(|(pending, _)| pending.version.clone())
    }

    /// How its pending updates were settled, in order.
    pub fn settled(&self) -> Vec<FakeSettled> {
        self.state().settled.clone()
    }

    /// How often its latest version was asked for.
    pub fn checks(&self) -> usize {
        self.state().newest_asked
    }

    /// The next answer to which version is the latest waits until the returned gate is notified.
    pub fn hold_next_check(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        self.state().hold_newest = Some(gate.clone());
        gate
    }

    /// How often an update began.
    pub fn updates(&self) -> usize {
        self.state().updates
    }

    /// How often an install began.
    pub fn installs(&self) -> usize {
        self.state().installs
    }

    /// The next install waits until the returned gate is notified.
    pub fn hold_next_install(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        self.state().hold_install = Some(gate.clone());
        gate
    }

    pub fn fail_next_install(&self, why: &str) {
        self.state().fail_install = Some(why.to_owned());
    }

    /// `version` does not run, wherever it is put.
    pub fn breaks_at(&self, version: &str) {
        self.state().broken = Some(version.to_owned());
    }

    pub fn program(&self) -> Option<Resolved> {
        self.state().found.clone()
    }

    /// Every look at it from now on fails with `why` (`None`: none does).
    pub fn fail_looks(&self, why: Option<&str>) {
        self.state().unreadable = why.map(str::to_owned);
    }

    /// The next look that may change something waits until the returned gate is notified.
    pub fn hold_next_locate(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        self.state().hold_locate = Some(gate.clone());
        gate
    }

    /// How often it was looked for in the way that may change something.
    pub fn locates(&self) -> usize {
        self.state().locates
    }
}

#[async_trait]
impl Provider for FakeTool {
    async fn locate(&self, needs: &[PathBuf]) -> Result<Option<Resolved>> {
        let held = {
            let mut state = self.state();
            state.locates += 1;
            state.end_going_back();
            state.hold_locate.take()
        };
        if let Some(held) = held {
            held.notified().await;
        }
        self.observe(needs).await
    }

    async fn observe(&self, _needs: &[PathBuf]) -> Result<Option<Resolved>> {
        let state = self.state();
        if let Some(why) = &state.unreadable {
            bail!("{why}");
        }
        let runs = |found: &Resolved| state.broken.is_none() || found.version != state.broken;
        Ok(state.found.clone().filter(runs).map(|found| Resolved {
            version: found.version.filter(|_| !state.is_server),
            ..found
        }))
    }

    async fn install(&self, _needs: &[PathBuf], progress: &ProgressSink) -> Result<Resolved> {
        let (held, fails) = {
            let mut state = self.state();
            state.installs += 1;
            (state.hold_install.take(), state.fail_install.take())
        };
        progress.report("installing it");
        if let Some(held) = held {
            held.notified().await;
        }
        if let Some(why) = fails {
            bail!("{why}");
        }
        let newest = self.newest().await?;
        let on_install = self.state().on_install.clone();
        if let Some(on_install) = on_install {
            on_install();
        }
        self.put(&newest, Source::InstalledByEvy);
        Ok(self.at(&newest, Source::InstalledByEvy))
    }

    async fn condemn(&self, _program: &Resolved) -> Result<()> {
        bail!("nothing is condemned here")
    }
}

#[async_trait]
impl Maintained for FakeTool {
    async fn newest(&self) -> Result<String> {
        let held = {
            let mut state = self.state();
            state.newest_asked += 1;
            state.hold_newest.take()
        };
        if let Some(held) = held {
            held.notified().await;
        }
        (self.state().newest.clone()).ok_or_else(|| anyhow!("nothing is published"))
    }

    fn update_way(&self, _current: &Resolved) -> Result<UpdateWay> {
        Ok(self.state().way.clone())
    }

    async fn update(
        &self,
        current: &Resolved,
        _needs: &[PathBuf],
        progress: &UpdateProgress,
    ) -> Result<Resolved, FailedUpdate> {
        let (on_update, held, fails) = {
            let mut state = self.state();
            state.updates += 1;
            (state.on_update.clone(), state.held.clone(), state.fails)
        };
        progress.updating.report("replacing it");
        if let Some(on_update) = on_update {
            on_update();
        }
        if let Some(held) = held {
            held.notified().await;
        }
        match fails {
            Some(FakeFailure::WentBack) => {
                progress.going_back.report("putting it back");
                Err(FailedUpdate {
                    error: anyhow!("it broke"),
                    after: AfterFailure::WentBack,
                })
            }
            Some(FakeFailure::Closed) => Err(FailedUpdate {
                error: Refused::Closed.into(),
                after: AfterFailure::Unchanged,
            }),
            None => {
                let newest = self.state().newest.clone();
                let newest = newest.or(current.version.clone()).unwrap_or_default();
                self.put(&newest, current.source);
                self.state().pend(&newest, current.clone());
                Ok(self.at(&newest, current.source))
            }
        }
    }

    fn pending(&self, _current: Option<&Resolved>) -> Result<Option<Pending>> {
        let state = self.state();
        Ok(state.pending.as_ref().map(|(pending, _)| pending.clone()))
    }

    async fn accept(&self, id: &str) -> Result<()> {
        let mut state = self.state();
        if let Some((pending, _)) = state.take_pending(id) {
            state.settled.push(FakeSettled::Accepted(pending.version));
        }
        Ok(())
    }

    async fn put_back(
        &self,
        id: &str,
        _needs: &[PathBuf],
        progress: &ProgressSink,
    ) -> Result<Option<WentBack>> {
        let held = {
            let mut state = self.state();
            let ours = state.pending.as_ref().filter(|(its, _)| its.id == id);
            let Some((_, old)) = ours.cloned() else {
                return Ok(None);
            };
            if let Some(why) = state.fail_put_back.take() {
                state.pending = None;
                bail!("{why}");
            }
            state.found = Some(old);
            state.going_back = true;
            state.hold_put_back.take()
        };
        progress.report("putting it back");
        if let Some(held) = held {
            held.notified().await;
        }
        Ok(self.state().end_going_back())
    }

    async fn remove(&self, _program: &Resolved) -> Result<()> {
        let mut state = self.state();
        state.found = None;
        state.pending = None;
        Ok(())
    }
}
