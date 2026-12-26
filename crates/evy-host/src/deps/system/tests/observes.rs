//! A look that only reads.

use std::collections::BTreeMap;
use std::path::Path;

use super::*;
use crate::deps::fake::FakeTool;
use crate::deps::installs::InstallLock;

/// Every file below `folder`, with what is in it.
fn files(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.insert(path.clone(), Vec::new());
            all.extend(files(&path));
        } else {
            let text = std::fs::read(&path).unwrap();
            all.insert(path, text);
        }
    }
    all
}

#[tokio::test]
async fn observe_finds_what_locate_finds() {
    let computer = Computer::new(Os::Macos).await;
    let tool = computer.tool();
    let same = async || {
        let observed = tool.observe(&[]).await.unwrap();
        assert_eq!(observed, located(&tool).await);
        observed
    };
    assert_eq!(same().await, None);
    computer.put_program(&FX.mac_app);
    assert_eq!(same().await.unwrap().source, Source::Found);
    tool.pretend_installed(&FX.version);
    let evys = same().await.unwrap();
    assert_eq!(evys.source, Source::InstalledByEvy);
    tool.condemn(&evys).await.unwrap();
    assert_eq!(same().await, None);
}

#[tokio::test]
async fn observe_leaves_an_unfinished_update_alone() {
    let computer = Computer::new(Os::Macos).await;
    let program = computer.put_program(&FX.mac_app);
    let tool = computer.tool();
    // An install that never ended, and the record and the copy of an update that never did.
    ownership::write(&tool.installed_path(), &Installed::begun()).unwrap();
    let record = computer.path("work.kept.json");
    std::fs::write(&record, b"half a record").unwrap();
    std::fs::create_dir(computer.path("work.kept")).unwrap();
    let before = files(&computer.path(""));
    let observed = tool.observe(&[]).await.unwrap().unwrap();
    assert_eq!(
        (observed.program, observed.source),
        (program, Source::Found)
    );
    assert_eq!(files(&computer.path("")), before);

    // The look that may change something does.
    tool.locate(&[]).await.unwrap_err();
    std::fs::remove_file(record).unwrap();
    located(&tool).await.unwrap();
    assert!(!computer.path("work.kept").exists());
    assert!(!tool.installed_path().exists());
}

#[tokio::test]
async fn observe_does_not_wait_for_the_install_lock() {
    let shared = tempfile::tempdir().unwrap();
    let tools = ["ollama", "node"].map(FakeTool::new);
    let manager = FakeTool::manager(shared.path(), &tools).unwrap();
    tools[0].put("1.0.0", Source::Found);
    let names = async || -> Vec<(String, bool)> {
        (manager.observe().await.unwrap().into_iter())
            .map(|looked| (looked.tool, looked.program.is_some()))
            .collect()
    };
    let missing = ("node".to_owned(), false);
    let found = ("ollama".to_owned(), true);
    let seen = names().await;
    assert!(seen.contains(&missing) && seen.contains(&found), "{seen:?}");
    assert_eq!(
        files(shared.path()),
        BTreeMap::new(),
        "no lock file is made"
    );

    // Another EVY changes the tools: what is missing now may be there in a moment.
    let lock = InstallLock::new(shared.path().join("tools.lock"), &quick());
    let held = lock.hold(&ProgressSink::discard()).await.unwrap();
    assert_eq!(names().await, [found]);
    drop(held);
    assert!(names().await.contains(&missing));
}
