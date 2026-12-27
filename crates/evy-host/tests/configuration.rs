//! Resolution of the packaged defaults and the environment overrides into `Settings`.
//!
//! Inputs and expected values live in `config/fixtures/host/configuration.json`, written
//! independently of the packaged resources, so an accidental change to a default fails here.
//! Every case injects its own environment: the test runner's environment is never read or
//! changed.

#![expect(clippy::unwrap_used, reason = "test code")]

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::os::unix::ffi::OsStringExt as _;

use evy_contracts::os::{Os, PerOs};
use evy_contracts::parts::FixKind;
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{Command, RuntimeState};
use evy_host::config::endpoints::{OllamaManagement, mcp_url};
use evy_host::config::{Environment, HostConfig, Settings, parts};
use evy_host::engine::{Engine, EngineParts};
use evy_host::model::NoopModelManager;
use evy_host::runtime::RuntimeAdapter;
use evy_host::runtime::browser::idle_target;
use evy_host::runtime::fake::FakeAdapter;
use evy_host::runtime::hermes::HermesAdapter;
use evy_host::runtime::pi::PiAdapter;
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
    rejected_at_start: Vec<RejectedAtStart>,
    non_unicode: NonUnicode,
    invalid_name: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NonUnicode {
    bytes: Vec<u8>,
    url_variable: String,
    path_variable: String,
}

/// Every field optional: a case lists what it is about.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct Expect {
    name: Option<String>,
    default_runtime: Option<RuntimeKind>,
    ollama: Option<String>,
    management: Option<String>,
    runtime_base: Option<String>,
    mcp: Option<String>,
    model: Option<String>,
    label: Option<String>,
    ollama_context: Option<u64>,
    pi_context: Option<u64>,
    data_dir: Option<String>,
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

/// A value EVY can read but the runtime cannot run with.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RejectedAtStart {
    runtime: RuntimeKind,
    env: BTreeMap<String, String>,
    names: String,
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
    if let Some(kind) = expect.default_runtime {
        assert_eq!(host.default_runtime(), kind, "{why}");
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
    if let Some(base) = &expect.runtime_base {
        assert_eq!(model.runtime_base().as_str(), base, "{why}");
    }
    if let Some(mcp) = &expect.mcp {
        let listener = SocketAddr::new(host.tool_bind().ip(), mcp_port);
        assert_eq!(mcp_url(listener).as_str(), mcp, "{why}");
    }
    if let Some(id) = &expect.model {
        assert_eq!(model.base(), id, "{why}");
    }
    if let Some(label) = &expect.label {
        assert_eq!(model.label(), label, "{why}");
        assert_eq!(model.id(), label, "{why}");
    }
    if let Some(n) = expect.ollama_context {
        assert_eq!(model.ollama_context(), n, "{why}");
    }
    if let Some(n) = expect.pi_context {
        assert_eq!(model.pi_context(), n, "{why}");
    }
    if let Some(dir) = &expect.data_dir {
        assert_eq!(host.data_dir().unwrap(), std::path::Path::new(dir), "{why}");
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

/// Each runtime refuses its own bad settings when it starts, before Ollama is given them or
/// anything is installed, and the start stays failed.
#[tokio::test]
async fn a_runtime_fails_to_start_on_settings_it_cannot_run_with() {
    for case in fixture().rejected_at_start {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("host");
        let mut config = HostConfig::new("host", &dir, idle_target(&dir));
        config.settings = std::sync::Arc::new(Settings::resolve(&env(&case.env)).unwrap());
        config.runtime = Some(case.runtime);
        let adapters: [std::sync::Arc<dyn RuntimeAdapter>; 2] = [
            std::sync::Arc::new(PiAdapter::new(&config)),
            std::sync::Arc::new(HermesAdapter::new(&config)),
        ];
        let model = std::sync::Arc::new(NoopModelManager::new());
        let parts = EngineParts::new(
            adapters.into_iter().map(|a| (a.kind(), a)).collect(),
            model.clone(),
            SyncConfig::disabled(),
        );
        let mut host = Engine::start_with(config, parts).unwrap();
        let ended = |state: &RuntimeState| {
            matches!(state, RuntimeState::Failed { .. } | RuntimeState::Ready)
        };
        let state = host
            .snapshot
            .wait_for(|snap| ended(&snap.runtime.state))
            .await
            .unwrap()
            .runtime
            .state
            .clone();
        let RuntimeState::Failed { error } = state else {
            panic!("{:?} started", case.env);
        };
        assert!(error.contains(&case.names), "{error}");
        assert_eq!(model.starts(), 0, "{:?} reached the model", case.env);
        assert_eq!(
            std::fs::read_dir(dir.join("runtimes/installs")).map_or(0, Iterator::count),
            0
        );
        host.commands.send(Command::Shutdown).unwrap();
        host.done.await.unwrap();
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
    assert_eq!(
        settings.host().data_dir().unwrap().as_os_str(),
        bad.as_os_str()
    );
}

/// Everything EVY does while the hook of one call waits ends before the call's deadline, each check
/// made twice.
#[test]
fn the_checks_of_a_held_call_fit_its_deadline() {
    let settings = Settings::defaults();
    let engine = settings.engine();
    let host: serde_json::Value =
        serde_json::from_str(include_str!("../../../config/host.json")).unwrap();
    let of = |limit: &str| {
        let ms = host["classifier"][limit].as_u64().unwrap();
        std::time::Duration::from_millis(ms)
    };
    // The program that scores may have to be started for it.
    let score = of("start_timeout_ms") + of("timeout_ms");
    let once = engine.intent.timeout + engine.page_subject.timeout + score;
    let deadline = engine.approvals.timeout;
    assert!(once * 2 < deadline, "{once:?} twice, within {deadline:?}");
}

const PARTS: &str = include_str!("../../../config/parts.json");

/// A misspelt fix is not skipped in silence: EVY does not start with such a list.
#[test]
fn a_fix_name_outside_the_closed_list_does_not_load() {
    parts::parse(PARTS).unwrap();
    let misspelt = PARTS.replace("\"reinstall\"", "\"install_again\"");
    assert_ne!(misspelt, PARTS);
    let error = parts::parse(&misspelt).unwrap_err().to_string();
    assert!(error.contains("install_again"), "{error}");
}

#[test]
fn every_list_of_fixes_ends_at_tell_me_and_names_known_kinds() {
    let written: serde_json::Value = serde_json::from_str(PARTS).unwrap();
    for (part, written) in (parts::packaged().iter()).zip(written.as_array().unwrap()) {
        assert_eq!(part.fixes.last(), Some(&FixKind::TellMe), "{:?}", part.id);
        let names: Vec<&str> = part.fixes.iter().map(|kind| kind.as_str()).collect();
        assert_eq!(serde_json::json!(names), written["fixes"]);
        let mut once = names.clone();
        once.sort_unstable();
        once.dedup();
        assert_eq!(once.len(), names.len(), "{:?} has each fix once", part.id);
    }
}

/// The checked-in `.env.example` is generated from `config/env.json` and the defaults.
/// Regenerate with `cargo run -p evy-host --example env_example > .env.example`.
#[test]
fn env_example_matches_the_mapping() {
    let expected = evy_host::config::env_example();
    assert_eq!(
        ENV_EXAMPLE, expected,
        ".env.example is stale: run `cargo run -p evy-host --example env_example > .env.example`"
    );
}

#[tokio::test]
async fn invalid_config_creates_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("host");
    let agent = env!("CARGO_BIN_EXE_evy-fake-agent");
    let adapters =
        RuntimeKind::ALL
            .into_iter()
            .map(|kind| {
                let fake: std::sync::Arc<dyn RuntimeAdapter> = std::sync::Arc::new(
                    FakeAdapter::new(kind, tmp.path().join(kind.as_str()), agent),
                );
                (kind, fake)
            })
            .collect();
    let parts = EngineParts::new(
        adapters,
        std::sync::Arc::new(NoopModelManager::new()),
        SyncConfig::disabled(),
    );
    let config = HostConfig::new(&fixture().invalid_name, &dir, idle_target(&dir));
    let err = Engine::start_with(config, parts).expect_err("an empty name is refused");
    assert!(format!("{err:#}").contains("name"), "{err:#}");
    assert!(!dir.exists());
}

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

/// A file no code embeds or reads is configuration that silently stopped meaning anything.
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
            .is_ok_and(|name| readers.contains(&format!("resource!({name:?})")));
        if !by_macro && !readers.contains(&rel) {
            unread.push(rel);
        }
    }
    assert!(unread.is_empty(), "no reader for {unread:#?}");
}
