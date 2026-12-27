//! Timing: `config/timing.json`, one group per component. No setting feeds two behaviours, so
//! tuning one never moves another.
//!
//! Each meaning is documented once: a duration's on the component settings that
//! [`Operational::views`](super::operational::Operational) fills from this file, or here when no
//! such settings repeat it, and a limit's in [`limits`](super::limits).

use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use serde::{Deserialize, Deserializer, Serialize};

const TIMING_JSON: &str = include_str!("../../../../config/timing.json");

pub(crate) static PACKAGED: LazyLock<Timing> =
    LazyLock::new(|| evy_contracts::embedded("config/timing.json", TIMING_JSON));

/// A duration written as whole milliseconds (fields named `*_ms`).
mod ms {
    use std::time::Duration;

    use serde::Serializer;

    pub(super) use super::millis as deserialize;

    pub(super) fn serialize<S: Serializer>(value: &Duration, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_u64(u64::try_from(value.as_millis()).unwrap_or(u64::MAX))
    }
}

/// `config/timing.json`: one group per component.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Timing {
    pub engine: EngineTiming,
    pub scheduler: SchedulerTiming,
    pub host_rank: HostRankTiming,
    pub acp: AcpTiming,
    pub store: StoreTiming,
    pub approvals: ApprovalTiming,
    pub permissions: PermissionTiming,
    pub intent: IntentTiming,
    pub page_subject: PageSubjectTiming,
    pub steer: SteerTiming,
    pub tools: ToolTiming,
    pub sync: SyncTiming,
    pub model: ModelTiming,
    pub checks: CheckTiming,
    pub install: InstallTiming,
    pub fixes: FixTiming,
    pub tool_updates: ToolUpdateTiming,
    pub pi: PiTiming,
    pub hermes: HermesTiming,
}

/// The durations of [`EngineSettings`](super::operational::EngineSettings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineTiming {
    #[serde(rename = "stop_grace_ms", with = "ms")]
    pub stop_grace: Duration,
    #[serde(rename = "shutdown_turn_wait_ms", with = "ms")]
    pub shutdown_turn_wait: Duration,
    #[serde(rename = "refresh_interval_ms", with = "ms")]
    pub refresh_interval: Duration,
    /// The first supervised restart delay. Each later one is the last times
    /// [`Self::restart_multiplier`].
    #[serde(rename = "restart_delay_ms", with = "ms")]
    pub restart_delay: Duration,
    pub restart_multiplier: u32,
    pub restart_attempts: u32,
    /// An agent that ran this long starts the count of its restarts again.
    #[serde(rename = "restart_settled_ms", with = "ms")]
    pub restart_settled: Duration,
}

/// The durations of [`SchedulerSettings`](super::operational::SchedulerSettings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerTiming {
    #[serde(rename = "tick_ms", with = "ms")]
    pub tick: Duration,
    #[serde(rename = "peer_startup_grace_ms", with = "ms")]
    pub peer_startup_grace: Duration,
    #[serde(rename = "setup_retry_ms", with = "ms")]
    pub setup_retry: Duration,
    #[serde(rename = "offline_gap_ms", with = "ms")]
    pub offline_gap: Duration,
}

/// The durations of [`HostRankSettings`](super::operational::HostRankSettings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostRankTiming {
    #[serde(rename = "rank_refresh_ms", with = "ms")]
    pub rank_refresh: Duration,
    #[serde(rename = "probe_timeout_ms", with = "ms")]
    pub probe_timeout: Duration,
}

/// The durations of [`AcpSettings`](super::operational::AcpSettings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpTiming {
    #[serde(rename = "initialize_timeout_ms", with = "ms")]
    pub initialize_timeout: Duration,
    #[serde(rename = "drain_after_exit_ms", with = "ms")]
    pub drain_after_exit: Duration,
    #[serde(rename = "kill_wait_ms", with = "ms")]
    pub kill_wait: Duration,
}

/// The durations of [`StoreSettings`](super::operational::StoreSettings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreTiming {
    #[serde(rename = "busy_timeout_ms", with = "ms")]
    pub busy_timeout: Duration,
}

/// The durations of [`ApprovalSettings`](super::operational::ApprovalSettings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalTiming {
    #[serde(rename = "timeout_ms", with = "ms")]
    pub timeout: Duration,
    /// Goes to the tool server's `ToolSettings`, with the approval timeout.
    #[serde(rename = "reply_margin_ms", with = "ms")]
    pub reply_margin: Duration,
    #[serde(rename = "attach_wait_ms", with = "ms")]
    pub attach_wait: Duration,
}

/// The durations of [`PermissionSettings`](super::operational::PermissionSettings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionTiming {
    #[serde(rename = "busy_timeout_ms", with = "ms")]
    pub busy_timeout: Duration,
    #[serde(rename = "grant_lifetime_ms", with = "ms")]
    pub grant_lifetime: Duration,
}

/// The durations of [`IntentSettings`](super::operational::IntentSettings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntentTiming {
    #[serde(rename = "timeout_ms", with = "ms")]
    pub timeout: Duration,
}

/// The durations of [`PageSubjectSettings`](super::operational::PageSubjectSettings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageSubjectTiming {
    #[serde(rename = "timeout_ms", with = "ms")]
    pub timeout: Duration,
}

/// The durations of [`SteerSettings`](super::operational::SteerSettings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteerTiming {
    #[serde(rename = "timeout_ms", with = "ms")]
    pub timeout: Duration,
}

/// The durations of the tool server's `ToolSettings`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolTiming {
    #[serde(rename = "body_wait_ms", with = "ms")]
    pub body_wait: Duration,
    #[serde(rename = "tool_wait_ms", with = "ms")]
    pub tool_wait: Duration,
    #[serde(rename = "observe_wait_ms", with = "ms")]
    pub observe_wait: Duration,
}

/// The durations of [`SyncSettings`](super::operational::SyncSettings).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncTiming {
    #[serde(rename = "dial_timeout_ms", with = "ms")]
    pub dial_timeout: Duration,
    #[serde(rename = "backoff_min_ms", with = "ms")]
    pub backoff_min: Duration,
    #[serde(rename = "backoff_max_ms", with = "ms")]
    pub backoff_max: Duration,
    pub backoff_multiplier: u32,
    #[serde(rename = "hello_timeout_ms", with = "ms")]
    pub hello_timeout: Duration,
    #[serde(rename = "path_refresh_ms", with = "ms")]
    pub path_refresh: Duration,
    #[serde(rename = "shutdown_grace_ms", with = "ms")]
    pub shutdown_grace: Duration,
}

/// How the model manager waits on Ollama.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelTiming {
    /// Bound for short calls (`/api/version`, `/api/tags`, `/api/ps`).
    #[serde(rename = "request_timeout_ms", with = "ms")]
    pub request_timeout: Duration,
    #[serde(rename = "connect_timeout_ms", with = "ms")]
    pub connect_timeout: Duration,
    /// A pull that receives nothing for this long is stalled (the client's read timeout).
    #[serde(rename = "pull_idle_timeout_ms", with = "ms")]
    pub pull_idle_timeout: Duration,
    /// Gap between version checks while waiting for a spawned `ollama serve`.
    #[serde(rename = "start_poll_ms", with = "ms")]
    pub start_poll: Duration,
    /// `/api/ps` poll and retry interval.
    #[serde(rename = "poll_interval_ms", with = "ms")]
    pub poll_interval: Duration,
    /// How long to wait for `/api/version` after spawning `ollama serve`.
    #[serde(rename = "start_timeout_ms", with = "ms")]
    pub start_timeout: Duration,
    /// How long a model may take to be read into memory and answer once. A cold one is no failure.
    #[serde(rename = "warm_timeout_ms", with = "ms")]
    pub warm_timeout: Duration,
    /// How long a check waits for an answer whose limit is over: it learns how long the model takes.
    #[serde(rename = "check_ceiling_ms", with = "ms")]
    pub check_ceiling: Duration,
    /// How long a server gets to end after SIGTERM, before SIGKILL, when its program is updated.
    #[serde(rename = "stop_wait_ms", with = "ms")]
    pub stop_wait: Duration,
    #[serde(rename = "stop_poll_ms", with = "ms")]
    pub stop_poll: Duration,
}

/// The durations of [`FixSettings`](super::operational::FixSettings).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixTiming {
    #[serde(rename = "silent_timeout_ms", with = "ms")]
    pub silent_timeout: Duration,
    #[serde(rename = "repeat_window_ms", with = "ms")]
    pub repeat_window: Duration,
}

/// When EVY looks for new versions of its tools by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolUpdateTiming {
    /// How long after EVY started.
    #[serde(rename = "first_check_after_ms", with = "ms")]
    pub first_check_after: Duration,
    #[serde(rename = "check_every_ms", with = "ms")]
    pub check_every: Duration,
}

/// How long a check of a part (`config/parts.json`) may take. A part that works answers far
/// sooner (`docs/dev_notes.md` has the times), so a limit is how long a broken one shows as checked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckTiming {
    /// A model server on this computer answers `/api/version` and `/api/tags`.
    #[serde(rename = "server_answer_ms", with = "ms")]
    pub server_answer: Duration,
    /// A session opens on a running agent and EVY's hook attaches from it.
    #[serde(rename = "agent_session_ms", with = "ms")]
    pub agent_session: Duration,
}

/// The durations of [`InstallSettings`](super::operational::InstallSettings).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallTiming {
    #[serde(rename = "connect_timeout_ms", with = "ms")]
    pub connect_timeout: Duration,
    #[serde(rename = "read_timeout_ms", with = "ms")]
    pub read_timeout: Duration,
    #[serde(rename = "step_timeout_ms", with = "ms")]
    pub step_timeout: Duration,
    #[serde(rename = "check_timeout_ms", with = "ms")]
    pub check_timeout: Duration,
    #[serde(rename = "check_settle_ms", with = "ms")]
    pub check_settle: Duration,
    #[serde(rename = "cleanup_timeout_ms", with = "ms")]
    pub cleanup_timeout: Duration,
    #[serde(rename = "cleanup_poll_ms", with = "ms")]
    pub cleanup_poll: Duration,
    #[serde(rename = "lock_poll_ms", with = "ms")]
    pub lock_poll: Duration,
    #[serde(rename = "default_browser_timeout_ms", with = "ms")]
    pub default_browser_timeout: Duration,
    #[serde(rename = "server_timeout_ms", with = "ms")]
    pub server_timeout: Duration,
    #[serde(rename = "server_poll_ms", with = "ms")]
    pub server_poll: Duration,
    #[serde(rename = "server_settle_ms", with = "ms")]
    pub server_settle: Duration,
    #[serde(rename = "retry_min_ms", with = "ms")]
    pub retry_min: Duration,
    #[serde(rename = "retry_max_ms", with = "ms")]
    pub retry_max: Duration,
    pub retry_multiplier: u32,
}

/// The durations of [`PiLifecycle`](super::operational::PiLifecycle).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiTiming {
    #[serde(rename = "stop_wait_ms", with = "ms")]
    pub stop_wait: Duration,
    #[serde(rename = "stop_poll_ms", with = "ms")]
    pub stop_poll: Duration,
    #[serde(rename = "exec_settle_ms", with = "ms")]
    pub exec_settle: Duration,
}

/// The durations of [`HermesLifecycle`](super::operational::HermesLifecycle).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HermesTiming {
    #[serde(rename = "ready_timeout_ms", with = "ms")]
    pub ready_timeout: Duration,
    #[serde(rename = "ready_retry_ms", with = "ms")]
    pub ready_retry: Duration,
    #[serde(rename = "probe_shutdown_grace_ms", with = "ms")]
    pub probe_shutdown_grace: Duration,
    #[serde(rename = "stop_timeout_ms", with = "ms")]
    pub stop_timeout: Duration,
    #[serde(rename = "exec_settle_ms", with = "ms")]
    pub exec_settle: Duration,
    #[serde(rename = "import_timeout_ms", with = "ms")]
    pub import_timeout: Duration,
}

impl EngineTiming {
    /// The supervised restart delays: `restart_delay × restart_multiplier^attempt` for each
    /// zero-based attempt. `None` when a delay overflows.
    pub fn restart_delays(&self) -> Option<Vec<Duration>> {
        (0..self.restart_attempts)
            .map(|attempt| {
                self.restart_multiplier
                    .checked_pow(attempt)
                    .and_then(|factor| self.restart_delay.checked_mul(factor))
            })
            .collect()
    }
}

impl Timing {
    pub(crate) fn validate(&self) -> Result<()> {
        let groups = serde_json::to_value(self)?;
        for (group, settings) in groups.as_object().context("expected timing groups")? {
            for (name, value) in settings
                .as_object()
                .with_context(|| format!("expected settings for timing group {group}"))?
            {
                if value.as_u64() == Some(0) {
                    bail!("timing {group}.{name} must be positive");
                }
            }
        }
        if self.engine.restart_delays().is_none() {
            bail!(
                "the engine restart delays overflow (check engine.restart_delay_ms, \
                 restart_multiplier and restart_attempts)"
            );
        }
        // A poll longer than the wait it serves would never run twice.
        for (poll, wait, what) in [
            (
                self.pi.stop_poll,
                self.pi.stop_wait,
                "pi.stop_poll_ms must not exceed pi.stop_wait_ms",
            ),
            (
                self.model.start_poll,
                self.model.start_timeout,
                "model.start_poll_ms must not exceed model.start_timeout_ms",
            ),
            (
                self.model.stop_poll,
                self.model.stop_wait,
                "model.stop_poll_ms must not exceed model.stop_wait_ms",
            ),
            (
                self.hermes.ready_retry,
                self.hermes.ready_timeout,
                "hermes.ready_retry_ms must not exceed hermes.ready_timeout_ms",
            ),
            (
                self.sync.backoff_min,
                self.sync.backoff_max,
                "sync.backoff_min_ms must not exceed sync.backoff_max_ms",
            ),
            (
                self.install.check_settle,
                self.install.check_timeout,
                "install.check_settle_ms must not exceed install.check_timeout_ms",
            ),
            (
                self.install.server_poll,
                self.install.server_settle,
                "install.server_poll_ms must not exceed install.server_settle_ms",
            ),
            (
                self.install.server_settle,
                self.install.server_timeout,
                "install.server_settle_ms must not exceed install.server_timeout_ms",
            ),
            (
                self.install.retry_min,
                self.install.retry_max,
                "install.retry_min_ms must not exceed install.retry_max_ms",
            ),
            // A tick longer than the gap would read every tick as the host having been asleep.
            (
                self.scheduler.tick,
                self.scheduler.offline_gap,
                "scheduler.tick_ms must not exceed scheduler.offline_gap_ms",
            ),
        ] {
            if poll > wait {
                bail!("timing {what}");
            }
        }
        // A question must not expire while the request it is about is still being read.
        for (timeout, what) in [
            (self.intent.timeout, "intent.timeout_ms"),
            (self.page_subject.timeout, "page_subject.timeout_ms"),
        ] {
            if timeout >= self.approvals.timeout {
                bail!("timing {what} must be shorter than approvals.timeout_ms");
            }
        }
        // What is asked in a check has to be able to be late.
        for (limit, what) in [
            (self.intent.timeout, "intent.timeout_ms"),
            (self.page_subject.timeout, "page_subject.timeout_ms"),
        ] {
            if limit >= self.model.check_ceiling {
                bail!("timing {what} must be shorter than model.check_ceiling_ms");
            }
        }
        Ok(())
    }
}

/// Deserializes a whole number of milliseconds (fields named `*_ms`). Public so test fixtures
/// can describe their timings the same way.
pub fn millis<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
    u64::deserialize(d).map(Duration::from_millis)
}

/// The waits between attempts: from `min`, each `multiplier` times the last, up to `max`.
#[derive(Clone, Debug)]
pub(crate) struct Backoff {
    next: Duration,
    min: Duration,
    max: Duration,
    multiplier: u32,
}

impl Backoff {
    pub(crate) fn new(min: Duration, max: Duration, multiplier: u32) -> Self {
        Self {
            next: min,
            min,
            max,
            multiplier,
        }
    }

    pub(crate) fn next(&mut self) -> Duration {
        let delay = self.next;
        self.next = delay
            .checked_mul(self.multiplier)
            .map_or(self.max, |grown| grown.min(self.max));
        delay
    }

    pub(crate) fn reset(&mut self) {
        self.next = self.min;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;

    #[derive(Deserialize)]
    struct Reconnect {
        sync_reconnect_delays_ms: Vec<u64>,
        overflowing_sync_backoff: Overflowing,
    }

    #[derive(Deserialize)]
    struct Overflowing {
        backoff_multiplier: u32,
        #[serde(rename = "backoff_max_ms", deserialize_with = "millis")]
        backoff_max: Duration,
        attempts: usize,
    }

    fn sync_backoff(settings: &Settings) -> Backoff {
        let sync = settings.sync();
        Backoff::new(sync.backoff_min, sync.backoff_max, sync.backoff_multiplier)
    }

    fn reconnect() -> Reconnect {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/operational.json"
        ))
        .unwrap()
    }

    #[test]
    fn reconnect_delays_grow_stay_capped_and_reset() {
        let settings = Settings::defaults();
        let want: Vec<Duration> = reconnect()
            .sync_reconnect_delays_ms
            .into_iter()
            .map(Duration::from_millis)
            .collect();
        let mut backoff = sync_backoff(&settings);
        let got: Vec<_> = want.iter().map(|_| backoff.next()).collect();
        assert_eq!(got, want);
        assert_eq!(backoff.next(), settings.sync().backoff_max);
        backoff.reset();
        assert_eq!(backoff.next(), settings.sync().backoff_min);
    }

    #[test]
    fn reconnect_growth_saturates_at_the_cap() {
        let o = reconnect().overflowing_sync_backoff;
        let settings = Settings::defaults_with(|op| {
            op.timing.sync.backoff_multiplier = o.backoff_multiplier;
            op.timing.sync.backoff_max = o.backoff_max;
        })
        .unwrap();
        let mut backoff = sync_backoff(&settings);
        let last = (0..o.attempts).map(|_| backoff.next()).last();
        assert_eq!(last, Some(o.backoff_max));
        assert_eq!(backoff.next(), o.backoff_max);
    }
}
