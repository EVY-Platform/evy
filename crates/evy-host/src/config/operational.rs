//! Operational settings: the shared timing (`config/timing.json`) and limits (`config/limits.json`),
//! with the host's probes and discovery names (`config/host.json`). Each component receives a small
//! read-only view of its own section, derived from these inputs whenever they change.

use std::net::IpAddr;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Deserializer, Serialize};

pub use super::limits::Limits;
use super::limits::{
    AcpLimits, ApprovalLimits, EngineLimits, IntentLimits, PageSubjectLimits, PermissionLimits,
    SchedulerLimits,
};
use super::os::Os;
pub use super::timing::Timing;

/// The packaged operational inputs.
pub(crate) static PACKAGED: LazyLock<Operational> = LazyLock::new(|| Operational {
    timing: super::timing::PACKAGED.clone(),
    limits: *super::limits::PACKAGED,
});

/// Inputs adjusted before deriving component settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operational {
    pub timing: Timing,
    pub limits: Limits,
}

/// A component that writes to the host log, named by its stable identifier. The runtimes log
/// under their own [`RuntimeKind`](crate::runtime::RuntimeKind) names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Component {
    Engine,
    Scheduler,
    Acp,
    /// A runtime agent's own stderr, kept apart from EVY's ACP messages.
    Agent,
    Model,
    Sync,
}

impl Component {
    pub const ALL: [Component; 6] = [
        Component::Engine,
        Component::Scheduler,
        Component::Acp,
        Component::Agent,
        Component::Model,
        Component::Sync,
    ];

    /// The log source shown for this component.
    pub fn as_str(self) -> &'static str {
        static NAMES: LazyLock<[(Component, &'static str); 6]> =
            LazyLock::new(|| crate::contracts::wire_names(Component::ALL));
        NAMES
            .iter()
            .find(|(c, _)| *c == self)
            .map_or_default(|(_, name)| *name)
    }
}

impl From<Component> for String {
    fn from(component: Component) -> Self {
        component.as_str().to_owned()
    }
}

/// Deserializes a whole number of milliseconds (fields named `*_ms`). Public so test fixtures
/// can describe their timings the same way.
pub fn millis<'de, D: Deserializer<'de>>(d: D) -> Result<Duration, D::Error> {
    u64::deserialize(d).map(Duration::from_millis)
}

/// How this host's mains state is read. The macOS command was calibrated against `pmset`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum PowerProbe {
    Command {
        program: String,
        args: Vec<String>,
        /// Text in the output when plugged in.
        plugged_in_marker: String,
    },
    /// A sysfs `power_supply` class. Tests point `root` at a temporary tree.
    PowerSupply { root: String },
}

/// How this host's available memory is read. The macOS command was calibrated against `vm_stat`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum MemoryProbe {
    Command {
        program: String,
        args: Vec<String>,
        /// Precedes the page size on the first output line.
        page_size_marker: String,
        /// Lines whose page counts add up to the available memory.
        available_labels: Vec<String>,
    },
    /// `sysinfo`: refresh the monitor's [`sysinfo::System`], then `available_memory`.
    /// Zero is unknown.
    System {},
}

/// How this host's default route is read. The macOS probe is frust-connectivity.
///
/// A [`Self::DefaultRoute`] reading never yields metered: the route table has no expensive or
/// constrained flag.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
pub enum ConnectivityProbe {
    System {},
    /// IPv4 route table and the sysfs net class. Tests point both at a temporary tree.
    DefaultRoute {
        routes: String,
        interfaces: String,
        /// `RTF_UP` (`linux/route.h`): the bit of the hexadecimal `Flags` column that marks a
        /// usable route.
        up_flag: u32,
        /// `RTF_REJECT` (`linux/route.h`): unreachable and prohibit routes, which the kernel also
        /// marks up.
        reject_flag: u32,
    },
}

/// What the engine reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EngineSettings {
    /// Supervised restart delays; one attempt per entry, then `Failed`.
    pub restart_backoff: Vec<Duration>,
    /// How long a graceful connection shutdown waits for the agent to exit after stdin closes.
    pub stop_grace: Duration,
    /// How long `Shutdown` waits for a cancelled turn to finish.
    pub shutdown_turn_wait: Duration,
    /// Store counts, cursors, peers and `Event::StoreChanged` are refreshed at most this often.
    pub refresh_interval: Duration,
    pub limits: EngineLimits,
    pub scheduler: SchedulerSettings,
    pub host_rank: HostRankSettings,
    pub acp: AcpSettings,
    pub store: StoreSettings,
    pub approvals: ApprovalSettings,
    pub permissions: PermissionSettings,
    pub intent: IntentSettings,
    pub page_subject: PageSubjectSettings,
}

/// How approval questions wait for the owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalSettings {
    /// How long one question waits, from its receipt, before it expires unanswered.
    pub timeout: Duration,
    pub reply_margin: Duration,
    pub limits: ApprovalLimits,
}

/// What the permission store reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PermissionSettings {
    pub busy_timeout: Duration,
    /// How long a saved grant stays in force, from the instant it was issued.
    pub grant_lifetime: Duration,
    pub limits: PermissionLimits,
}

/// How the owner's request is extracted on every interactive turn, with the agent's own model
/// on the local Ollama.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IntentSettings {
    /// Bound on one extraction, during which the turn's first step waits. A later result is
    /// dropped.
    pub timeout: Duration,
    pub limits: IntentLimits,
}

/// How the agent's model on the local Ollama names what a web page is about, once per site.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageSubjectSettings {
    /// Bound on one naming, during which the browser step waits.
    pub timeout: Duration,
    pub limits: PageSubjectLimits,
}

/// What the scheduler reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchedulerSettings {
    pub tick: Duration,
    /// How long a host with peers waits to hear from them before running schedules itself.
    pub peer_startup_grace: Duration,
    /// Pause before retrying a scheduled run whose setup failed.
    pub setup_retry: Duration,
    /// A gap between ticks longer than this means the host was asleep or closed.
    pub offline_gap: Duration,
    pub limits: SchedulerLimits,
}

/// Settings used to measure and rank this host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRankSettings {
    /// How often the host's rank is measured again.
    pub rank_refresh: Duration,
    /// A preferred host loses its preference below half the required memory.
    pub low_memory_bytes: u64,
    pub enough_memory_bytes: u64,
    pub probe_timeout: Duration,
    pub power_probe: PowerProbe,
    pub memory_probe: MemoryProbe,
    pub connectivity_probe: ConnectivityProbe,
}

/// What an ACP connection reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpSettings {
    pub initialize_timeout: Duration,
    /// How long messages already sent are still read after the agent exited.
    pub drain_after_exit: Duration,
    /// How long a killed agent gets to exit.
    pub kill_wait: Duration,
    pub limits: AcpLimits,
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

/// How long a runtime install may take, and how much of a failed command it reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstallSettings {
    pub connect_timeout: Duration,
    /// A download that receives nothing for this long fails.
    pub read_timeout: Duration,
    /// One step (a download, an unpack or a command) fails after this long.
    pub step_timeout: Duration,
    /// Lines of a failed command's output kept for its error.
    pub output_tail_lines: usize,
}

/// What the Pi adapter reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiLifecycle {
    /// How long `stop` waits for Pi's process group to exit after SIGTERM before SIGKILL.
    pub stop_wait: Duration,
    pub stop_poll: Duration,
    /// How long a recorded pi-acp that shows no command line is read again before it is taken
    /// for another process.
    pub exec_settle: Duration,
    /// Longest session id accepted for a new import (it becomes a file name).
    pub session_id_bytes: usize,
    /// Longest id of a session file an earlier version may have written, still found and
    /// discarded.
    pub legacy_session_id_bytes: usize,
}

/// What the Hermes adapter reads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HermesLifecycle {
    /// How long `start` keeps retrying until ACP answers `initialize` and `session/list`.
    pub ready_timeout: Duration,
    pub ready_retry: Duration,
    /// How long a failed readiness attempt's ACP process gets to exit after stdin closes.
    pub probe_shutdown_grace: Duration,
    /// How long the gateway gets to exit after SIGTERM before SIGKILL (graceful: it releases its
    /// session locks).
    pub stop_timeout: Duration,
    /// How long a recorded gateway that shows no command line is read again before it is taken
    /// for another process.
    pub exec_settle: Duration,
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
    pub pi: PiLifecycle,
    pub hermes: HermesLifecycle,
    pub install: InstallSettings,
}

impl Operational {
    /// The component views of these inputs. Host-rank probes are the `os` side of their dictionaries.
    pub(crate) fn views(&self, os: Os) -> Views {
        let t = &self.timing;
        let l = &self.limits;
        let host = &super::defaults::HOST;
        let probes = &host.host_rank;
        Views {
            engine: EngineSettings {
                restart_backoff: t.restart_delays().unwrap_or_default(),
                stop_grace: t.grace,
                shutdown_turn_wait: t.grace,
                refresh_interval: t.refresh_interval,
                limits: l.engine,
                scheduler: SchedulerSettings {
                    tick: t.tick,
                    peer_startup_grace: t.grace,
                    setup_retry: t.cleanup_retry,
                    offline_gap: t.offline_gap,
                    limits: l.scheduler,
                },
                host_rank: HostRankSettings {
                    rank_refresh: t.rank_refresh,
                    low_memory_bytes: l.low_memory_bytes(),
                    enough_memory_bytes: l.host_rank.enough_memory_bytes,
                    probe_timeout: t.connect_timeout,
                    power_probe: probes.power_probe.get(os).clone(),
                    memory_probe: probes.memory_probe.get(os).clone(),
                    connectivity_probe: probes.connectivity_probe.get(os).clone(),
                },
                acp: AcpSettings {
                    initialize_timeout: t.operation_timeout,
                    drain_after_exit: t.cleanup_retry,
                    kill_wait: t.grace,
                    limits: l.acp,
                },
                store: StoreSettings {
                    subscribe_capacity: l.store.subscribe_capacity,
                    busy_timeout: t.request_timeout,
                },
                approvals: ApprovalSettings {
                    timeout: t.approval_timeout,
                    reply_margin: t.grace,
                    limits: l.approvals,
                },
                permissions: PermissionSettings {
                    busy_timeout: t.request_timeout,
                    grant_lifetime: t.grant_lifetime,
                    limits: l.permissions,
                },
                intent: IntentSettings {
                    timeout: t.intent_timeout,
                    limits: l.intent,
                },
                page_subject: PageSubjectSettings {
                    timeout: t.page_subject_timeout,
                    limits: l.page_subject,
                },
            },
            sync: SyncSettings {
                fixed_port_bind: host.sync.fixed_port_bind,
                mdns_service: host.sync.mdns_service.clone(),
                page: l.sync.page,
                dial_timeout: t.connect_timeout,
                backoff_min: t.poll,
                backoff_max: t.background_refresh,
                backoff_multiplier: t.backoff_multiplier,
                hello_timeout: t.bounded_wait,
                path_refresh: t.tick,
                shutdown_grace: t.cleanup_retry,
            },
            pi: PiLifecycle {
                stop_wait: t.grace,
                stop_poll: t.poll,
                exec_settle: t.exec_settle,
                session_id_bytes: l.session_id_bytes,
                legacy_session_id_bytes: crate::contracts::PI_SESSION.legacy_session_id_bytes,
            },
            hermes: HermesLifecycle {
                ready_timeout: t.startup_timeout,
                ready_retry: t.poll,
                probe_shutdown_grace: t.cleanup_retry,
                stop_timeout: t.bounded_wait,
                exec_settle: t.exec_settle,
                import_timeout: t.long_operation_timeout,
                session_id_bytes: l.session_id_bytes,
            },
            install: InstallSettings {
                connect_timeout: t.connect_timeout,
                read_timeout: t.long_operation_timeout,
                step_timeout: t.install_timeout,
                output_tail_lines: l.install.output_tail_lines,
            },
        }
    }

    /// Valid timing and limits.
    pub(crate) fn validate(&self) -> Result<()> {
        self.timing.validate()?;
        self.limits.validate()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Settings;
    use crate::runtime::RuntimeKind;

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
        odd_memory: OddMemory,
        /// Enough levels whose half leaves no lower level.
        memory_without_lower_level: Vec<u64>,
    }

    /// Small limits, each accepted.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Accepted {
        enough_memory_bytes: u64,
        subscribe_capacity: usize,
        sync_page: usize,
    }

    /// An odd enough level and the lower level derived from it.
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct OddMemory {
        enough_memory_bytes: u64,
        low_memory_bytes: u64,
    }

    static CASES: LazyLock<Cases> = LazyLock::new(|| {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/fixtures/host/config.json"))
                .unwrap();
        serde_json::from_value(fixture["operational"].clone()).unwrap()
    });

    fn with_timing(timing: &Timing) -> Settings {
        Settings::defaults_with(|o| o.timing = timing.clone()).unwrap()
    }

    fn check_timing(settings: &Settings, timing: &Timing) {
        assert_eq!(settings.timing(), timing);

        let engine = settings.engine();
        assert_eq!(engine.stop_grace, timing.grace);
        assert_eq!(engine.shutdown_turn_wait, timing.grace);
        assert_eq!(engine.refresh_interval, timing.refresh_interval);
        assert_eq!(engine.scheduler.tick, timing.tick);
        assert_eq!(engine.scheduler.peer_startup_grace, timing.grace);
        assert_eq!(engine.scheduler.setup_retry, timing.cleanup_retry);
        assert_eq!(engine.scheduler.offline_gap, timing.offline_gap);
        assert_eq!(engine.host_rank.rank_refresh, timing.rank_refresh);
        assert_eq!(engine.host_rank.probe_timeout, timing.connect_timeout);
        assert_eq!(engine.acp.initialize_timeout, timing.operation_timeout);
        assert_eq!(engine.acp.drain_after_exit, timing.cleanup_retry);
        assert_eq!(engine.acp.kill_wait, timing.grace);
        assert_eq!(engine.store.busy_timeout, timing.request_timeout);
        assert_eq!(engine.approvals.timeout, timing.approval_timeout);
        assert_eq!(engine.permissions.busy_timeout, timing.request_timeout);
        assert_eq!(engine.permissions.grant_lifetime, timing.grant_lifetime);
        assert_eq!(engine.intent.timeout, timing.intent_timeout);
        assert_eq!(engine.page_subject.timeout, timing.page_subject_timeout);
        assert_eq!(
            Some(engine.restart_backoff.clone()),
            timing.restart_delays()
        );

        let sync = settings.sync();
        assert_eq!(sync.dial_timeout, timing.connect_timeout);
        assert_eq!(sync.backoff_min, timing.poll);
        assert_eq!(sync.backoff_max, timing.background_refresh);
        assert_eq!(sync.backoff_multiplier, timing.backoff_multiplier);
        assert_eq!(sync.hello_timeout, timing.bounded_wait);
        assert_eq!(sync.path_refresh, timing.tick);
        assert_eq!(sync.shutdown_grace, timing.cleanup_retry);
        assert_eq!(settings.tools().body_wait, timing.bounded_wait);
        assert_eq!(settings.tools().tool_wait, timing.operation_timeout);
        assert_eq!(
            settings.tools().prepare_wait,
            timing.approval_timeout + timing.grace
        );

        let model = settings.model().timing();
        assert_eq!(model.request_timeout, timing.request_timeout);
        assert_eq!(model.connect_timeout, timing.connect_timeout);
        assert_eq!(model.pull_idle_timeout, timing.long_operation_timeout);
        assert_eq!(model.start_poll, timing.poll);
        assert_eq!(model.poll_interval, timing.background_refresh);
        assert_eq!(model.start_timeout, timing.command_timeout);

        let install = settings.install();
        assert_eq!(install.connect_timeout, timing.connect_timeout);
        assert_eq!(install.read_timeout, timing.long_operation_timeout);
        assert_eq!(install.step_timeout, timing.install_timeout);
        assert_eq!(settings.pi().stop_wait, timing.grace);
        assert_eq!(settings.pi().stop_poll, timing.poll);
        assert_eq!(settings.pi().exec_settle, timing.exec_settle);

        let hermes = settings.hermes();
        assert_eq!(hermes.ready_timeout, timing.startup_timeout);
        assert_eq!(hermes.ready_retry, timing.poll);
        assert_eq!(hermes.probe_shutdown_grace, timing.cleanup_retry);
        assert_eq!(hermes.import_timeout, timing.long_operation_timeout);
        assert_eq!(hermes.stop_timeout, timing.bounded_wait);
        assert_eq!(hermes.exec_settle, timing.exec_settle);
    }

    #[test]
    fn packaged_settings_match_the_fixture() {
        let want: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/operational.json"
        ))
        .unwrap();
        let timing: Timing = serde_json::from_value(want["timing"].clone()).unwrap();
        let s = Settings::defaults();
        check_timing(&s, &timing);

        let sources = &want["log_sources"];
        for (component, key) in [
            (Component::Engine, "engine"),
            (Component::Scheduler, "scheduler"),
            (Component::Acp, "acp"),
            (Component::Agent, "agent"),
            (Component::Model, "model"),
            (Component::Sync, "sync"),
        ] {
            assert_eq!(String::from(component), sources[key]);
        }
        assert_eq!(RuntimeKind::Pi.as_str(), sources["pi"]);
        assert_eq!(RuntimeKind::Hermes.as_str(), sources["hermes"]);
        let count = |key: &str| want[key].as_u64().unwrap() as usize;
        let host_rank = &s.engine().host_rank;
        assert_eq!(
            host_rank.enough_memory_bytes as usize,
            count("enough_memory_bytes")
        );
        assert_eq!(
            host_rank.low_memory_bytes as usize,
            count("low_memory_bytes")
        );
        assert_eq!(s.pi().session_id_bytes, count("session_id_bytes"));
        assert_eq!(s.hermes().session_id_bytes, count("session_id_bytes"));
        assert_eq!(
            s.pi().legacy_session_id_bytes,
            count("legacy_pi_session_id_bytes")
        );
        assert_eq!(
            s.engine().scheduler.limits.missed_listed,
            count("missed_listed")
        );
        assert_eq!(s.engine().limits.title_chars, count("title_chars"));
        assert_eq!(
            s.engine().store.subscribe_capacity,
            count("store_subscribe_capacity")
        );
        assert_eq!(s.sync().page, count("sync_page"));
        assert_eq!(
            s.hermes().stop_timeout.as_millis() as usize,
            count("hermes_stop_timeout_ms")
        );
        assert_eq!(
            s.install().output_tail_lines,
            count("install_output_tail_lines")
        );
        let approvals = s.engine().approvals.limits;
        assert_eq!(approvals.max_pending, count("approval_max_pending"));
        assert_eq!(approvals.preview_bytes, count("approval_preview_bytes"));
        let permissions = s.engine().permissions.limits;
        assert_eq!(permissions.audit_rows, count("permission_audit_rows"));
        assert_eq!(permissions.history_rows, count("permission_history_rows"));
        let intent = &s.engine().intent;
        assert_eq!(
            intent.limits.max_request_bytes,
            count("intent_max_request_bytes")
        );
        assert_eq!(
            intent.limits.max_response_bytes,
            count("intent_max_response_bytes")
        );
    }

    /// Distinct values expose miswired consumers. Check both snapshots after creating both hosts.
    #[test]
    fn hosts_keep_their_own_timing() {
        let a = with_timing(&CASES.distinct);
        let b = with_timing(&CASES.other_host);
        check_timing(&a, &CASES.distinct);
        check_timing(&b, &CASES.other_host);
        assert_ne!(Settings::defaults().timing(), a.timing());
    }

    #[test]
    fn small_distinct_limits_are_accepted() {
        let a = &CASES.accepted;
        let s = Settings::defaults_with(|o| {
            o.limits.host_rank.enough_memory_bytes = a.enough_memory_bytes;
            o.limits.store.subscribe_capacity = a.subscribe_capacity;
            o.limits.sync.page = a.sync_page;
        })
        .unwrap();
        assert_eq!(s.engine().store.subscribe_capacity, a.subscribe_capacity);
        assert_eq!(s.sync().page, a.sync_page);
    }

    /// The lower memory level is half the enough level, rounded down, and must stay positive.
    #[test]
    fn the_low_memory_level_is_half_the_enough_level() {
        let odd = &CASES.odd_memory;
        let s = Settings::defaults_with(|o| {
            o.limits.host_rank.enough_memory_bytes = odd.enough_memory_bytes;
        })
        .unwrap();
        assert_eq!(s.engine().host_rank.low_memory_bytes, odd.low_memory_bytes);
        for &enough in &CASES.memory_without_lower_level {
            let err = Settings::defaults_with(|o| o.limits.host_rank.enough_memory_bytes = enough)
                .unwrap_err()
                .to_string();
            assert!(err.contains("enough memory level"), "{enough}: {err}");
        }
    }

    type Adjust = Box<dyn FnOnce(&mut Operational)>;

    #[test]
    fn invalid_values_are_refused_with_the_setting_named() {
        let overshoot = CASES.overshoot;
        let cases: Vec<(&str, Adjust)> = vec![
            ("tick", Box::new(|o| o.timing.tick = Duration::ZERO)),
            (
                "exec settle",
                Box::new(|o| o.timing.exec_settle = Duration::ZERO),
            ),
            (
                "connect timeout",
                Box::new(|o| o.timing.connect_timeout = Duration::ZERO),
            ),
            (
                "startup timeout",
                Box::new(|o| o.timing.startup_timeout = Duration::ZERO),
            ),
            (
                "store subscriber capacity",
                Box::new(|o| o.limits.store.subscribe_capacity = 0),
            ),
            ("sync page size", Box::new(|o| o.limits.sync.page = 0)),
            (
                "session id length",
                Box::new(|o| o.limits.session_id_bytes = 0),
            ),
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
                Box::new(move |o| o.timing.grace = o.timing.poll.checked_sub(overshoot).unwrap()),
            ),
            (
                "poll must not exceed the command timeout",
                Box::new(move |o| {
                    o.timing.command_timeout = o.timing.poll.checked_sub(overshoot).unwrap();
                }),
            ),
            (
                "approval timeout",
                Box::new(|o| o.timing.approval_timeout = Duration::ZERO),
            ),
            (
                "intent timeout must be shorter than the approval timeout",
                Box::new(|o| o.timing.intent_timeout = o.timing.approval_timeout),
            ),
            (
                "page subject timeout must be shorter than the approval timeout",
                Box::new(|o| o.timing.page_subject_timeout = o.timing.approval_timeout),
            ),
            (
                "page subject request limit",
                Box::new(|o| o.limits.page_subject.max_request_bytes = 0),
            ),
            (
                "pending approval limit",
                Box::new(|o| o.limits.approvals.max_pending = 0),
            ),
            (
                "approval preview budget",
                Box::new(|o| o.limits.approvals.preview_bytes = 0),
            ),
            (
                "permission audit retention",
                Box::new(|o| o.limits.permissions.audit_rows = 0),
            ),
            (
                "permission history page",
                Box::new(|o| o.limits.permissions.history_rows = 0),
            ),
            (
                "intent request limit",
                Box::new(|o| o.limits.intent.max_request_bytes = 0),
            ),
            (
                "intent response limit",
                Box::new(|o| o.limits.intent.max_response_bytes = 0),
            ),
        ];
        for (named, adjust) in cases {
            let err = Settings::defaults_with(adjust).unwrap_err().to_string();
            assert!(err.contains(named), "{named}: {err}");
        }
    }

    #[test]
    fn resources_reject_unknown_fields() {
        let mut limits: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/limits.json")).unwrap();
        limits["scheduler"]["surprise"] = serde_json::json!(1);
        assert!(serde_json::from_value::<Limits>(limits.clone()).is_err());
        limits["scheduler"]
            .as_object_mut()
            .unwrap()
            .remove("surprise");
        limits["sync"].as_object_mut().unwrap().remove("page");
        assert!(serde_json::from_value::<Limits>(limits).is_err());
        let mut timing: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/timing.json")).unwrap();
        timing["surprise_ms"] = serde_json::json!(1);
        assert!(serde_json::from_value::<Timing>(timing).is_err());
    }
}
