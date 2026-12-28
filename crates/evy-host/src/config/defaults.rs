//! Packaged defaults: the JSON resources under `config/`, embedded at compile time so they never
//! depend on the working directory, and deserialized into strict types (every field required,
//! unknown fields rejected). A malformed resource is a build defect: a test parses each one,
//! so it fails `cargo test` before it can ship.

use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use evy_contracts::embedded;
use evy_contracts::runtime_names::RuntimeKind;
use serde::Deserialize;

pub(crate) const HOST_JSON: &str = include_str!("../../../../config/host.json");
pub(crate) const MODEL_JSON: &str = include_str!("../../../../config/model.json");
pub(crate) const ENV_JSON: &str = include_str!("../../../../config/env.json");
pub(crate) const DEV_JSON: &str = include_str!("../../../../config/dev.json");

pub(crate) static HOST: LazyLock<HostResource> =
    LazyLock::new(|| embedded("config/host.json", HOST_JSON));
pub(crate) static MODEL: LazyLock<ModelResource> =
    LazyLock::new(|| embedded("config/model.json", MODEL_JSON));
pub(crate) static ENV: LazyLock<EnvResource> =
    LazyLock::new(|| embedded("config/env.json", ENV_JSON));
pub(crate) static DEV: LazyLock<DevResource> =
    LazyLock::new(|| embedded("config/dev.json", DEV_JSON));

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostResource {
    pub name: String,
    pub data_dir: DataDirResource,
    pub default_runtime: RuntimeKind,
    /// The native tool groups each managed runtime may use, each call checked by EVY. `browser` is
    /// required.
    pub native_tools:
        std::collections::BTreeMap<RuntimeKind, Vec<evy_contracts::runtime_names::ToolGroup>>,
    /// The loopback address the MCP tool server binds and development hosts sync over.
    pub loopback: std::net::IpAddr,
    pub tool_server: ToolServerResource,
    pub host_rank: ProbesResource,
    pub sync: DiscoveryResource,
    pub classifier: ClassifierSettings,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProbesResource {
    pub power_probe: evy_contracts::os::PerOs<PowerProbe>,
    pub memory_probe: evy_contracts::os::PerOs<MemoryProbe>,
    pub connectivity_probe: evy_contracts::os::PerOs<ConnectivityProbe>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DiscoveryResource {
    pub fixed_port_bind: std::net::IpAddr,
    pub mdns_service: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DataDirResource {
    pub relative_to_home: evy_contracts::os::PerOs<String>,
    /// Under an absolute `$XDG_DATA_HOME` on Linux: that variable is the base directory, not the
    /// EVY directory.
    pub relative_to_data_home: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolServerResource {
    /// Zero lets the OS assign a free port.
    pub port: u16,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelResource {
    pub ollama_url: String,
    /// Appended to the origin for the OpenAI-compatible base both runtime profiles use.
    pub runtime_api_path: String,
    pub model: ModelIdentityResource,
    pub context: ContextResource,
    pub binary: OllamaBinaryResource,
    pub plain_question: PlainQuestion,
    pub use_proxy: bool,
}

/// What a model is asked to show that it works.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlainQuestion {
    pub ask: String,
    pub answer: String,
}

impl PlainQuestion {
    /// Whether `said` is the answer, with or without a full stop.
    pub(crate) fn is_answered_by(&self, said: &str) -> bool {
        said.trim().trim_end_matches('.') == self.answer
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelIdentityResource {
    /// One model per OS: an MLX build does not run on Linux.
    pub ids: evy_contracts::os::PerOs<String>,
    /// In front of a model's name, it names EVY's own copy of that model.
    pub copy_prefix: String,
    /// Written into both runtime profiles (Pi's sampling parameters, Hermes' agent settings).
    /// Qwen3.5 thinks by default (1–6k thought tokens per reply); `none` disables it via Ollama.
    pub reasoning_effort: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContextResource {
    pub ollama_tokens: u64,
    pub hermes_minimum_tokens: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OllamaBinaryResource {
    pub serve_args: Vec<String>,
    pub host_variable: String,
}

/// `config/dev.json`: the two-host development launcher (`scripts/dev-two-hosts.sh` reads the
/// same file).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DevResource {
    pub package: String,
    pub binary: String,
    #[serde(rename = "relay")]
    _relay: bool,
    /// Each host's data directory is its lower-case label below this root.
    pub data_root: String,
    /// Host `i` syncs on `base_port + i` unless its own variable overrides it.
    pub base_port: u16,
    pub hosts: [DevHost; 2],
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DevHost {
    pub label: String,
    /// Empty: the host's saved runtime.
    pub runtime: String,
}

impl DevResource {
    /// The launcher passes these to a shell: keep them to plain, quotable values. Labels become
    /// one path component each; every derived port must fit.
    pub(crate) fn validate(&self) -> Result<()> {
        let plain = |s: &str, extra: &[char]| {
            !s.is_empty()
                && s.chars().all(|c| {
                    c.is_ascii_alphanumeric() || matches!(c, '-' | '_') || extra.contains(&c)
                })
        };
        let path = ['.', '/'];
        anyhow::ensure!(
            plain(&self.package, &path)
                && plain(&self.binary, &path)
                && plain(&self.data_root, &path),
            "config/dev.json: package, binary and data_root must be plain relative names"
        );
        anyhow::ensure!(
            self.base_port > 0,
            "config/dev.json: base_port must be a port"
        );
        for (index, host) in self.hosts.iter().enumerate() {
            anyhow::ensure!(
                plain(&host.label, &[]),
                "config/dev.json: host label {:?} must be a single plain name",
                host.label
            );
            anyhow::ensure!(
                host.runtime.is_empty() || host.runtime.parse::<RuntimeKind>().is_ok(),
                "config/dev.json: host {} has an unknown runtime {:?}",
                host.label,
                host.runtime
            );
            anyhow::ensure!(
                self.port(index).is_some(),
                "config/dev.json: host {}'s port base_port + {index} is not a port",
                host.label
            );
        }
        Ok(())
    }

    pub(crate) fn port(&self, index: usize) -> Option<u16> {
        u16::try_from(index)
            .ok()
            .and_then(|i| self.base_port.checked_add(i))
    }
}

/// `config/env.json`: the only environment variables EVY reads.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnvResource {
    /// How `.env.example` names each OS when a default differs (`macOS`, `Linux`).
    pub os_labels: evy_contracts::os::PerOs<String>,
    pub variables: Vec<EnvVariable>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnvVariable {
    pub name: String,
    pub target: EnvTarget,
    pub summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EnvTarget {
    OllamaUrl,
    Model,
    OllamaContextLength,
    PiContextLength,
    ChatModel,
    PermissionsModel,
    SteeringModel,
    ClaudeModel,
    ClaudeBinary,
    DataDir,
    DataHome,
    OllamaBinary,
    PiBinary,
    PiAcpBinary,
    HermesBinary,
    GoogleClient,
    Home,
    SearchPath,
    DevASyncPort,
    DevBSyncPort,
}

/// The `classifier` section of `config/host.json`: the `CatBoost` permission classifier, which
/// scores every native operation. Relative paths are inside the data directory. No native step runs
/// with a missing library or a bundle that fails its checks; nothing turns the classifier off.
#[derive(Clone, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClassifierSettings {
    /// The folder holding the pinned `CatBoost` model library for this platform, loaded at
    /// runtime ([`crate::config::HostConfig::classifier_library`] can name another).
    pub library: PathBuf,
    /// The program that loads it and scores, by its name beside EVY's own
    /// ([`crate::config::HostConfig::classifier_program`] can name another).
    pub program: PathBuf,
    /// How long that program may take until it is ready.
    #[serde(
        rename = "start_timeout_ms",
        deserialize_with = "crate::config::timing::millis"
    )]
    pub start_timeout: Duration,
    /// How long it may take for one prediction.
    #[serde(
        rename = "timeout_ms",
        deserialize_with = "crate::config::timing::millis"
    )]
    pub timeout: Duration,
    /// Predictions that may wait while the program makes one; one more is refused, never queued.
    pub queue: usize,
}

impl ClassifierSettings {
    pub(crate) fn library_dir(&self, data_dir: &Path) -> PathBuf {
        data_dir.join(&self.library)
    }

    /// The program beside the one that runs now.
    pub(crate) fn beside_evy(&self) -> Result<PathBuf> {
        let evy = std::env::current_exe().context("finding EVY's own program")?;
        Ok(evy.with_file_name(&self.program))
    }

    pub(crate) fn validate(&self) -> Result<()> {
        if self.library.as_os_str().is_empty() {
            bail!("the classifier library path must not be empty");
        }
        if self.program.as_os_str().is_empty() {
            bail!("the classifier program must not be empty");
        }
        if self.timeout.is_zero() || self.start_timeout.is_zero() {
            bail!("the classifier timeouts must be above zero");
        }
        if self.queue == 0 {
            bail!("the classifier queue must hold at least one prediction");
        }
        Ok(())
    }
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

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DevFixture {
        hosts: [ExpectedHost; 2],
        /// `EVY_A_SYNC_PORT` and `EVY_B_SYNC_PORT`, each set or unset.
        port_cases: Vec<Ports>,
        colliding: Ports,
        invalid_ports: Vec<String>,
        overflowing_base_port: u16,
        unsafe_labels: Vec<String>,
        unsafe_root: String,
        /// The shell the launcher runs under, and the `PATH` that finds `jq`.
        shell: String,
        shell_path: String,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct ExpectedHost {
        label: String,
        data_dir: String,
        runtime: Option<RuntimeKind>,
        sync_port: u16,
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Ports {
        a: Option<String>,
        b: Option<String>,
    }

    static DEV_FX: LazyLock<DevFixture> = LazyLock::new(|| {
        serde_json::from_str(include_str!("../../../../config/fixtures/host/dev.json")).unwrap()
    });

    impl Ports {
        fn pairs(&self) -> Vec<(&'static str, String)> {
            use crate::config::environment::name;
            [
                (EnvTarget::DevASyncPort, &self.a),
                (EnvTarget::DevBSyncPort, &self.b),
            ]
            .into_iter()
            .filter_map(|(target, port)| port.clone().map(|p| (name(target), p)))
            .collect()
        }
    }

    /// The hosts the sourced launcher's `load_hosts` parsed, one `|`-separated line each, with
    /// only these variables set.
    fn launcher_hosts(pairs: &[(&str, String)]) -> std::process::Output {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/dev-two-hosts.sh");
        let mut cmd = std::process::Command::new(&DEV_FX.shell);
        cmd.env_clear()
            .env("PATH", &DEV_FX.shell_path)
            .arg("-c")
            // `$0` names the shell, so sourcing defines the functions without running `main`.
            .arg(concat!(
                "source \"$1\" && load_hosts && for i in \"${!names[@]}\"; do printf ",
                "'%s|%s|%s|%s\\n' \"${names[i]}\" \"${dirs[i]}\" \"${runtimes[i]}\" \"${ports[i]}\"; done"
            ))
            .arg(&DEV_FX.shell)
            .arg(script);
        for (k, v) in pairs {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    }

    #[test]
    fn launcher_preserves_host_defaults_and_applies_port_overrides() {
        for case in &DEV_FX.port_cases {
            let pairs = case.pairs();
            let out = launcher_hosts(&pairs);
            assert!(
                out.status.success(),
                "{}",
                String::from_utf8_lossy(&out.stderr)
            );
            let mut expected = String::new();
            for (host, port) in DEV_FX.hosts.iter().zip([&case.a, &case.b]) {
                let runtime = host.runtime.map_or_default(RuntimeKind::as_str);
                let port = port.clone().unwrap_or_else(|| host.sync_port.to_string());
                writeln!(
                    expected,
                    "{}|{}|{runtime}|{port}",
                    host.label, host.data_dir
                )
                .unwrap();
            }
            assert_eq!(
                String::from_utf8(out.stdout).unwrap(),
                expected,
                "{pairs:?}"
            );
        }
    }

    #[test]
    fn colliding_ports_stop_only_the_launcher() {
        let pairs = DEV_FX.colliding.pairs();
        let out = launcher_hosts(&pairs);
        assert!(!out.status.success());
        let env = crate::config::Environment::from_pairs(pairs);
        crate::config::Settings::resolve(&env).unwrap();
    }

    #[test]
    fn port_variables_follow_the_labels_and_refuse_bad_values() {
        use crate::config::environment::name;
        let targets = [EnvTarget::DevASyncPort, EnvTarget::DevBSyncPort];
        for (host, target) in DEV.hosts.iter().zip(targets) {
            assert_eq!(name(target), format!("EVY_{}_SYNC_PORT", host.label));
        }
        for bad in &DEV_FX.invalid_ports {
            let pairs = [(name(EnvTarget::DevASyncPort), bad.clone())];
            assert!(!launcher_hosts(&pairs).status.success(), "{bad}");
            let env = crate::config::Environment::from_pairs(pairs);
            let err = crate::config::Settings::resolve(&env)
                .unwrap_err()
                .to_string();
            assert!(err.contains(name(EnvTarget::DevASyncPort)), "{err}");
        }
    }

    #[test]
    fn dev_resource_refuses_unsafe_values_and_overflowing_ports() {
        let edit = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut dev: serde_json::Value = serde_json::from_str(DEV_JSON).unwrap();
            change(&mut dev);
            serde_json::from_value::<DevResource>(dev)
                .unwrap()
                .validate()
        };
        assert!(edit(&|d| d["data_root"] = DEV_FX.unsafe_root.clone().into()).is_err());
        assert!(edit(&|d| d["hosts"][1]["runtime"] = "nope".into()).is_err());
        assert!(edit(&|d| d["base_port"] = DEV_FX.overflowing_base_port.into()).is_err());
        for label in &DEV_FX.unsafe_labels {
            assert!(
                edit(&|d| d["hosts"][0]["label"] = label.clone().into()).is_err(),
                "{label}"
            );
        }
    }
}
