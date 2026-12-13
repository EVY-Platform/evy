//! Operational settings: the shared timing (`config/timing.json`) and the limits, capacities and
//! probes of the engine, scheduler, ACP, store, sync and the runtime adapters (`config/engine.json`,
//! `config/sync.json`, `config/runtimes/<kind>/lifecycle.json`). Each component receives a small
//! read-only view of its own section, derived from these inputs whenever they change.

use std::net::IpAddr;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Result, bail};
use serde::{Deserialize, Deserializer};

pub use super::timing::Timing;

const ENGINE_JSON: &str = include_str!("../../../../config/engine.json");
const SYNC_JSON: &str = include_str!("../../../../config/sync.json");
const PI_LIFECYCLE_JSON: &str = include_str!("../../../../config/runtimes/pi/lifecycle.json");
const HERMES_LIFECYCLE_JSON: &str =
    include_str!("../../../../config/runtimes/hermes/lifecycle.json");

/// The packaged operational inputs.
pub(crate) static PACKAGED: LazyLock<Operational> = LazyLock::new(|| Operational {
    timing: super::timing::PACKAGED.clone(),
    engine: super::defaults::embedded("config/engine.json", ENGINE_JSON),
    sync: super::defaults::embedded("config/sync.json", SYNC_JSON),
    pi: super::defaults::embedded("config/runtimes/pi/lifecycle.json", PI_LIFECYCLE_JSON),
    hermes: super::defaults::embedded(
        "config/runtimes/hermes/lifecycle.json",
        HERMES_LIFECYCLE_JSON,
    ),
});

/// Every operational input. Adjust a copy with [`super::Settings::with_operational`]; the
/// component views are derived again from the result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operational {
    pub timing: Timing,
    pub engine: EngineResource,
    pub sync: SyncResource,
    pub pi: PiResource,
    pub hermes: HermesResource,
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
pub struct EngineResource {
    pub log_source: String,
    /// Tool activities kept on one turn.
    pub max_tool_activities: usize,
    /// Characters of a conversation title derived from its first prompt.
    pub title_chars: usize,
    pub scheduler: SchedulerResource,
    pub acp: AcpResource,
    pub store: StoreResource,
}

/// The `scheduler` section of `config/engine.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerResource {
    pub log_source: String,
    /// The most missed occurrences one question lists. The answer covers any beyond it too.
    pub missed_listed: usize,
    /// Available memory that makes a host preferred for scheduled runs…
    pub enough_memory_bytes: u64,
    /// …and the level it must fall below before it loses that preference.
    pub low_memory_bytes: u64,
    pub power_probe: PowerProbe,
    pub memory_probe: MemoryProbe,
}

/// The `acp` section of `config/engine.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpResource {
    pub log_source: String,
    /// Log source of the agent's stderr.
    pub agent_log_source: String,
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
pub struct StoreResource {
    /// Commits a slow subscriber may lag before it must re-read.
    pub subscribe_capacity: usize,
}

/// `config/sync.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncResource {
    /// Address a fixed `--sync-port` binds (all interfaces, so peers can reach it).
    pub fixed_port_bind: IpAddr,
    pub log_source: String,
    /// mDNS service name hosts announce and look up.
    pub mdns_service: String,
    /// Records sent per catch-up page.
    pub page: usize,
}

/// `config/runtimes/pi/lifecycle.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiResource {
    pub log_source: String,
    /// Longest session id accepted (it becomes a file name).
    pub session_id_bytes: usize,
}

/// `config/runtimes/hermes/lifecycle.json`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HermesResource {
    pub log_source: String,
    /// Longest session id accepted (it becomes a file and variable value).
    pub session_id_bytes: usize,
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

/// What the engine reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineSettings {
    pub log_source: String,
    /// Supervised restart delays; one attempt per entry, then `Failed`.
    pub restart_backoff: Vec<Duration>,
    /// How long a graceful connection shutdown waits for the agent to exit after stdin closes.
    pub stop_grace: Duration,
    /// How long `Shutdown` waits for a cancelled turn to finish.
    pub shutdown_turn_wait: Duration,
    /// Store counts, cursors, peers and `Event::StoreChanged` are refreshed at most this often.
    pub refresh_interval: Duration,
    /// Tool activities kept on one turn.
    pub max_tool_activities: usize,
    /// Characters of a conversation title derived from its first prompt.
    pub title_chars: usize,
    pub scheduler: SchedulerSettings,
    pub acp: AcpSettings,
    pub store: StoreSettings,
}

/// What the scheduler reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchedulerSettings {
    pub log_source: String,
    pub tick: Duration,
    /// How long a host with peers waits to hear from them before running schedules itself.
    pub peer_startup_grace: Duration,
    /// Pause before retrying a scheduled run whose setup failed.
    pub setup_retry: Duration,
    /// A gap between ticks longer than this means the host was asleep or closed.
    pub offline_gap: Duration,
    /// How often the host's own rank (power and memory) is measured again.
    pub rank_refresh: Duration,
    /// The most missed occurrences one question lists. The answer covers any beyond it too.
    pub missed_listed: usize,
    /// Available memory that makes a host preferred for scheduled runs…
    pub enough_memory_bytes: u64,
    /// …and the level it must fall below before it loses that preference.
    pub low_memory_bytes: u64,
    pub probe_timeout: Duration,
    pub power_probe: PowerProbe,
    pub memory_probe: MemoryProbe,
}

/// What an ACP connection reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpSettings {
    pub log_source: String,
    /// Log source of the agent's stderr.
    pub agent_log_source: String,
    pub initialize_timeout: Duration,
    /// How long messages already sent are still read after the agent exited.
    pub drain_after_exit: Duration,
    /// How long a killed agent gets to exit.
    pub kill_wait: Duration,
    /// Most `session/list` pages read.
    pub list_pages: usize,
    /// Larger tool inputs and outputs are replaced by a note in the history.
    pub tool_payload_bytes: usize,
    /// Wire text longer than this is shortened in messages and logs.
    pub clip_bytes: usize,
}

/// What the store reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreSettings {
    /// Commits a slow subscriber may lag before it must re-read.
    pub subscribe_capacity: usize,
    pub busy_timeout: Duration,
}

/// What sync reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncSettings {
    /// Address a fixed `--sync-port` binds (all interfaces, so peers can reach it).
    pub fixed_port_bind: IpAddr,
    pub log_source: String,
    /// mDNS service name hosts announce and look up.
    pub mdns_service: String,
    /// Records sent per catch-up page.
    pub page: usize,
    pub dial_timeout: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    pub backoff_multiplier: u32,
    pub hello_timeout: Duration,
    /// How often a peer's connection path is checked.
    pub path_refresh: Duration,
    pub shutdown_grace: Duration,
}

/// How long `docker` invocations may take.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockerTiming {
    /// Bound for `docker ps` and `docker rm -f`.
    pub command_timeout: Duration,
    /// Bound for `docker run -d` of an image already built.
    pub run_timeout: Duration,
    /// Added to `docker stop -t`'s own grace period for the client-side bound.
    pub stop_margin: Duration,
}

/// What the Pi adapter reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiLifecycle {
    pub log_source: String,
    /// How long `stop` waits for `docker run --rm` to remove the container by itself.
    pub stop_wait: Duration,
    pub stop_poll: Duration,
    /// Longest session id accepted (it becomes a file name).
    pub session_id_bytes: usize,
}

/// What the Hermes adapter reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HermesLifecycle {
    pub log_source: String,
    /// How long `start` keeps retrying until ACP answers `initialize` and `session/list`.
    pub ready_timeout: Duration,
    pub ready_retry: Duration,
    /// How long a failed readiness attempt's ACP process gets to exit after stdin closes.
    pub probe_shutdown_grace: Duration,
    /// `docker stop -t` (graceful: the gateway releases its session locks).
    pub stop_timeout_secs: u32,
    /// Upper bound for one history import.
    pub import_timeout: Duration,
    /// Longest session id accepted (it becomes a file and variable value).
    pub session_id_bytes: usize,
}

/// Every component view, derived from one set of inputs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Views {
    pub engine: EngineSettings,
    pub sync: SyncSettings,
    pub docker: DockerTiming,
    pub pi: PiLifecycle,
    pub hermes: HermesLifecycle,
}

impl Operational {
    /// The component views of these inputs.
    pub(crate) fn views(&self) -> Views {
        let t = &self.timing;
        let e = &self.engine;
        let s = &e.scheduler;
        let a = &e.acp;
        let y = &self.sync;
        Views {
            engine: EngineSettings {
                log_source: e.log_source.clone(),
                restart_backoff: t.restart_delays().unwrap_or_default(),
                stop_grace: t.grace,
                shutdown_turn_wait: t.grace,
                refresh_interval: t.refresh_interval,
                max_tool_activities: e.max_tool_activities,
                title_chars: e.title_chars,
                scheduler: SchedulerSettings {
                    log_source: s.log_source.clone(),
                    tick: t.tick,
                    peer_startup_grace: t.grace,
                    setup_retry: t.cleanup_retry,
                    offline_gap: t.offline_gap,
                    rank_refresh: t.rank_refresh,
                    missed_listed: s.missed_listed,
                    enough_memory_bytes: s.enough_memory_bytes,
                    low_memory_bytes: s.low_memory_bytes,
                    probe_timeout: t.connect_timeout,
                    power_probe: s.power_probe.clone(),
                    memory_probe: s.memory_probe.clone(),
                },
                acp: AcpSettings {
                    log_source: a.log_source.clone(),
                    agent_log_source: a.agent_log_source.clone(),
                    initialize_timeout: t.operation_timeout,
                    drain_after_exit: t.cleanup_retry,
                    kill_wait: t.grace,
                    list_pages: a.list_pages,
                    tool_payload_bytes: a.tool_payload_bytes,
                    clip_bytes: a.clip_bytes,
                },
                store: StoreSettings {
                    subscribe_capacity: e.store.subscribe_capacity,
                    busy_timeout: t.request_timeout,
                },
            },
            sync: SyncSettings {
                fixed_port_bind: y.fixed_port_bind,
                log_source: y.log_source.clone(),
                mdns_service: y.mdns_service.clone(),
                page: y.page,
                dial_timeout: t.connect_timeout,
                backoff_min: t.poll,
                backoff_max: t.background_refresh,
                backoff_multiplier: t.backoff_multiplier,
                hello_timeout: t.bounded_wait,
                path_refresh: t.tick,
                shutdown_grace: t.cleanup_retry,
            },
            docker: DockerTiming {
                command_timeout: t.command_timeout,
                run_timeout: t.startup_timeout,
                stop_margin: t.command_timeout,
            },
            pi: PiLifecycle {
                log_source: self.pi.log_source.clone(),
                stop_wait: t.grace,
                stop_poll: t.poll,
                session_id_bytes: self.pi.session_id_bytes,
            },
            hermes: HermesLifecycle {
                log_source: self.hermes.log_source.clone(),
                ready_timeout: t.startup_timeout,
                ready_retry: t.poll,
                probe_shutdown_grace: t.cleanup_retry,
                stop_timeout_secs: t.bounded_wait_secs(),
                import_timeout: t.long_operation_timeout,
                session_id_bytes: self.hermes.session_id_bytes,
            },
        }
    }

    /// Valid timing, positive capacities and ordered memory thresholds.
    pub(crate) fn validate(&self) -> Result<()> {
        self.timing.validate()?;
        let e = &self.engine;
        let s = &e.scheduler;
        let a = &e.acp;
        let counts = [
            ("engine tool activity limit", e.max_tool_activities),
            ("conversation title length", e.title_chars),
            ("missed run listing limit", s.missed_listed),
            ("ACP list page limit", a.list_pages),
            ("ACP tool payload limit", a.tool_payload_bytes),
            ("ACP clip length", a.clip_bytes),
            ("store subscriber capacity", e.store.subscribe_capacity),
            ("sync page size", self.sync.page),
            ("Pi session id length", self.pi.session_id_bytes),
            ("Hermes session id length", self.hermes.session_id_bytes),
        ];
        for (what, value) in counts {
            if value == 0 {
                bail!("the {what} must be positive");
            }
        }
        if s.low_memory_bytes == 0 || s.low_memory_bytes >= s.enough_memory_bytes {
            bail!("the scheduler's low memory level must be positive and below the enough level");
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
        /// A complete timing whose values all differ from each other.
        distinct: Timing,
        /// Another complete timing, for a second host.
        other_host: Timing,
        accepted: Accepted,
        /// Restart attempts whose last delay overflows.
        overflowing_restart_attempts: u32,
        /// How far past a bound an invalid value is set.
        #[serde(rename = "overshoot_ms", deserialize_with = "millis")]
        overshoot: Duration,
        /// A bounded wait Docker cannot take (not whole seconds).
        #[serde(rename = "fractional_bounded_wait_ms", deserialize_with = "millis")]
        fractional_bounded_wait: Duration,
    }

    /// Small limits, each accepted.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Accepted {
        enough_memory_bytes: u64,
        low_memory_bytes: u64,
        subscribe_capacity: usize,
        sync_page: usize,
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

    fn with_timing(timing: &Timing) -> Settings {
        adjusted(|o| o.timing = timing.clone()).unwrap()
    }

    type Read = fn(&Settings) -> Duration;
    type Source = fn(&Timing) -> Duration;

    /// Every consumer of a shared duration and the shared value it reads.
    fn consumers() -> Vec<(&'static str, Read, Source)> {
        vec![
            ("engine stop grace", |s| s.engine().stop_grace, |t| t.grace),
            (
                "engine shutdown turn wait",
                |s| s.engine().shutdown_turn_wait,
                |t| t.grace,
            ),
            (
                "engine refresh",
                |s| s.engine().refresh_interval,
                |t| t.refresh_interval,
            ),
            ("scheduler tick", |s| s.engine().scheduler.tick, |t| t.tick),
            (
                "scheduler peer startup grace",
                |s| s.engine().scheduler.peer_startup_grace,
                |t| t.grace,
            ),
            (
                "scheduler setup retry",
                |s| s.engine().scheduler.setup_retry,
                |t| t.cleanup_retry,
            ),
            (
                "scheduler offline gap",
                |s| s.engine().scheduler.offline_gap,
                |t| t.offline_gap,
            ),
            (
                "scheduler rank refresh",
                |s| s.engine().scheduler.rank_refresh,
                |t| t.rank_refresh,
            ),
            (
                "scheduler probe",
                |s| s.engine().scheduler.probe_timeout,
                |t| t.connect_timeout,
            ),
            (
                "ACP initialize",
                |s| s.engine().acp.initialize_timeout,
                |t| t.operation_timeout,
            ),
            (
                "ACP drain after exit",
                |s| s.engine().acp.drain_after_exit,
                |t| t.cleanup_retry,
            ),
            ("ACP kill wait", |s| s.engine().acp.kill_wait, |t| t.grace),
            (
                "store busy timeout",
                |s| s.engine().store.busy_timeout,
                |t| t.request_timeout,
            ),
            (
                "sync dial",
                |s| s.sync().dial_timeout,
                |t| t.connect_timeout,
            ),
            ("sync minimum backoff", |s| s.sync().backoff_min, |t| t.poll),
            (
                "sync maximum backoff",
                |s| s.sync().backoff_max,
                |t| t.background_refresh,
            ),
            ("sync hello", |s| s.sync().hello_timeout, |t| t.bounded_wait),
            ("sync path refresh", |s| s.sync().path_refresh, |t| t.tick),
            (
                "sync shutdown grace",
                |s| s.sync().shutdown_grace,
                |t| t.cleanup_retry,
            ),
            (
                "tool body wait",
                |s| s.tools().body_wait,
                |t| t.bounded_wait,
            ),
            (
                "tool wait",
                |s| s.tools().tool_wait,
                |t| t.operation_timeout,
            ),
            (
                "model request",
                |s| s.model().timing().request_timeout,
                |t| t.request_timeout,
            ),
            (
                "model connect",
                |s| s.model().timing().connect_timeout,
                |t| t.connect_timeout,
            ),
            (
                "model pull idle",
                |s| s.model().timing().pull_idle_timeout,
                |t| t.long_operation_timeout,
            ),
            (
                "model start poll",
                |s| s.model().timing().start_poll,
                |t| t.poll,
            ),
            (
                "model poll interval",
                |s| s.model().timing().poll_interval,
                |t| t.background_refresh,
            ),
            (
                "model start timeout",
                |s| s.model().timing().start_timeout,
                |t| t.command_timeout,
            ),
            (
                "Docker command",
                |s| s.docker().cli().timing.command_timeout,
                |t| t.command_timeout,
            ),
            (
                "Docker run",
                |s| s.docker().cli().timing.run_timeout,
                |t| t.startup_timeout,
            ),
            (
                "Docker stop margin",
                |s| s.docker().cli().timing.stop_margin,
                |t| t.command_timeout,
            ),
            ("Pi stop wait", |s| s.pi().stop_wait, |t| t.grace),
            ("Pi stop poll", |s| s.pi().stop_poll, |t| t.poll),
            (
                "Hermes ready timeout",
                |s| s.hermes().ready_timeout,
                |t| t.startup_timeout,
            ),
            ("Hermes ready retry", |s| s.hermes().ready_retry, |t| t.poll),
            (
                "Hermes probe exit",
                |s| s.hermes().probe_shutdown_grace,
                |t| t.cleanup_retry,
            ),
            (
                "Hermes import",
                |s| s.hermes().import_timeout,
                |t| t.long_operation_timeout,
            ),
        ]
    }

    /// Restart delays and Docker's whole-second stop wait, which are not plain durations.
    fn check_derived(s: &Settings, t: &Timing) {
        assert_eq!(Some(s.engine().restart_backoff.clone()), t.restart_delays());
        assert_eq!(s.sync().backoff_multiplier, t.backoff_multiplier);
        assert_eq!(
            u64::from(s.hermes().stop_timeout_secs),
            t.bounded_wait.as_secs()
        );
    }

    #[test]
    fn packaged_settings_match_the_fixture() {
        let want: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/operational.json"
        ))
        .unwrap();
        let timing: Timing = serde_json::from_value(want["timing"].clone()).unwrap();
        let s = Settings::defaults();
        assert_eq!(s.timing(), &timing);
        for (what, read, source) in consumers() {
            assert_eq!(read(&s), source(&timing), "{what}");
        }
        check_derived(&s, &timing);
        // The five defaults that joined their shared group.
        let changed = &want["deliberate_changes"];
        let ms = |key: &str| Duration::from_millis(changed[key].as_u64().unwrap());
        assert_eq!(s.pi().stop_poll, ms("pi_stop_poll_ms"));
        assert_eq!(s.model().timing().start_poll, ms("model_start_poll_ms"));
        assert_eq!(s.hermes().ready_retry, ms("hermes_ready_retry_ms"));
        assert_eq!(
            s.engine().acp.drain_after_exit,
            ms("acp_drain_after_exit_ms")
        );
        assert_eq!(
            s.engine().scheduler.peer_startup_grace,
            ms("peer_startup_grace_ms")
        );
        let count = |key: &str| want[key].as_u64().unwrap() as usize;
        assert_eq!(s.engine().scheduler.missed_listed, count("missed_listed"));
        assert_eq!(s.engine().title_chars, count("title_chars"));
        assert_eq!(
            s.engine().store.subscribe_capacity,
            count("store_subscribe_capacity")
        );
        assert_eq!(s.sync().page, count("sync_page"));
        assert_eq!(
            s.hermes().stop_timeout_secs as usize,
            count("hermes_stop_timeout_secs")
        );
    }

    /// Each consumer follows its shared value, and only that value: every shared value is
    /// distinct, so a consumer wired to the wrong one fails.
    #[test]
    fn every_consumer_reads_its_shared_timing() {
        let t = &CASES.distinct;
        let s = with_timing(t);
        for (what, read, source) in consumers() {
            assert_eq!(read(&s), source(t), "{what}");
        }
        check_derived(&s, t);
        // The packaged snapshot is untouched.
        assert_ne!(Settings::defaults().timing(), t);
    }

    /// Two hosts in one process keep their own timing.
    #[test]
    fn hosts_keep_their_own_timing() {
        let (a, b) = (&CASES.distinct, &CASES.other_host);
        let (sa, sb) = (with_timing(a), with_timing(b));
        for (what, read, source) in consumers() {
            assert_eq!(read(&sa), source(a), "{what} on A");
            assert_eq!(read(&sb), source(b), "{what} on B");
            assert_ne!(read(&sa), read(&sb), "{what}");
        }
        check_derived(&sa, a);
        check_derived(&sb, b);
    }

    #[test]
    fn small_distinct_limits_are_accepted() {
        let a = &CASES.accepted;
        let s = adjusted(|o| {
            o.engine.scheduler.enough_memory_bytes = a.enough_memory_bytes;
            o.engine.scheduler.low_memory_bytes = a.low_memory_bytes;
            o.engine.store.subscribe_capacity = a.subscribe_capacity;
            o.sync.page = a.sync_page;
        })
        .unwrap();
        assert_eq!(s.engine().store.subscribe_capacity, a.subscribe_capacity);
        assert_eq!(s.sync().page, a.sync_page);
    }

    type Adjust = Box<dyn FnOnce(&mut Operational)>;

    #[test]
    fn invalid_values_are_refused_with_the_setting_named() {
        let overshoot = CASES.overshoot;
        let fractional = CASES.fractional_bounded_wait;
        let cases: Vec<(&str, Adjust)> = vec![
            ("tick", Box::new(|o| o.timing.tick = Duration::ZERO)),
            (
                "connect timeout",
                Box::new(|o| o.timing.connect_timeout = Duration::ZERO),
            ),
            (
                "startup timeout",
                Box::new(|o| o.timing.startup_timeout = Duration::ZERO),
            ),
            (
                "whole number of seconds",
                Box::new(move |o| o.timing.bounded_wait = fractional),
            ),
            (
                "store subscriber capacity",
                Box::new(|o| o.engine.store.subscribe_capacity = 0),
            ),
            ("sync page size", Box::new(|o| o.sync.page = 0)),
            (
                "restart attempts",
                Box::new(|o| o.timing.restart_attempts = 0),
            ),
            (
                "backoff multiplier",
                Box::new(|o| o.timing.backoff_multiplier = 0),
            ),
            (
                "restart delays overflow",
                Box::new(|o| o.timing.restart_attempts = CASES.overflowing_restart_attempts),
            ),
            (
                "low memory",
                Box::new(|o| {
                    o.engine.scheduler.low_memory_bytes = o.engine.scheduler.enough_memory_bytes
                }),
            ),
            (
                "offline gap",
                Box::new(move |o| o.timing.tick = o.timing.offline_gap + overshoot),
            ),
            (
                "poll must not exceed the background refresh",
                Box::new(move |o| {
                    o.timing.background_refresh = o.timing.poll;
                    o.timing.poll += overshoot;
                    o.timing.grace = o.timing.poll;
                }),
            ),
            (
                "poll must not exceed the grace",
                Box::new(move |o| o.timing.grace = o.timing.poll - overshoot),
            ),
            (
                "poll must not exceed the command timeout",
                Box::new(move |o| o.timing.command_timeout = o.timing.poll - overshoot),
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
        assert!(serde_json::from_value::<EngineResource>(engine).is_err());
        let mut sync: serde_json::Value = serde_json::from_str(SYNC_JSON).unwrap();
        sync.as_object_mut().unwrap().remove("page");
        assert!(serde_json::from_value::<SyncResource>(sync).is_err());
        let mut timing: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/timing.json")).unwrap();
        timing["surprise_ms"] = serde_json::json!(1);
        assert!(serde_json::from_value::<Timing>(timing).is_err());
    }
}
