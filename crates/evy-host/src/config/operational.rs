//! Operational settings: timings, limits and capacities of the engine, scheduler, ACP, store, sync,
//! Docker CLI and the runtime adapters. Packaged in `config/engine.json`, `config/sync.json`,
//! `config/docker.json` and `config/runtimes/<kind>/lifecycle.json`; durations carry their unit in
//! the field name (`_ms`, `_secs`). Each component receives only its own section.

use std::net::IpAddr;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Result, bail};
use serde::{Deserialize, Deserializer};

const ENGINE_JSON: &str = include_str!("../../../../config/engine.json");
const SYNC_JSON: &str = include_str!("../../../../config/sync.json");
const PI_LIFECYCLE_JSON: &str = include_str!("../../../../config/runtimes/pi/lifecycle.json");
const HERMES_LIFECYCLE_JSON: &str =
    include_str!("../../../../config/runtimes/hermes/lifecycle.json");

/// The packaged operational settings.
pub(crate) static PACKAGED: LazyLock<Operational> = LazyLock::new(|| Operational {
    engine: super::defaults::embedded("config/engine.json", ENGINE_JSON),
    sync: super::defaults::embedded("config/sync.json", SYNC_JSON),
    docker: super::defaults::DOCKER.timing.clone(),
    pi: super::defaults::embedded("config/runtimes/pi/lifecycle.json", PI_LIFECYCLE_JSON),
    hermes: super::defaults::embedded(
        "config/runtimes/hermes/lifecycle.json",
        HERMES_LIFECYCLE_JSON,
    ),
});

/// Every operational section. Adjust a copy with [`super::Settings::with_operational`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operational {
    pub engine: EngineSettings,
    pub sync: SyncSettings,
    pub docker: DockerTiming,
    pub pi: PiLifecycle,
    pub hermes: HermesLifecycle,
}

/// Deserializes a whole number of milliseconds (fields named `*_ms`). Public so test fixtures
/// can describe their timings the same way.
pub fn millis<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
    u64::deserialize(d).map(Duration::from_millis)
}

/// Deserializes a list of whole milliseconds.
pub fn millis_list<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Duration>, D::Error> {
    Vec::<u64>::deserialize(d).map(|v| v.into_iter().map(Duration::from_millis).collect())
}

/// `config/engine.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineSettings {
    pub log_source: String,
    /// Supervised restart delays; one attempt per entry, then `Failed`.
    #[serde(rename = "restart_backoff_ms", deserialize_with = "millis_list")]
    pub restart_backoff: Vec<Duration>,
    /// How long a graceful connection shutdown waits for the agent to exit after stdin closes.
    #[serde(rename = "stop_grace_ms", deserialize_with = "millis")]
    pub stop_grace: Duration,
    /// How long `Shutdown` waits for a cancelled turn to finish.
    #[serde(rename = "shutdown_turn_wait_ms", deserialize_with = "millis")]
    pub shutdown_turn_wait: Duration,
    /// Store counts, cursors, peers and `Event::StoreChanged` are refreshed at most this often.
    #[serde(rename = "refresh_interval_ms", deserialize_with = "millis")]
    pub refresh_interval: Duration,
    /// Tool activities kept on one turn.
    pub max_tool_activities: usize,
    /// Characters of a conversation title derived from its first prompt.
    pub title_chars: usize,
    pub scheduler: SchedulerSettings,
    pub acp: AcpSettings,
    pub store: StoreSettings,
}

/// The `scheduler` section of `config/engine.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerSettings {
    pub log_source: String,
    #[serde(rename = "tick_ms", deserialize_with = "millis")]
    pub tick: Duration,
    /// How long a host with peers waits to hear from them before running schedules itself.
    #[serde(rename = "peer_startup_grace_ms", deserialize_with = "millis")]
    pub peer_startup_grace: Duration,
    /// Pause before retrying a scheduled run whose setup failed.
    #[serde(rename = "setup_retry_ms", deserialize_with = "millis")]
    pub setup_retry: Duration,
    /// A gap between ticks longer than this means the host was asleep or closed.
    #[serde(rename = "offline_gap_ms", deserialize_with = "millis")]
    pub offline_gap: Duration,
    /// How often the host's own rank (power and memory) is measured again.
    #[serde(rename = "rank_refresh_ms", deserialize_with = "millis")]
    pub rank_refresh: Duration,
    /// The most missed occurrences one question lists. The answer covers any beyond it too.
    pub missed_listed: usize,
    /// Available memory that makes a host preferred for scheduled runs…
    pub enough_memory_bytes: u64,
    /// …and the level it must fall below before it loses that preference.
    pub low_memory_bytes: u64,
    #[serde(rename = "probe_timeout_ms", deserialize_with = "millis")]
    pub probe_timeout: Duration,
    pub power_probe: PowerProbe,
    pub memory_probe: MemoryProbe,
}

/// Reads whether the host runs on mains power.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PowerProbe {
    pub program: String,
    pub args: Vec<String>,
    /// Text in the output when plugged in.
    pub plugged_in_marker: String,
}

/// Reads the host's available memory.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryProbe {
    pub program: String,
    pub args: Vec<String>,
    /// Precedes the page size on the first output line.
    pub page_size_marker: String,
    /// Lines whose page counts add up to the available memory.
    pub available_labels: Vec<String>,
}

/// The `acp` section of `config/engine.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpSettings {
    pub log_source: String,
    /// Log source of the agent's stderr.
    pub agent_log_source: String,
    #[serde(rename = "initialize_timeout_ms", deserialize_with = "millis")]
    pub initialize_timeout: Duration,
    /// How long messages already sent are still read after the agent exited.
    #[serde(rename = "drain_after_exit_ms", deserialize_with = "millis")]
    pub drain_after_exit: Duration,
    /// How long a killed agent gets to exit.
    #[serde(rename = "kill_wait_ms", deserialize_with = "millis")]
    pub kill_wait: Duration,
    /// Most `session/list` pages read.
    pub list_pages: usize,
    /// Larger tool inputs and outputs are replaced by a note in the history.
    pub tool_payload_bytes: usize,
    /// Wire text longer than this is shortened in messages and logs.
    pub clip_bytes: usize,
}

/// The `store` section of `config/engine.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreSettings {
    /// Commits a slow subscriber may lag before it must re-read.
    pub subscribe_capacity: usize,
    #[serde(rename = "busy_timeout_ms", deserialize_with = "millis")]
    pub busy_timeout: Duration,
}

/// `config/sync.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncSettings {
    /// Address a fixed `--sync-port` binds (all interfaces, so peers can reach it).
    pub fixed_port_bind: IpAddr,
    pub log_source: String,
    /// mDNS service name hosts announce and look up.
    pub mdns_service: String,
    /// Records sent per catch-up page.
    pub page: usize,
    #[serde(rename = "dial_timeout_ms", deserialize_with = "millis")]
    pub dial_timeout: Duration,
    #[serde(rename = "backoff_min_ms", deserialize_with = "millis")]
    pub backoff_min: Duration,
    #[serde(rename = "backoff_max_ms", deserialize_with = "millis")]
    pub backoff_max: Duration,
    pub backoff_multiplier: u32,
    #[serde(rename = "hello_timeout_ms", deserialize_with = "millis")]
    pub hello_timeout: Duration,
    /// How often a peer's connection path is checked.
    #[serde(rename = "path_refresh_ms", deserialize_with = "millis")]
    pub path_refresh: Duration,
    #[serde(rename = "shutdown_grace_ms", deserialize_with = "millis")]
    pub shutdown_grace: Duration,
}

/// The `timing` section of `config/docker.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DockerTiming {
    /// Bound for `docker ps` and `docker rm -f`.
    #[serde(rename = "command_timeout_ms", deserialize_with = "millis")]
    pub command_timeout: Duration,
    /// Bound for `docker run -d` of an image already built.
    #[serde(rename = "run_timeout_ms", deserialize_with = "millis")]
    pub run_timeout: Duration,
    /// Added to `docker stop -t`'s own grace period for the client-side bound.
    #[serde(rename = "stop_margin_ms", deserialize_with = "millis")]
    pub stop_margin: Duration,
}

/// `config/runtimes/pi/lifecycle.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiLifecycle {
    pub log_source: String,
    /// How long `stop` waits for `docker run --rm` to remove the container by itself.
    #[serde(rename = "stop_wait_ms", deserialize_with = "millis")]
    pub stop_wait: Duration,
    #[serde(rename = "stop_poll_ms", deserialize_with = "millis")]
    pub stop_poll: Duration,
    /// Longest session id accepted (it becomes a file name).
    pub session_id_bytes: usize,
}

/// `config/runtimes/hermes/lifecycle.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HermesLifecycle {
    pub log_source: String,
    /// How long `start` keeps retrying until ACP answers `initialize` and `session/list`.
    #[serde(rename = "ready_timeout_ms", deserialize_with = "millis")]
    pub ready_timeout: Duration,
    #[serde(rename = "ready_retry_ms", deserialize_with = "millis")]
    pub ready_retry: Duration,
    /// How long a failed readiness attempt's ACP process gets to exit after stdin closes.
    #[serde(rename = "probe_shutdown_grace_ms", deserialize_with = "millis")]
    pub probe_shutdown_grace: Duration,
    /// `docker stop -t` (graceful: the gateway releases its session locks).
    pub stop_timeout_secs: u32,
    /// Upper bound for one history import.
    #[serde(rename = "import_timeout_ms", deserialize_with = "millis")]
    pub import_timeout: Duration,
    /// Longest session id accepted (it becomes a file and variable value).
    pub session_id_bytes: usize,
}

impl Operational {
    /// Positive durations and capacities, ordered thresholds and a non-decreasing backoff.
    pub(crate) fn validate(&self) -> Result<()> {
        let e = &self.engine;
        let s = &e.scheduler;
        let a = &e.acp;
        let y = &self.sync;
        let d = &self.docker;
        let durations = [
            ("engine stop grace", e.stop_grace),
            ("engine shutdown turn wait", e.shutdown_turn_wait),
            ("engine refresh interval", e.refresh_interval),
            ("scheduler tick", s.tick),
            ("scheduler setup retry", s.setup_retry),
            ("scheduler offline gap", s.offline_gap),
            ("scheduler rank refresh", s.rank_refresh),
            ("scheduler probe timeout", s.probe_timeout),
            ("ACP initialize timeout", a.initialize_timeout),
            ("ACP drain after exit", a.drain_after_exit),
            ("ACP kill wait", a.kill_wait),
            ("store busy timeout", e.store.busy_timeout),
            ("sync dial timeout", y.dial_timeout),
            ("sync minimum backoff", y.backoff_min),
            ("sync hello timeout", y.hello_timeout),
            ("sync path refresh", y.path_refresh),
            ("sync shutdown grace", y.shutdown_grace),
            ("Docker command timeout", d.command_timeout),
            ("Docker run timeout", d.run_timeout),
            ("Pi stop wait", self.pi.stop_wait),
            ("Pi stop poll", self.pi.stop_poll),
            ("Hermes ready timeout", self.hermes.ready_timeout),
            ("Hermes ready retry", self.hermes.ready_retry),
            (
                "Hermes probe shutdown grace",
                self.hermes.probe_shutdown_grace,
            ),
            ("Hermes import timeout", self.hermes.import_timeout),
        ];
        for (what, value) in durations {
            if value.is_zero() {
                bail!("the {what} must be positive");
            }
        }
        let counts = [
            ("engine tool activity limit", e.max_tool_activities),
            ("conversation title length", e.title_chars),
            ("missed run listing limit", s.missed_listed),
            ("ACP list page limit", a.list_pages),
            ("ACP tool payload limit", a.tool_payload_bytes),
            ("ACP clip length", a.clip_bytes),
            ("store subscriber capacity", e.store.subscribe_capacity),
            ("sync page size", y.page),
            ("Pi session id length", self.pi.session_id_bytes),
            ("Hermes session id length", self.hermes.session_id_bytes),
        ];
        for (what, value) in counts {
            if value == 0 {
                bail!("the {what} must be positive");
            }
        }
        if e.restart_backoff.is_empty() || e.restart_backoff.iter().any(Duration::is_zero) {
            bail!("the engine restart backoff needs at least one positive delay");
        }
        if e.restart_backoff.windows(2).any(|w| w[1] < w[0]) {
            bail!("the engine restart backoff must not decrease");
        }
        if s.low_memory_bytes == 0 || s.low_memory_bytes >= s.enough_memory_bytes {
            bail!("the scheduler's low memory level must be positive and below the enough level");
        }
        if s.tick > s.offline_gap {
            bail!("the scheduler tick must not exceed the offline gap");
        }
        if y.backoff_min > y.backoff_max {
            bail!("the sync minimum backoff must not exceed the maximum");
        }
        if y.backoff_multiplier == 0 {
            bail!("the sync backoff multiplier must be positive");
        }
        if self.pi.stop_poll > self.pi.stop_wait {
            bail!("the Pi stop poll must not exceed the stop wait");
        }
        if self.hermes.ready_retry > self.hermes.ready_timeout {
            bail!("the Hermes ready retry must not exceed the ready timeout");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;

    /// The `operational` section of `config/fixtures/host/config.json`.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Cases {
        accepted: Accepted,
        #[serde(rename = "decreasing_backoff_ms", deserialize_with = "millis_list")]
        decreasing_backoff: Vec<Duration>,
        /// How far past a bound an invalid value is set.
        #[serde(rename = "overshoot_ms", deserialize_with = "millis")]
        overshoot: Duration,
    }

    /// Small distinct values, each accepted.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Accepted {
        #[serde(rename = "restart_backoff_ms", deserialize_with = "millis_list")]
        restart_backoff: Vec<Duration>,
        #[serde(rename = "scheduler_tick_ms", deserialize_with = "millis")]
        scheduler_tick: Duration,
        #[serde(rename = "offline_gap_ms", deserialize_with = "millis")]
        offline_gap: Duration,
        enough_memory_bytes: u64,
        low_memory_bytes: u64,
        subscribe_capacity: usize,
        sync_page: usize,
        #[serde(rename = "docker_command_timeout_ms", deserialize_with = "millis")]
        docker_command_timeout: Duration,
    }

    static CASES: LazyLock<Cases> = LazyLock::new(|| {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/fixtures/host/config.json"))
                .unwrap();
        serde_json::from_value(fixture["operational"].clone()).unwrap()
    });

    fn adjusted(adjust: impl FnOnce(&mut Operational)) -> Result<Settings> {
        Settings::defaults().with_operational(adjust)
    }

    #[test]
    fn packaged_settings_match_the_fixture() {
        let want: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/operational.json"
        ))
        .unwrap();
        let ms = |d: Duration| d.as_millis() as u64;
        let s = Settings::defaults();
        let e = s.engine();
        assert_eq!(
            e.restart_backoff
                .iter()
                .copied()
                .map(ms)
                .collect::<Vec<_>>(),
            serde_json::from_value::<Vec<u64>>(want["restart_backoff_ms"].clone()).unwrap()
        );
        assert_eq!(ms(e.refresh_interval), want["refresh_interval_ms"]);
        assert_eq!(ms(e.scheduler.tick), want["scheduler_tick_ms"]);
        assert_eq!(
            e.scheduler.missed_listed,
            want["missed_listed"].as_u64().unwrap() as usize
        );
        assert_eq!(
            e.title_chars,
            want["title_chars"].as_u64().unwrap() as usize
        );
        assert_eq!(
            ms(e.acp.initialize_timeout),
            want["acp_initialize_timeout_ms"]
        );
        assert_eq!(
            e.store.subscribe_capacity,
            want["store_subscribe_capacity"].as_u64().unwrap() as usize
        );
        assert_eq!(ms(s.sync().dial_timeout), want["sync_dial_timeout_ms"]);
        assert_eq!(s.sync().page, want["sync_page"].as_u64().unwrap() as usize);
        assert_eq!(ms(s.pi().stop_wait), want["pi_stop_wait_ms"]);
        assert_eq!(
            ms(s.hermes().ready_timeout),
            want["hermes_ready_timeout_ms"]
        );
        assert_eq!(
            s.hermes().stop_timeout_secs as u64,
            want["hermes_stop_timeout_secs"]
        );
    }

    #[test]
    fn small_distinct_values_are_accepted() {
        let a = &CASES.accepted;
        let s = adjusted(|o| {
            o.engine.restart_backoff = a.restart_backoff.clone();
            o.engine.scheduler.tick = a.scheduler_tick;
            o.engine.scheduler.offline_gap = a.offline_gap;
            o.engine.scheduler.enough_memory_bytes = a.enough_memory_bytes;
            o.engine.scheduler.low_memory_bytes = a.low_memory_bytes;
            o.engine.store.subscribe_capacity = a.subscribe_capacity;
            o.sync.page = a.sync_page;
            o.docker.command_timeout = a.docker_command_timeout;
        })
        .unwrap();
        assert_eq!(s.engine().scheduler.tick, a.scheduler_tick);
        // The Docker CLI sees the same adjusted timing.
        assert_eq!(
            s.docker().cli().timing.command_timeout,
            a.docker_command_timeout
        );
        // The packaged snapshot is untouched.
        assert_ne!(
            Settings::defaults().engine().scheduler.tick,
            a.scheduler_tick
        );
    }

    type Adjust = Box<dyn FnOnce(&mut Operational)>;

    #[test]
    fn invalid_values_are_refused_with_the_setting_named() {
        let overshoot = CASES.overshoot;
        let cases: Vec<(&str, Adjust)> = vec![
            (
                "scheduler tick",
                Box::new(|o| o.engine.scheduler.tick = Duration::ZERO),
            ),
            (
                "sync dial timeout",
                Box::new(|o| o.sync.dial_timeout = Duration::ZERO),
            ),
            (
                "Docker run timeout",
                Box::new(|o| o.docker.run_timeout = Duration::ZERO),
            ),
            (
                "store subscriber capacity",
                Box::new(|o| o.engine.store.subscribe_capacity = 0),
            ),
            ("sync page size", Box::new(|o| o.sync.page = 0)),
            (
                "restart backoff",
                Box::new(|o| o.engine.restart_backoff.clear()),
            ),
            (
                "must not decrease",
                Box::new(|o| o.engine.restart_backoff = CASES.decreasing_backoff.clone()),
            ),
            (
                "low memory",
                Box::new(|o| {
                    o.engine.scheduler.low_memory_bytes = o.engine.scheduler.enough_memory_bytes
                }),
            ),
            (
                "offline gap",
                Box::new(move |o| {
                    o.engine.scheduler.tick = o.engine.scheduler.offline_gap + overshoot
                }),
            ),
            (
                "minimum backoff",
                Box::new(move |o| o.sync.backoff_min = o.sync.backoff_max + overshoot),
            ),
            (
                "Hermes ready retry",
                Box::new(|o| o.hermes.ready_retry = o.hermes.ready_timeout * 2),
            ),
            (
                "Pi stop poll",
                Box::new(|o| o.pi.stop_poll = o.pi.stop_wait * 2),
            ),
        ];
        for (named, adjust) in cases {
            let err = adjusted(adjust).unwrap_err().to_string();
            assert!(err.contains(named), "{named}: {err}");
        }
    }

    #[test]
    fn resources_reject_unknown_fields() {
        let mut engine: serde_json::Value = serde_json::from_str(ENGINE_JSON).unwrap();
        engine["scheduler"]["surprise"] = serde_json::json!(1);
        assert!(serde_json::from_value::<EngineSettings>(engine).is_err());
        let mut sync: serde_json::Value = serde_json::from_str(SYNC_JSON).unwrap();
        sync.as_object_mut().unwrap().remove("page");
        assert!(serde_json::from_value::<SyncSettings>(sync).is_err());
    }
}
