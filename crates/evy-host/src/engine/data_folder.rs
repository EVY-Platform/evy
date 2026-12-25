//! The data folder as the engine starts: created, named by its real path and locked.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};

use super::grants::store_files;
use super::local_file::LocalFile;
use crate::api::{StartFailure, StoreName};
use crate::config::{Component, DataLayout, HostConfig, HostLock};
use crate::disk::sync_paths;
use crate::fresh::{file_time, now_ms};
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
        (self.local.record_set_up(name, now_ms())).map_err(|e| self.local.failed(&e))?;
        Ok(store)
    }

    /// Moves the files of the store `name` aside and forgets it, so that [`Self::open_store`] creates
    /// it. EVY never opens or deletes what was moved.
    ///
    /// The number of a record is the next one of this computer's id. An empty history would give out
    /// numbers that my other computers already hold, so this computer gets a new id with it.
    pub(super) fn start_fresh(
        &self,
        layout: &DataLayout,
        name: StoreName,
    ) -> Result<(), StartFailure> {
        let (path, key) = match name {
            StoreName::Chat => (layout.db(), Some(layout.secret_key())),
            StoreName::Permissions => (layout.permissions_db(), None),
        };
        let mark = format!(".broken-{}", file_time(now_ms()));
        let mut moves: Vec<_> = (key.into_iter())
            .map(|key| (key.clone(), marked(&key, &mark)))
            .collect();
        moves.extend(
            store_files(&path)
                .into_iter()
                .zip(store_files(&marked(&path, &mark))),
        );
        move_aside(&moves).map_err(|e| StartFailure::at(name.part(), &path, &e))?;
        (self.local.forget_set_up(name)).map_err(|e| self.local.failed(&e))
    }

    /// Says which stops of mine are still in force.
    pub(super) fn log_holds(&self, log: &LogSink) {
        for hold in self.local.holds() {
            let text = format!("{} stays stopped: {}", hold.tool, hold.why);
            log.info(Component::Engine, text);
        }
    }
}

fn marked(path: &Path, mark: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(mark);
    PathBuf::from(name)
}

/// Renames each file that is there, unless its new name is taken.
fn move_aside(moves: &[(PathBuf, PathBuf)]) -> Result<()> {
    for (_, to) in moves {
        let taken = to.try_exists().context("looking for an earlier file")?;
        ensure!(!taken, "{} is already there", to.display());
    }
    for (from, to) in moves {
        match std::fs::rename(from, to) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(e).with_context(|| format!("moving {} aside", from.display()));
            }
            _ => {}
        }
    }
    let folders: Vec<PathBuf> = moves.iter().map(|(_, to)| to.clone()).collect();
    sync_paths(&folders)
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

    /// A second start fresh in the same second would give the files the names of the first.
    #[test]
    fn a_name_that_is_taken_moves_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let at = |name: &str| tmp.path().join(name);
        let read = |name: &str| std::fs::read_to_string(at(name)).unwrap();
        for name in ["key", "db", "db.aside"] {
            std::fs::write(at(name), name).unwrap();
        }
        let moves = ["key", "db", "db-wal"].map(|name| (at(name), at(&format!("{name}.aside"))));

        let error = move_aside(&moves).unwrap_err();
        assert!(format!("{error:#}").contains("db.aside"), "{error:#}");
        assert_eq!(
            [read("key"), read("db"), read("db.aside")],
            ["key", "db", "db.aside"]
        );
        assert!(!at("key.aside").exists());

        // What is not there is not moved, and what is keeps its bytes.
        std::fs::remove_file(at("db.aside")).unwrap();
        move_aside(&moves).unwrap();
        assert_eq!([read("key.aside"), read("db.aside")], ["key", "db"]);
        for gone in ["key", "db", "db-wal.aside"] {
            assert!(!at(gone).exists(), "{gone}");
        }
    }
}
