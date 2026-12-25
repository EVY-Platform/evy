//! What stops EVY from starting, and what it says.

use evy_host::api::StartPart;

use super::*;

fn failure(fixture: &HostFixture) -> StartFailure {
    (Host::try_start(&fixture.dir, &fixture.fakes, Opts::default()).err()).expect("EVY started")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_evy_in_the_folder_is_its_own_failure() {
    let fixture = HostFixture::new();
    let mut first = fixture.ready().await;
    let refused = failure(&fixture);
    assert_eq!(refused.part, StartPart::InUse, "{refused}");
    first.shutdown().await;
}

/// A store that cannot be read names itself and its file, and is left as it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_damaged_store_is_named_with_its_file() {
    for part in [StartPart::ChatStore, StartPart::PermissionStore] {
        let fixture = HostFixture::new();
        let mut host = fixture.ready().await;
        host.shutdown().await;
        drop(host);
        let path = store_file(&fixture, part);
        std::fs::write(&path, WIRE.to_string()).unwrap();

        let refused = failure(&fixture);
        assert_eq!(refused.part, part, "{refused}");
        assert_eq!(refused.path, Some(path.clone()));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), WIRE.to_string());
    }
}

/// The store's file as the engine names it: under the folder's real path.
fn store_file(fixture: &HostFixture, part: StartPart) -> PathBuf {
    let layout = DataLayout::new(fixture.dir.canonicalize().unwrap());
    if part == StartPart::ChatStore {
        layout.db()
    } else {
        layout.permissions_db()
    }
}
