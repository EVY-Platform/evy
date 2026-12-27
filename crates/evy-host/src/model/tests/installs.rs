//! What the manager does about an Ollama that does not answer: finds it, installs it, or waits.

use anyhow::{anyhow, bail};
use evy_contracts::installs::Source;
use evy_contracts::messages::HoldReason;
use evy_contracts::os::Os;

use evy_test_support::faults::{self, Write, WriteFault};

use super::*;
use crate::api::StartPart;
use crate::config::InstallSettings;
use crate::deps::elevate::Refused;
use crate::deps::installs::Look;
use crate::deps::installs::{InstallHolds, InstallLock, Installs};
use crate::deps::manager::ToolManager;
use crate::deps::provider::Provider;
use crate::deps::system::computer::Computer;
use crate::deps::system::{NamedProgram, Place, SystemSpec, SystemTool};
use crate::disk::write_atomic_executable;

pub(super) fn store(dir: &Path) -> Store {
    Store::open(&DataLayout::new(dir).db(), &defaults().engine().store).unwrap()
}

/// Who installed the server, as the host in `dir` saved it.
fn saved_source(dir: &Path) -> Option<Source> {
    let saved = store(dir).installed_program("ollama").unwrap();
    saved.map(|program| program.source)
}

fn server_tool(provider: Arc<dyn Provider>, dir: &Path, settings: &InstallSettings) -> ServerTool {
    let registry = deps::registry().unwrap();
    let name = registry.chosen(Purpose::ModelServer).unwrap();
    let holds = InstallHolds::default();
    ServerTool {
        name,
        lock: InstallLock::new(dir.join("install.lock"), settings),
        installs: Installs::new(
            (name, registry.label(name).unwrap()),
            provider,
            settings,
            &holds,
        ),
        holds,
        store: Arc::new(store(dir)),
        failures: Arc::default(),
        owner: HostEnvironment::from_vars([]),
    }
}

/// The manager of a host in `dir` that finds Ollama only as `named` or in `dir`, on a computer without
/// any program an install needs.
pub(super) fn manager(config: OllamaConfig, dir: &Path, named: Option<PathBuf>) -> OllamaManager {
    let place = Place {
        os: Os::current().unwrap(),
        root: Some(dir.join("computer")),
        data: dir.join("data"),
        work: dir.join("work"),
        kept: dir.join("kept"),
        named: named.map(|program| NamedProgram {
            variable: "EVY_OLLAMA".to_owned(),
            program,
        }),
        search_path: vec![dir.to_owned()],
        values: config.install_values(),
        settings: *defaults().install(),
        host: HostEnvironment::from_vars([]),
    };
    let spec = deps::registry().unwrap().spec("ollama").unwrap();
    let spec = Arc::new(SystemSpec::load(spec).unwrap());
    let provider = Arc::new(SystemTool::new("ollama", spec, place));
    let tool = server_tool(provider, dir, defaults().install());
    OllamaManager::new(config, tool)
}

/// Says no program is there and fails every install with `error`, and counts both.
#[derive(Debug)]
struct NoProgram {
    looked: AtomicUsize,
    installs: AtomicUsize,
    error: fn() -> anyhow::Error,
}

impl NoProgram {
    fn new(error: fn() -> anyhow::Error) -> Arc<NoProgram> {
        Arc::new(NoProgram {
            looked: AtomicUsize::new(0),
            installs: AtomicUsize::new(0),
            error,
        })
    }

    fn counts(&self) -> (usize, usize) {
        let count = |n: &AtomicUsize| n.load(Ordering::SeqCst);
        (count(&self.looked), count(&self.installs))
    }
}

#[async_trait]
impl Provider for NoProgram {
    async fn locate(&self, _needs: &[PathBuf]) -> Result<Option<Resolved>> {
        self.looked.fetch_add(1, Ordering::SeqCst);
        Ok(None)
    }

    async fn observe(&self, needs: &[PathBuf]) -> Result<Option<Resolved>> {
        self.locate(needs).await
    }

    async fn install(&self, _needs: &[PathBuf], _progress: &ProgressSink) -> Result<Resolved> {
        self.installs.fetch_add(1, Ordering::SeqCst);
        Err((self.error)())
    }

    async fn condemn(&self, _program: &Resolved) -> Result<()> {
        bail!("nothing is condemned here")
    }
}

fn stopped() -> anyhow::Error {
    anyhow!("connection reset").context("the download stopped")
}

fn closed() -> anyhow::Error {
    Refused::Closed.into()
}

async fn failure(m: &OllamaManager) -> String {
    let s = wait_for(m, "Failed", |s| matches!(s.state, ModelState::Failed(_))).await;
    assert!(!s.managed);
    let ModelState::Failed(failure) = s.state else {
        unreachable!()
    };
    failure.text()
}

#[tokio::test]
async fn a_missing_ollama_is_installed_and_becomes_ready() {
    for os in Os::ALL {
        let computer = Computer::new(os).await;
        let fake = Fake {
            up_marker: Some(computer.up()),
            ..fake_with_model()
        };
        fake.up.store(false, Ordering::SeqCst);
        let endpoint = serve(Arc::new(fake)).await;
        let tmp = tempfile::tempdir().unwrap();
        let start = || {
            let tool = server_tool(Arc::new(computer.tool()), tmp.path(), defaults().install());
            let m = OllamaManager::new(test_config(&endpoint, tmp.path()), tool);
            m.start(LogSink::discard());
            m
        };
        let m = start();
        failure(&m).await;
        assert_eq!(m.program(), Program::Missing);
        let states = record_states(&m);
        let (sink, told) = steps();
        m.install_server(&sink).await.unwrap();
        assert!(!told.lock().unwrap().is_empty(), "its steps are told");
        let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
        assert_eq!(
            saved_source(tmp.path()),
            Some(Source::InstalledByEvy),
            "{os:?}"
        );
        assert!(!s.managed, "its own app or service runs it");
        assert!(s.version.is_some());
        m.shutdown().await;
        let states = states.lock().unwrap().clone();
        let installing = |s: &ModelState| matches!(s, ModelState::Installing { .. });
        assert!(states.iter().any(installing), "{states:?}");
        assert!(!states.contains(&ModelState::Starting), "{states:?}");

        // The next start finds its server, installs nothing and still knows whose it is.
        let m = start();
        let states = record_states(&m);
        wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
        assert_eq!(saved_source(tmp.path()), Some(Source::InstalledByEvy));
        m.shutdown().await;
        assert!(!states.lock().unwrap().iter().any(installing));
    }
}

#[tokio::test]
async fn a_running_server_is_used_without_looking_for_a_program() {
    let endpoint = serve(Arc::new(fake_with_model())).await;
    let tmp = tempfile::tempdir().unwrap();
    let provider = NoProgram::new(stopped);
    let tool = server_tool(provider.clone(), tmp.path(), defaults().install());
    let m = OllamaManager::new(test_config(&endpoint, tmp.path()), tool);
    m.start(LogSink::discard());
    wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    assert_eq!(saved_source(tmp.path()), None);
    // So a check that the server answers too late installs nothing over it.
    assert_eq!(m.program(), Program::Found);
    m.shutdown().await;
    assert_eq!(provider.counts(), (0, 0));
}

/// Another host installs Ollama, and its server answers before the lock is free.
#[tokio::test]
async fn a_host_that_waited_for_anothers_install_uses_its_server() {
    let fake = Arc::new(fake_with_model());
    fake.up.store(false, Ordering::SeqCst);
    let endpoint = serve(fake.clone()).await;
    let tmp = tempfile::tempdir().unwrap();
    let provider = NoProgram::new(stopped);
    let tool = server_tool(provider.clone(), tmp.path(), defaults().install());
    let held = tool.lock.hold(&ProgressSink::discard()).await.unwrap();
    let m = OllamaManager::new(test_config(&endpoint, tmp.path()), tool);
    let waits = |s: &ModelStatus| matches!(&s.state, ModelState::Installing { step } if step.contains("another EVY"));
    let others = async {
        wait_for(&m, "the wait for the other host", waits).await;
        fake.up.store(true, Ordering::SeqCst);
        drop(held);
    };
    let nobody = ProgressSink::discard();
    let (installed, ()) = tokio::join!(m.install_server(&nobody), others);
    installed.unwrap();
    m.start(LogSink::discard());
    wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    m.shutdown().await;
    assert_eq!(provider.counts(), (0, 0));
}

#[tokio::test]
async fn a_remote_address_installs_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let provider = NoProgram::new(stopped);
    let tool = server_tool(provider.clone(), tmp.path(), defaults().install());
    let remote = endpoint_at(&FX.fake_ollama.external_endpoint, dead_addr());
    let m = OllamaManager::new(test_config(&remote, tmp.path()), tool);
    m.start(LogSink::discard());
    let message = failure(&m).await;
    assert!(message.contains("unavailable"), "{message}");
    assert_eq!(saved_source(tmp.path()), None);
    m.shutdown().await;
    assert_eq!(provider.counts(), (0, 0));
}

/// A manager without a server and without a program, whose installs fail with `error`.
async fn without_a_program(
    error: fn() -> anyhow::Error,
    dir: &Path,
) -> (OllamaManager, Arc<Fake>, Arc<NoProgram>) {
    let fake = Arc::new(Fake::default());
    let endpoint = serve(fake.clone()).await;
    let provider = NoProgram::new(error);
    let tool = server_tool(provider.clone(), dir, defaults().install());
    let m = OllamaManager::new(test_config(&endpoint, dir), tool);
    m.start(LogSink::discard());
    failure(&m).await;
    (m, fake, provider)
}

#[tokio::test]
async fn the_manager_installs_nothing_by_itself() {
    let tmp = tempfile::tempdir().unwrap();
    let (m, fake, provider) = without_a_program(stopped, tmp.path()).await;
    let looks = || fake.version_calls.lock().unwrap().len();
    waits::never("another look for a server", || looks() > 1).await;
    // One that I start myself is found.
    *fake.tags.lock().unwrap() = vec![model_name()];
    *fake.ps.lock().unwrap() = no_models();
    fake.up.store(true, Ordering::SeqCst);
    wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    m.shutdown().await;
    assert_eq!(provider.counts().1, 0);
}

#[tokio::test]
async fn a_failed_install_says_why_and_is_not_begun_again_at_once() {
    let nobody = ProgressSink::discard();
    let next = "EVY can try again in 1 minute.";
    let by_me = "EVY does not try again until I say so.";
    let refused = Some(HoldReason::ClosedPrompt);
    let cases: [(fn() -> anyhow::Error, _, _, _); 2] = [
        (stopped, "the download stopped", next, None),
        (closed, "the password prompt was closed", by_me, refused),
    ];
    for (error, why, next, held) in cases {
        let tmp = tempfile::tempdir().unwrap();
        let (m, _, provider) = without_a_program(error, tmp.path()).await;
        // The second one ends at the hold of the first.
        for _ in 0..2 {
            let failed = m.install_server(&nobody).await.unwrap_err();
            let message = format!("Ollama could not be installed: {why}. {next}");
            assert_eq!(failed.message, message);
            assert_eq!(failed.held, held);
        }
        failure(&m).await;
        m.shutdown().await;
        assert_eq!(provider.counts().1, 1);
    }
}

/// The install worked, and its server does not answer in time: the program is EVY's, and is started
/// like any other.
#[tokio::test]
async fn an_installed_program_whose_server_stays_silent_is_started() {
    #[derive(Debug)]
    struct Silent(PathBuf);

    #[async_trait]
    impl Provider for Silent {
        async fn locate(&self, _needs: &[PathBuf]) -> Result<Option<Resolved>> {
            Ok(self.0.is_file().then(|| Resolved {
                tool: "ollama".to_owned(),
                program: self.0.clone(),
                version: None,
                source: Source::InstalledByEvy,
            }))
        }

        async fn observe(&self, needs: &[PathBuf]) -> Result<Option<Resolved>> {
            self.locate(needs).await
        }

        async fn install(&self, _needs: &[PathBuf], _progress: &ProgressSink) -> Result<Resolved> {
            fake_binary(self.0.parent().unwrap(), &FX.serve.tails.long);
            bail!("it did not start")
        }

        async fn condemn(&self, _program: &Resolved) -> Result<()> {
            bail!("nothing is condemned here")
        }
    }

    let tmp = tempfile::tempdir().unwrap();
    let fake = Fake {
        up_marker: Some(tmp.path().join(&FX.serve.spawned)),
        ..fake_with_model()
    };
    fake.up.store(false, Ordering::SeqCst);
    let endpoint = serve(Arc::new(fake)).await;
    let provider = Arc::new(Silent(tmp.path().join(&FX.serve.binary)));
    let tool = server_tool(provider, tmp.path(), defaults().install());
    let m = OllamaManager::new(test_config(&endpoint, tmp.path()), tool);
    m.start(LogSink::discard());
    failure(&m).await;
    let nobody = ProgressSink::discard();
    m.install_server(&nobody).await.unwrap_err();
    failure(&m).await;
    assert_eq!(m.program(), Program::Found);
    m.start_server(&nobody).await.unwrap();
    let s = wait_for(&m, "Ready", |s| s.state == ModelState::Ready).await;
    assert!(s.managed, "this host started it");
    assert_eq!(saved_source(tmp.path()), Some(Source::InstalledByEvy));
    m.shutdown().await;
}

/// The next poll would find the server and never save whose it is: the engine is told at once.
#[tokio::test]
async fn a_server_whose_program_cannot_be_saved_is_a_failure_of_the_store() {
    let computer = Computer::new(Os::Macos).await;
    let fake = Fake {
        up_marker: Some(computer.up()),
        ..fake_with_model()
    };
    fake.up.store(false, Ordering::SeqCst);
    let endpoint = serve(Arc::new(fake)).await;
    let tmp = tempfile::tempdir().unwrap();
    let tool = server_tool(Arc::new(computer.tool()), tmp.path(), defaults().install());
    let db = DataLayout::new(tmp.path()).db();
    let _fault = WriteFault::on(&db, "installed_programs", &[Write::Insert]);
    let m = OllamaManager::new(test_config(&endpoint, tmp.path()), tool);
    let (failures, mut told) = mpsc::unbounded_channel();
    m.report_to(failures);
    m.install_server(&ProgressSink::discard())
        .await
        .unwrap_err();
    let failure = tokio::time::timeout(TIMING.timeout(), told.recv()).await;
    let failure = failure.expect("no failure in time").unwrap();
    assert_eq!(failure.part, StartPart::ChatStore);
    assert_eq!(failure.path, Some(db));
    assert!(failure.error.contains(faults::MESSAGE), "{failure}");
    m.shutdown().await;
}

#[tokio::test]
async fn a_host_looks_for_programs_only_in_its_install_home() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let home = tmp.path().join("home");
    let mut config = HostConfig::new("host", &data, crate::runtime::browser::idle_target(&data));
    config.install_home = Some(home.clone());
    let store = Store::open(&config.layout().db(), &config.settings.engine().store).unwrap();
    let owner = HostEnvironment::from_vars([]);
    let m = OllamaManager::for_host(&config, &owner, Arc::new(store)).unwrap();
    assert_eq!(
        m.bound().tool.installs.look(&[]).await.unwrap(),
        Look::Missing
    );
    let program = home.join("usr/local/bin/ollama");
    write_atomic_executable(&program, b"").unwrap();
    let Look::Found(found) = m.bound().tool.installs.look(&[]).await.unwrap() else {
        panic!("not found");
    };
    assert_eq!(found.program, program);

    // The tools of the same host have it too, unless its server is elsewhere.
    let registry = deps::registry().unwrap();
    let remote = test_config(&FX.fake_ollama.external_endpoint, tmp.path());
    for (ollama, there) in [(&m.bound().config, true), (&remote, false)] {
        let values = ollama.local_install_values();
        let tools = ToolManager::for_host(registry, &config, &owner, values.as_deref()).unwrap();
        let looked = tools.look().await.unwrap();
        let server = looked.into_iter().find(|looked| looked.tool == "ollama");
        assert_eq!(server.is_some(), there);
        assert!(server.is_none_or(|server| server.program.unwrap().program == program));
        assert_eq!(tools.tools().iter().any(|tool| tool.serves_model), there);
    }
}
