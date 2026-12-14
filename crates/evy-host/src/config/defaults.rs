//! Packaged defaults: the JSON resources under `config/`, embedded at compile time so they never
//! depend on the working directory, and deserialized into strict types (every field required,
//! unknown fields rejected). A malformed resource is a build defect: the `defaults_*` unit tests
//! parse each one, so it fails `cargo test` before it can ship.

use std::sync::LazyLock;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::runtime::RuntimeKind;

pub(crate) const HOST_JSON: &str = include_str!("../../../../config/host.json");
pub(crate) const MODEL_JSON: &str = include_str!("../../../../config/model.json");
pub(crate) const DOCKER_JSON: &str = include_str!("../../../../config/docker.json");
pub(crate) const ENV_JSON: &str = include_str!("../../../../config/env.json");
pub(crate) const DEV_JSON: &str = include_str!("../../../../config/dev.json");

/// Parse one embedded resource. Panics with the resource name: only a broken build can fail.
pub(crate) fn embedded<T: DeserializeOwned>(name: &str, text: &str) -> T {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("packaged {name} is invalid: {e}"))
}

pub(crate) static HOST: LazyLock<HostResource> =
    LazyLock::new(|| embedded("config/host.json", HOST_JSON));
pub(crate) static MODEL: LazyLock<ModelResource> =
    LazyLock::new(|| embedded("config/model.json", MODEL_JSON));
pub(crate) static DOCKER: LazyLock<DockerResource> =
    LazyLock::new(|| embedded("config/docker.json", DOCKER_JSON));
pub(crate) static ENV: LazyLock<EnvResource> =
    LazyLock::new(|| embedded("config/env.json", ENV_JSON));
pub(crate) static DEV: LazyLock<DevResource> =
    LazyLock::new(|| embedded("config/dev.json", DEV_JSON));

/// `config/host.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostResource {
    pub name: String,
    pub data_dir: DataDirResource,
    pub runtime_fallback: RuntimeKind,
    /// The native tool groups each managed runtime may use, behind EVY's gate. Packaged with the
    /// `files` group for both. An empty list turns a runtime's native tools off.
    pub native_tools:
        std::collections::BTreeMap<RuntimeKind, Vec<crate::runtime::policy::ToolGroup>>,
    /// The loopback address the MCP tool server binds and development hosts sync over.
    pub loopback: std::net::IpAddr,
    /// Install locations shared by the executables EVY looks for.
    pub install_dirs: InstallDirs,
    pub layout: LayoutNames,
    pub tool_server: ToolServerResource,
    /// How host rank measures this host's power, memory and connectivity, one probe set per OS.
    pub host_rank: ProbesResource,
    /// How sync binds a fixed port and finds peers.
    pub sync: DiscoveryResource,
    /// The optional local permission classifier (see [`super::ClassifierSettings`]).
    pub classifier: super::ClassifierSettings,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProbesResource {
    pub power_probe: super::os::PerOs<super::operational::PowerProbe>,
    pub memory_probe: super::os::PerOs<super::operational::MemoryProbe>,
    pub connectivity_probe: super::os::PerOs<super::operational::ConnectivityProbe>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DiscoveryResource {
    /// Address a fixed `--sync-port` binds (all interfaces, so peers can reach it).
    pub fixed_port_bind: std::net::IpAddr,
    /// mDNS service name hosts announce and look up.
    pub mdns_service: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DataDirResource {
    /// Used in place of `HOME` when it is unset.
    pub home_fallback: String,
    /// Under `$HOME`. Each OS keeps its own conventional location.
    pub relative_to_home: super::os::PerOs<String>,
    /// Under an absolute `$XDG_DATA_HOME` on Linux: that variable is the base directory, not the
    /// EVY directory.
    pub relative_to_data_home: String,
}

/// File and directory names inside a host data directory.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LayoutNames {
    pub lock: String,
    pub secret_key: String,
    pub db: String,
    pub sync_addr: String,
    pub logs: String,
    pub host_log: String,
    pub ollama_log: String,
    pub runtimes: String,
    pub pi_home: String,
    pub hermes_data: String,
    pub workspace: String,
    /// Owner-only directory of the permission store, outside every runtime mount.
    pub permissions: String,
    pub permissions_db: String,
    /// The staged runtime gates, outside every runtime mount: each launch mounts one of its
    /// digest-named directories read-only.
    pub policies: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolServerResource {
    /// Zero lets the OS assign a free port.
    pub port: u16,
}

/// Directories executables are installed in, named so each executable lists them in its own
/// order.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct InstallDirs {
    pub homebrew: String,
    pub local: String,
}

/// A named entry of [`InstallDirs`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum InstallDir {
    Homebrew,
    Local,
}

impl InstallDirs {
    pub(crate) fn path(&self, dir: InstallDir) -> &str {
        match dir {
            InstallDir::Homebrew => &self.homebrew,
            InstallDir::Local => &self.local,
        }
    }
}

/// `config/model.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelResource {
    pub ollama_url: String,
    pub container_api_path: String,
    pub model: ModelIdentityResource,
    pub intent: IntentModelResource,
    pub context: ContextResource,
    pub binary: OllamaBinaryResource,
    pub use_proxy: bool,
    pub not_installed: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelIdentityResource {
    /// One model per OS: an MLX build does not run on Linux.
    pub ids: super::os::PerOs<String>,
    /// Written into both runtime profiles (Pi's sampling parameters, Hermes' agent settings).
    /// Qwen3.5 thinks by default (1–6k thought tokens per reply); `none` disables it via Ollama.
    pub reasoning_effort: String,
}

/// The local model that extracts what the owner asked for. Chosen on its own: selecting another
/// agent model never changes it.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct IntentModelResource {
    pub model: String,
    pub mode: super::operational::IntentMode,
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
    pub executable: String,
    /// Searched after `EVY_OLLAMA` and `PATH`, in order.
    pub install_dirs: Vec<InstallDir>,
    pub serve_args: Vec<String>,
    pub context_variable: String,
    pub host_variable: String,
}

/// `config/docker.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DockerResource {
    /// Address a bridge-network container uses to reach this machine. Host networking uses
    /// [`HostResource::loopback`] instead, and runs the container as this process.
    pub gateway: String,
    /// `bridge` keeps Docker's network (macOS). `host` shares this machine's network (Linux).
    pub network: super::os::PerOs<super::DockerNetwork>,
    /// Container paths every runtime image shares.
    pub container: SharedContainerResource,
    pub image_template: ImageTemplateResource,
    pub gateway_policy: GatewayPolicyResource,
    pub binary: DockerBinaryResource,
    /// Set on every `docker` invocation.
    pub cli_environment: std::collections::BTreeMap<String, String>,
    /// Added for `docker build`.
    pub build_environment: std::collections::BTreeMap<String, String>,
}

/// How `runtimes/<kind>/Dockerfile` and `image.json` refer to shared values and to the
/// exec-form instructions Docker cannot expand from build arguments.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ImageTemplateResource {
    /// Prefix of an input shared by every image, e.g. `{docker.workspace}`.
    pub shared_prefix: String,
    pub entrypoint_marker: String,
    pub command_marker: String,
    /// Characters of a commit that `{NAME|short}` keeps, in tags and displayed versions.
    pub commit_abbreviation: usize,
    /// Build digest characters appended to a tag whose inputs differ from its baseline.
    pub digest_abbreviation: usize,
    /// Every image's `ENTRYPOINT` starts with this; the image resource adds its `executable`.
    pub entrypoint_prefix: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SharedContainerResource {
    /// Mount target of a runtime's workspace and the session cwd.
    pub workspace: String,
}

/// Where to look for `docker` after `EVY_DOCKER` and `PATH`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DockerBinaryResource {
    pub executable: String,
    /// Directories below `HOME`, searched after `EVY_DOCKER` and `PATH`, in order.
    pub home_relative_dirs: Vec<String>,
    /// Searched last, in order.
    pub install_dirs: Vec<InstallDir>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayPolicyResource {
    /// Host names other than the packaged gateway that Docker Desktop, OrbStack and Podman
    /// resolve to this machine. With the packaged gateway, the names trusted without an opt-in.
    pub additional_aliases: Vec<String>,
    /// Accept private (RFC 1918) and unique-local IPv6 gateway addresses without an opt-in.
    pub allow_private_addresses: bool,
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
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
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

    /// `base_port + index`, if it is a port.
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
    pub os_labels: super::os::PerOs<String>,
    pub variables: Vec<EnvVariable>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnvVariable {
    pub name: String,
    pub target: EnvTarget,
    pub summary: String,
}

/// The setting a variable overrides.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EnvTarget {
    DockerGateway,
    OllamaUrl,
    DockerOllamaUrl,
    AllowCustomGateway,
    Model,
    OllamaContextLength,
    PiContextLength,
    DataDir,
    DataHome,
    DockerBinary,
    OllamaBinary,
    Home,
    SearchPath,
    DevASyncPort,
    DevBSyncPort,
    LiveScenes,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_parse() {
        LazyLock::force(&HOST);
        LazyLock::force(&MODEL);
        LazyLock::force(&DOCKER);
        LazyLock::force(&ENV);
        LazyLock::force(&crate::config::operational::PACKAGED);
        LazyLock::force(&crate::config::timing::PACKAGED);
        LazyLock::force(&crate::config::limits::PACKAGED);
        LazyLock::force(&DEV);
    }

    #[test]
    fn defaults_reject_unknown_fields() {
        let mut host: serde_json::Value = serde_json::from_str(HOST_JSON).unwrap();
        host["surprise"] = serde_json::json!(true);
        assert!(serde_json::from_value::<HostResource>(host).is_err());
        let mut model: serde_json::Value = serde_json::from_str(MODEL_JSON).unwrap();
        model["context"]
            .as_object_mut()
            .unwrap()
            .remove("hermes_minimum_tokens");
        assert!(serde_json::from_value::<ModelResource>(model).is_err());
    }

    /// The launcher's inputs (`config/fixtures/host/dev.json`).
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct DevFixture {
        hosts: [ExpectedHost; 2],
        /// `EVY_A_SYNC_PORT` and `EVY_B_SYNC_PORT`, each set or unset.
        port_cases: Vec<Ports>,
        /// Overrides that make both hosts sync on one port.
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
        let script =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/dev-two-hosts.sh");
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
                let runtime = host.runtime.map(RuntimeKind::as_str).unwrap_or_default();
                let port = port.clone().unwrap_or_else(|| host.sync_port.to_string());
                expected.push_str(&format!(
                    "{}|{}|{runtime}|{port}\n",
                    host.label, host.data_dir
                ));
            }
            assert_eq!(
                String::from_utf8(out.stdout).unwrap(),
                expected,
                "{pairs:?}"
            );
        }
    }

    /// Two hosts on one port stop the launcher, but not an ordinary desktop launch.
    #[test]
    fn colliding_ports_stop_only_the_launcher() {
        let pairs = DEV_FX.colliding.pairs();
        let out = launcher_hosts(&pairs);
        assert!(!out.status.success());
        let env = crate::config::Environment::from_pairs(pairs);
        crate::config::Settings::resolve(&env).unwrap();
    }

    /// Each host's port variable is named after its label, and invalid values are refused by
    /// both the launcher and desktop before anything starts.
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
