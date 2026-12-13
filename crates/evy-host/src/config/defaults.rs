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
pub(crate) const TOOLS_JSON: &str = include_str!("../../../../config/tools.json");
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
pub(crate) static TOOLS: LazyLock<ToolsResource> =
    LazyLock::new(|| embedded("config/tools.json", TOOLS_JSON));
pub(crate) static DEV: LazyLock<DevResource> =
    LazyLock::new(|| embedded("config/dev.json", DEV_JSON));

/// `config/host.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HostResource {
    pub name: String,
    pub data_dir: DataDirResource,
    pub runtime_fallback: RuntimeKind,
    pub layout: LayoutNames,
    pub tool_server: ToolServerResource,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DataDirResource {
    /// Used in place of `HOME` when it is unset.
    pub home_fallback: String,
    pub relative_to_home: String,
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
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolServerResource {
    /// Loopback address the MCP listener binds.
    pub bind: std::net::IpAddr,
    /// Zero lets the OS assign a free port.
    pub port: u16,
}

/// `config/model.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelResource {
    pub ollama_url: String,
    pub container_api_path: String,
    pub model: ModelIdentityResource,
    pub context: ContextResource,
    pub timing: ModelTimingResource,
    pub binary: OllamaBinaryResource,
    pub use_proxy: bool,
    pub log_source: String,
    pub not_installed: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelIdentityResource {
    pub id: String,
    /// Display label for the packaged model only; another model is shown by its id.
    pub label: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ContextResource {
    pub ollama_tokens: u64,
    pub pi_tokens: u64,
    pub hermes_minimum_tokens: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ModelTimingResource {
    pub request_timeout_ms: u64,
    pub connect_timeout_ms: u64,
    pub pull_idle_timeout_ms: u64,
    pub start_poll_ms: u64,
    pub poll_interval_ms: u64,
    pub start_timeout_ms: u64,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OllamaBinaryResource {
    pub executable: String,
    pub fallback_paths: Vec<String>,
    pub serve_args: Vec<String>,
    pub context_variable: String,
    pub host_variable: String,
}

/// `config/docker.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DockerResource {
    pub gateway: String,
    /// Container paths every runtime image shares.
    pub container: SharedContainerResource,
    pub image_template: ImageTemplateResource,
    pub gateway_policy: GatewayPolicyResource,
    pub binary: DockerBinaryResource,
    /// Set on every `docker` invocation.
    pub cli_environment: std::collections::BTreeMap<String, String>,
    /// Added for `docker build`.
    pub build_environment: std::collections::BTreeMap<String, String>,
    pub timing: super::operational::DockerTiming,
    /// Lines of build output kept for the error message of a failed build.
    pub build_tail_lines: usize,
    /// A `docker …` command line is shortened to this many bytes in error messages.
    pub describe_chars: usize,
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
    /// Below `HOME`, in order.
    pub home_relative_paths: Vec<String>,
    pub fallback_paths: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GatewayPolicyResource {
    /// Host names that Docker Desktop, OrbStack and Podman resolve to this machine.
    pub aliases: Vec<String>,
    /// Accept private (RFC 1918) and unique-local IPv6 gateway addresses without an opt-in.
    pub allow_private_addresses: bool,
}

/// `config/tools.json`: limits of the MCP tool server.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ToolsResource {
    pub max_request_bytes: usize,
    pub body_wait_ms: u64,
    pub tool_wait_ms: u64,
    /// Tool calls waiting for the engine before new ones are refused.
    pub pending_requests: usize,
}

/// `config/dev.json`: the two-host development launcher (`scripts/dev-two-hosts.sh` reads the
/// same file).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DevResource {
    pub package: String,
    pub binary: String,
    pub loopback: std::net::IpAddr,
    pub relay: bool,
    pub hosts: Vec<DevHost>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DevHost {
    pub label: String,
    pub data_dir: String,
    /// Empty: the host's saved runtime.
    pub runtime: String,
    pub sync_port: u16,
}

impl DevResource {
    /// The launcher passes these to a shell: keep them to plain, quotable values.
    pub(crate) fn validate(&self) -> anyhow::Result<()> {
        let plain = |s: &str| {
            !s.is_empty()
                && s.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'))
        };
        anyhow::ensure!(
            plain(&self.package) && plain(&self.binary),
            "config/dev.json: package and binary must be plain relative names"
        );
        anyhow::ensure!(
            self.loopback.is_loopback(),
            "config/dev.json: loopback must be a loopback address"
        );
        for host in &self.hosts {
            anyhow::ensure!(
                plain(&host.label) && plain(&host.data_dir),
                "config/dev.json: host {:?} needs a plain label and data directory",
                host.label
            );
            anyhow::ensure!(
                host.runtime.is_empty() || host.runtime.parse::<RuntimeKind>().is_ok(),
                "config/dev.json: host {} has an unknown runtime {:?}",
                host.label,
                host.runtime
            );
            anyhow::ensure!(
                host.sync_port > 0,
                "config/dev.json: host {} needs a fixed sync port",
                host.label
            );
        }
        Ok(())
    }
}

/// `config/env.json`: the only environment variables EVY reads.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnvResource {
    pub variables: Vec<EnvVariable>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct EnvVariable {
    pub name: String,
    #[serde(rename = "type")]
    pub kind: EnvKind,
    pub target: EnvTarget,
    pub summary: String,
}

/// How a variable's value is parsed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EnvKind {
    /// A host name or IP address, no port.
    Host,
    /// `scheme://host[:port]`.
    Origin,
    /// `scheme://host[:port]` plus the OpenAI API path.
    ContainerBase,
    Flag,
    Model,
    Tokens,
    /// A TCP port, 1 to 65535.
    Port,
    /// An EVY path override: non-Unicode allowed, empty refused.
    Path,
    /// A system path: unset or empty means "not available".
    SystemPath,
    /// A `PATH`-style list.
    SearchPath,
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
    DockerBinary,
    OllamaBinary,
    Home,
    SearchPath,
    DevASyncPort,
    DevBSyncPort,
    LiveScenes,
}

impl EnvTarget {
    /// The only kind each target accepts.
    pub(crate) fn kind(self) -> EnvKind {
        match self {
            EnvTarget::DockerGateway => EnvKind::Host,
            EnvTarget::OllamaUrl => EnvKind::Origin,
            EnvTarget::DockerOllamaUrl => EnvKind::ContainerBase,
            EnvTarget::AllowCustomGateway | EnvTarget::LiveScenes => EnvKind::Flag,
            EnvTarget::DevASyncPort | EnvTarget::DevBSyncPort => EnvKind::Port,
            EnvTarget::Model => EnvKind::Model,
            EnvTarget::OllamaContextLength | EnvTarget::PiContextLength => EnvKind::Tokens,
            EnvTarget::DataDir | EnvTarget::DockerBinary | EnvTarget::OllamaBinary => EnvKind::Path,
            EnvTarget::Home => EnvKind::SystemPath,
            EnvTarget::SearchPath => EnvKind::SearchPath,
        }
    }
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
        LazyLock::force(&TOOLS);
        LazyLock::force(&DEV);
    }

    #[test]
    fn defaults_reject_unknown_fields() {
        let mut host: serde_json::Value = serde_json::from_str(HOST_JSON).unwrap();
        host["surprise"] = serde_json::json!(true);
        assert!(serde_json::from_value::<HostResource>(host).is_err());
        let mut model: serde_json::Value = serde_json::from_str(MODEL_JSON).unwrap();
        model["timing"]
            .as_object_mut()
            .unwrap()
            .remove("start_poll_ms");
        assert!(serde_json::from_value::<ModelResource>(model).is_err());
    }

    /// The launcher reads `config/dev.json` and the two port variables `config/env.json`
    /// declares; packaged and overridden ports resolve the same way for the host's own checks.
    #[test]
    fn dev_launcher_inputs() {
        use crate::config::environment::name;
        use crate::config::{Environment, Settings};

        DEV.validate().unwrap();
        let script = include_str!("../../../../scripts/dev-two-hosts.sh");
        for target in [EnvTarget::DevASyncPort, EnvTarget::DevBSyncPort] {
            assert!(
                script.contains(&format!("${{{}:-", name(target))),
                "{target:?}"
            );
        }
        assert!(script.contains("config/dev.json"));
        let packaged: Vec<u16> = DEV.hosts.iter().map(|h| h.sync_port).collect();
        assert_eq!(Settings::defaults().development().sync_ports, packaged);
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../../config/fixtures/host/dev.json"))
                .unwrap();
        assert_eq!(serde_json::json!(packaged), fixture["sync_ports"]);
        let overridden = fixture["overridden_ports"].as_array().unwrap();
        let env = Environment::from_pairs([
            (name(EnvTarget::DevASyncPort), overridden[0].to_string()),
            (name(EnvTarget::DevBSyncPort), overridden[1].to_string()),
            (name(EnvTarget::LiveScenes), "1".to_string()),
        ]);
        let settings = Settings::resolve(&env).unwrap();
        assert_eq!(
            serde_json::json!(settings.development().sync_ports),
            fixture["overridden_ports"]
        );
        assert!(settings.development().live_scenes);
        for bad in fixture["invalid_ports"].as_array().unwrap() {
            let env =
                Environment::from_pairs([(name(EnvTarget::DevASyncPort), bad.as_str().unwrap())]);
            let err = Settings::resolve(&env).unwrap_err().to_string();
            assert!(err.contains(name(EnvTarget::DevASyncPort)), "{err}");
        }
    }

    #[test]
    fn dev_resource_refuses_shell_unsafe_values() {
        let mut dev: serde_json::Value = serde_json::from_str(DEV_JSON).unwrap();
        dev["hosts"][0]["data_dir"] = "target/$(touch x)".into();
        let parsed: DevResource = serde_json::from_value(dev).unwrap();
        assert!(parsed.validate().is_err());
        let mut dev: serde_json::Value = serde_json::from_str(DEV_JSON).unwrap();
        dev["hosts"][1]["runtime"] = "nope".into();
        let parsed: DevResource = serde_json::from_value(dev).unwrap();
        assert!(parsed.validate().is_err());
    }
}
