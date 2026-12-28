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
    /// It had no chats when this EVY took it.
    pub(super) is_new: bool,
    _lock: HostLock,
}

impl Folder {
    pub(super) fn take(layout: &DataLayout) -> Result<Folder> {
        let lock = layout.lock()?;
        let local = LocalFile::open(&layout.local_file())?;
        Ok(Folder {
            is_new: !local.is_set_up(StoreName::Chat),
            local,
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

    /// Moves the files of the store `name` aside, marked with the time `at_ms`, and forgets it, so that
    /// [`Self::open_store`] creates it. EVY never opens or deletes what was moved.
    pub(super) fn start_fresh(
        &self,
        layout: &DataLayout,
        name: StoreName,
        at_ms: i64,
    ) -> Result<(), StartFailure> {
        let path = store_path(layout, name);
        let moves = fresh_moves(layout, name, at_ms);
        move_aside(&moves).map_err(|e| StartFailure::at(name.part(), &path, &e))?;
        (self.local.forget_set_up(name)).map_err(|e| self.local.failed(&e))
    }

    /// Says which stops of mine are still in force.
    pub(super) fn log_holds(&self, log: &LogSink) {
        for hold in self.local.holds() {
            let what = if hold.update { "the update of " } else { "" };
            let text = format!("{what}{} waits for me: {:?}", hold.tool, hold.why);
            log.info(Component::Engine, text);
        }
    }
}

fn store_path(layout: &DataLayout, name: StoreName) -> PathBuf {
    match name {
        StoreName::Chat => layout.db(),
        StoreName::Permissions => layout.permissions_db(),
    }
}

/// What a start without the store `name` renames, in this order.
///
/// The number of a record is the next one of this computer's id. An empty history would give out
/// numbers that my other computers already hold, so this computer gets a new id with it. The store
/// goes first and the key last: when only some were moved, the store is missing, which fails the next
/// start, and never does the old history open under a new id.
fn fresh_moves(layout: &DataLayout, name: StoreName, at_ms: i64) -> Vec<(PathBuf, PathBuf)> {
    let mark = format!(".broken-{}", file_time(at_ms));
    let path = store_path(layout, name);
    let mut files = store_files(&path);
    let mut moved = store_files(&marked(&path, &mark));
    if name == StoreName::Chat {
        let key = layout.secret_key();
        moved.push(marked(&key, &mark));
        files.push(key);
    }
    files.into_iter().zip(moved).collect()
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
    use crate::store::Store;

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

    /// The data folder of a computer that has a key and a chat store.
    struct Computer {
        layout: DataLayout,
        folder: Folder,
        root: tempfile::TempDir,
    }

    impl Computer {
        fn set_up() -> Computer {
            let tmp = tempfile::tempdir().unwrap();
            let layout = DataLayout::new(tmp.path());
            layout.create_dirs().unwrap();
            let computer = Computer {
                folder: Folder::take(&layout).unwrap(),
                layout,
                root: tmp,
            };
            computer.start().unwrap();
            computer
        }

        /// Opens the chat store, and then the key, as a start does. Returns the key.
        fn start(&self) -> Result<Vec<u8>, StartFailure> {
            let settings = crate::config::Settings::defaults();
            let settings = &settings.engine().store;
            self.folder.open_store(
                StoreName::Chat,
                &self.layout.db(),
                |path| Store::create(path, settings),
                |path| Store::open_existing(path, settings),
            )?;
            self.layout.load_or_create_secret_key().unwrap();
            Ok(std::fs::read(self.layout.secret_key()).unwrap())
        }

        fn start_fresh(&self, at_ms: i64) -> Result<(), StartFailure> {
            self.folder
                .start_fresh(&self.layout, StoreName::Chat, at_ms)
        }

        /// What was moved aside, by its name.
        fn moved(&self) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
            (std::fs::read_dir(self.root.path()).unwrap())
                .map(|entry| entry.unwrap().path())
                .filter(|path| path.to_str().unwrap().contains(".broken-"))
                .map(|path| (path.clone(), std::fs::read(path).unwrap()))
                .collect()
        }
    }

    const SECOND: i64 = 1000;

    /// Wherever the files stop being moved, the old history never opens under a new id: it opens as it
    /// was, or not at all until the next press has moved the rest.
    #[test]
    fn a_half_failed_start_fresh_is_finished_by_the_next_press() {
        let all = fresh_moves(&DataLayout::new("/data"), StoreName::Chat, 0).len();
        for done in 0..=all {
            let computer = Computer::set_up();
            let key = computer.start().unwrap();
            let moves = fresh_moves(&computer.layout, StoreName::Chat, 0);
            move_aside(&moves[..done]).unwrap();

            match computer.start() {
                Ok(same) => assert_eq!((done, same), (0, key.clone())),
                Err(failure) => assert_eq!(failure.part, StoreName::Chat.part(), "{failure}"),
            }
            computer.start_fresh(SECOND).unwrap();
            assert_ne!(computer.start().unwrap(), key, "{done} files were moved");
            assert!(computer.moved().values().any(|bytes| *bytes == key));
        }
    }

    #[test]
    fn a_second_press_never_overwrites_what_the_first_moved_aside() {
        let computer = Computer::set_up();
        computer.start_fresh(0).unwrap();
        let first = computer.moved();
        assert!(!first.is_empty());
        let key = computer.start().unwrap();

        // Within the same second the names are taken: nothing is moved, and EVY goes on as it was.
        computer.start_fresh(SECOND - 1).unwrap_err();
        assert_eq!(computer.moved(), first);
        assert_eq!(computer.start().unwrap(), key);

        computer.start_fresh(SECOND).unwrap();
        let both = computer.moved();
        assert!(both.len() > first.len());
        assert!(
            first
                .iter()
                .all(|(path, bytes)| both.get(path) == Some(bytes))
        );
    }
}
