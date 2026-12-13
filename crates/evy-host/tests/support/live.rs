//! Data dirs, container cleanup and the shared fixtures of the tests that start real runtime
//! containers (`config/fixtures/host/{live,recall,live-adapters}.json`).

use std::path::PathBuf;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

use evy_host::config::operational::millis;
use evy_host::config::{DataLayout, Environment, HostConfig, Settings, host_id};
use evy_host::runtime::docker::Docker;
use evy_host::runtime::{RuntimeKind, container_name};
use serde::Deserialize;
use serde::de::DeserializeOwned;

/// Parses an embedded test fixture; only a broken fixture can fail.
pub fn fixture<T: DeserializeOwned>(name: &str, text: &str) -> T {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("fixture {name} is invalid: {e}"))
}

/// `config/fixtures/host/live.json`: what every live test binary shares.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Live {
    /// Name of the host data dir inside a test's temp dir.
    pub data_dir: String,
    /// How long `docker run --rm` may take to remove a stopped container.
    #[serde(rename = "containers_gone_timeout_ms", deserialize_with = "millis")]
    pub containers_gone_timeout: Duration,
    #[serde(rename = "containers_gone_poll_ms", deserialize_with = "millis")]
    pub containers_gone_poll: Duration,
    pub pong: Pong,
}

/// A liveness prompt and the word its reply must contain (case-insensitive).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pong {
    pub prompt: String,
    pub reply: String,
}

impl Pong {
    pub fn answered(&self, reply: &str) -> bool {
        reply.to_lowercase().contains(&self.reply)
    }
}

pub static LIVE: LazyLock<Live> = LazyLock::new(|| {
    fixture(
        "live.json",
        include_str!("../../../../config/fixtures/host/live.json"),
    )
});

/// `config/fixtures/host/recall.json`: a code planted in one turn and asked for in a later one.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Recall {
    pub code: String,
    pub plant: String,
    pub ask: String,
}

pub static RECALL: LazyLock<Recall> = LazyLock::new(|| {
    fixture(
        "recall.json",
        include_str!("../../../../config/fixtures/host/recall.json"),
    )
});

/// `config/fixtures/host/live-adapters.json`: shared by the live Pi and Hermes adapter tests.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adapters {
    /// Host name of the adapter tests' config.
    pub host_name: String,
    #[serde(rename = "turn_timeout_ms", deserialize_with = "millis")]
    pub turn_timeout: Duration,
    /// Graceful ACP connection shutdown.
    #[serde(rename = "shutdown_grace_ms", deserialize_with = "millis")]
    pub shutdown_grace: Duration,
    /// Suffix of temp files a profile write must not leave behind.
    pub temp_suffix: String,
    /// Expected `agentInfo.name` per runtime.
    pub agents: AgentNames,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentNames {
    pub pi: String,
    pub hermes: String,
}

pub static ADAPTERS: LazyLock<Adapters> = LazyLock::new(|| {
    fixture(
        "live-adapters.json",
        include_str!("../../../../config/fixtures/host/live-adapters.json"),
    )
});

/// Live tests run on the real environment, like the app: `EVY_*` overrides apply.
pub fn live_settings() -> Settings {
    Settings::resolve(&Environment::from_process()).expect("the EVY_* environment is invalid")
}

/// A host config on [`live_settings`].
pub fn live_config(name: &str, path: &std::path::Path) -> HostConfig {
    HostConfig::new(name, path).with_settings(live_settings())
}

/// A fresh data dir under `target/tmp` with its host key already created (so the test knows the
/// host ID and container names before the engine starts).
pub struct Dir {
    _tmp: Option<tempfile::TempDir>,
    pub path: PathBuf,
    pub host_id: String,
}

impl Dir {
    pub fn new() -> Dir {
        let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let path = tmp.path().join(&LIVE.data_dir);
        let host_id = host_id(&DataLayout::new(&path).load_or_create_secret_key().unwrap());
        Dir {
            _tmp: Some(tmp),
            path,
            host_id,
        }
    }

    fn containers(&self) -> Vec<(RuntimeKind, String)> {
        RuntimeKind::ALL
            .iter()
            .map(|k| (*k, container_name(&self.host_id, *k)))
            .collect()
    }
}

/// Removes every container of the given hosts on drop (also on panic): Hermes gets a graceful
/// `docker stop` first so its gateway releases session locks.
pub struct ContainerGuard {
    containers: Vec<(RuntimeKind, String)>,
}

impl ContainerGuard {
    pub fn new(dirs: &[&Dir]) -> ContainerGuard {
        ContainerGuard {
            containers: dirs.iter().flat_map(|d| d.containers()).collect(),
        }
    }

    fn names(&self) -> impl Iterator<Item = &String> {
        self.containers.iter().map(|(_, name)| name)
    }

    /// (g) None of this test's containers is left.
    pub async fn assert_none_left(&self) {
        let docker = Docker::locate(live_settings().docker()).expect("docker");
        // `docker run --rm` (Pi) may still be removing a container for a moment.
        let deadline = Instant::now() + LIVE.containers_gone_timeout;
        loop {
            let mut left = Vec::new();
            for name in self.names() {
                left.extend(
                    docker
                        .ps_names(name)
                        .await
                        .unwrap()
                        .into_iter()
                        .filter(|n| n == name),
                );
            }
            if left.is_empty() {
                eprintln!(
                    "no container left of {:?}",
                    self.names().collect::<Vec<_>>()
                );
                return;
            }
            assert!(Instant::now() < deadline, "containers left: {left:?}");
            tokio::time::sleep(LIVE.containers_gone_poll).await;
        }
    }
}

impl Drop for ContainerGuard {
    fn drop(&mut self) {
        let settings = live_settings();
        let Ok(docker) = Docker::locate(settings.docker()) else {
            return;
        };
        let stop_timeout = settings.hermes().stop_timeout_secs.to_string();
        for (kind, name) in &self.containers {
            if *kind == RuntimeKind::Hermes {
                let _ = std::process::Command::new(docker.binary())
                    .args(["stop", "-t", &stop_timeout, name])
                    .output();
            }
            let _ = std::process::Command::new(docker.binary())
                .args(["rm", "-f", name])
                .output();
        }
    }
}
