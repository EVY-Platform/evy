//! Shared timing: `config/timing.json`. Every duration EVY waits, polls or retries with comes from
//! one of these values; each is shared by every consumer that makes the same decision, so tuning
//! one changes all of them together. Each field lists its consumers.

use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Result, bail};
use serde::Deserialize;

use super::operational::{millis, millis_list};

const TIMING_JSON: &str = include_str!("../../../../config/timing.json");

/// The packaged timing.
pub(crate) static PACKAGED: LazyLock<Timing> =
    LazyLock::new(|| super::defaults::embedded("config/timing.json", TIMING_JSON));

/// `config/timing.json`. Durations are whole milliseconds (`*_ms`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timing {
    /// Polling cadence: Pi's container removal check, model start checks, Hermes readiness
    /// retries and the first sync reconnect delay.
    #[serde(rename = "poll_ms", deserialize_with = "millis")]
    pub poll: Duration,
    /// Scheduler tick and sync path refresh.
    #[serde(rename = "tick_ms", deserialize_with = "millis")]
    pub tick: Duration,
    /// Model connect, sync dial and scheduler probe deadline.
    #[serde(rename = "connect_timeout_ms", deserialize_with = "millis")]
    pub connect_timeout: Duration,
    /// Hermes probe exit, sync shutdown and the scheduler's setup retry.
    #[serde(rename = "cleanup_retry_ms", deserialize_with = "millis")]
    pub cleanup_retry: Duration,
    /// Engine stop and shutdown waits, ACP kill wait and Pi stop wait.
    #[serde(rename = "grace_ms", deserialize_with = "millis")]
    pub grace: Duration,
    /// Model HTTP requests and SQLite's busy timeout.
    #[serde(rename = "request_timeout_ms", deserialize_with = "millis")]
    pub request_timeout: Duration,
    /// Sync hello, tool request body and Hermes `docker stop -t` (whole seconds).
    #[serde(rename = "bounded_wait_ms", deserialize_with = "millis")]
    pub bounded_wait: Duration,
    /// Docker commands and stop margin, and the model's start deadline.
    #[serde(rename = "command_timeout_ms", deserialize_with = "millis")]
    pub command_timeout: Duration,
    /// ACP `initialize` and an MCP tool call's wait for the engine.
    #[serde(rename = "operation_timeout_ms", deserialize_with = "millis")]
    pub operation_timeout: Duration,
    /// `docker run` and Hermes readiness, one deadline across run and retries.
    #[serde(rename = "startup_timeout_ms", deserialize_with = "millis")]
    pub startup_timeout: Duration,
    /// A model pull's read inactivity and one Hermes import's total time.
    #[serde(rename = "long_operation_timeout_ms", deserialize_with = "millis")]
    pub long_operation_timeout: Duration,
    /// Model status polling and the longest sync reconnect delay.
    #[serde(rename = "background_refresh_ms", deserialize_with = "millis")]
    pub background_refresh: Duration,
    /// Store counts, cursors, peers and store events are refreshed at most this often.
    #[serde(rename = "refresh_interval_ms", deserialize_with = "millis")]
    pub refresh_interval: Duration,
    /// A gap between scheduler ticks longer than this means the host was asleep or closed.
    #[serde(rename = "offline_gap_ms", deserialize_with = "millis")]
    pub offline_gap: Duration,
    /// How often the host's own rank (power and memory) is measured again.
    #[serde(rename = "rank_refresh_ms", deserialize_with = "millis")]
    pub rank_refresh: Duration,
    /// Supervised runtime restart delays; one attempt per entry, then `Failed`.
    #[serde(rename = "restart_backoff_ms", deserialize_with = "millis_list")]
    pub restart_backoff: Vec<Duration>,
    /// Values that still differ from their shared group.
    pub pending: Pending,
}

/// Defaults that differ from the shared value of their group.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pending {
    #[serde(rename = "pi_stop_poll_ms", deserialize_with = "millis")]
    pub pi_stop_poll: Duration,
    #[serde(rename = "model_start_poll_ms", deserialize_with = "millis")]
    pub model_start_poll: Duration,
    #[serde(rename = "hermes_ready_retry_ms", deserialize_with = "millis")]
    pub hermes_ready_retry: Duration,
    #[serde(rename = "acp_drain_after_exit_ms", deserialize_with = "millis")]
    pub acp_drain_after_exit: Duration,
    #[serde(rename = "peer_startup_grace_ms", deserialize_with = "millis")]
    pub peer_startup_grace: Duration,
}

impl Timing {
    /// The bounded wait in whole seconds, as `docker stop -t` takes it.
    pub fn bounded_wait_secs(&self) -> u32 {
        u32::try_from(self.bounded_wait.as_secs()).unwrap_or(u32::MAX)
    }

    /// Positive durations, whole Docker seconds and ordered polling bounds.
    pub(crate) fn validate(&self) -> Result<()> {
        let p = &self.pending;
        let durations = [
            ("poll", self.poll),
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
            ("background refresh", self.background_refresh),
            ("refresh interval", self.refresh_interval),
            ("offline gap", self.offline_gap),
            ("rank refresh", self.rank_refresh),
            ("Pi stop poll", p.pi_stop_poll),
            ("model start poll", p.model_start_poll),
            ("Hermes ready retry", p.hermes_ready_retry),
            ("ACP drain after exit", p.acp_drain_after_exit),
            ("peer startup grace", p.peer_startup_grace),
        ];
        for (what, value) in durations {
            if value.is_zero() {
                bail!("the {what} must be positive");
            }
        }
        if self.bounded_wait.subsec_nanos() != 0
            || u32::try_from(self.bounded_wait.as_secs()).is_err()
        {
            bail!("the bounded wait must be a whole number of seconds (Docker takes seconds)");
        }
        if self.restart_backoff.is_empty() || self.restart_backoff.iter().any(Duration::is_zero) {
            bail!("the engine restart backoff needs at least one positive delay");
        }
        if self.restart_backoff.windows(2).any(|w| w[1] < w[0]) {
            bail!("the engine restart backoff must not decrease");
        }
        for (poll, bound, what) in [
            (
                self.poll,
                self.background_refresh,
                "poll must not exceed the background refresh",
            ),
            (
                p.pi_stop_poll,
                self.grace,
                "Pi stop poll must not exceed the grace",
            ),
            (
                p.model_start_poll,
                self.command_timeout,
                "model start poll must not exceed the command timeout",
            ),
            (
                p.hermes_ready_retry,
                self.startup_timeout,
                "Hermes ready retry must not exceed the startup timeout",
            ),
        ] {
            if poll > bound {
                bail!("the {what}");
            }
        }
        if self.tick > self.offline_gap {
            bail!("the tick must not exceed the offline gap");
        }
        Ok(())
    }
}
