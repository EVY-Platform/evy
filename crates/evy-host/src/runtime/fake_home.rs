//! A folder that stands for this computer, with small scripts in the place of Node.js, Pi, pi-acp and
//! the browser server: `config/fixtures/host/fake_home.json`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use evy_contracts::installs::Source;
use serde::Deserialize;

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
    let package = serde_json::json!({ "version": HOME.versions["pi-acp"] });
    write_atomic(
        &home.join(&HOME.pi_acp_package),
        package.to_string().as_bytes(),
    )
    .unwrap();
}

/// Every program as it would be found in `home`, which nothing checks.
pub(super) fn programs(home: &Path) -> Programs {
    let places = [
        ("node", &HOME.node),
        ("pi", &HOME.pi),
        ("pi-acp", &HOME.pi_acp),
        ("chrome-devtools-mcp", &HOME.chrome_server),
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
