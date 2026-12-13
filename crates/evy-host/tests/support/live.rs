//! Data dirs and container cleanup for the tests that start real runtime containers.

use std::path::PathBuf;
use std::time::{Duration, Instant};

use evy_host::config::{DataLayout, Environment, HostConfig, Settings, host_id};
use evy_host::runtime::docker::Docker;
use evy_host::runtime::{RuntimeKind, container_name};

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
        let path = tmp.path().join("host");
        let host_id = host_id(&DataLayout::new(&path).load_or_create_secret_key().unwrap());
        Dir {
            _tmp: Some(tmp),
            path,
            host_id,
        }
    }

    fn containers(&self) -> Vec<String> {
        RuntimeKind::ALL
            .iter()
            .map(|k| container_name(&self.host_id, *k))
            .collect()
    }
}

/// Removes every container of the given hosts on drop (also on panic): Hermes gets a graceful
/// `docker stop` first so its gateway releases session locks.
pub struct ContainerGuard {
    names: Vec<String>,
}

impl ContainerGuard {
    pub fn new(dirs: &[&Dir]) -> ContainerGuard {
        ContainerGuard {
            names: dirs.iter().flat_map(|d| d.containers()).collect(),
        }
    }

    /// (g) None of this test's containers is left.
    pub async fn assert_none_left(&self) {
        let docker = Docker::locate(live_settings().docker()).expect("docker");
        // `docker run --rm` (Pi) may still be removing a container for a moment.
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let mut left = Vec::new();
            for name in &self.names {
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
                eprintln!("no container left of {:?}", self.names);
                return;
            }
            assert!(Instant::now() < deadline, "containers left: {left:?}");
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

impl Drop for ContainerGuard {
    fn drop(&mut self) {
        let Ok(docker) = Docker::locate(live_settings().docker()) else {
            return;
        };
        for name in &self.names {
            if name.ends_with("-hermes") {
                let _ = std::process::Command::new(docker.binary())
                    .args(["stop", "-t", "10", name])
                    .output();
            }
            let _ = std::process::Command::new(docker.binary())
                .args(["rm", "-f", name])
                .output();
        }
    }
}
