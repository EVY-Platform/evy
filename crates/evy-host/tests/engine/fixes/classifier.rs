//! What EVY does for the classifier, on its real program: each start goes as a script says, and the
//! dependency manager puts what a test says where the library belongs.

use evy_host::api::{ClassifierStatus, StartRequest, StoreName};
use evy_host::deps::fake::FakeTool;
use evy_host::engine::classifier_script::{Script, Start};

use super::*;
use crate::approval_models::program::Hanging;
use crate::approval_models::real_library;
use crate::scripts::PROGRAM;
use crate::start::{Window, working_parts};

const CLASSIFIER: PartId = PartId::Classifier;
const NAME: &str = "the part that checks each step";

/// The folder of the classifier's library, and the tool that EVY installs into it.
pub(super) struct Library {
    pub(super) folder: tempfile::TempDir,
    pub(super) tool: Arc<FakeTool>,
}

impl Library {
    /// `content` stands where the library belongs.
    pub(super) fn new(content: Option<&str>) -> Library {
        let folder = tempfile::tempdir().unwrap();
        if let Some(content) = content {
            std::fs::write(folder.path().join(file()), content).unwrap();
        }
        let tool = library_tool();
        Library { folder, tool }
    }

    /// From now on an install puts the real library there.
    pub(super) fn is_published(&self) {
        let place = self.place();
        self.tool.on_install(move || put_real(&place));
    }

    fn place(&self) -> PathBuf {
        self.folder.path().join(file())
    }

    fn opts(&self, fixture: &HostFixture) -> Opts {
        Opts {
            classifier: TestClassifier::Packaged(self.folder.path().to_owned()),
            tools: Some(manager(fixture, &self.tool)),
            ..Opts::default()
        }
    }

    /// The window of an EVY that starts with [`Self::opts`].
    fn window(&self, fixture: &HostFixture) -> Window {
        let (dir, library) = (fixture.dir.clone(), self.folder.path().to_owned());
        let config = move || {
            let mut config = HostConfig::new(&FX.hosts.a, &dir, idle_target(&dir));
            config.classifier_library = Some(library.clone());
            config.classifier_program = Some(env!("CARGO_BIN_EXE_evy-classifier").into());
            Ok(config)
        };
        let (fakes, tools) = (fixture.fakes.clone(), manager(fixture, &self.tool));
        Window::with_parts(config, move |_| {
            let mut parts = working_parts(&fakes);
            parts.tools = Some(tools.clone());
            parts
        })
    }
}

/// The real library is at `place`, whatever was there.
fn put_real(place: &Path) {
    if place.exists() {
        std::fs::remove_file(place).unwrap();
    }
    std::os::unix::fs::symlink(real_library().join(file()), place).unwrap();
}

fn file() -> &'static str {
    Script::library_file().unwrap()
}

fn library_tool() -> Arc<FakeTool> {
    let tool = FakeTool::new("catboost");
    tool.publish("1.2.8");
    tool
}

fn manager(fixture: &HostFixture, tool: &Arc<FakeTool>) -> Arc<ToolManager> {
    let folder = fixture.dir.parent().unwrap();
    let manager = FakeTool::manager(folder, std::slice::from_ref(tool)).unwrap();
    Arc::new(manager)
}

/// A host whose classifier is not ready yet.
fn starts(fixture: &HostFixture, opts: Opts) -> Host {
    start::ran_before(fixture);
    Host::start(&fixture.dir, &fixture.fakes, opts)
}

fn trouble(reason: &str) -> String {
    format!("The part that checks each step is not working: {reason}")
}

fn fits() -> String {
    let fits = &texts().record.fits;
    fill(&texts().record.skipped, &[("reason", fits)])
}

/// The step that found it stopped does not run, and the next one is scored before it does.
#[tokio::test]
async fn a_stopped_classifier_is_started_again_and_the_task_carries_on() {
    let program = Hanging::new(&[Start::HangsLater, Start::HangsScoring, Start::Works]);
    let opts = program.opts(TIMING.timeout(), TIMING.short_timeout());
    let (fixture, mut host) = Box::pin(approval_host(opts)).await;
    let (chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let reply = hook.check("write", call("workspace_write")).await;
    assert!(denied(&reply, reason("paused")), "{reply}");
    let fixed = host.fixed().await.text;
    assert!(fixed.contains("works again"), "{fixed}");
    host.goes_on(&chat).await;
    host.nothing_ran(&fixture);
    assert_eq!(program.started().len(), 3);
    let hook = host.hook(host.snap().runtime.session_id.expect("a native session"));
    hook.run("again", call("workspace_write")).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;
    program.all_ended().await;
}

#[tokio::test]
async fn a_damaged_library_is_downloaded_again() {
    let library = Library::new(Some("not a library"));
    library.is_published();
    let fixture = HostFixture::new();
    let mut host = starts(&fixture, library.opts(&fixture));
    let did = named(&of_kind(FixKind::DownloadAgain).did, NAME);
    let name = "The part that checks each step";
    let fixed = fill(&texts().fixed, &[("did", &did), ("name", name)]);
    assert_eq!(host.fixed().await.text, fixed);
    assert_eq!(library.tool.installs(), 1);
    assert_eq!(host.snap().classifier, ClassifierStatus::Ready);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

/// Neither can a program that is not there or is of another build: only another EVY has a good one.
#[tokio::test]
async fn a_damaged_bundle_ends_at_tell_me_and_nothing_is_started_or_downloaded() {
    let tool = library_tool();
    let damaged = Hanging::new(&[Start::Damaged]);
    let absent = tempfile::tempdir().unwrap();
    let whole = damaged.opts(TIMING.timeout(), TIMING.timeout());
    let none = TestClassifier::AllFrom(absent.path().to_owned());
    std::fs::write(absent.path().join(file()), "never read").unwrap();
    // The shell runs what stands where the library should be.
    let stale = tempfile::tempdir().unwrap();
    std::os::unix::fs::symlink("/bin/sh", stale.path().join(PROGRAM)).unwrap();
    let says = r#"echo start >> "$0.starts"
        echo '{"ready":{"vectors":0,"max_drift":[]}}'
        while read -r _; do :; done"#;
    std::fs::write(stale.path().join(file()), says).unwrap();
    let other = TestClassifier::AllFrom(stale.path().to_owned());
    let texts = &REPAIR_TEXT.classifier;
    for (classifier, why) in [
        (whole.classifier, &texts.damaged),
        (none, &texts.no_program),
        (other, &texts.other_build),
    ] {
        let fixture = HostFixture::new();
        let opts = Opts {
            classifier,
            tools: Some(manager(&fixture, &tool)),
            ..Opts::default()
        };
        let mut host = starts(&fixture, opts);
        let message = host.offers(&["try_again"]).await;
        let told = format!("EVY can’t fix this by itself. {why}.");
        assert_eq!(message.text, told);
        let blocked = host.held_then_withdrawn().await;
        assert!(matches!(blocked, Blocked::Failed { .. }), "{blocked:?}");
        host.shutdown().await;
    }
    assert_eq!(damaged.started().len(), 1);
    let starts = stale.path().join(format!("{}.starts", file()));
    assert_eq!(std::fs::read_to_string(starts).unwrap(), "start\n");
    assert_eq!(tool.installs(), 0);
}

#[tokio::test]
async fn fixes_that_run_out_tell_me_what_was_tried() {
    let library = Library::new(Some("not a library"));
    let fixture = HostFixture::new();
    let mut host = starts(&fixture, library.opts(&fixture));
    let message = host.offers(&["try_again"]).await;
    let ClassifierStatus::Failed(why) = host.snap().classifier else {
        panic!("{:?}", host.snap().classifier)
    };
    let told = format!(
        "EVY can’t fix this by itself. {}. What EVY tried: started {NAME} again, downloaded {NAME} again.",
        trouble(&why)
    );
    assert_eq!(message.text, told);
    let kinds = [FixKind::StartAgain, FixKind::DownloadAgain];
    assert_eq!(
        record(&message),
        kinds.map(|kind| line(kind, &failed(&why)))
    );

    // I put it right myself.
    put_real(&library.place());
    host.press(&message, "try_again");
    let works_again = &texts().works_again;
    let name = "The part that checks each step";
    assert_eq!(host.fixed().await.text, named(works_again, name));
    assert_eq!(library.tool.installs(), 1);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

/// EVY does not say that it downloaded what it did not, also when the whole library does not open.
#[tokio::test]
async fn a_whole_library_is_not_downloaded_again() {
    for (start, limit) in [
        (Start::HangsStarting, TIMING.settle()),
        (Start::Unopened, TIMING.timeout()),
    ] {
        let program = Hanging::new(&[start]);
        let tool = library_tool();
        let fixture = HostFixture::new();
        let opts = Opts {
            tools: Some(manager(&fixture, &tool)),
            ..program.opts(limit, TIMING.timeout())
        };
        let mut host = starts(&fixture, opts);
        let record = record(&host.offers(&["try_again"]).await);
        assert_eq!(record.len(), 2, "{record:?}");
        assert_eq!(record[1], line(FixKind::DownloadAgain, &fits()));
        assert_eq!(program.started().len(), 2);
        assert_eq!(tool.installs(), 0);
        host.shutdown().await;
        program.all_ended().await;
    }
}

/// The classifier has no other check than its status, which still says why it failed when a fix begins.
#[tokio::test]
async fn a_fix_is_not_judged_by_the_failure_from_before_it() {
    let program = Hanging::new(&[Start::Unopened, Start::HangsStarting]);
    let fixture = HostFixture::new();
    let mut host = starts(&fixture, program.opts(TIMING.settle(), TIMING.timeout()));
    let record = record(&host.offers(&["try_again"]).await);
    let why = format!("it was not ready within {:?}", TIMING.settle());
    assert_eq!(record[0], line(FixKind::StartAgain, &failed(&why)));
    assert_eq!(program.started().len(), 2);
    host.shutdown().await;
    program.all_ended().await;
}

/// It is there when EVY starts, and the first fix finds out that it is not any more.
#[tokio::test]
async fn a_program_that_goes_missing_is_told_as_such() {
    let program = Hanging::new(&[Start::HangsLater]);
    let folder = program.0.path();
    let place = folder.join(PROGRAM);
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_evy-classifier"), &place).unwrap();
    let opts = Opts {
        classifier: TestClassifier::AllFrom(folder.to_owned()),
        ..program.opts(TIMING.timeout(), TIMING.short_timeout())
    };
    let (fixture, mut host) = Box::pin(approval_host(opts)).await;
    std::fs::remove_file(place).unwrap();
    let (_chat, hook) = host.streaming(&FX.approvals.prompt).await;
    let reply = hook.check("write", call("workspace_write")).await;
    assert!(denied(&reply, reason("paused")), "{reply}");
    let why = &REPAIR_TEXT.classifier.no_program;
    let told =
        format!("EVY can’t fix this by itself. {why}. What EVY tried: started {NAME} again.");
    assert_eq!(host.offers(&["try_again"]).await.text, told);
    host.nothing_ran(&fixture);
    host.shutdown().await;
    program.all_ended().await;
}

#[tokio::test]
async fn a_stopped_download_of_the_library_is_not_made_at_the_next_start() {
    let library = Library::new(Some("not a library"));
    library.is_published();
    let _never = library.tool.hold_next_install();
    let fixture = HostFixture::new();
    let mut host = starts(&fixture, library.opts(&fixture));
    wait_until("the download", || library.tool.installs() == 1).await;
    let message = host.offers(&[STOP]).await;
    host.press(&message, STOP);
    let held = host.offers(&["go_on"]).await;
    host.shutdown().await;
    std::fs::remove_file(library.place()).unwrap();

    let mut host = starts(&fixture, library.opts(&fixture));
    let failed = |s: &HostSnapshot| matches!(s.classifier, ClassifierStatus::Failed(_));
    host.wait_snap("the classifier has no library", failed)
        .await;
    assert_eq!(host.offers(&["go_on"]).await.id, held.id);
    assert_eq!(library.tool.installs(), 1);
    assert!(!library.place().exists());
    host.press(&held, "go_on");
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(library.tool.installs(), 2);
    host.shutdown().await;
}

#[tokio::test]
async fn a_stopped_download_of_the_library_is_told_again_in_a_new_chat_history() {
    let library = Library::new(Some("not a library"));
    library.is_published();
    let _never = library.tool.hold_next_install();
    let fixture = HostFixture::new();
    let mut host = starts(&fixture, library.opts(&fixture));
    wait_until("the download", || library.tool.installs() == 1).await;
    let message = host.offers(&[STOP]).await;
    host.press(&message, STOP);
    let held = host.offers(&["go_on"]).await;
    let kept = start::local_file(&fixture)["holds"].clone();
    assert_eq!(kept, json!([{"tool": "catboost", "why": "stopped"}]));
    host.shutdown().await;
    drop(host);
    std::fs::remove_file(library.place()).unwrap();

    let mut window = library.window(&fixture);
    window.ask(StartRequest::StartFresh(StoreName::Chat));
    let mut host = window.started().await;
    let written = host.offers(&["go_on"]).await;
    assert_ne!(written.id, held.id);
    assert_eq!(written.text, held.text);
    let failed = |s: &HostSnapshot| matches!(s.classifier, ClassifierStatus::Failed(_));
    host.wait_snap("the classifier has no library", failed)
        .await;
    assert_eq!(host.offers(&["go_on"]).await.id, written.id);
    assert_eq!(start::local_file(&fixture)["holds"], kept);
    assert_eq!(library.tool.installs(), 1);

    host.press(&written, "go_on");
    let did = named(&of_kind(FixKind::DownloadAgain).did, NAME);
    let fixed = host.fixed().await;
    assert!(fixed.text.contains(&did), "{}", fixed.text);
    assert_eq!(record(&fixed), Vec::<String>::new());
    assert_eq!(library.tool.installs(), 2);
    assert_eq!(start::local_file(&fixture)["holds"], json!([]));
    host.shutdown().await;
}

/// It is no failure that a new computer has none.
#[tokio::test]
async fn the_first_start_installs_the_library() {
    let library = Library::new(None);
    library.is_published();
    let gate = library.tool.hold_next_install();
    let fixture = HostFixture::new();
    let mut host = starts(&fixture, library.opts(&fixture));
    let installs = |s: &HostSnapshot| {
        let part = s.parts.iter().find(|part| part.id == CLASSIFIER);
        part.is_some_and(|part| part.step.is_some())
    };
    let snap = host.wait_snap("the install is shown", installs).await;
    assert_eq!(snap.classifier, ClassifierStatus::Starting);
    host.held_then_withdrawn().await;
    gate.notify_one();
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(library.tool.installs(), 1);
    assert_eq!(host.snap().messages, []);
    host.shutdown().await;
}

#[tokio::test]
async fn a_first_install_that_fails_is_made_again_as_a_fix() {
    let library = Library::new(None);
    library.is_published();
    library.tool.fail_next_install("the site is down");
    let fixture = HostFixture::new();
    let mut host = starts(&fixture, library.opts(&fixture));
    let shown = |m: &EvyMessage| m.text.contains("the site is down");
    host.fix("why there is no library", shown).await;
    host.fixed().await;
    assert_eq!(library.tool.installs(), 2);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

/// Nothing is installed before every tool was looked at.
#[tokio::test]
async fn tools_that_cannot_be_looked_at_do_not_leave_the_classifier_starting() {
    let library = Library::new(None);
    let fixture = HostFixture::new();
    std::fs::create_dir(fixture.dir.parent().unwrap().join("tools.lock")).unwrap();
    let mut host = starts(&fixture, library.opts(&fixture));
    let shown = |m: &EvyMessage| m.text.contains("looking at the installed tools");
    host.fix("why there is no library", shown).await;
    assert_eq!(library.tool.installs(), 0);
    host.shutdown().await;
}
