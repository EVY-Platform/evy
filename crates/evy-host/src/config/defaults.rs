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
pub(crate) const SYNC_JSON: &str = include_str!("../../../../config/sync.json");
pub(crate) const TOOLS_JSON: &str = include_str!("../../../../config/tools.json");
pub(crate) const OLLAMA_JSON: &str = include_str!("../../../../config/contracts/ollama.json");
pub(crate) const MCP_JSON: &str = include_str!("../../../../config/contracts/mcp.json");
pub(crate) const SESSIONS_JSON: &str = include_str!("../../../../config/contracts/sessions.json");

/// Parse one embedded resource. Panics with the resource name: only a broken build can fail.
fn embedded<T: DeserializeOwned>(name: &str, text: &str) -> T {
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
pub(crate) static SYNC: LazyLock<SyncResource> =
    LazyLock::new(|| embedded("config/sync.json", SYNC_JSON));
pub(crate) static TOOLS: LazyLock<ToolsResource> =
    LazyLock::new(|| embedded("config/tools.json", TOOLS_JSON));
pub(crate) static OLLAMA: LazyLock<OllamaContract> =
    LazyLock::new(|| embedded("config/contracts/ollama.json", OLLAMA_JSON));
pub(crate) static MCP: LazyLock<McpContract> =
    LazyLock::new(|| embedded("config/contracts/mcp.json", MCP_JSON));
pub(crate) static SESSIONS: LazyLock<SessionsContract> =
    LazyLock::new(|| embedded("config/contracts/sessions.json", SESSIONS_JSON));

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
    pub gateway_policy: GatewayPolicyResource,
    pub binary: DockerBinaryResource,
    /// Set on every `docker` invocation.
    pub cli_environment: std::collections::BTreeMap<String, String>,
    /// Added for `docker build`.
    pub build_environment: std::collections::BTreeMap<String, String>,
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

/// `config/sync.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SyncResource {
    /// Address a fixed `--sync-port` binds (all interfaces, so peers can reach it).
    pub fixed_port_bind: std::net::IpAddr,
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

/// `config/contracts/ollama.json`: the parts of Ollama's native API EVY uses.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OllamaContract {
    pub paths: OllamaPaths,
    pub pull_stream: bool,
    /// The pull progress status that means done.
    pub pull_success: String,
    /// The tag a model name without one means.
    pub implicit_tag: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct OllamaPaths {
    pub version: String,
    pub tags: String,
    pub pull: String,
    pub ps: String,
}

/// `config/contracts/mcp.json`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct McpContract {
    /// The server name in both runtime profiles.
    pub server_name: String,
    pub scheme: String,
    pub route: String,
    pub authorization_scheme: String,
}

/// `config/contracts/sessions.json`: how runtime session caches are tied to a model identity.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SessionsContract {
    /// Prefix of the per-runtime key in the local `settings` table.
    pub identity_setting_prefix: String,
    /// Part of every digest: bump it to invalidate every cached session once.
    pub identity_version: u32,
    /// What each runtime served before identities were recorded.
    pub legacy_identity: std::collections::BTreeMap<RuntimeKind, LegacyIdentity>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LegacyIdentity {
    pub model: String,
    pub provider: String,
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
}

impl EnvTarget {
    /// The only kind each target accepts.
    pub(crate) fn kind(self) -> EnvKind {
        match self {
            EnvTarget::DockerGateway => EnvKind::Host,
            EnvTarget::OllamaUrl => EnvKind::Origin,
            EnvTarget::DockerOllamaUrl => EnvKind::ContainerBase,
            EnvTarget::AllowCustomGateway => EnvKind::Flag,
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
        LazyLock::force(&SYNC);
        LazyLock::force(&TOOLS);
        LazyLock::force(&OLLAMA);
        LazyLock::force(&MCP);
        LazyLock::force(&SESSIONS);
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

    #[test]
    fn every_legacy_identity_names_a_runtime() {
        for kind in RuntimeKind::ALL {
            assert!(SESSIONS.legacy_identity.contains_key(&kind), "{kind}");
        }
    }
}
