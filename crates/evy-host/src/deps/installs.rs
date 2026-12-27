//! Looks for a tool and installs it, around any [`Provider`]. After a failed install no other is tried
//! for a wait that grows with each, or until I say so when it was my decision ([`InstallHolds`]).

use std::collections::BTreeMap;
use std::fs::File;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::Context as _;
use evy_contracts::installs::Source;
use evy_contracts::messages::HoldReason;
use evy_contracts::parts::REPAIR_TEXT;
use evy_contracts::{embedded, fill};
use serde::Deserialize;
use tokio::time::Instant;

use super::download::Unreached;
use super::elevate::Refused;
use super::progress::ProgressSink;
use super::provider::{AfterFailure, FailedUpdate, Provider, Resolved, WentBack};
use crate::config::InstallSettings;
use crate::config::timing::Backoff;
use crate::disk::{is_locked, try_lock};

const MESSAGES_JSON: &str = include_str!("../../../../config/install/messages.json");

pub(crate) static MESSAGES: LazyLock<Messages> =
    LazyLock::new(|| embedded("config/install/messages.json", MESSAGES_JSON));

/// What I am told about an install.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Messages {
    /// `{tool}` and what its installer does now, as `{step}`.
    pub(crate) installing: String,
    /// `{variable}` and the `{program}` it names, which is not the tool.
    pub(super) named: String,
    /// `{tool}`, which is in none of its places.
    pub(crate) missing: String,
    /// `{tool}` at `{program}` is of `{version}`, below the `{needed}` its runtime cannot do without.
    pub(crate) too_old: String,
    /// Why the agent is `{unfit}`, and its `{program}`, which EVY did not install.
    pub(crate) owners: String,
    /// Something is at `{place}`, where the tool's installer writes, that EVY did not put there and,
    /// for `{reason}`, cannot use.
    pub(super) occupied: String,
    /// The reason when no check of the tool says one.
    pub(super) incomplete: String,
    /// `{program}` was EVY's when it was looked for, and is not any more.
    pub(super) replaced: String,
    /// `{program}` is neither in the official installer's place nor Homebrew's.
    pub(super) not_by_evy: String,
    /// `{variable}` names `{program}`, which is there to be updated.
    pub(super) named_update: String,
    /// `{program}` was found when the update was asked for, and another one is by now.
    pub(super) not_in_use: String,
    /// An installer ended well and left `{version}`.
    pub(super) not_newer: String,
    /// A server that does not run, where going back needs its version.
    pub(super) version_unknown: String,
    /// The steps of a change that no spec names.
    pub(crate) beginning: String,
    pub(super) keeping: String,
    pub(super) going_back: String,
    pub(super) not_updated: NotUpdated,
    /// Why no update begins on a tool whose last one is pending.
    pub(crate) unjudged: String,
    /// `{tool}` was put back from the version `{new}` to `{old}`.
    went_back: String,
    /// `{tool}` was not, for `{reason}`.
    pub(super) not_put_back: String,
    /// `{tool}` and the `{step}` of its update, for which the runtime is stopped.
    pub(crate) updating: String,
    /// `{tool}` and the `{reason}`, for each of these.
    pub(super) not_checked: String,
    pub(super) not_installed: String,
    pub(super) not_taken_away: String,
    /// `{tool}`, which is there to be removed.
    pub(crate) still_in_use: String,
    /// `{program}`, which is there to be removed.
    pub(crate) not_removed: String,
    pub(super) not_removable: String,
    /// Another host installs something.
    waiting: String,
    /// `{tool}` and the `{reason}`, in a sentence without its full stop.
    pub(crate) why_not: String,
    /// `{tool}`, `{reason}`, and `{next}`: one of the two below.
    failed: String,
    /// `{minutes}` until the next attempt.
    retried: String,
    /// It waits for me.
    pub(crate) stopped: String,
    /// The `{failure}` of an installer that told the `{step}` it was at.
    pub(super) failed_at: String,
    /// The reason of an install that I stopped.
    pub(crate) by_me: String,
}

/// `{tool}` could not be updated for `{reason}`: one for each [`AfterFailure`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NotUpdated {
    pub(super) unchanged: String,
    went_back: String,
    /// `{lost}`: why it did not go back.
    lost: String,
}

/// Whether `step`, which a runtime reported while it prepared, is one of an install.
pub(crate) fn is_install_step(step: &str) -> bool {
    let named = MESSAGES.installing.split_once("{tool}");
    named.is_some_and(|(installing, _)| step.starts_with(installing))
}

/// Shows the steps of an install in `shown` with the `label` of its tool, for one that shows among
/// those of others.
pub(super) fn labelled(shown: &ProgressSink, label: &str) -> ProgressSink {
    let (shown, label) = (shown.clone(), label.to_owned());
    ProgressSink::new(move |step| {
        let values = [("tool", label.as_str()), ("step", step.as_str())];
        shown.report(fill(&MESSAGES.installing, &values));
    })
}

impl FailedUpdate {
    /// What to tell me. `label` is the name messages use for the tool.
    pub fn message(&self, label: &str) -> String {
        let messages = &MESSAGES.not_updated;
        let reason = self.error.to_string();
        let (template, lost) = match &self.after {
            AfterFailure::Unchanged => (&messages.unchanged, String::new()),
            AfterFailure::WentBack => (&messages.went_back, String::new()),
            AfterFailure::Lost(why) => (&messages.lost, why.to_string()),
        };
        fill(
            template,
            &[("tool", label), ("reason", &reason), ("lost", &lost)],
        )
    }
}

impl WentBack {
    /// What to tell me. `label` is the name messages use for the tool.
    pub fn message(&self, label: &str) -> String {
        let WentBack { new, old } = self;
        fill(
            &MESSAGES.went_back,
            &[("tool", label), ("new", new), ("old", old)],
        )
    }
}

/// The installs of one tool.
#[derive(Clone, Debug)]
pub(crate) struct Installs {
    /// Its name in `config/dependencies.json`.
    tool: String,
    /// The name messages use.
    label: String,
    provider: Arc<dyn Provider>,
    backoff: Backoff,
    holds: InstallHolds,
}

/// The tools that nothing installs, each with why. Its clones are one: whoever installs for a
/// part, on whatever task, sees the hold that the engine sets or clears.
#[derive(Clone, Debug, Default)]
pub struct InstallHolds(Arc<Mutex<BTreeMap<String, Pause>>>);

/// No install is tried after a failed one or a stop of mine.
#[derive(Clone, Debug)]
struct Pause {
    since: Instant,
    /// `None`: until I say so.
    wait: Option<Duration>,
    /// `None`: an ordinary failure.
    reason: Option<HoldReason>,
    /// Why, in a sentence without its full stop.
    why: String,
}

impl InstallHolds {
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, Pause>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Nothing installs `tool` until [`Self::clear_hold`].
    pub fn hold(&self, tool: &str, reason: HoldReason) {
        let pause = Pause {
            since: Instant::now(),
            wait: None,
            why: said(&reason),
            reason: Some(reason),
        };
        self.lock().insert(tool.to_owned(), pause);
    }

    /// Lets `tool` be installed again, unless it is held for something else than `expected` by now.
    /// `None` stands for an ordinary failure. Whether nothing holds it any more.
    pub fn clear_hold(&self, tool: &str, expected: Option<&HoldReason>) -> bool {
        let mut holds = self.lock();
        let other = (holds.get(tool)).is_some_and(|pause| pause.reason.as_ref() != expected);
        if !other {
            holds.remove(tool);
        }
        !other
    }

    /// The tools that only I can let go on, with why.
    pub fn lasting(&self) -> Vec<(String, HoldReason)> {
        let holds = self.lock();
        let lasting = holds.iter().filter_map(|(tool, pause)| {
            let reason = pause.reason.clone().filter(HoldReason::lasts)?;
            Some((tool.clone(), reason))
        });
        lasting.collect()
    }

    /// The last attempt to install `tool` left this `pause`, or it is there. What waits for me stays: only
    /// [`Self::clear_hold`] ends that.
    fn set_wait(&self, tool: &str, pause: Option<Pause>) {
        let mut holds = self.lock();
        if holds.get(tool).is_some_and(|held| held.wait.is_none()) {
            return;
        }
        match pause {
            Some(pause) => holds.insert(tool.to_owned(), pause),
            None => holds.remove(tool),
        };
    }

    /// `tool` need not wait any longer after a failed install. What waits for me stays.
    pub(crate) fn end_wait(&self, tool: &str) {
        let lasts = |pause: &Pause| pause.reason.as_ref().is_some_and(HoldReason::lasts);
        self.lock()
            .retain(|name, pause| name != tool || lasts(pause));
    }

    /// Why the last install of `tool` was none, in a sentence without its full stop. `None`: nothing holds
    /// it.
    pub(crate) fn why(&self, tool: &str) -> Option<String> {
        self.lock().get(tool).map(|pause| pause.why.clone())
    }

    /// Why `tool` is held, for whatever reason. The outer `None`: it is not.
    pub fn reason(&self, tool: &str) -> Option<Option<HoldReason>> {
        self.lock().get(tool).map(|pause| pause.reason.clone())
    }
}

/// Why nothing more is tried after `error`. `None`: it is an ordinary failure.
pub(crate) fn held_by(error: &anyhow::Error) -> Option<HoldReason> {
    if error.is::<Unreached>() {
        return Some(HoldReason::Network);
    }
    Some(match error.downcast_ref()? {
        Refused::Closed => HoldReason::ClosedPrompt,
        Refused::Unavailable { command } => HoldReason::NoAdministrator {
            command: command.clone(),
        },
    })
}

/// `reason` as an installer that met it says it.
fn said(reason: &HoldReason) -> String {
    match reason {
        HoldReason::Stopped => MESSAGES.by_me.clone(),
        HoldReason::ClosedPrompt => Refused::Closed.to_string(),
        HoldReason::NoAdministrator { command } => {
            let command = command.clone();
            Refused::Unavailable { command }.to_string()
        }
        HoldReason::Network => REPAIR_TEXT.reasons.no_network.clone(),
    }
}

/// Whether the tool is there.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Look {
    Found(Resolved),
    /// It is not, and [`Installs::install`] may try.
    Missing,
    /// It is not, and the last install failed too recently: what to tell me.
    Held(String),
}

#[derive(Debug)]
pub(crate) struct FailedInstall {
    /// What to log.
    pub(crate) error: anyhow::Error,
    /// What to tell me.
    pub(crate) message: String,
    /// The program, when it is there all the same: only its check failed.
    pub(crate) placed: Option<Resolved>,
}

/// What all of the owner's hosts lock, since they share the programs: while one installs, another
/// neither installs nor takes what is half there for a program.
#[derive(Clone, Debug)]
pub(crate) struct InstallLock {
    file: PathBuf,
    poll: Duration,
}

/// The [`InstallLock`], until this is dropped.
#[derive(Debug)]
pub(crate) struct Held {
    _file: File,
    /// Another host had it first, and may have changed what is installed and what runs.
    pub(crate) waited: bool,
}

impl InstallLock {
    pub(crate) fn new(file: PathBuf, settings: &InstallSettings) -> InstallLock {
        InstallLock {
            file,
            poll: settings.lock_poll,
        }
    }

    /// Whether a host has it now. A lock that is free is let go at once and none is made, so this
    /// holds up another host for one of its tries at most.
    pub(crate) fn is_held(&self) -> anyhow::Result<bool> {
        is_locked(&self.file)
    }

    /// `progress` says when another host has it first.
    pub(crate) async fn hold(&self, progress: &ProgressSink) -> anyhow::Result<Held> {
        let folder = self.file.parent().context("the lock is in no folder")?;
        (tokio::fs::create_dir_all(folder).await)
            .with_context(|| format!("creating {}", folder.display()))?;
        let mut tries = tokio::time::interval(self.poll);
        let mut waited = false;
        loop {
            tries.tick().await;
            if let Some(file) = try_lock(&self.file)? {
                return Ok(Held {
                    _file: file,
                    waited,
                });
            }
            if !waited {
                progress.report(&MESSAGES.waiting);
                waited = true;
            }
        }
    }
}

impl Installs {
    /// `tool` by its name in `config/dependencies.json`, and as messages name it.
    pub(crate) fn new(
        (tool, label): (&str, &str),
        provider: Arc<dyn Provider>,
        settings: &InstallSettings,
        holds: &InstallHolds,
    ) -> Installs {
        Installs {
            tool: tool.to_owned(),
            label: label.to_owned(),
            provider,
            backoff: Backoff::new(
                settings.retry_min,
                settings.retry_max,
                settings.retry_multiplier,
            ),
            holds: holds.clone(),
        }
    }

    /// `needs` as for [`Provider`]. The error is one no install can repair.
    pub(crate) async fn look(&mut self, needs: &[PathBuf]) -> anyhow::Result<Look> {
        // Looked for during a wait too: I may have installed it myself.
        if let Some(found) = self.provider.locate(needs).await? {
            self.release();
            return Ok(Look::Found(found));
        }
        let pause = self.holds.lock().get(&self.tool).cloned();
        Ok(match pause {
            Some(pause) if pause.wait.is_none_or(|wait| pause.since.elapsed() < wait) => {
                Look::Held(self.told(&pause))
            }
            _ => Look::Missing,
        })
    }

    /// What I am told while the tool is not installed until I say so.
    pub(crate) fn waits_for_me(&self) -> Option<String> {
        let pause = self.holds.lock().get(&self.tool).cloned()?;
        pause.wait.is_none().then(|| self.told(&pause))
    }

    /// Installs what [`Installs::look`] says is [`Look::Missing`].
    pub(crate) async fn install(
        &mut self,
        needs: &[PathBuf],
        progress: &ProgressSink,
    ) -> Result<Resolved, FailedInstall> {
        let error = match self.provider.install(needs, progress).await {
            Ok(installed) => {
                self.release();
                return Ok(installed);
            }
            Err(error) => error,
        };
        let message = self.hold(&error);
        match self.provider.locate(needs).await {
            Ok(placed) => Err(FailedInstall {
                error,
                message,
                placed: placed.map(|placed| Resolved {
                    source: Source::InstalledByEvy,
                    ..placed
                }),
            }),
            Err(unusable) => Err(FailedInstall {
                error: unusable.context(format!("{error:#}")),
                message,
                placed: None,
            }),
        }
    }

    /// Has `program`, which EVY installed, installed again ([`Provider::condemn`]).
    pub(crate) async fn condemn(&self, program: &Resolved) -> anyhow::Result<()> {
        self.provider.condemn(program).await
    }

    fn release(&mut self) {
        self.holds.set_wait(&self.tool, None);
        self.backoff.reset();
    }

    fn hold(&mut self, error: &anyhow::Error) -> String {
        let reason = held_by(error);
        let waits = !reason.as_ref().is_some_and(HoldReason::lasts);
        let pause = Pause {
            since: Instant::now(),
            wait: waits.then(|| self.backoff.next()),
            reason,
            why: error.to_string(),
        };
        let message = self.told(&pause);
        self.holds.set_wait(&self.tool, Some(pause));
        message
    }

    /// What I am told while `pause` lasts.
    fn told(&self, pause: &Pause) -> String {
        let next = pause.wait.map_or_else(
            || MESSAGES.stopped.clone(),
            |wait| fill(&MESSAGES.retried, &[("minutes", &minutes(wait))]),
        );
        let values = [
            ("tool", self.label.as_str()),
            ("reason", &pause.why),
            ("next", &next),
        ];
        fill(&MESSAGES.failed, &values)
    }
}

/// `wait` in whole minutes, as a sentence says it.
fn minutes(wait: Duration) -> String {
    match wait.as_secs().div_ceil(60) {
        0 | 1 => "1 minute".to_owned(),
        n => format!("{n} minutes"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use anyhow::{Result, bail};
    use async_trait::async_trait;

    use super::*;
    use crate::config::Settings;

    /// Every install fails, and `found` is what is there.
    #[derive(Debug, Default)]
    struct Failing {
        found: Mutex<Option<Resolved>>,
    }

    #[async_trait]
    impl Provider for Failing {
        async fn locate(&self, _needs: &[PathBuf]) -> Result<Option<Resolved>> {
            Ok(self.found.lock().unwrap().clone())
        }

        async fn observe(&self, needs: &[PathBuf]) -> Result<Option<Resolved>> {
            self.locate(needs).await
        }

        async fn install(&self, _needs: &[PathBuf], _progress: &ProgressSink) -> Result<Resolved> {
            bail!("it broke")
        }

        async fn condemn(&self, _program: &Resolved) -> Result<()> {
            bail!("nothing is condemned here")
        }
    }

    /// Every install is refused by a password prompt that I close.
    #[derive(Debug, Default)]
    struct Refusing(AtomicUsize);

    #[async_trait]
    impl Provider for Refusing {
        async fn locate(&self, _needs: &[PathBuf]) -> Result<Option<Resolved>> {
            Ok(None)
        }

        async fn observe(&self, _needs: &[PathBuf]) -> Result<Option<Resolved>> {
            Ok(None)
        }

        async fn install(&self, _needs: &[PathBuf], _progress: &ProgressSink) -> Result<Resolved> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(anyhow::Error::new(Refused::Closed).context("installing it"))
        }

        async fn condemn(&self, _program: &Resolved) -> Result<()> {
            bail!("nothing is condemned here")
        }
    }

    fn refusing(holds: &InstallHolds) -> Installs {
        let settings = *Settings::defaults().install();
        let provider = Arc::new(Refusing::default());
        Installs::new(("tool", "The tool"), provider, &settings, holds)
    }

    async fn is_held(installs: &mut Installs) -> bool {
        matches!(installs.look(&[]).await.unwrap(), Look::Held(_))
    }

    #[tokio::test(start_paused = true)]
    async fn a_closed_prompt_holds_until_it_is_cleared() {
        let holds = InstallHolds::default();
        let mut installs = refusing(&holds);
        let told = failed(&mut installs).await;
        assert!(told.ends_with(&MESSAGES.stopped), "{told}");
        tokio::time::advance(Settings::defaults().install().retry_max * 100).await;
        // A worker runs a clone of it.
        let mut worker = installs.clone();
        assert!(is_held(&mut installs).await && is_held(&mut worker).await);
        let closed = HoldReason::ClosedPrompt;
        assert_eq!(holds.lasting(), [("tool".to_owned(), closed.clone())]);
        assert!(holds.clear_hold("tool", Some(&closed)));
        assert_eq!(installs.look(&[]).await.unwrap(), Look::Missing);
        assert_eq!(worker.look(&[]).await.unwrap(), Look::Missing);
        // As one that was read from the file at the start of EVY.
        holds.hold("tool", closed);
        assert_eq!(
            installs.look(&[]).await.unwrap(),
            Look::Held(told_of_closed())
        );
    }

    /// I pressed Stop as an installer ran, which then ended; or I put the tool there, and took it away.
    #[tokio::test]
    async fn neither_an_install_nor_a_find_ends_what_waits_for_me() {
        let holds = InstallHolds::default();
        let mut stopped = refusing(&holds);
        holds.hold("tool", HoldReason::Stopped);
        failed(&mut stopped).await;
        let kept = [("tool".to_owned(), HoldReason::Stopped)];
        assert_eq!(holds.lasting(), kept);

        let provider = Arc::new(Failing::default());
        let settings = *Settings::defaults().install();
        let mut installs = Installs::new(("tool", "The tool"), provider.clone(), &settings, &holds);
        *provider.found.lock().unwrap() = Some(by_hand());
        let look = installs.look(&[]).await.unwrap();
        assert_eq!(look, Look::Found(by_hand()));
        *provider.found.lock().unwrap() = None;
        assert!(is_held(&mut installs).await);
        assert_eq!(holds.lasting(), kept);
    }

    fn by_hand() -> Resolved {
        Resolved {
            tool: "tool".to_owned(),
            program: PathBuf::from("tool"),
            version: None,
            source: Source::Found,
        }
    }

    fn told_of_closed() -> String {
        let reason = Refused::Closed.to_string();
        let values = [
            ("tool", "The tool"),
            ("reason", &reason),
            ("next", &MESSAGES.stopped),
        ];
        fill(&MESSAGES.failed, &values)
    }

    #[tokio::test]
    async fn clear_hold_leaves_a_hold_of_another_reason() {
        let holds = InstallHolds::default();
        let mut installs = refusing(&holds);
        failed(&mut installs).await;
        let network = HoldReason::Network;
        for other in [None, Some(&HoldReason::Stopped), Some(&network)] {
            assert!(!holds.clear_hold("tool", other), "{other:?}");
        }
        assert!(holds.clear_hold("another", None), "nothing holds it");
        holds.end_wait("tool");
        assert!(is_held(&mut installs).await);
    }

    async fn failed(installs: &mut Installs) -> String {
        let failed = installs.install(&[], &ProgressSink::discard()).await;
        failed.unwrap_err().message
    }

    #[tokio::test]
    async fn each_failed_install_waits_longer_until_the_tool_is_found() {
        let settings = *Settings::defaults().install();
        let provider = Arc::new(Failing::default());
        let holds = InstallHolds::default();
        let names = ("tool", "The tool");
        let mut installs = Installs::new(names, provider.clone(), &settings, &holds);
        let told = |wait| {
            let minutes = minutes(wait);
            format!("The tool could not be installed: it broke. EVY can try again in {minutes}.")
        };
        assert_eq!(installs.look(&[]).await.unwrap(), Look::Missing);
        for before in 0..3 {
            let wait = settings.retry_min * settings.retry_multiplier.pow(before);
            assert_eq!(failed(&mut installs).await, told(wait));
            assert_eq!(installs.look(&[]).await.unwrap(), Look::Held(told(wait)));
        }
        for _ in 0..20 {
            failed(&mut installs).await;
        }
        assert_eq!(failed(&mut installs).await, told(settings.retry_max));

        *provider.found.lock().unwrap() = Some(by_hand());
        assert_eq!(installs.look(&[]).await.unwrap(), Look::Found(by_hand()));
        *provider.found.lock().unwrap() = None;
        assert_eq!(installs.look(&[]).await.unwrap(), Look::Missing);
        assert_eq!(failed(&mut installs).await, told(settings.retry_min));
    }

    #[test]
    fn a_wait_is_said_in_whole_minutes() {
        let said = |seconds| minutes(Duration::from_secs(seconds));
        assert_eq!([said(0), said(60)], ["1 minute"; 2]);
        assert_eq!([said(61), said(120)], ["2 minutes"; 2]);
    }
}
