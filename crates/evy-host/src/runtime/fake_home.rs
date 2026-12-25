//! A folder that stands for this computer, with small scripts in the place of Node.js, Pi, pi-acp,
//! the browser server and Hermes: `config/fixtures/host/fake_home.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use evy_contracts::fill;
use evy_contracts::installs::Source;
use evy_contracts::runtime_names::RuntimeKind;
use serde::Deserialize;

use crate::config::HostConfig;
use crate::deps::environment::HostEnvironment;
use crate::deps::provider::Resolved;
use crate::deps::toolset::Programs;
use crate::disk::{write_atomic, write_atomic_executable};

/// Where each program is, below the home.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct FakeHome {
    pub(super) node: String,
    pub(super) npm: String,
    pub(super) pi: String,
    pub(super) pi_acp: String,
    /// The `package.json` pi-acp's version is read from.
    pi_acp_package: String,
    pub(super) chrome_server: String,
    pub(super) hermes: String,
    pub(super) hermes_source: String,
    pub(super) hermes_python: String,
    /// Answers what EVY asks Hermes, then goes on with `{rest}`. In a `HERMES_HOME` it runs only once
    /// `{pm}`, its `pm`, left dependencies there.
    hermes_command: Vec<String>,
    /// The `{pm}` that does.
    pub(super) hermes_commits: String,
    /// In `HERMES_HOME`: what its `pm` was called with.
    pub(super) hermes_calls: String,
    pub(super) hermes_install: String,
    /// By tool.
    pub(super) versions: BTreeMap<String, String>,
    /// An npm that installs the browser server.
    pub(super) installing_npm: Vec<String>,
    /// What it notes in `npm-calls`, with `{home}` and `{node}`.
    pub(super) npm_call: String,
}

pub(super) static HOME: LazyLock<FakeHome> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../config/fixtures/host/fake_home.json"
    ))
    .unwrap()
});

/// The home of the host whose data folder is `data`.
pub(super) fn home_of(data: &Path) -> PathBuf {
    data.join("computer")
}

/// The program `place` in `home`, which is `text`.
pub(super) fn put(home: &Path, place: &str, text: &str) -> PathBuf {
    let file = home.join(place);
    write_atomic_executable(&file, text.as_bytes()).unwrap();
    file
}

fn printing(version: &str) -> String {
    format!("#!/bin/sh\necho {version}\n")
}

pub(super) fn put_node(home: &Path) {
    let version = format!("v{}", HOME.versions["node"]);
    put(home, &HOME.node, &printing(&version));
    put(home, &HOME.npm, "#!/bin/sh\nexit 1\n");
}

/// The browser server and its Node.js.
pub(super) fn put_browser_server(home: &Path) {
    put_node(home);
    let version = &HOME.versions["chrome-devtools-mcp"];
    put(home, &HOME.chrome_server, &printing(version));
}

/// Pi, its Node.js, and `adapter` in the place of pi-acp.
pub(super) fn put_pi(home: &Path, adapter: &str) {
    put_node(home);
    put(home, &HOME.pi, &printing(&HOME.versions["pi"]));
    put(home, &HOME.pi_acp, adapter);
    put_pi_acp_version(home, &HOME.versions["pi-acp"]);
}

pub(super) fn put_pi_acp_version(home: &Path, version: &str) {
    let package = serde_json::json!({ "name": "pi-acp", "version": version });
    write_atomic(
        &home.join(&HOME.pi_acp_package),
        package.to_string().as_bytes(),
    )
    .unwrap();
}

/// Has `tool`, as it is in the home of the host `config` is for, count as installed by EVY.
pub(super) fn installed_by_evy(config: &HostConfig, tool: &str, version: &str) {
    let owner = HostEnvironment::from_vars([]);
    let registry = crate::deps::registry().unwrap();
    let tool = registry.system_tool(tool, config, &owner, Vec::new());
    tool.unwrap().pretend_installed(version);
}

/// A Hermes of `version` whose `pm` runs `pm`, and which runs `rest` as everything else.
pub(super) fn put_hermes(home: &Path, version: &str, pm: &str, rest: &str) {
    let below = |place: &str| home.join(place).display().to_string();
    let command = fill(
        &HOME.hermes_command.join("\n"),
        &[
            ("version", version),
            ("source", &below(&HOME.hermes_source)),
            ("python", &below(&HOME.hermes_python)),
            ("pm", pm),
            ("rest", rest),
        ],
    );
    put(home, &HOME.hermes, &command);
}

/// Every program as it would be found in `home`, which nothing checks.
pub(super) fn programs(home: &Path) -> Programs {
    let places = [
        ("node", &HOME.node),
        ("pi", &HOME.pi),
        ("pi-acp", &HOME.pi_acp),
        ("chrome-devtools-mcp", &HOME.chrome_server),
        ("hermes", &HOME.hermes),
    ];
    places
        .into_iter()
        .map(|(tool, place)| Resolved {
            tool: tool.to_owned(),
            program: home.join(place),
            version: Some(HOME.versions[tool].clone()),
            source: Source::Found,
        })
        .collect()
}

/// The adapter runs what the registry, and so an update, takes to run while `kind` does.
pub(super) fn assert_programs_of(kind: RuntimeKind, programs: &[Resolved]) {
    let registry = crate::deps::registry().unwrap();
    let mut run = registry.run_by(kind).unwrap();
    let mut found: Vec<&str> = programs.iter().map(|found| found.tool.as_str()).collect();
    // The browser server needs Node.js too.
    run.sort_unstable();
    run.dedup();
    found.sort_unstable();
    found.dedup();
    assert_eq!(found, run);
}
