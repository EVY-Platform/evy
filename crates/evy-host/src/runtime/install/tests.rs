//! The installer against a local download server and archives built here: scenarios in
//! `config/fixtures/host/install.json`.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use axum::Router;
use axum::extract::{Path as UrlPath, State};
use axum::http::StatusCode;
use axum::routing::get;

use evy_test_support::timing::TIMING;

use super::*;
use crate::contracts::fill;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    platform: String,
    toolchain: Value,
    recipe: Value,
    archive_files: BTreeMap<String, ArchiveFiles>,
    executable_mode: String,
    tool_version_variable: String,
    low_tool_version: String,
    expected: Expected,
    environment: EnvironmentCase,
    failing_mode: FailingMode,
    wrong_sha: String,
    messages: BTreeMap<String, String>,
    stray: String,
    changed_commit: String,
    changed_version: String,
    versions: Vec<VersionCase>,
    packaged: Packaged,
    cleanup: Cleanup,
}

/// Commands for a shell; `{pid}` is the file each writes its process id to.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cleanup {
    ends: String,
    fails: String,
    endless: String,
    /// Longer than `endless` takes to write its process id, however busy the machine.
    limit_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchiveFiles {
    folder: String,
    files: BTreeMap<String, String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Expected {
    versions: BTreeMap<String, String>,
    kept: Vec<String>,
    commit_file: String,
    stamp_file: String,
    downloads: usize,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EnvironmentCase {
    host: BTreeMap<String, String>,
    present: Vec<String>,
    absent: Vec<String>,
    home: String,
    path_first: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FailingMode {
    variable: String,
    value: String,
    says: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VersionCase {
    found: String,
    minimum: String,
    ok: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Packaged {
    pi: PackagedCase,
    hermes: PackagedCase,
    unknown_platform: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PackagedCase {
    versions: BTreeMap<String, String>,
}

static F: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/install.json"
    ))
    .expect("install fixture")
});

fn message(name: &str) -> &'static str {
    &F.messages[name]
}

struct Server {
    url: String,
    served: Arc<AtomicUsize>,
    hashes: BTreeMap<String, String>,
    _dir: tempfile::TempDir,
}

/// The archives by name, and the count of downloads served.
type Served = (Arc<BTreeMap<String, Vec<u8>>>, Arc<AtomicUsize>);

async fn handler(
    State((files, served)): State<Served>,
    UrlPath(name): UrlPath<String>,
) -> Result<Vec<u8>, StatusCode> {
    let bytes = files.get(&name).cloned().ok_or(StatusCode::NOT_FOUND)?;
    served.fetch_add(1, Ordering::SeqCst);
    Ok(bytes)
}

async fn server() -> Server {
    use std::os::unix::fs::PermissionsExt as _;
    let dir = tempfile::tempdir().unwrap();
    let mut files = BTreeMap::new();
    let mut hashes = BTreeMap::new();
    let mode = u32::from_str_radix(&F.executable_mode, 8).unwrap();
    for (name, archive) in &F.archive_files {
        let src = dir.path().join(name);
        for (path, text) in &archive.files {
            let file = src.join(&archive.folder).join(path);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, text).unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
        }
        let tarball = dir.path().join(format!("{name}.tar.gz"));
        let status = std::process::Command::new(TOOLCHAIN.tar().unwrap())
            .arg("-czf")
            .arg(&tarball)
            .arg("-C")
            .arg(&src)
            .arg(&archive.folder)
            .status()
            .unwrap();
        assert!(status.success());
        let bytes = std::fs::read(&tarball).unwrap();
        hashes.insert(name.clone(), HEXLOWER.encode(&Sha256::digest(&bytes)));
        files.insert(name.clone(), bytes);
    }
    // The toolchain archive is served under its platform name.
    let tool = files.remove("tool").unwrap();
    let platform_name = F.toolchain["platforms"][&F.platform]["tool"]
        .as_str()
        .unwrap()
        .to_owned();
    files.insert(format!("{platform_name}.tar.gz"), tool);
    let extra = files.remove("extra").unwrap();
    files.insert("extra.tar.gz".to_owned(), extra);
    let served = Arc::new(AtomicUsize::new(0));
    let app = Router::new()
        .route("/{name}", get(handler))
        .with_state((Arc::new(files), served.clone()));
    let loopback = Settings::defaults().host().tool_bind().ip();
    let listener = tokio::net::TcpListener::bind((loopback, 0)).await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    Server {
        url,
        served,
        hashes,
        _dir: dir,
    }
}

impl Server {
    fn served(&self) -> usize {
        self.served.load(Ordering::SeqCst)
    }

    fn plan(&self, adjust: impl FnOnce(&mut Value)) -> Plan {
        let values = [
            ("SERVER", self.url.as_str()),
            ("TOOL_SHA", self.hashes["tool"].as_str()),
            ("EXTRA_SHA", self.hashes["extra"].as_str()),
        ];
        let toolchain: Toolchain =
            serde_json::from_str(&fill(&F.toolchain.to_string(), &values)).unwrap();
        let mut recipe: Value =
            serde_json::from_str(&fill(&F.recipe.to_string(), &values)).unwrap();
        adjust(&mut recipe);
        Plan::new("tool", "Tool", &recipe.to_string(), &toolchain, &F.platform).unwrap()
    }
}

fn installer(installs: &Path) -> Installer {
    let mut vars: Vec<(OsString, OsString)> = F
        .environment
        .host
        .iter()
        .map(|(k, v)| (k.into(), v.into()))
        .collect();
    vars.extend(std::env::var_os("PATH").map(|p| ("PATH".into(), p)));
    Installer::new(
        installs,
        &Settings::defaults(),
        HostEnvironment::from_vars(vars),
    )
}

fn set_env(recipe: &mut Value, name: &str, value: &str) {
    recipe["environment"]["set"][name] = Value::String(value.to_owned());
}

fn root_fill(text: &str, installed: &Installed) -> String {
    fill(text, &[("root", installed.dir().to_str().unwrap())])
}

#[tokio::test]
async fn an_install_is_built_verified_and_reused() {
    let server = server().await;
    let installs = tempfile::tempdir().unwrap();
    let installer = installer(installs.path());
    let plan = server.plan(|_| {});
    assert!(
        installer
            .locate(&plan)
            .unwrap_err()
            .to_string()
            .contains(message("not_installed"))
    );
    let (progress, mut steps) = ProgressSink::channel();
    let installed = installer.ensure(&plan, &progress).await.unwrap();
    assert_eq!(installed.dir(), plan.dir(installs.path()));
    assert_eq!(plan.versions().unwrap(), F.expected.versions);
    assert!(steps.try_recv().is_ok(), "progress is reported");
    let dir = installed.dir();
    let kept: Vec<String> = std::fs::read_dir(dir.join("extra"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(kept, F.expected.kept);
    assert_eq!(
        std::fs::read_to_string(dir.join("COMMIT")).unwrap(),
        F.expected.commit_file
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("stamp.json")).unwrap(),
        F.expected.stamp_file
    );
    assert!(!dir.join(&TOOLCHAIN.layout.downloads).exists());
    assert!(!dir.join("scratch").exists());
    assert!(dir.join(&TOOLCHAIN.layout.marker).is_file());
    assert_eq!(server.served(), F.expected.downloads);

    let again = installer
        .ensure(&plan, &ProgressSink::discard())
        .await
        .unwrap();
    assert_eq!(again.dir(), dir);
    assert_eq!(server.served(), F.expected.downloads);
    assert_eq!(
        installer
            .locate(&plan)
            .unwrap()
            .fill("{TOOL}", &[])
            .unwrap(),
        root_fill("{root}/tool", &installed)
    );
}

#[tokio::test]
async fn install_commands_get_only_the_allowed_environment() {
    let server = server().await;
    let installs = tempfile::tempdir().unwrap();
    let installer = installer(installs.path());
    let plan = server.plan(|_| {});
    let installed = installer
        .ensure(&plan, &ProgressSink::discard())
        .await
        .unwrap();
    let dump = std::fs::read_to_string(installed.dir().join("out")).unwrap();
    let vars: BTreeMap<&str, &str> = dump.lines().filter_map(|l| l.split_once('=')).collect();
    for name in &F.environment.present {
        assert!(vars.contains_key(name.as_str()), "{name} is passed");
    }
    for name in &F.environment.absent {
        assert!(!vars.contains_key(name.as_str()), "{name} is not passed");
    }
    assert_eq!(
        vars["HOME"],
        root_fill(&F.environment.home, &installed).as_str()
    );
    let first = std::env::split_paths(vars["PATH"]).next().unwrap();
    assert_eq!(
        first,
        PathBuf::from(root_fill(&F.environment.path_first, &installed))
    );
}

#[tokio::test]
async fn a_hash_mismatch_installs_nothing() {
    let server = server().await;
    let installs = tempfile::tempdir().unwrap();
    let installer = installer(installs.path());
    let plan = server.plan(|recipe| {
        recipe["archives"]["extra"]["sha256"] = Value::String(F.wrong_sha.clone());
    });
    let error = installer
        .ensure(&plan, &ProgressSink::discard())
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains(message("mismatch")),
        "{error:#}"
    );
    assert!(!plan.dir(installs.path()).exists());
    assert!(installer.locate(&plan).is_err());
}

/// A download over its limit fails; the packaged limit lets a small one through.
#[tokio::test]
async fn a_download_over_its_limit_fails() {
    let server = server().await;
    let dir = tempfile::tempdir().unwrap();
    let mut installer = installer(dir.path());
    let url = format!("{}/extra.tar.gz", server.url);
    let file = dir.path().join("extra");
    app::Machine::download(&installer, "extra", &url, &file)
        .await
        .unwrap();
    let size = file.metadata().unwrap().len();
    installer.settings.max_app_bytes = size;
    app::Machine::download(&installer, "extra", &url, &file)
        .await
        .unwrap();
    installer.settings.max_app_bytes = size - 1;
    let error = app::Machine::download(&installer, "extra", &url, &file)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains(message("too_large")), "{error}");
}

/// A cleanup command is waited for and its failure told; one that does not end in time is killed.
#[test]
fn a_cleanup_command_is_waited_for_and_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let mut installer = installer(dir.path());
    let pid = dir.path().join("pid");
    let run = |installer: &Installer, script: &str| {
        let script = fill(script, &[("pid", pid.to_str().unwrap())]);
        app::Machine::run_now(installer, &["/bin/sh", "-c", &script].map(str::to_owned))
    };
    let case = &F.cleanup;
    run(&installer, &case.ends).unwrap();
    assert!(pid.is_file());
    run(&installer, &case.fails).unwrap_err();

    installer.settings.cleanup_timeout = Duration::from_millis(case.limit_ms);
    run(&installer, &case.endless).unwrap_err();
    let group: u32 = (std::fs::read_to_string(&pid).unwrap().trim())
        .parse()
        .unwrap();
    let deadline = std::time::Instant::now() + TIMING.timeout();
    while crate::runtime::process::group_alive(group) {
        assert!(std::time::Instant::now() < deadline, "it still runs");
        std::thread::sleep(TIMING.poll());
    }
}

/// An install whose checks pass but which no longer runs is built again.
#[tokio::test]
async fn an_install_that_no_longer_runs_is_rebuilt() {
    use std::os::unix::fs::PermissionsExt as _;

    let server = server().await;
    let installs = tempfile::tempdir().unwrap();
    let installer = installer(installs.path());
    let plan = server.plan(|_| {});
    let progress = ProgressSink::discard();
    let installed = installer.ensure(&plan, &progress).await.unwrap();
    let tool = installed.dir().join("tool/bin/tool");
    let whole = std::fs::read(&tool).unwrap();
    std::fs::write(&tool, "").unwrap();
    let mode = u32::from_str_radix(&F.executable_mode, 8).unwrap();
    std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(mode)).unwrap();
    installer.locate(&plan).unwrap();
    installer.ensure(&plan, &progress).await.unwrap();
    assert_eq!(std::fs::read(&tool).unwrap(), whole);
    assert_eq!(server.served(), 2 * F.expected.downloads);
}

#[tokio::test]
async fn an_interrupted_or_failed_install_is_rebuilt() {
    let server = server().await;
    let installs = tempfile::tempdir().unwrap();
    let installer = installer(installs.path());

    let failing = server.plan(|recipe| {
        set_env(recipe, &F.failing_mode.variable, &F.failing_mode.value);
    });
    let error = installer
        .ensure(&failing, &ProgressSink::discard())
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains(&F.failing_mode.says),
        "{error:#}"
    );
    assert!(!failing.dir(installs.path()).exists());

    // A folder without its marker, as a crash mid-install leaves it.
    let plan = server.plan(|_| {});
    let dir = plan.dir(installs.path());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(&F.stray), "").unwrap();
    assert!(
        installer
            .locate(&plan)
            .unwrap_err()
            .to_string()
            .contains(message("incomplete"))
    );
    installer
        .ensure(&plan, &ProgressSink::discard())
        .await
        .unwrap();
    assert!(!dir.join(&F.stray).exists());
    installer.locate(&plan).unwrap();
}

#[tokio::test]
async fn a_new_identity_installs_beside_the_others() {
    let server = server().await;
    let installs = tempfile::tempdir().unwrap();
    let installer = installer(installs.path());
    let first = server.plan(|_| {});
    let sibling = installer
        .ensure(&first, &ProgressSink::discard())
        .await
        .unwrap();
    std::fs::write(sibling.dir().join(&F.stray), "").unwrap();
    let second = server.plan(|recipe| {
        recipe["inputs"]["VERSION"] = Value::String(F.changed_version.clone());
    });
    assert_ne!(first.identity(), second.identity());
    assert_ne!(first.dir(installs.path()), second.dir(installs.path()));
    installer
        .ensure(&second, &ProgressSink::discard())
        .await
        .unwrap();
    assert_eq!(second.versions().unwrap()["tool"], F.changed_version);
    installer.locate(&second).unwrap();
    installer.locate(&first).unwrap();
    let served = server.served();
    installer
        .ensure(&first, &ProgressSink::discard())
        .await
        .unwrap();
    assert_eq!(server.served(), served, "the first install is reused");
    assert!(sibling.dir().join(&F.stray).exists());
}

#[tokio::test]
async fn a_changed_install_is_refused_before_activation() {
    use std::os::unix::fs::PermissionsExt as _;

    let server = server().await;
    let installs = tempfile::tempdir().unwrap();
    let installer = installer(installs.path());
    let plan = server.plan(|_| {});
    let installed = installer
        .ensure(&plan, &ProgressSink::discard())
        .await
        .unwrap();
    let dir = installed.dir().to_path_buf();

    std::fs::write(dir.join("COMMIT"), &F.changed_commit).unwrap();
    let error = installer.locate(&plan).unwrap_err().to_string();
    assert!(error.contains(message("pins")), "{error}");
    installer
        .ensure(&plan, &ProgressSink::discard())
        .await
        .unwrap();

    let stamp = F
        .expected
        .stamp_file
        .replace(&F.expected.versions["tool"], &F.changed_version);
    std::fs::write(dir.join("stamp.json"), stamp).unwrap();
    let error = installer.locate(&plan).unwrap_err().to_string();
    assert!(error.contains(message("pins")), "{error}");

    installer
        .ensure(&plan, &ProgressSink::discard())
        .await
        .unwrap();
    let plain = std::fs::Permissions::from_mode(crate::contracts::FILES.private_mode);
    std::fs::set_permissions(dir.join("tool/bin/tool"), plain).unwrap();
    let error = installer.locate(&plan).unwrap_err().to_string();
    assert!(error.contains(message("not_executable")), "{error}");
    installer
        .ensure(&plan, &ProgressSink::discard())
        .await
        .unwrap();
    std::fs::remove_file(dir.join("extra/kept.txt")).unwrap();
    let error = installer.locate(&plan).unwrap_err().to_string();
    assert!(error.contains(message("missing")), "{error}");

    installer
        .ensure(&plan, &ProgressSink::discard())
        .await
        .unwrap();
    let other = server.plan(|recipe| {
        recipe["inputs"]["COMMIT"] = Value::String(F.changed_commit.clone());
    });
    let other_dir = other.dir(installs.path());
    std::fs::create_dir_all(&other_dir).unwrap();
    std::fs::copy(
        dir.join(&TOOLCHAIN.layout.marker),
        other_dir.join(&TOOLCHAIN.layout.marker),
    )
    .unwrap();
    let error = installer.locate(&other).unwrap_err().to_string();
    assert!(error.contains(message("other")), "{error}");
}

#[tokio::test]
async fn a_version_below_the_minimum_is_refused() {
    let server = server().await;
    let installs = tempfile::tempdir().unwrap();
    let installer = installer(installs.path());
    let plan = server.plan(|recipe| {
        set_env(recipe, &F.tool_version_variable, &F.low_tool_version);
    });
    let error = installer
        .ensure(&plan, &ProgressSink::discard())
        .await
        .unwrap_err();
    assert!(
        format!("{error:#}").contains(message("minimum")),
        "{error:#}"
    );
    assert!(!plan.dir(installs.path()).exists());
}

#[tokio::test]
async fn two_hosts_installing_at_once_build_once() {
    let server = server().await;
    let installs = tempfile::tempdir().unwrap();
    let first = installer(installs.path());
    let second = installer(installs.path());
    let plan = server.plan(|_| {});
    let progress = ProgressSink::discard();
    let (a, b) = tokio::join!(
        first.ensure(&plan, &progress),
        second.ensure(&plan, &progress)
    );
    assert_eq!(a.unwrap().dir(), b.unwrap().dir());
    assert_eq!(server.served(), F.expected.downloads);
}

#[test]
fn versions_compare_part_by_part() {
    for case in &F.versions {
        assert_eq!(
            version_at_least(&case.found, &case.minimum).unwrap(),
            case.ok,
            "{} >= {}",
            case.found,
            case.minimum
        );
    }
}

#[test]
fn the_packaged_recipes_resolve_on_every_listed_platform() {
    let cases = [
        (RuntimeKind::Pi, &F.packaged.pi),
        (RuntimeKind::Hermes, &F.packaged.hermes),
    ];
    let root = tempfile::tempdir().unwrap();
    for (kind, case) in cases {
        let text = recipe(kind);
        let mut identities = Vec::new();
        for platform in TOOLCHAIN.platforms.keys() {
            let plan = Plan::new(
                kind.as_str(),
                kind.display_name(),
                text,
                &TOOLCHAIN,
                platform,
            )
            .unwrap();
            let values = plan.values(root.path()).unwrap();
            assert_eq!(versions(&plan, &values).unwrap(), case.versions);
            for step in &plan.recipe.steps {
                if let Step::Unpack { unpack, .. } = step {
                    values.fill(&plan.archives[unpack].0).unwrap();
                }
            }
            identities.push(plan.identity().to_owned());
        }
        identities.dedup();
        assert_eq!(identities.len(), TOOLCHAIN.platforms.len(), "{kind:?}");
        let error = Plan::new(
            kind.as_str(),
            kind.display_name(),
            text,
            &TOOLCHAIN,
            &F.packaged.unknown_platform,
        )
        .unwrap_err();
        assert!(error.to_string().contains(message("unsupported")));
    }
}

#[test]
fn every_packaged_step_has_a_short_name() {
    let root = tempfile::tempdir().unwrap();
    let names = |kind: RuntimeKind| -> Vec<String> {
        let platform = TOOLCHAIN.platforms.keys().next().unwrap();
        let plan = Plan::new(
            kind.as_str(),
            kind.display_name(),
            recipe(kind),
            &TOOLCHAIN,
            platform,
        )
        .unwrap();
        let values = plan.values(root.path()).unwrap();
        plan.recipe
            .steps
            .iter()
            .map(|step| step.name(&values).unwrap())
            .collect()
    };
    assert_eq!(
        names(RuntimeKind::Pi),
        [
            "unpack node",
            "npm install",
            "unpack pi-acp",
            "npm ci",
            "npm run",
            "npm ci",
            "trim pi-acp",
            "write COMMIT",
            "remove scratch",
        ]
    );
    for name in names(RuntimeKind::Hermes) {
        assert!((1..=2).contains(&name.split(' ').count()), "{name}");
    }
}
