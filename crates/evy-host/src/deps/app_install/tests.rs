//! The app install with a machine that records what it is asked and moves files instead of
//! downloading, attaching, checking or copying anything.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde_json::Value;

use evy_test_support::timing::TIMING;
use evy_test_support::waits;

use super::*;
use crate::config::Settings;
use crate::process_group::group_alive;
use crate::process_group::tests::{ROUNDS, chain, often};
use crate::runtime::browser::macos_app;

/// `config/fixtures/host/app_install.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fixture {
    image: String,
    too_large: String,
    cleanup: Cleanup,
}

/// Scripts that write their process id to `{pid}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Cleanup {
    ends: String,
    fails: String,
    endless: String,
    /// Longer than `endless` takes to write it, however busy the machine.
    limit_ms: u64,
}

static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../../config/fixtures/host/app_install.json"
    ))
    .unwrap()
});

const ORDER: [&str; 6] = [
    "download",
    "attach",
    "check_image",
    "copy",
    "check_copy",
    "detach",
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Trouble {
    Fails,
    Hangs,
    /// An empty folder appears at the destination meanwhile.
    Intrudes,
    /// What it makes is a link.
    Links,
}

#[derive(Clone)]
struct Fake {
    bench: Arc<Bench>,
}

struct Bench {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    asked: Mutex<Vec<String>>,
    trouble: Mutex<Option<(String, Trouble)>>,
    /// Set to a channel: detaching waits until its sender is dropped.
    detaching: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
}

impl Fake {
    fn new() -> Fake {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let fake = Fake {
            bench: Arc::new(Bench {
                _tmp: tmp,
                root,
                asked: Mutex::default(),
                trouble: Mutex::default(),
                detaching: Mutex::default(),
            }),
        };
        std::fs::create_dir_all(fake.installs()).unwrap();
        fake
    }

    fn failing(step: &str, trouble: Trouble) -> Fake {
        let fake = Fake::new();
        *fake.bench.trouble.lock().unwrap() = Some((step.to_owned(), trouble));
        fake
    }

    fn work(&self) -> PathBuf {
        self.installs().join(&macos_app().files.work)
    }

    fn mount(&self) -> PathBuf {
        self.work().join(&macos_app().files.mount)
    }

    fn installs(&self) -> PathBuf {
        self.bench.root.join("installs")
    }

    fn destination(&self) -> PathBuf {
        let home = self.bench.root.to_str().unwrap();
        fill(&macos_app().destination, &[("home", home)]).into()
    }

    fn staging(&self) -> PathBuf {
        let mut id = sha256_hex(self.installs().to_str().unwrap().as_bytes());
        id.truncate(macos_app().files.id_chars);
        let name = fill(&macos_app().files.staging, &[("id", &id)]);
        self.destination().with_file_name(name)
    }

    fn step(&self, argv: &[String]) -> &'static str {
        let recipe = macos_app();
        let values = [
            ("image", self.work().join(&recipe.files.image)),
            ("mount", self.mount()),
            ("app", self.mount().join(&recipe.app)),
            ("staged", self.staging().join(&recipe.app)),
            ("requirement", PathBuf::from(&recipe.requirement)),
        ];
        let values = values.each_ref().map(|(n, v)| (*n, v.to_str().unwrap()));
        let c = &recipe.commands;
        [
            ("attach", &c.attach),
            ("check_image", &c.check_image),
            ("copy", &c.copy),
            ("check_copy", &c.check_copy),
            ("detach", &c.detach),
        ]
        .into_iter()
        .find(|(_, command)| command.iter().map(|a| fill(a, &values)).eq(argv.to_vec()))
        .map_or_else(|| panic!("not a step: {argv:?}"), |(name, _)| name)
    }

    fn asked(&self) -> Vec<String> {
        self.bench.asked.lock().unwrap().clone()
    }

    async fn ask(&self, step: &str) -> Result<()> {
        self.bench.asked.lock().unwrap().push(step.to_owned());
        let trouble = self.bench.trouble.lock().unwrap().clone();
        match trouble {
            Some((at, Trouble::Fails)) if at == step => bail!("{step} went wrong"),
            Some((at, Trouble::Hangs)) if at == step => std::future::pending().await,
            Some((at, Trouble::Intrudes)) if at == step => {
                std::fs::create_dir_all(self.destination())?;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    async fn install(&self) -> Result<()> {
        self.install_telling(&ProgressSink::discard()).await
    }

    async fn install_telling(&self, progress: &ProgressSink) -> Result<()> {
        let (folder, destination) = (self.installs(), self.destination());
        install(self, &folder, macos_app(), "Chrome", &destination, progress).await
    }

    fn writable(&self, writable: bool) {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = if writable { FILES.private_dir_mode } else { 0 };
        let mode = std::fs::Permissions::from_mode(mode | FILES.executable_bits);
        std::fs::set_permissions(self.installs(), mode).unwrap();
    }

    fn lock_is_free(&self) -> bool {
        let lock = self.installs().join(&macos_app().files.lock);
        std::fs::File::open(lock).unwrap().try_lock().is_ok()
    }

    async fn until_asked(&self, step: &str) {
        while self.asked().last().is_none_or(|asked| asked != step) {
            tokio::task::yield_now().await;
        }
    }

    fn assert_nothing_left(&self) {
        assert!(!self.work().exists(), "the work folder");
        assert!(!self.staging().exists(), "the staging folder");
    }

    fn app_file(&self, app: &Path) -> PathBuf {
        app.join("Contents/Info.plist")
    }
}

#[async_trait]
impl Machine for Fake {
    async fn download(&self, _name: &str, url: &str, file: &Path, told: &Told<'_>) -> Result<()> {
        assert_eq!(url, macos_app().url);
        told(40);
        self.ask("download").await?;
        std::fs::write(file, "image")?;
        Ok(())
    }

    async fn run(&self, argv: &[String]) -> Result<()> {
        let step = self.step(argv);
        self.ask(step).await?;
        let links = matches!(
            &*self.bench.trouble.lock().unwrap(),
            Some((at, Trouble::Links)) if *at == step
        );
        let write = |app: &Path| {
            if links {
                return std::os::unix::fs::symlink(&self.bench.root, app).unwrap();
            }
            let file = self.app_file(app);
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "new").unwrap();
        };
        match step {
            "attach" => write(&self.mount().join(&macos_app().app)),
            "copy" => write(&self.staging().join(&macos_app().app)),
            _ => {}
        }
        Ok(())
    }

    fn run_now(&self, argv: &[String]) -> Result<()> {
        let step = self.step(argv).to_owned();
        self.bench.asked.lock().unwrap().push(step.clone());
        if let Some(held) = self.bench.detaching.lock().unwrap().take() {
            held.recv().expect_err("its sender is only ever dropped");
        }
        if self.bench.trouble.lock().unwrap().as_ref() == Some(&(step, Trouble::Fails)) {
            // An attached image keeps its folder from being removed.
            self.writable(false);
            bail!("detach went wrong");
        }
        Ok(())
    }
}

#[tokio::test]
async fn an_app_is_checked_copied_and_published() {
    let fake = Fake::new();
    let (progress, mut told) = ProgressSink::channel();
    fake.install_telling(&progress).await.unwrap();
    assert_eq!(fake.asked(), ORDER);
    let steps = &macos_app().progress;
    let part = fill(&steps.download_part, &[("percent", "40")]);
    for step in [&steps.download, &part, &steps.check, &steps.copy] {
        assert_eq!(told.try_recv().as_ref(), Ok(step));
    }
    assert!(told.is_empty());
    assert!(fake.app_file(&fake.destination()).is_file());
    fake.assert_nothing_left();
}

#[tokio::test]
async fn a_failed_step_ends_the_install_and_cleans_up() {
    for (index, step) in ORDER.iter().enumerate().take(ORDER.len() - 1) {
        let fake = Fake::failing(step, Trouble::Fails);
        let error = fake.install().await.unwrap_err();
        assert!(format!("{error:#}").contains(step), "{error:#}");
        assert_eq!(fake.asked(), [&ORDER[..=index], &["detach"]].concat());
        assert!(!fake.destination().exists(), "{step}");
        fake.assert_nothing_left();
    }
}

#[tokio::test]
async fn a_dropped_install_cleans_up() {
    for step in ["download", "attach", "copy"] {
        let fake = Fake::failing(step, Trouble::Hangs);
        tokio::select! {
            _ = fake.install() => panic!("{step} never ends"),
            () = fake.until_asked(step) => {}
        }
        assert_eq!(fake.asked().last().unwrap(), "detach");
        assert!(!fake.destination().exists());
        fake.assert_nothing_left();
    }
}

#[tokio::test]
async fn what_a_killed_install_left_is_cleared_by_the_next() {
    for app_is_there in [false, true] {
        let fake = Fake::new();
        std::fs::create_dir_all(fake.mount().join("stray")).unwrap();
        std::fs::create_dir_all(fake.staging().join("stray")).unwrap();
        if app_is_there {
            std::fs::create_dir_all(fake.destination()).unwrap();
        }
        fake.install().await.unwrap();
        let then = if app_is_there { &[][..] } else { &ORDER };
        assert_eq!(fake.asked(), [&["detach"], then].concat());
        fake.assert_nothing_left();
    }
}

#[tokio::test]
async fn a_dropped_install_keeps_the_lock_while_it_clears() {
    let fake = Fake::new();
    std::fs::create_dir_all(fake.mount()).unwrap();
    let (held, wait) = std::sync::mpsc::channel();
    *fake.bench.detaching.lock().unwrap() = Some(wait);
    tokio::select! {
        _ = fake.install() => panic!("detaching never ends"),
        () = fake.until_asked("detach") => {}
    }
    assert!(!fake.lock_is_free());
    drop(held);
    waits::until("the lock to be free", TIMING.timeout(), || {
        fake.lock_is_free()
    })
    .await;
    fake.assert_nothing_left();
}

#[tokio::test]
async fn what_cannot_be_cleaned_up_is_an_error() {
    let fake = Fake::failing("detach", Trouble::Fails);
    for _ in 0..2 {
        let error = fake.install().await.unwrap_err();
        fake.writable(true);
        assert!(
            format!("{error:#}").contains("detach went wrong"),
            "{error:#}"
        );
        assert!(fake.app_file(&fake.destination()).is_file());
        assert!(fake.work().exists());
        std::fs::create_dir_all(fake.mount()).unwrap();
    }
    *fake.bench.trouble.lock().unwrap() = None;
    fake.install().await.unwrap();
    fake.assert_nothing_left();
}

#[tokio::test]
async fn a_link_is_never_installed_through() {
    let refused = |fake: Fake, link: PathBuf| async move {
        let error = fake.install().await.unwrap_err();
        let text = fill(
            &macos_app().linked,
            &[("destination", link.to_str().unwrap())],
        );
        assert!(format!("{error:#}").contains(&text), "{error:#}");
        assert!(fake.installs().is_dir());
    };
    for place in [Fake::work, Fake::staging, Fake::destination] {
        let fake = Fake::new();
        let link = place(&fake);
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(&fake.bench.root, &link).unwrap();
        refused(fake.clone(), link.clone()).await;
        assert!(link.is_symlink());
        assert!(fake.asked().is_empty());
    }
    for step in ["attach", "copy"] {
        let fake = Fake::failing(step, Trouble::Links);
        let folder = if step == "attach" {
            fake.mount()
        } else {
            fake.staging()
        };
        let link = folder.join(&macos_app().app);
        refused(fake.clone(), link).await;
        assert!(!fake.destination().exists());
        fake.assert_nothing_left();
    }
}

#[tokio::test]
async fn an_app_at_the_destination_is_never_replaced() {
    let fake = Fake::new();
    let file = fake.app_file(&fake.destination());
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, "theirs").unwrap();
    fake.install().await.unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "theirs");
    assert!(fake.asked().is_empty());

    let fake = Fake::failing("check_copy", Trouble::Intrudes);
    fake.install().await.unwrap();
    let mut kept = std::fs::read_dir(fake.destination()).unwrap();
    assert!(kept.next().is_none());
    fake.assert_nothing_left();
}

fn installer(folder: &Path, settings: InstallSettings) -> AppInstaller {
    let host = HostEnvironment::from_vars([("PATH".into(), "/usr/bin:/bin".into())]);
    AppInstaller::new(folder.to_owned(), settings, host)
}

#[tokio::test]
async fn a_download_over_its_limit_fails() {
    let image = FX.image.as_str();
    let loopback = Settings::defaults().host().tool_bind().ip();
    let listener = tokio::net::TcpListener::bind((loopback, 0)).await.unwrap();
    let url = format!("http://{}/", listener.local_addr().unwrap());
    let site = axum::Router::new().fallback(move || async move { image });
    tokio::spawn(async move { axum::serve(listener, site).await.unwrap() });

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("image.dmg");
    let mut settings = *Settings::defaults().install();
    settings.max_app_bytes = u64::try_from(image.len()).unwrap();
    let local = |settings| AppInstaller {
        transport: Transport::Plain,
        ..installer(dir.path(), settings)
    };
    // However long it takes, while something arrives.
    settings.step_timeout = Duration::ZERO;
    let whole = local(settings);
    let last = AtomicU64::new(0);
    let told = |percent| last.store(percent, Ordering::SeqCst);
    (whole.download("Chrome", &url, &file, &told).await).unwrap();
    assert_eq!(std::fs::read_to_string(&file).unwrap(), image);
    assert_eq!(last.into_inner(), 100);

    settings.max_app_bytes -= 1;
    let smaller = local(settings);
    let ignore = |_| ();
    let error = (smaller.download("Chrome", &url, &file, &ignore).await).unwrap_err();
    assert!(error.to_string().contains(&FX.too_large), "{error:#}");

    let real = installer(dir.path(), settings);
    let error = (real.download("Chrome", &url, &file, &ignore).await).unwrap_err();
    assert!(
        format!("{error:#}").contains("URL scheme is not allowed"),
        "{error:#}"
    );
}

#[test]
fn a_cleanup_command_is_waited_for_and_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let pid = dir.path().join("pid");
    let run = |settings: InstallSettings, script: &str| {
        let script = fill(script, &[("pid", pid.to_str().unwrap())]);
        installer(dir.path(), settings).run_now(&["/bin/sh", "-c", &script].map(str::to_owned))
    };
    let mut settings = *Settings::defaults().install();
    run(settings, &FX.cleanup.ends).unwrap();
    assert!(pid.is_file());
    run(settings, &FX.cleanup.fails).unwrap_err();

    settings.cleanup_timeout = Duration::from_millis(FX.cleanup.limit_ms);
    run(settings, &FX.cleanup.endless).unwrap_err();
    let group = evy_test_support::processes::read_pid_file(&pid);
    assert!(!group_alive(group), "it still runs");

    settings.cleanup_timeout /= 4;
    settings.cleanup_poll = often();
    for _ in 0..ROUNDS {
        let (folder, script) = chain();
        run(settings, &script).unwrap_err();
        let group = evy_test_support::processes::read_pid_file(&folder.path().join("pid"));
        assert!(!group_alive(group), "what it started still runs");
    }
}

#[test]
fn a_recipe_that_could_not_be_trusted_is_refused() {
    let all: Value =
        serde_json::from_str(include_str!("../../../../../config/runtimes/browser.json")).unwrap();
    let recipe = &all["app_install"]["macos"]["app"];
    let load = |recipe: &Value| {
        serde_json::from_value::<AppRecipe>(recipe.clone())
            .unwrap()
            .validate()
    };
    load(recipe).unwrap();
    let mut plain = recipe.clone();
    plain["url"] = Value::from(recipe["url"].as_str().unwrap().replace("https", "http"));
    assert!(load(&plain).is_err());
    let mut found = recipe.clone();
    found["commands"]["copy"][0] = Value::from("ditto");
    assert!(load(&found).is_err());
    for check in ["check_image", "check_copy"] {
        let mut unchecked = recipe.clone();
        unchecked["commands"][check] = recipe["commands"]["copy"].clone();
        assert!(load(&unchecked).is_err(), "{check}");
    }
}
