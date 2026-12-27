//! The quick look at each part: it changes nothing, and one that fails asks for the full check.

use super::*;

/// Every file under `folder`, with what is in it. Not where SQLite notes who reads a store: the
/// engine reads its stores meanwhile.
fn contents(folder: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut all = BTreeMap::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(contents(&path));
        } else if !path.to_string_lossy().ends_with("-shm") {
            all.insert(path.clone(), std::fs::read(path).unwrap());
        }
    }
    all
}

#[tokio::test]
async fn the_quick_look_changes_nothing() {
    let fixture = HostFixture::new();
    let (script, _asks) = Script::holding(&[]);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, checked_by(&script)).await;
    let pi = &fixture.fakes.pi;
    waits::until("the check's session gone", TIMING.timeout(), || {
        opened(&fixture).is_none()
    })
    .await;
    let root = fixture.dir.parent().unwrap();
    let before = contents(root);
    let checks = script.said.lock().unwrap().checked.len();
    for round in 1..=2 {
        host.look();
        let all = "the looks at the server, the model and the agent";
        waits::until(all, TIMING.timeout(), || script.looked() == 3 * round).await;
        // The loop took their results before it answers this.
        host.send(Command::CheckPart(PartId::Settings));
        host.part_checked().await;
    }
    assert_eq!(host.snap().blocked, None);
    assert_eq!(script.said.lock().unwrap().checked.len(), checks);
    assert_eq!((pi.prepares(), pi.starts()), (1, 1));
    let after = contents(root);
    let names = |all: &BTreeMap<PathBuf, _>| all.keys().cloned().collect::<Vec<_>>();
    assert_eq!(names(&after), names(&before));
    for (path, content) in &before {
        assert!(after[path] == *content, "{} changed", path.display());
    }
    host.shutdown().await;
}

#[tokio::test]
async fn a_failed_quick_look_asks_for_the_full_check() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[]);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, checked_by(&script)).await;
    script.hold(&[Of::Server]);
    script.look_finds(Of::Server, Err(silent()));
    host.look();
    let verdict = asks.of(Of::Server).await;
    let snap = host.wait_broken(&[PartId::Ollama]).await;
    assert_eq!(
        part(&snap, PartId::Ollama).health,
        failed(silent().reason())
    );
    verdict.send(Ok(())).unwrap();
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(script.checks(Of::Server), 2);
    host.shutdown().await;
}
