//! The tool of which EVY can use one version alone: the library of the step checker, in EVY's own data
//! folder. What the site serves stands for it, and is pinned.

use std::path::PathBuf;

use evy_contracts::installs::Source;

use super::site::Computer;
use crate::deps::manager::Changed;
use crate::deps::progress::ProgressSink;
use crate::deps::provider::{Maintained as _, Provider as _, UpdateWay};

const LIBRARY: &str = "catboost";

/// A computer whose site serves `served` where the makers publish a library that is `pinned`.
async fn computer(served: &str, pinned: &str) -> (Computer, PathBuf) {
    let mut computer = Computer::new().await;
    let (address, file) = computer.pin(LIBRARY, pinned);
    computer.site.serve(&address, served);
    // Where the step checker looks for it.
    let folder = (computer.config.settings.classifier()).library_dir(&computer.path("data"));
    (computer, folder.join(file))
}

async fn install(computer: &Computer) -> Changed {
    let manager = computer.manager();
    manager.install(LIBRARY, &ProgressSink::discard()).await
}

#[tokio::test]
async fn a_download_with_the_wrong_digest_installs_nothing() {
    let (computer, library) = computer("another library", "the library").await;
    let failed = install(&computer).await.result.unwrap_err();
    assert!(format!("{:#}", failed.error).contains("SHA-256"));
    assert_eq!(failed.held, None);
    assert!(!library.exists());
    // One that is there stays as it is.
    std::fs::create_dir_all(library.parent().unwrap()).unwrap();
    std::fs::write(&library, "a damaged library").unwrap();
    install(&computer).await.result.unwrap_err();
    let there = std::fs::read_to_string(&library).unwrap();
    assert_eq!(there, "a damaged library");
}

#[tokio::test]
async fn a_pinned_tool_has_no_update() {
    let (computer, library) = computer("the library", "the library").await;
    install(&computer).await.result.unwrap();
    let asked = computer.site.asked().len();
    let tool = computer.tool(LIBRARY);
    let there = tool.locate(&[]).await.unwrap().unwrap();
    assert_eq!(there.program, library);
    assert_eq!(tool.newest().await.unwrap(), there.version.clone().unwrap());
    assert_eq!(tool.update_way(&there).unwrap(), UpdateWay::Official(None));
    assert_eq!(computer.site.asked().len(), asked, "nobody is asked");
}

#[tokio::test]
async fn the_library_is_installed_removed_and_installed_again() {
    let (computer, library) = computer("the library", "the library").await;
    for _ in 0..2 {
        install(&computer).await.result.unwrap();
        let there = computer.tool(LIBRARY).locate(&[]).await.unwrap().unwrap();
        assert_eq!(there.source, Source::InstalledByEvy);
        assert_eq!(std::fs::read_to_string(&library).unwrap(), "the library");
        computer.manager().remove(LIBRARY).await.result.unwrap();
        assert!(!library.exists());
    }
}

/// Everything in EVY's own data folder is EVY's, so a file it cannot use is no reason to ask me.
#[tokio::test]
async fn a_damaged_library_is_replaced_and_a_good_one_is_kept() {
    let (computer, library) = computer("the library", "the library").await;
    std::fs::create_dir_all(library.parent().unwrap()).unwrap();
    std::fs::write(&library, "a damaged library").unwrap();
    let damaged = computer.tool(LIBRARY).locate(&[]).await.unwrap();
    assert_eq!(damaged, None);
    install(&computer).await.result.unwrap();
    assert_eq!(std::fs::read_to_string(&library).unwrap(), "the library");
    let asked = computer.site.asked().len();
    install(&computer).await.result.unwrap();
    assert_eq!(computer.site.asked().len(), asked, "downloaded again");
}
