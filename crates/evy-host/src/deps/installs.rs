//! Looks for a tool and installs it, around any [`Provider`]. After a failed install no other is tried
//! for a wait that grows with each, or until EVY starts again when I closed the password prompt.

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use evy_contracts::installs::Source;
use evy_contracts::{embedded, fill};
use serde::Deserialize;
use tokio::time::Instant;

use super::elevate::Refused;
use super::progress::ProgressSink;
use super::provider::{Provider, Resolved};
use crate::config::InstallSettings;
use crate::config::timing::Backoff;

const MESSAGES_JSON: &str = include_str!("../../../../config/install/messages.json");

static MESSAGES: LazyLock<Messages> =
    LazyLock::new(|| embedded("config/install/messages.json", MESSAGES_JSON));

/// What I am told about a failed install.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Messages {
    /// `{tool}`, `{reason}`, and `{next}`: one of the two below.
    failed: String,
    /// `{minutes}` until the next attempt.
    retried: String,
    stopped: String,
}

/// The installs of one tool.
#[derive(Clone, Debug)]
pub(crate) struct Installs {
    /// The name messages use.
    label: String,
    provider: Arc<dyn Provider>,
    backoff: Backoff,
    held: Option<Held>,
}

/// After a failed install, until when no other is tried (`None`: until EVY starts again), and what
/// I am told meanwhile.
#[derive(Clone, Debug)]
struct Held {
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
            held: None,
        }
    }

    pub(crate) fn look(&mut self) -> Look {
        // Looked for during a wait too: I may have installed it myself.
        if let Some(found) = self.provider.locate() {
            self.release();
            return Look::Found(found);
        }
        match &self.held {
            Some(held) if held.until.is_none_or(|until| Instant::now() < until) => {
                Look::Held(held.message.clone())
            }
            _ => Look::Missing,
        }
    }

    /// Installs what [`Installs::look`] says is [`Look::Missing`].
    pub(crate) async fn install(
        &mut self,
        progress: &ProgressSink,
    ) -> Result<Resolved, FailedInstall> {
        match self.provider.install(progress).await {
            Ok(installed) => {
                self.release();
                Ok(installed)
            }
            Err(error) => Err(FailedInstall {
                message: self.hold(&error),
                error,
                placed: self.provider.locate().map(|placed| Resolved {
                    source: Source::InstalledByEvy,
                    ..placed
                }),
            }),
        }
    }

    fn release(&mut self) {
        self.held = None;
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
        self.held = Some(Held {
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
    use std::path::PathBuf;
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
        fn locate(&self) -> Option<Resolved> {
            self.found.lock().unwrap().clone()
        }

        async fn install(&self, _progress: &ProgressSink) -> Result<Resolved> {
            bail!("it broke")
        }
    }

    async fn failed(installs: &mut Installs) -> String {
        let failed = installs.install(&ProgressSink::discard()).await;
        failed.unwrap_err().message
    }

    #[tokio::test]
    async fn each_failed_install_waits_longer_until_the_tool_is_found() {
        let settings = *Settings::defaults().install();
        let provider = Arc::new(Failing::default());
        let mut installs = Installs::new("The tool", provider.clone(), &settings);
        let told = |wait| {
            let minutes = minutes(wait);
            format!("The tool could not be installed: it broke. EVY will try again in {minutes}.")
        };
        assert_eq!(installs.look(), Look::Missing);
        for before in 0..3 {
            let wait = settings.retry_min * settings.retry_multiplier.pow(before);
            assert_eq!(failed(&mut installs).await, told(wait));
            assert_eq!(installs.look(), Look::Held(told(wait)));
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
        assert_eq!(installs.look(), Look::Found(found));
        *provider.found.lock().unwrap() = None;
        assert_eq!(installs.look(), Look::Missing);
        assert_eq!(failed(&mut installs).await, told(settings.retry_min));
    }

    #[test]
    fn a_wait_is_said_in_whole_minutes() {
        let said = |seconds| minutes(Duration::from_secs(seconds));
        assert_eq!([said(0), said(60)], ["1 minute"; 2]);
        assert_eq!([said(61), said(120)], ["2 minutes"; 2]);
    }
}
