//! Looks for a tool and installs it, around any [`Provider`]. After a failed install no other is tried
//! for a wait that grows with each, or until EVY starts again when I closed the password prompt.

use std::fs::File;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use anyhow::Context as _;
use evy_contracts::installs::Source;
use evy_contracts::{embedded, fill};
use serde::Deserialize;
use tokio::time::Instant;

use super::elevate::Refused;
use super::progress::ProgressSink;
use super::provider::{AfterFailure, FailedUpdate, Provider, Resolved};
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
    pub(super) installing: String,
    /// `{variable}` and the `{program}` it names, which is not the tool.
    pub(super) named: String,
    /// `{tool}`, which is in none of its places.
    pub(super) missing: String,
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
    /// `{tool}`, `{reason}`, and `{next}`: one of the two below.
    failed: String,
    /// `{minutes}` until the next attempt.
    retried: String,
    stopped: String,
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

/// The installs of one tool.
#[derive(Clone, Debug)]
pub(crate) struct Installs {
    /// The name messages use.
    label: String,
    provider: Arc<dyn Provider>,
    backoff: Backoff,
    pause: Option<Pause>,
}

/// After a failed install, until when no other is tried (`None`: until EVY starts again), and what
/// I am told meanwhile.
#[derive(Clone, Debug)]
struct Pause {
    until: Option<Instant>,
    message: String,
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
    pub(crate) fn new(
        label: &str,
        provider: Arc<dyn Provider>,
        settings: &InstallSettings,
    ) -> Installs {
        Installs {
            label: label.to_owned(),
            provider,
            backoff: Backoff::new(
                settings.retry_min,
                settings.retry_max,
                settings.retry_multiplier,
            ),
            pause: None,
        }
    }

    /// `needs` as for [`Provider`]. The error is one no install can repair.
    pub(crate) async fn look(&mut self, needs: &[PathBuf]) -> anyhow::Result<Look> {
        // Looked for during a wait too: I may have installed it myself.
        if let Some(found) = self.provider.locate(needs).await? {
            self.release();
            return Ok(Look::Found(found));
        }
        Ok(match &self.pause {
            Some(pause) if pause.until.is_none_or(|until| Instant::now() < until) => {
                Look::Held(pause.message.clone())
            }
            _ => Look::Missing,
        })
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
        self.pause = None;
        self.backoff.reset();
    }

    fn hold(&mut self, error: &anyhow::Error) -> String {
        let messages = &*MESSAGES;
        let (until, next) = if let Some(Refused::Closed) = error.downcast_ref() {
            (None, messages.stopped.clone())
        } else {
            let wait = self.backoff.next();
            let next = fill(&messages.retried, &[("minutes", &minutes(wait))]);
            (Some(Instant::now() + wait), next)
        };
        let reason = error.to_string();
        let message = fill(
            &messages.failed,
            &[("tool", &self.label), ("reason", &reason), ("next", &next)],
        );
        self.pause = Some(Pause {
            until,
            message: message.clone(),
        });
        message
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
    use std::sync::Mutex;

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

    async fn failed(installs: &mut Installs) -> String {
        let failed = installs.install(&[], &ProgressSink::discard()).await;
        failed.unwrap_err().message
    }

    #[tokio::test]
    async fn each_failed_install_waits_longer_until_the_tool_is_found() {
        let settings = *Settings::defaults().install();
        let provider = Arc::new(Failing::default());
        let mut installs = Installs::new("The tool", provider.clone(), &settings);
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

        let found = Resolved {
            tool: "tool".to_owned(),
            program: PathBuf::from("tool"),
            version: None,
            source: Source::Found,
        };
        *provider.found.lock().unwrap() = Some(found.clone());
        assert_eq!(installs.look(&[]).await.unwrap(), Look::Found(found));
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
