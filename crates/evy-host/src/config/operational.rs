//! Operational settings: the timing (`config/timing.json`) and limits (`config/limits.json`),
//! with the host's probes and discovery names (`config/host.json`). Each component receives a small
//! read-only view of its own section, filled from these inputs when the settings are resolved.

use std::net::IpAddr;
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::Result;
use serde::{Deserialize, Deserializer};

pub use super::limits::Limits;
use super::limits::{
    AcpLimits, ApprovalLimits, EngineLimits, IntentLimits, PageSubjectLimits, PermissionLimits,
    SchedulerLimits,
};
use super::os::Os;
pub use super::timing::Timing;

pub(crate) static PACKAGED: LazyLock<Operational> = LazyLock::new(|| Operational {
    timing: super::timing::PACKAGED.clone(),
    limits: *super::limits::PACKAGED,
});

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Operational {
    pub timing: Timing,
    pub limits: Limits,
}

crate::contracts::wire_enum! {
    /// A component that writes to the host log, named by its stable identifier. The runtimes log
    /// under their own [`RuntimeKind`](crate::runtime::RuntimeKind) names.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Component {
        Engine => "engine",
        Scheduler => "scheduler",
        Acp => "acp",
        /// A runtime agent's own stderr, kept apart from EVY's ACP messages.
        Agent => "agent",
        Model => "model",
        Sync => "sync",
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
    },
}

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApprovalSettings {
    /// How long one question waits, from its receipt, before it expires unanswered.
    pub timeout: Duration,
    pub attach_wait: Duration,
    pub limits: ApprovalLimits,
}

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

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SchedulerSettings {
    pub tick: Duration,
    /// How long a host with peers waits to hear from them before running schedules itself.
    pub peer_startup_grace: Duration,
    pub setup_retry: Duration,
    /// A gap between ticks longer than this means the host was asleep or closed.
    pub offline_gap: Duration,
    pub limits: SchedulerLimits,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostRankSettings {
    pub rank_refresh: Duration,
    /// A preferred host loses its preference below half the required memory.
    pub low_memory_bytes: u64,
    pub enough_memory_bytes: u64,
    pub probe_timeout: Duration,
    pub power_probe: PowerProbe,
    pub memory_probe: MemoryProbe,
    pub connectivity_probe: ConnectivityProbe,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpSettings {
    pub initialize_timeout: Duration,
    /// How long messages already sent are still read after the agent exited.
    pub drain_after_exit: Duration,
    pub kill_wait: Duration,
    pub limits: AcpLimits,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoreSettings {
    /// Commits a slow subscriber may lag before it must re-read.
    pub subscribe_capacity: usize,
    pub busy_timeout: Duration,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncSettings {
    /// Address a fixed `--sync-port` binds (all interfaces, so peers can reach it).
    pub fixed_port_bind: IpAddr,
    pub mdns_service: String,
    /// Records sent per catch-up page.
    pub page: usize,
    pub dial_timeout: Duration,
    pub backoff_min: Duration,
    pub backoff_max: Duration,
    pub backoff_multiplier: u32,
    pub hello_timeout: Duration,
    pub path_refresh: Duration,
    pub shutdown_grace: Duration,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InstallSettings {
    pub connect_timeout: Duration,
    /// A download that receives nothing for this long fails.
    pub read_timeout: Duration,
    /// One step (a download, an unpack or a command) fails after this long.
    pub step_timeout: Duration,
    /// A check that runs what was installed fails after this long.
    pub check_timeout: Duration,
    /// Detaching an app's disk image fails after this long.
    pub cleanup_timeout: Duration,
    /// The owner's default browser is unknown when the OS has not named it after this long.
    pub default_browser_timeout: Duration,
    /// Lines of a failed command's output kept for its error.
    pub output_tail_lines: usize,
    /// The largest app download.
    pub max_app_bytes: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PiLifecycle {
    /// How long `stop` waits for Pi's process group to exit after SIGTERM before SIGKILL.
    pub stop_wait: Duration,
    pub stop_poll: Duration,
    /// How long a recorded pi-acp that shows no command line is read again before it is taken
    /// for another process.
    pub exec_settle: Duration,
    /// Longest session id (it becomes a file name).
    pub session_id_bytes: usize,
}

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
    pub import_timeout: Duration,
    /// Longest session id accepted (it becomes a file and variable value).
    pub session_id_bytes: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Views {
    pub engine: EngineSettings,
    pub sync: SyncSettings,
    pub pi: PiLifecycle,
    pub hermes: HermesLifecycle,
    pub install: InstallSettings,
}

impl Operational {
    pub(crate) fn views(&self, os: Os) -> Views {
        let t = &self.timing;
        let l = &self.limits;
        let host = &super::defaults::HOST;
        let probes = &host.host_rank;
        Views {
            engine: EngineSettings {
                restart_backoff: t.engine.restart_delays().unwrap_or_default(),
                stop_grace: t.engine.stop_grace,
                shutdown_turn_wait: t.engine.shutdown_turn_wait,
                refresh_interval: t.engine.refresh_interval,
                limits: l.engine,
                scheduler: SchedulerSettings {
                    tick: t.scheduler.tick,
                    peer_startup_grace: t.scheduler.peer_startup_grace,
                    setup_retry: t.scheduler.setup_retry,
                    offline_gap: t.scheduler.offline_gap,
                    limits: l.scheduler,
                },
                host_rank: HostRankSettings {
                    rank_refresh: t.host_rank.rank_refresh,
                    low_memory_bytes: l.low_memory_bytes(),
                    enough_memory_bytes: l.host_rank.enough_memory_bytes,
                    probe_timeout: t.host_rank.probe_timeout,
                    power_probe: probes.power_probe.get(os).clone(),
                    memory_probe: probes.memory_probe.get(os).clone(),
                    connectivity_probe: probes.connectivity_probe.get(os).clone(),
                },
                acp: AcpSettings {
                    initialize_timeout: t.acp.initialize_timeout,
                    drain_after_exit: t.acp.drain_after_exit,
                    kill_wait: t.acp.kill_wait,
                    limits: l.acp,
                },
                store: StoreSettings {
                    subscribe_capacity: l.store.subscribe_capacity,
                    busy_timeout: t.store.busy_timeout,
                },
                approvals: ApprovalSettings {
                    timeout: t.approvals.timeout,
                    attach_wait: t.approvals.attach_wait,
                    limits: l.approvals,
                },
                permissions: PermissionSettings {
                    busy_timeout: t.permissions.busy_timeout,
                    grant_lifetime: t.permissions.grant_lifetime,
                    limits: l.permissions,
                },
                intent: IntentSettings {
                    timeout: t.intent.timeout,
                    limits: l.intent,
                },
                page_subject: PageSubjectSettings {
                    timeout: t.page_subject.timeout,
                    limits: l.page_subject,
                },
            },
            sync: SyncSettings {
                fixed_port_bind: host.sync.fixed_port_bind,
                mdns_service: host.sync.mdns_service.clone(),
                page: l.sync.page,
                dial_timeout: t.sync.dial_timeout,
                backoff_min: t.sync.backoff_min,
                backoff_max: t.sync.backoff_max,
                backoff_multiplier: t.sync.backoff_multiplier,
                hello_timeout: t.sync.hello_timeout,
                path_refresh: t.sync.path_refresh,
                shutdown_grace: t.sync.shutdown_grace,
            },
            pi: PiLifecycle {
                stop_wait: t.pi.stop_wait,
                stop_poll: t.pi.stop_poll,
                exec_settle: t.pi.exec_settle,
                session_id_bytes: l.session_id_bytes,
            },
            hermes: HermesLifecycle {
                ready_timeout: t.hermes.ready_timeout,
                ready_retry: t.hermes.ready_retry,
                probe_shutdown_grace: t.hermes.probe_shutdown_grace,
                stop_timeout: t.hermes.stop_timeout,
                exec_settle: t.hermes.exec_settle,
                import_timeout: t.hermes.import_timeout,
                session_id_bytes: l.session_id_bytes,
            },
            install: InstallSettings {
                connect_timeout: t.install.connect_timeout,
                read_timeout: t.install.read_timeout,
                step_timeout: t.install.step_timeout,
                check_timeout: t.install.check_timeout,
                cleanup_timeout: t.install.cleanup_timeout,
                default_browser_timeout: t.install.default_browser_timeout,
                output_tail_lines: l.install.output_tail_lines,
                max_app_bytes: l.install.max_app_bytes,
            },
        }
    }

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
        accepted: Accepted,
        overflowing_restart_attempts: u32,
        /// How far past a bound an invalid value is set.
        #[serde(rename = "overshoot_ms", deserialize_with = "millis")]
        overshoot: Duration,
        odd_memory: OddMemory,
        memory_without_lower_level: Vec<u64>,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Accepted {
        enough_memory_bytes: u64,
        subscribe_capacity: usize,
        sync_page: usize,
    }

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

    #[test]
    fn packaged_settings_match_the_fixture() {
        let want: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/operational.json"
        ))
        .unwrap();
        let timing: Timing = serde_json::from_value(want["timing"].clone()).unwrap();
        let s = Settings::defaults();
        assert_eq!(s.timing(), &timing);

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
        assert_eq!(
            s.install().max_app_bytes as usize,
            count("install_max_app_bytes")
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

    /// Changing one setting moves the one behaviour it names and nothing else.
    #[test]
    fn a_timing_setting_moves_only_its_own_behaviour() {
        let packaged = Settings::defaults();
        let longer = packaged.pi().stop_wait + CASES.overshoot;
        let changed = Settings::defaults_with(|o| o.timing.pi.stop_wait = longer).unwrap();
        assert_eq!(changed.pi().stop_wait, longer);
        let mut expected = packaged.pi().clone();
        expected.stop_wait = longer;
        assert_eq!(changed.pi(), &expected);
        assert_eq!(changed.engine(), packaged.engine());
        assert_eq!(changed.sync(), packaged.sync());
        assert_eq!(changed.hermes(), packaged.hermes());
        assert_eq!(changed.install(), packaged.install());
        assert_eq!(changed.model().timing(), packaged.model().timing());
        assert_eq!(changed.tools(), packaged.tools());
    }

    /// A hook's `check` outlasts the approval it waits for by the reply margin.
    #[test]
    fn the_check_wait_is_the_approval_timeout_plus_its_margin() {
        let s = Settings::defaults();
        let tools = s.tools();
        assert_eq!(
            tools.check_wait,
            s.engine().approvals.timeout + tools.reply_margin
        );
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
            (
                "scheduler.tick_ms must be positive",
                Box::new(|o| o.timing.scheduler.tick = Duration::ZERO),
            ),
            (
                "pi.exec_settle_ms must be positive",
                Box::new(|o| o.timing.pi.exec_settle = Duration::ZERO),
            ),
            (
                "model.connect_timeout_ms must be positive",
                Box::new(|o| o.timing.model.connect_timeout = Duration::ZERO),
            ),
            (
                "hermes.ready_timeout_ms must be positive",
                Box::new(|o| o.timing.hermes.ready_timeout = Duration::ZERO),
            ),
            (
                "approvals.timeout_ms must be positive",
                Box::new(|o| o.timing.approvals.timeout = Duration::ZERO),
            ),
            (
                "engine.restart_attempts must be positive",
                Box::new(|o| o.timing.engine.restart_attempts = 0),
            ),
            (
                "engine.restart_multiplier must be positive",
                Box::new(|o| o.timing.engine.restart_multiplier = 0),
            ),
            (
                "sync.backoff_multiplier must be positive",
                Box::new(|o| o.timing.sync.backoff_multiplier = 0),
            ),
            (
                "restart delays overflow",
                Box::new(|o| o.timing.engine.restart_attempts = CASES.overflowing_restart_attempts),
            ),
            (
                "scheduler.tick_ms must not exceed scheduler.offline_gap_ms",
                Box::new(move |o| {
                    o.timing.scheduler.tick = o.timing.scheduler.offline_gap + overshoot;
                }),
            ),
            (
                "sync.backoff_min_ms must not exceed sync.backoff_max_ms",
                Box::new(move |o| {
                    o.timing.sync.backoff_min = o.timing.sync.backoff_max + overshoot;
                }),
            ),
            (
                "pi.stop_poll_ms must not exceed pi.stop_wait_ms",
                Box::new(move |o| o.timing.pi.stop_poll = o.timing.pi.stop_wait + overshoot),
            ),
            (
                "model.start_poll_ms must not exceed model.start_timeout_ms",
                Box::new(move |o| {
                    o.timing.model.start_poll = o.timing.model.start_timeout + overshoot;
                }),
            ),
            (
                "hermes.ready_retry_ms must not exceed hermes.ready_timeout_ms",
                Box::new(move |o| {
                    o.timing.hermes.ready_retry = o.timing.hermes.ready_timeout + overshoot;
                }),
            ),
            (
                "intent.timeout_ms must be shorter than approvals.timeout_ms",
                Box::new(|o| o.timing.intent.timeout = o.timing.approvals.timeout),
            ),
            (
                "page_subject.timeout_ms must be shorter than approvals.timeout_ms",
                Box::new(|o| o.timing.page_subject.timeout = o.timing.approvals.timeout),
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
        timing["sync"]["surprise_ms"] = serde_json::json!(1);
        assert!(serde_json::from_value::<Timing>(timing).is_err());
    }
}
