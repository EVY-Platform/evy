//! The data folder as the engine starts: created, named by its real path and locked.

use std::path::Path;

use anyhow::{Context as _, Result};

use super::local_file::LocalFile;
use crate::api::{StartFailure, StartPart, StoreName};
use crate::config::{Component, DataLayout, HostConfig, HostLock};
use crate::fresh::now_ms;
use crate::log::LogSink;
use crate::store::holds_tables;

/// The data folder while this process uses it. No other EVY opens it before every share is gone.
pub(super) struct Folder {
    pub(super) local: LocalFile,
    _lock: HostLock,
}

impl Folder {
    pub(super) fn take(layout: &DataLayout) -> Result<Folder> {
        let lock = layout.lock()?;
        Ok(Folder {
            local: LocalFile::open(&layout.local_file())?,
            _lock: lock,
        })
    }

    /// Opens the store `name` at `path`. It is created only while `local.json` has no record of it and
    /// there is nothing in the file: a recorded one that is missing, empty or damaged fails.
    pub(super) fn open_store<S>(
        &self,
        name: StoreName,
        path: &Path,
        create: impl FnOnce(&Path) -> Result<S>,
        open_existing: impl FnOnce(&Path) -> Result<S>,
    ) -> Result<S, StartFailure> {
        let failed = |e| StartFailure::at(name.part(), path, &e);
        if self.local.is_set_up(name) {
            return open_existing(path).map_err(failed);
        }
        let store = if holds_tables(path).map_err(failed)? {
            open_existing(path)
        } else {
            create(path)
        };
        let store = store.map_err(failed)?;
        (self.local.record_set_up(name, now_ms()))
            .map_err(|e| StartFailure::at(StartPart::DataFolder, self.local.path(), &e))?;
        Ok(store)
    }

    /// Says which stops of mine are still in force.
    pub(super) fn log_holds(&self, log: &LogSink) {
        for hold in self.local.holds() {
            let text = format!("{} stays stopped: {}", hold.tool, hold.why);
            log.info(Component::Engine, text);
        }
    }
}

/// Creates the data folder and its folders, and names it in `config` by its real path from then
/// on. Runtime launches, hook files and installs need absolute paths, and the snapshot should
/// show where the data really is. A link above it (on macOS `/tmp` is one) would otherwise give
/// each workspace two names: the one EVY decides on, and the real one the runtimes work in and
/// every open file reports, which EVY would then take for outside it.
/// The folder may not exist before this, so it is created first.
pub(super) fn create(config: &mut HostConfig) -> Result<DataLayout> {
    config.data_dir = std::path::absolute(&config.data_dir)
        .with_context(|| format!("resolving {}", config.data_dir.display()))?;
    config.layout().create_dirs()?;
    config.data_dir = std::fs::canonicalize(&config.data_dir)
        .with_context(|| format!("resolving {}", config.data_dir.display()))?;
    Ok(config.layout())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::runtime::RuntimeAdapter as _;
    use crate::runtime::hermes::HermesAdapter;
    use crate::runtime::pi::PiAdapter;

    fn fixture() -> serde_json::Value {
        serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/operational.json"
        ))
        .unwrap()
    }

    #[test]
    fn a_data_folder_under_a_link_is_named_by_its_real_path() {
        let names = &fixture()["linked_data_dir"];
        let name = |key: &str| names[key].as_str().unwrap().to_owned();
        let tmp = tempfile::tempdir().unwrap();
        let top = std::fs::canonicalize(tmp.path()).unwrap();
        let real = top.join(name("real"));
        std::fs::create_dir(&real).unwrap();
        std::os::unix::fs::symlink(&real, top.join(name("link"))).unwrap();
        let named = top.join(name("link")).join(name("data_dir"));
        let mut config = HostConfig::new(
            "linked",
            &named,
            crate::runtime::browser::idle_target(&named),
        );

        let layout = create(&mut config).unwrap();
        let data = real.join(name("data_dir"));
        assert_eq!(config.data_dir, data);
        assert_eq!(layout, config.layout());
        for workspace in [layout.pi_workspace(), layout.hermes_workspace()] {
            assert!(workspace.starts_with(&data), "{}", workspace.display());
            assert_eq!(std::fs::canonicalize(&workspace).unwrap(), workspace);
        }
        let pi = PiAdapter::new(&config).describe();
        let hermes = HermesAdapter::new(&config).describe();
        assert_eq!(pi.session_cwd, layout.pi_workspace().display().to_string());
        assert_eq!(
            hermes.session_cwd,
            layout.hermes_workspace().display().to_string()
        );
    }
}
