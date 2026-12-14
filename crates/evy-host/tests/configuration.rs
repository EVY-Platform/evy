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
use evy_host::config::{ClassifierMode, Environment, HostConfig, Os, PerOs, Settings};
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
    defaults: PerOs<Expect>,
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
    /// The local model that reads what the owner asked for: never follows the agent model.
    intent_model: Option<String>,
    /// The permission classifier ships off.
    classifier_mode: Option<ClassifierMode>,
    ollama_context: Option<u64>,
    pi_context: Option<u64>,
    data_dir: Option<String>,
    data_dir_under_home: Option<String>,
    warnings: Option<usize>,
}

#[derive(Deserialize)]
struct Accepted {
    why: String,
    /// Set when the outcome depends on the OS. Absent means the case holds for every OS.
    #[serde(default)]
    os: Option<Os>,
    env: BTreeMap<String, String>,
    expect: Expect,
}

#[derive(Deserialize)]
struct Rejected {
    /// Set when the refusal depends on the OS. Absent means the case is refused on every OS.
    #[serde(default)]
    os: Option<Os>,
    env: BTreeMap<String, String>,
    /// The variable the error must name.
    names: String,
    /// A part of the value that must not be echoed.
    secret: Option<String>,
    /// Further text the error must contain, such as the host-network refusal.
    #[serde(default)]
    says: Option<String>,
}

fn operating_systems(os: Option<Os>) -> Vec<Os> {
    match os {
        Some(os) => vec![os],
        None => Os::ALL.to_vec(),
    }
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
    if let Some(id) = &expect.intent_model {
        assert_eq!(&settings.engine().intent.model, id, "{why}");
    }
    if let Some(mode) = expect.classifier_mode {
        assert_eq!(settings.classifier().mode, mode, "{why}");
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
    for os in Os::ALL {
        let settings = Settings::defaults_for(os);
        check(
            &settings,
            f.defaults.get(os),
            f.mcp_port,
            &format!("defaults for {os:?}"),
        );
        assert_eq!(
            settings,
            Settings::resolve_for(os, &Environment::empty()).unwrap()
        );
    }
}

#[test]
fn accepted_overrides_resolve_as_documented() {
    let f = fixture();
    for case in &f.accepted {
        for os in operating_systems(case.os) {
            let why = format!("{} ({os:?})", case.why);
            let settings = Settings::resolve_for(os, &env(&case.env))
                .unwrap_or_else(|e| panic!("{why}: {e:#}"));
            check(&settings, &case.expect, f.mcp_port, &why);
        }
    }
}

#[test]
fn invalid_overrides_name_the_variable_without_echoing_secrets() {
    for case in fixture().rejected {
        for os in operating_systems(case.os) {
            let err = match Settings::resolve_for(os, &env(&case.env)) {
                Ok(_) => panic!("{:?} ({os:?}) was accepted", case.env),
                Err(e) => format!("{e:#}"),
            };
            assert!(err.contains(&case.names), "{:?} ({os:?}): {err}", case.env);
            if let Some(secret) = &case.secret {
                assert!(
                    !err.contains(secret),
                    "{:?} ({os:?}) echoed: {err}",
                    case.env
                );
            }
            if let Some(says) = &case.says {
                assert!(err.contains(says), "{:?} ({os:?}): {err}", case.env);
            }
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
    let [host_a, host_b] = &f.hosts;
    for os in Os::ALL {
        let shared = f
            .accepted
            .iter()
            .find(|case| case.os.is_none())
            .expect("an override that holds on every OS");
        let a = Settings::resolve_for(os, &env(&shared.env)).unwrap();
        let b = Settings::defaults_for(os);
        assert_ne!(a, b);
        check(
            &b,
            f.defaults.get(os),
            f.mcp_port,
            "defaults after an override",
        );
        let config_a = HostConfig::new(&host_a.name, &host_a.data_dir).with_settings(a.clone());
        assert_eq!(*config_a.settings, a);
    }
    // `HostConfig::new` uses the OS this build runs on.
    let current = Settings::defaults();
    let config_b = HostConfig::new(&host_b.name, &host_b.data_dir);
    assert_eq!(*config_b.settings, current);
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

/// Files under `dir`, recursively, skipping Finder metadata.
fn files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            out.extend(files(&path));
        } else if path.file_name().is_some_and(|n| n != ".DS_Store") {
            out.push(path);
        }
    }
    out
}

/// Every packaged resource, template, image build file and fixture has a reader. A file no
/// code embeds or reads is configuration that silently stopped meaning anything.
#[test]
fn every_resource_and_fixture_has_a_reader() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    // Read the Python modules at the top level without descending into training artifacts or venvs.
    let training = std::fs::read_dir(root.join("training/permissions"))
        .unwrap()
        .map(|entry| entry.unwrap().path());
    let readers: String = ["crates", "scripts", "training/permissions/tests"]
        .iter()
        .flat_map(|dir| files(&root.join(dir)))
        .chain(training)
        .filter(|p| {
            matches!(
                p.extension().and_then(|e| e.to_str()),
                Some("rs" | "sh" | "py")
            )
        })
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect();
    let contracts = root.join("config/contracts");
    let mut unread = Vec::new();
    for file in ["config", "runtimes"]
        .iter()
        .flat_map(|dir| files(&root.join(dir)))
    {
        let rel = file
            .strip_prefix(&root)
            .unwrap()
            .to_str()
            .unwrap()
            .to_owned();
        let by_macro = file
            .strip_prefix(&contracts)
            .ok()
            .is_some_and(|name| readers.contains(&format!("resource!({name:?})")));
        if !by_macro && !readers.contains(&rel) {
            unread.push(rel);
        }
    }
    assert!(unread.is_empty(), "no reader for {unread:#?}");
}
