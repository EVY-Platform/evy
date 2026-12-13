//! Resolution of the packaged defaults and the environment overrides into `Settings`.
//!
//! Inputs and expected values live in `config/fixtures/host/configuration.json`, written
//! independently of the packaged resources, so an accidental change to a default fails here.
//! Every case injects its own environment: the test runner's environment is never read or
//! changed.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt as _;

use evy_host::config::endpoints::{OllamaManagement, mcp_url};
use evy_host::config::{Environment, HostConfig, Settings};
use evy_host::engine::{Engine, EngineParts};
use evy_host::model::NoopModelManager;
use evy_host::runtime::{FakeAdapter, RuntimeAdapter, RuntimeKind};
use evy_host::sync::SyncConfig;
use serde::Deserialize;

const FIXTURE: &str = include_str!("../../../config/fixtures/host/configuration.json");
const ENV_EXAMPLE: &str = include_str!("../../../.env.example");

#[derive(Deserialize)]
struct Fixture {
    mcp_port: u16,
    defaults: Expect,
    accepted: Vec<Accepted>,
    rejected: Vec<Rejected>,
    non_unicode: NonUnicode,
    /// Two independent hosts.
    hosts: [Host; 2],
    /// A host name that is refused.
    invalid_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NonUnicode {
    bytes: Vec<u8>,
    url_variable: String,
    path_variable: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Host {
    name: String,
    data_dir: String,
}

/// Every field optional: a case lists what it is about.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Expect {
    name: Option<String>,
    runtime_fallback: Option<RuntimeKind>,
    gateway: Option<String>,
    ollama: Option<String>,
    management: Option<String>,
    container_base: Option<String>,
    mcp: Option<String>,
    model: Option<String>,
    label: Option<String>,
    ollama_context: Option<u64>,
    pi_context: Option<u64>,
    data_dir: Option<String>,
    data_dir_under_home: Option<String>,
    warnings: Option<usize>,
}

#[derive(Deserialize)]
struct Accepted {
    why: String,
    env: BTreeMap<String, String>,
    expect: Expect,
}

#[derive(Deserialize)]
struct Rejected {
    env: BTreeMap<String, String>,
    /// The variable the error must name.
    names: String,
    /// A part of the value that must not be echoed.
    secret: Option<String>,
}

fn fixture() -> Fixture {
    serde_json::from_str(FIXTURE).expect("configuration fixture")
}

fn env(pairs: &BTreeMap<String, String>) -> Environment {
    Environment::from_pairs(pairs.iter().map(|(k, v)| (k, v.as_str())))
}

fn check(settings: &Settings, expect: &Expect, mcp_port: u16, why: &str) {
    let host = settings.host();
    let model = settings.model();
    if let Some(name) = &expect.name {
        assert_eq!(host.name(), name, "{why}");
    }
    if let Some(kind) = expect.runtime_fallback {
        assert_eq!(host.runtime_fallback(), kind, "{why}");
    }
    if let Some(gateway) = &expect.gateway {
        assert_eq!(&settings.docker().gateway().to_string(), gateway, "{why}");
    }
    if let Some(ollama) = &expect.ollama {
        assert_eq!(&model.ollama().base(), ollama, "{why}");
    }
    if let Some(management) = &expect.management {
        let actual = match model.ollama().management() {
            OllamaManagement::Local => "local",
            OllamaManagement::External => "external",
        };
        assert_eq!(actual, management, "{why}");
    }
    if let Some(base) = &expect.container_base {
        assert_eq!(model.container_base().as_str(), base, "{why}");
    }
    if let Some(mcp) = &expect.mcp {
        assert_eq!(
            mcp_url(settings.docker().gateway(), mcp_port).as_str(),
            mcp,
            "{why}"
        );
    }
    if let Some(id) = &expect.model {
        assert_eq!(model.id(), id, "{why}");
    }
    if let Some(label) = &expect.label {
        assert_eq!(model.label(), label, "{why}");
    }
    if let Some(n) = expect.ollama_context {
        assert_eq!(model.ollama_context(), n, "{why}");
    }
    if let Some(n) = expect.pi_context {
        assert_eq!(model.pi_context(), n, "{why}");
    }
    if let Some(dir) = &expect.data_dir {
        assert_eq!(host.data_dir(), std::path::Path::new(dir), "{why}");
    }
    if let Some(rel) = &expect.data_dir_under_home {
        assert!(
            host.data_dir().ends_with(rel),
            "{why}: {:?}",
            host.data_dir()
        );
    }
    if let Some(n) = expect.warnings {
        assert_eq!(
            settings.warnings().len(),
            n,
            "{why}: {:?}",
            settings.warnings()
        );
    }
}

#[test]
fn packaged_defaults_match_the_independent_expectations() {
    let f = fixture();
    let settings = Settings::defaults();
    check(&settings, &f.defaults, f.mcp_port, "defaults");
    assert_eq!(settings, Settings::resolve(&Environment::empty()).unwrap());
}

#[test]
fn accepted_overrides_resolve_as_documented() {
    let f = fixture();
    for case in &f.accepted {
        let settings =
            Settings::resolve(&env(&case.env)).unwrap_or_else(|e| panic!("{}: {e:#}", case.why));
        check(&settings, &case.expect, f.mcp_port, &case.why);
    }
}

#[test]
fn invalid_overrides_name_the_variable_without_echoing_secrets() {
    for case in fixture().rejected {
        let err = match Settings::resolve(&env(&case.env)) {
            Ok(_) => panic!("{:?} was accepted", case.env),
            Err(e) => format!("{e:#}"),
        };
        assert!(err.contains(&case.names), "{:?}: {err}", case.env);
        if let Some(secret) = case.secret {
            assert!(!err.contains(&secret), "{:?} echoed: {err}", case.env);
        }
    }
}

/// A non-Unicode URL is an error; a non-Unicode data directory is a valid macOS path.
#[test]
fn non_unicode_values() {
    let case = fixture().non_unicode;
    let bad = OsString::from_vec(case.bytes);
    let err = Settings::resolve(&Environment::from_pairs([(
        &case.url_variable,
        bad.clone(),
    )]))
    .unwrap_err();
    assert!(format!("{err:#}").contains(&case.url_variable), "{err:#}");
    let settings = Settings::resolve(&Environment::from_pairs([(
        &case.path_variable,
        bad.clone(),
    )]))
    .unwrap();
    assert_eq!(settings.host().data_dir().as_os_str(), bad.as_os_str());
}

/// Settings are values: resolving one host's overrides never changes another's, nor the
/// packaged defaults.
#[test]
fn hosts_resolve_independently() {
    let f = fixture();
    let a = Settings::resolve(&env(&f.accepted[0].env)).unwrap();
    let b = Settings::defaults();
    assert_ne!(a, b);
    check(&b, &f.defaults, f.mcp_port, "defaults after an override");
    let [host_a, host_b] = &f.hosts;
    let config_a = HostConfig::new(&host_a.name, &host_a.data_dir).with_settings(a.clone());
    let config_b = HostConfig::new(&host_b.name, &host_b.data_dir);
    assert_eq!(*config_a.settings, a);
    assert_eq!(*config_b.settings, b);
}

/// The checked-in `.env.example` is generated from `config/env.json` and the defaults.
/// Regenerate with `cargo test -p evy-host --test configuration -- --ignored write_env_example`.
#[test]
fn env_example_matches_the_mapping() {
    let expected = evy_host::config::environment::env_example();
    assert_eq!(
        ENV_EXAMPLE, expected,
        ".env.example is stale; regenerate it (see this test's doc comment)"
    );
}

#[test]
#[ignore = "writes .env.example"]
fn write_env_example() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.env.example");
    std::fs::write(path, evy_host::config::environment::env_example()).unwrap();
}

/// Every variable in `config/env.json` is documented in `docs/configuration.md`.
#[test]
fn every_variable_is_documented() {
    let docs = include_str!("../../../docs/configuration.md");
    for line in ENV_EXAMPLE.lines() {
        if let Some((name, _)) = line.strip_prefix("# ").and_then(|l| l.split_once('='))
            && name.chars().all(|c| c.is_ascii_uppercase() || c == '_')
        {
            assert!(
                docs.contains(&format!("`{name}`")),
                "{name} is undocumented"
            );
        }
    }
}

/// An invalid host config fails before the data directory is created.
#[tokio::test]
async fn invalid_config_creates_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("host");
    let agent = env!("CARGO_BIN_EXE_evy-fake-agent");
    let adapters = RuntimeKind::ALL
        .into_iter()
        .map(|kind| {
            let fake = FakeAdapter::new(kind, tmp.path().join(kind.as_str()), agent);
            (
                kind,
                std::sync::Arc::new(fake) as std::sync::Arc<dyn RuntimeAdapter>,
            )
        })
        .collect();
    let parts = EngineParts::new(
        adapters,
        std::sync::Arc::new(NoopModelManager::new()),
        SyncConfig::disabled(),
    );
    let err = Engine::start_with(HostConfig::new(fixture().invalid_name, &dir), parts)
        .err()
        .expect("an empty name is refused");
    assert!(format!("{err:#}").contains("name"), "{err:#}");
    assert!(!dir.exists());
}
