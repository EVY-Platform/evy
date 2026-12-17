//! Shared timing: `config/timing.json`. Every duration EVY waits, polls, retries or expires with
//! comes from one of these values; each is shared by every consumer that makes the same decision,
//! so tuning one changes all of them together. Each field lists its consumers.

use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Result, bail};
use serde::Deserialize;

use super::operational::millis;

const TIMING_JSON: &str = include_str!("../../../../config/timing.json");

/// The packaged timing.
pub(crate) static PACKAGED: LazyLock<Timing> =
    LazyLock::new(|| super::defaults::embedded("config/timing.json", TIMING_JSON));

/// `config/timing.json`. Durations are whole milliseconds (`*_ms`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timing {
    /// Polling cadence: runtime process stop checks, model start checks, Hermes readiness
    /// retries and the first sync reconnect delay. At most the grace, command, startup and
    /// background refresh durations.
    #[serde(rename = "poll_ms", deserialize_with = "millis")]
    pub poll: Duration,
    /// How long a recorded runtime process whose start time matches but whose command line
    /// reads empty is read again, at the poll, before it is taken for another process. A process
    /// shows no command line while it replaces itself (macOS `/bin/sh` re-executes itself as
    /// bash just after it starts). Read again only: a process still unreadable then is left
    /// alone.
    #[serde(rename = "exec_settle_ms", deserialize_with = "millis")]
    pub exec_settle: Duration,
    /// Scheduler tick, sync path refresh and the first engine restart delay.
    #[serde(rename = "tick_ms", deserialize_with = "millis")]
    pub tick: Duration,
    /// Model connect, sync dial and host rank probe deadline.
    #[serde(rename = "connect_timeout_ms", deserialize_with = "millis")]
    pub connect_timeout: Duration,
    /// Hermes probe exit, sync shutdown, the scheduler's setup retry and how long late ACP
    /// output is still read after the agent exited.
    #[serde(rename = "cleanup_retry_ms", deserialize_with = "millis")]
    pub cleanup_retry: Duration,
    /// Engine stop and shutdown waits, ACP kill wait, Pi stop wait, how long a host with
    /// peers waits for their first election offer and how much longer than the approval timeout
    /// a gate's `prepare` call stays open.
    #[serde(rename = "grace_ms", deserialize_with = "millis")]
    pub grace: Duration,
    /// Model HTTP requests and SQLite's busy timeout.
    #[serde(rename = "request_timeout_ms", deserialize_with = "millis")]
    pub request_timeout: Duration,
    /// Sync hello, tool and permission request bodies, and how long the Hermes gateway gets to
    /// exit after SIGTERM.
    #[serde(rename = "bounded_wait_ms", deserialize_with = "millis")]
    pub bounded_wait: Duration,
    /// The model's start deadline.
    #[serde(rename = "command_timeout_ms", deserialize_with = "millis")]
    pub command_timeout: Duration,
    /// ACP `initialize` and how long an MCP tool call, or a gate's `claim` or `complete`, waits
    /// for the engine.
    #[serde(rename = "operation_timeout_ms", deserialize_with = "millis")]
    pub operation_timeout: Duration,
    /// Hermes readiness, one deadline across the gateway start and retries.
    #[serde(rename = "startup_timeout_ms", deserialize_with = "millis")]
    pub startup_timeout: Duration,
    /// A model pull's read inactivity and one Hermes import's total time.
    #[serde(rename = "long_operation_timeout_ms", deserialize_with = "millis")]
    pub long_operation_timeout: Duration,
    /// One step of a runtime install: a download, an unpack or a command.
    #[serde(rename = "install_timeout_ms", deserialize_with = "millis")]
    pub install_timeout: Duration,
    /// Model status polling and the longest sync reconnect delay (sync starts at the poll and
    /// grows by the backoff multiplier).
    #[serde(rename = "background_refresh_ms", deserialize_with = "millis")]
    pub background_refresh: Duration,
    /// Store counts, cursors, peers and store events are refreshed at most this often.
    #[serde(rename = "refresh_interval_ms", deserialize_with = "millis")]
    pub refresh_interval: Duration,
    /// A gap between scheduler ticks longer than this means the host was asleep or closed.
    #[serde(rename = "offline_gap_ms", deserialize_with = "millis")]
    pub offline_gap: Duration,
    /// How often the host's own rank is measured again.
    #[serde(rename = "rank_refresh_ms", deserialize_with = "millis")]
    pub rank_refresh: Duration,
    /// How long one approval question waits for the owner, from its receipt. A question asked
    /// after part of the prepare wait has already passed expires with what remains, less the
    /// grace. Anything that holds an operation open for the answer must wait at least this long.
    #[serde(rename = "approval_timeout_ms", deserialize_with = "millis")]
    pub approval_timeout: Duration,
    /// How long local intent extraction may take for one owner turn. Shorter than the approval
    /// timeout, so a question never expires while the request is still being read.
    #[serde(rename = "intent_timeout_ms", deserialize_with = "millis")]
    pub intent_timeout: Duration,
    /// How long the local model may take to name one site's subject, during which the browser
    /// step waits. Short: only the first step on a site waits, and a late answer leaves the page
    /// not established. Shorter than the approval timeout.
    #[serde(rename = "page_subject_timeout_ms", deserialize_with = "millis")]
    pub page_subject_timeout: Duration,
    /// How long a saved grant stays in force, from `issued_at_ms`. The permission store uses it
    /// for the owner's list, for treating a repeat save as the grant already in force, and for
    /// the checks when an operation is begun and claimed.
    #[serde(rename = "grant_lifetime_ms", deserialize_with = "millis")]
    pub grant_lifetime: Duration,
    /// Growth factor of the engine's restart delays and of sync's reconnect delays.
    pub backoff_multiplier: u32,
    /// Supervised restarts of a runtime that keeps stopping, before it is marked failed.
    pub restart_attempts: u32,
}

impl Timing {
    /// The engine's restart delays: `tick × multiplier^attempt` for each zero-based attempt.
    /// `None` when a delay overflows.
    pub fn restart_delays(&self) -> Option<Vec<Duration>> {
        (0..self.restart_attempts)
            .map(|attempt| {
                self.backoff_multiplier
                    .checked_pow(attempt)
                    .and_then(|factor| self.tick.checked_mul(factor))
            })
            .collect()
    }

    /// Positive durations, ordered polling bounds, restart delays that
    /// fit and an intent timeout inside the approval timeout.
    pub(crate) fn validate(&self) -> Result<()> {
        let durations = [
            ("poll", self.poll),
            ("exec settle", self.exec_settle),
            ("tick", self.tick),
            ("connect timeout", self.connect_timeout),
            ("cleanup retry", self.cleanup_retry),
            ("grace", self.grace),
            ("request timeout", self.request_timeout),
            ("bounded wait", self.bounded_wait),
            ("command timeout", self.command_timeout),
            ("operation timeout", self.operation_timeout),
            ("startup timeout", self.startup_timeout),
            ("long operation timeout", self.long_operation_timeout),
            ("install timeout", self.install_timeout),
            ("background refresh", self.background_refresh),
            ("refresh interval", self.refresh_interval),
            ("offline gap", self.offline_gap),
            ("rank refresh", self.rank_refresh),
            ("approval timeout", self.approval_timeout),
            ("intent timeout", self.intent_timeout),
            ("page subject timeout", self.page_subject_timeout),
            ("grant lifetime", self.grant_lifetime),
        ];
        for (what, value) in durations {
            if value.is_zero() {
                bail!("the {what} must be positive");
            }
        }
        if self.backoff_multiplier == 0 {
            bail!("the backoff multiplier must be positive");
        }
        if self.restart_attempts == 0 {
            bail!("the restart attempts must be positive");
        }
        if self.restart_delays().is_none() {
            bail!(
                "the restart delays overflow (check the tick, backoff multiplier and restart attempts)"
            );
        }
        for (bound, what) in [
            (self.grace, "grace"),
            (self.command_timeout, "command timeout"),
            (self.startup_timeout, "startup timeout"),
            (self.background_refresh, "background refresh"),
        ] {
            if self.poll > bound {
                bail!("the poll must not exceed the {what}");
            }
        }
        if self.tick > self.offline_gap {
            bail!("the tick must not exceed the offline gap");
        }
        if self.intent_timeout >= self.approval_timeout {
            bail!("the intent timeout must be shorter than the approval timeout");
        }
        if self.page_subject_timeout >= self.approval_timeout {
            bail!("the page subject timeout must be shorter than the approval timeout");
        }
        Ok(())
    }
}
