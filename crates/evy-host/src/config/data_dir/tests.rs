use std::sync::LazyLock;

use serde::Deserialize;

use super::*;
use crate::config::HostConfig;
use crate::runtime::browser::idle_target;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    layout: LayoutCase,
    secret_key: SecretKeyCase,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LayoutCase {
    data_dir: PathBuf,
    host_name: String,
    paths: LayoutPaths,
    created_root: String,
    /// Octal permission bits of the permission directory, and looser ones that
    /// `create_dirs` resets.
    private_dir_mode: String,
    loose_dir_mode: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LayoutPaths {
    lock_file: PathBuf,
    secret_key: PathBuf,
    db: PathBuf,
    local_file: PathBuf,
    sync_addr: PathBuf,
    host_log: PathBuf,
    ollama_log: PathBuf,
    pi_home: PathBuf,
    pi_workspace: PathBuf,
    hermes_data: PathBuf,
    hermes_workspace: PathBuf,
    permissions_dir: PathBuf,
    permissions_db: PathBuf,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretKeyCase {
    created_root: String,
    file: String,
    hex_chars: usize,
    /// Octal permission bits.
    mode: String,
    short_id_chars: usize,
    interrupted: LeftoverFile,
    stale: LeftoverFile,
    /// Racing first launches: rounds, and launchers per round.
    rounds: usize,
    launchers: usize,
    invalid: Vec<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LeftoverFile {
    file: String,
    content: String,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/data-dir.json"
    ))
    .unwrap()
});

#[test]
fn layout_paths() {
    let case = &FX.layout;
    let want = &case.paths;
    let l = DataLayout::new(&case.data_dir);
    assert_eq!(l.lock_file(), want.lock_file);
    assert_eq!(l.secret_key(), want.secret_key);
    assert_eq!(l.db(), want.db);
    assert_eq!(l.local_file(), want.local_file);
    assert_eq!(l.sync_addr(), want.sync_addr);
    assert_eq!(l.host_log(), want.host_log);
    assert_eq!(l.ollama_log(), want.ollama_log);
    assert_eq!(l.pi_home(), want.pi_home);
    assert_eq!(l.pi_workspace(), want.pi_workspace);
    assert_eq!(l.hermes_data(), want.hermes_data);
    assert_eq!(l.hermes_workspace(), want.hermes_workspace);
    assert_eq!(l.permissions_dir(), want.permissions_dir);
    assert_eq!(l.permissions_db(), want.permissions_db);
    assert_eq!(
        HostConfig::new(
            case.host_name.as_str(),
            &case.data_dir,
            idle_target(&case.data_dir)
        )
        .layout(),
        l
    );
}

#[test]
fn create_dirs_makes_every_mount() {
    let tmp = tempfile::tempdir().unwrap();
    let l = DataLayout::new(tmp.path().join(&FX.layout.created_root));
    l.create_dirs().unwrap();
    for d in [
        l.logs_dir(),
        l.pi_home(),
        l.pi_workspace(),
        l.hermes_data(),
        l.hermes_workspace(),
    ] {
        assert!(d.is_dir(), "{} missing", d.display());
    }
    l.create_dirs().unwrap(); // idempotent
}

#[test]
fn create_dirs_keeps_the_permission_store_private() {
    let case = &FX.layout;
    let tmp = tempfile::tempdir().unwrap();
    let l = DataLayout::new(tmp.path().join(&case.created_root));
    l.create_dirs().unwrap();
    let dir = l.permissions_dir();
    assert!(dir.is_dir());
    assert_eq!(l.permissions_db().parent(), Some(dir.as_path()));
    assert!(
        !l.permissions_db().exists(),
        "the store creates its own file"
    );
    for mount in l.runtime_folders() {
        assert!(!dir.starts_with(&mount), "{} is mounted", dir.display());
        assert!(!mount.starts_with(&dir), "{} holds a mount", dir.display());
    }
    for kind in RuntimeKind::ALL {
        assert!(!dir.starts_with(l.runtime_dir(kind)));
    }
    assert_ne!(l.permissions_db(), l.db());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let bits = |text: &str| u32::from_str_radix(text, 8).unwrap();
        let mode = || std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(), bits(&case.private_dir_mode));
        let loose = std::fs::Permissions::from_mode(bits(&case.loose_dir_mode));
        std::fs::set_permissions(&dir, loose).unwrap();
        assert_eq!(mode(), bits(&case.loose_dir_mode));
        l.create_dirs().unwrap();
        assert_eq!(mode(), bits(&case.private_dir_mode));
    }
}

#[test]
fn lock_refuses_a_second_holder() {
    let tmp = tempfile::tempdir().unwrap();
    let l = DataLayout::new(tmp.path());
    let first = l.lock().unwrap();
    let err = l.lock().unwrap_err();
    assert!(err.to_string().contains("in use"), "{err:#}");
    drop(first);
    let again = l.lock().unwrap();
    assert_eq!(again.path(), l.lock_file());
}

#[test]
fn a_dropped_lock_is_free_while_a_child_still_holds_a_copy_of_the_file() {
    let tmp = tempfile::tempdir().unwrap();
    let l = DataLayout::new(tmp.path());
    let first = l.lock().unwrap();
    let _copy = first.file.try_clone().unwrap();
    drop(first);
    l.lock().unwrap();
}

#[test]
fn secret_key_round_trips_with_mode_0600() {
    let case = &FX.secret_key;
    let tmp = tempfile::tempdir().unwrap();
    let l = DataLayout::new(tmp.path().join(&case.created_root));
    let created = l.load_or_create_secret_key().unwrap();
    let loaded = l.load_or_create_secret_key().unwrap();
    assert_eq!(created.to_bytes(), loaded.to_bytes());

    let text = std::fs::read_to_string(l.secret_key()).unwrap();
    assert_eq!(text.len(), case.hex_chars);
    assert_eq!(text, HEXLOWER.encode(&created.to_bytes()));
    let uppercase = parse_secret_key(&l.secret_key(), &text.to_ascii_uppercase()).unwrap();
    assert_eq!(uppercase.to_bytes(), created.to_bytes());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(l.secret_key())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, u32::from_str_radix(&case.mode, 8).unwrap());
    }

    let id = host_id(&loaded);
    assert_eq!(id.len(), case.hex_chars);
    assert_eq!(id, created.public().to_string());
    assert_eq!(id.parse::<iroh::EndpointId>().unwrap(), created.public());
    assert_eq!(
        Some(evy_contracts::record::short_id(&id)),
        id.get(..case.short_id_chars)
    );
}

#[test]
fn concurrent_first_launches_share_one_complete_key() {
    let case = &FX.secret_key;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(&case.file);
    let interrupted = tmp.path().join(&case.interrupted.file);
    std::fs::write(&interrupted, &case.interrupted.content).unwrap();
    for _ in 0..case.rounds {
        if path.exists() {
            std::fs::remove_file(&path).unwrap();
        }
        let barrier = std::sync::Barrier::new(case.launchers);
        let keys: Vec<_> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..case.launchers)
                .map(|_| {
                    s.spawn(|| {
                        barrier.wait();
                        load_or_create_secret_key(&path).unwrap().to_bytes()
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(keys.iter().all(|k| *k == keys[0]));
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(HEXLOWER.decode(text.as_bytes()).unwrap(), keys[0]);
    }
    let mut names: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, [case.interrupted.file.clone(), case.file.clone()]);
}

#[test]
fn a_stale_secret_key_tmp_is_not_published() {
    let case = &FX.secret_key;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(&case.file);
    let stale = tmp.path().join(&case.stale.file);
    let stale_bytes = &case.stale.content;
    std::fs::write(&stale, stale_bytes).unwrap();

    let created = load_or_create_secret_key(&path).unwrap();
    let loaded = load_or_create_secret_key(&path).unwrap();
    assert_eq!(created.to_bytes(), loaded.to_bytes());
    assert_ne!(&HEXLOWER.encode(&created.to_bytes()), stale_bytes);
    assert_eq!(&std::fs::read_to_string(&stale).unwrap(), stale_bytes);
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        HEXLOWER.encode(&created.to_bytes())
    );

    let mut names: Vec<_> = std::fs::read_dir(tmp.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, [case.stale.file.clone(), case.file.clone()]);
}

#[test]
fn a_key_whose_folder_cannot_be_synced_is_an_error() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let folder = tmp.path().join(&FX.secret_key.created_root);
    std::fs::create_dir(&folder).unwrap();
    let mode = |mode| std::fs::set_permissions(&folder, PermissionsExt::from_mode(mode)).unwrap();
    // Files can be created in it, but it cannot be opened.
    mode(0o300);
    let created = load_or_create_secret_key(&folder.join(&FX.secret_key.file));
    mode(0o700);
    let error = format!("{:#}", created.unwrap_err());
    assert!(error.contains("syncing"), "{error}");
}

#[test]
fn bad_secret_key_is_an_error() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join(&FX.secret_key.file);
    for (case, bad) in FX.secret_key.invalid.iter().enumerate() {
        std::fs::write(&path, bad).unwrap();
        assert!(load_or_create_secret_key(&path).is_err(), "case {case}");
    }
}
