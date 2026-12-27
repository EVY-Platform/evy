//! Which fixes of the server and of the model are made: that follows from why the check of the model
//! failed. What each does is tested where the model is managed.

use evy_contracts::messages::SettingsPage;
use evy_contracts::model_failure::ModelQuestion;
use evy_host::api::model::ModelState;
use evy_host::config::Environment;
use evy_host::deps::manager::FailedChange;
use evy_host::model::{ModelRepairs, Program};

use super::*;

const NAME: &str = "the model EVY thinks with";

/// Which repair EVY had made, and what ends it: I refused it, or it did what it can.
type Made = (Repair, oneshot::Sender<Option<HoldReason>>);

/// What a test says of the server's program, and tells the test of each repair.
#[derive(Debug)]
struct Repairs {
    program: Mutex<Program>,
    made: mpsc::UnboundedSender<Made>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Repair {
    Install,
    Start,
    Download,
}

impl Repairs {
    async fn make(&self, repair: Repair) -> Result<(), FailedChange> {
        let (end, ended) = oneshot::channel();
        self.made.send((repair, end)).unwrap();
        ended.await.unwrap().map_or(Ok(()), |held| {
            Err(FailedChange {
                error: anyhow::anyhow!("refused"),
                message: String::new(),
                held: Some(held),
            })
        })
    }
}

#[async_trait]
impl ModelRepairs for Repairs {
    fn program(&self) -> Program {
        self.program.lock().unwrap().clone()
    }

    async fn install_server(&self, _progress: &ProgressSink) -> Result<(), FailedChange> {
        self.make(Repair::Install).await
    }

    async fn start_server(&self, _progress: &ProgressSink) -> Result<(), FailedChange> {
        self.make(Repair::Start).await
    }

    async fn download(&self, _progress: &ProgressSink) -> Result<(), FailedChange> {
        self.make(Repair::Download).await
    }
}

/// A computer with EVY's own fixes of the server and the model, whose repairs a test sees.
struct Scene {
    bench: Bench,
    repairs: Arc<Repairs>,
    made: mpsc::UnboundedReceiver<Made>,
}

impl Scene {
    /// `part` is broken, and its check says `failure`.
    fn broken(part: PartId, failure: ModelFailure, program: Program) -> Scene {
        let bench = Bench::new(&[]);
        bench.checks.breaks(part);
        bench.checks.found().says = Some(failure);
        let (tx, made) = mpsc::unbounded_channel();
        let repairs = Arc::new(Repairs {
            program: Mutex::new(program),
            made: tx,
        });
        bench.model.repaired_by(repairs.clone());
        Scene {
            bench,
            repairs,
            made,
        }
    }

    async fn repair(&mut self) -> Made {
        (timeout(TIMING.timeout(), self.made.recv()).await)
            .expect("nothing was repaired in time")
            .unwrap()
    }

    async fn end(mut self, host: Host) {
        assert!(self.made.try_recv().is_err(), "another repair was made");
        self.bench.end(host).await;
    }
}

fn silent() -> ModelFailure {
    ModelFailure::silent("the server")
}

/// Every failure of the model that a repair may help.
fn repairable() -> [ModelFailure; 5] {
    [
        ModelFailure::ModelMissing {
            address: "the server".to_owned(),
            model: GONE.to_owned(),
        },
        ModelFailure::CopyNotMade {
            why: "it was refused".to_owned(),
        },
        ModelFailure::NotLoaded {
            why: "it was refused".to_owned(),
        },
        ModelFailure::ContextTooSmall { got: 1, want: 2 },
        wrong_shape(),
    ]
}

fn wrong_shape() -> ModelFailure {
    ModelFailure::WrongAnswer {
        to: ModelQuestion::Request,
        why: REPAIR_TEXT.reasons.wrong_shape.clone(),
    }
}

fn too_slow() -> ModelFailure {
    ModelFailure::TooSlow {
        to: ModelQuestion::Request,
        took: Duration::new(31, 0),
        limit: Duration::new(20, 0),
    }
}

#[tokio::test]
async fn a_wrong_shaped_answer_is_broken_and_opens_the_fixes() {
    let mut scene = Scene::broken(MODEL, wrong_shape(), Program::Found);
    let mut host = scene.bench.start();
    let (made, end) = scene.repair().await;
    assert_eq!(made, Repair::Download);
    let message = host.offers(&[STOP]).await;
    let why = wrong_shape().text();
    let trouble = format!("The model EVY thinks with is not working: {why}");
    assert_eq!(
        message.text,
        fill(&texts().working, &[("trouble", &trouble)])
    );
    scene.bench.checks.works(MODEL);
    end.send(None).unwrap();
    assert_eq!(
        host.fixed().await.text,
        "EVY set up the model EVY thinks with again. The model EVY thinks with works again."
    );
    scene.end(host).await;
}

/// The last button of `message` opens the form of the address and the model.
fn assert_opens_the_model(message: &EvyMessage) {
    let last = message.buttons.last().unwrap();
    assert_eq!(last.opens, Some(SettingsPage::Model));
    assert_eq!(last.label, "Change the model");
}

#[tokio::test]
async fn too_slow_downloads_nothing_and_runs_no_fix() {
    let scene = Scene::broken(MODEL, too_slow(), Program::Found);
    let mut host = scene.bench.start();
    let message = host.offers(&["try_again", "model"]).await;
    assert_opens_the_model(&message);
    assert_eq!(
        message.text,
        "EVY can’t fix this by itself. The model answers on this computer, but too slowly: reading a \
         request took 31 seconds and the limit is 20. Downloading it again would not help. I can use \
         a model on another computer."
    );
    scene.end(host).await;
}

#[tokio::test]
async fn no_model_failure_reinstalls_ollama() {
    for failure in repairable() {
        let missing = matches!(failure, ModelFailure::ModelMissing { .. });
        let mut scene = Scene::broken(MODEL, failure, Program::Missing);
        let mut host = scene.bench.start();
        let (made, end) = scene.repair().await;
        assert_eq!(made, Repair::Download);
        end.send(None).unwrap();
        // It did not help, and there is nothing else to try.
        let told = host.offers(&["try_again"]).await;
        let kind = if missing {
            FixKind::Install
        } else {
            FixKind::DownloadAgain
        };
        let did = named(&texts().of_part(MODEL, kind).did, NAME);
        let tried = fill(&texts().tried, &[("tried", &did)]);
        assert!(told.text.ends_with(&tried), "{}", told.text);
        scene.end(host).await;
    }
}

#[tokio::test]
async fn a_silent_server_is_installed_only_when_it_is_missing() {
    let unusable = "EVY_OLLAMA names no program".to_owned();
    let cases = [
        (Program::Missing, Some(Repair::Install)),
        (Program::Found, Some(Repair::Start)),
        (Program::Unusable(unusable.clone()), None),
    ];
    for (program, repair) in cases {
        let mut scene = Scene::broken(OLLAMA, silent(), program);
        let mut host = scene.bench.start();
        if let Some(repair) = repair {
            let (made, end) = scene.repair().await;
            assert_eq!(made, repair);
            // Now it is there, and still does not answer.
            *scene.repairs.program.lock().unwrap() = Program::Found;
            end.send(None).unwrap();
            if repair == Repair::Install {
                let (made, end) = scene.repair().await;
                assert_eq!(made, Repair::Start);
                end.send(None).unwrap();
            }
            host.offers(&["try_again"]).await;
        } else {
            let told = host.offers(&["try_again"]).await;
            assert_eq!(told.text, fill(&texts().told, &[("trouble", &unusable)]));
        }
        scene.end(host).await;
    }
}

#[tokio::test]
async fn nothing_is_repaired_on_another_computer() {
    let case = &FX.model_change;
    let env = [(case.address_variable.as_str(), case.remote.as_str())];
    let settings = Settings::resolve(&Environment::from_pairs(env)).unwrap();
    for (part, failure) in [(MODEL, wrong_shape()), (OLLAMA, silent())] {
        let why = failure.text();
        let scene = Scene::broken(part, failure, Program::Missing);
        let mut host = scene.bench.start_with(Opts {
            settings: Some(settings.clone()),
            ..scene.bench.opts()
        });
        let told = host.offers(&["try_again", "model"]).await;
        assert_opens_the_model(&told);
        assert!(told.text.contains(&why), "{}", told.text);
        if part == MODEL {
            let trouble = fill(&texts().elsewhere, &[("reason", &why)]);
            assert_eq!(told.text, fill(&texts().told, &[("trouble", &trouble)]));
        }
        scene.end(host).await;
    }
}

#[tokio::test]
async fn the_button_clears_a_refused_password_and_asks_again() {
    let mut scene = Scene::broken(OLLAMA, silent(), Program::Missing);
    let mut host = scene.bench.start();
    let (made, end) = scene.repair().await;
    assert_eq!(made, Repair::Install);
    // The installer remembers it too.
    let holds = scene.bench.model.install_holds();
    holds.hold("ollama", HoldReason::ClosedPrompt);
    end.send(Some(HoldReason::ClosedPrompt)).unwrap();
    let held = host.offers(&["ask_again"]).await;
    assert_eq!(
        held.text,
        "I closed the password window, so Ollama isn’t installed. EVY can’t work without it."
    );
    assert_eq!(held.buttons[0].label, "Ask me again");
    host.press(&held, "ask_again");
    let (made, end) = scene.repair().await;
    assert_eq!(made, Repair::Install);
    assert_eq!(holds.lasting(), []);
    assert_eq!(scene.bench.holds(), json!([]));
    scene.bench.checks.works(OLLAMA);
    end.send(None).unwrap();
    host.fixed().await;
    scene.end(host).await;
}

/// I stopped the download of a model that is missing, and `host` says so.
async fn stopped_download(scene: &mut Scene, host: &mut Host) -> EvyMessage {
    let (made, end) = scene.repair().await;
    assert_eq!(made, Repair::Download);
    let pulls = |s: &mut evy_host::api::model::ModelStatus| {
        s.state = ModelState::Pulling {
            status: String::new(),
            completed: Some(3_149_000_000),
            total: Some(6_600_000_000),
        };
    };
    scene.bench.model.say(pulls);
    let shown = |s: &HostSnapshot| matches!(s.model.state, ModelState::Pulling { .. });
    host.wait_snap("the download", shown).await;
    let message = host.offers(&[STOP]).await;
    host.press(&message, STOP);
    let held = host.offers(&["go_on"]).await;
    assert!(end.is_closed());
    let [missing, ..] = repairable();
    (scene.bench.model).say(|s| s.state = ModelState::Failed(missing));
    held
}

#[tokio::test]
async fn a_stopped_download_is_not_started_again_after_a_restart() {
    let [missing, ..] = repairable();
    let mut scene = Scene::broken(MODEL, missing, Program::Found);
    let mut host = scene.bench.start();
    let held = stopped_download(&mut scene, &mut host).await;
    assert_eq!(
        held.text,
        "I stopped the model download at 3.1 of 6.6 GB. EVY can’t work without the model."
    );
    assert_eq!(held.buttons[0].label, "Continue the download");
    host.shutdown().await;

    let mut host = scene.bench.start();
    let failed = |s: &HostSnapshot| matches!(s.blocked, Some(Blocked::Failed { .. }));
    host.wait_snap("it failed again", failed).await;
    host.look_now();
    host.held_then_withdrawn().await;
    assert_eq!(fixes_in(&host.snap()), [held]);
    scene.end(host).await;
}

#[tokio::test]
async fn the_button_continues_a_stopped_download() {
    let [missing, ..] = repairable();
    let mut scene = Scene::broken(MODEL, missing, Program::Found);
    let mut host = scene.bench.start();
    let held = stopped_download(&mut scene, &mut host).await;
    host.press(&held, "go_on");
    let (made, end) = scene.repair().await;
    assert_eq!(made, Repair::Download);
    scene.bench.model.say(|s| s.state = ModelState::Ready);
    scene.bench.checks.works(MODEL);
    end.send(None).unwrap();
    assert_eq!(
        host.fixed().await.text,
        "EVY downloaded the model EVY thinks with. The model EVY thinks with works again."
    );
    scene.end(host).await;
}

/// The server went away under the download, which ended before EVY saw why.
#[tokio::test]
async fn a_download_that_its_server_cut_off_is_made_again_once_the_server_is_back() {
    let [missing, ..] = repairable();
    let mut scene = Scene::broken(MODEL, missing.clone(), Program::Found);
    let mut host = scene.bench.start();
    let (made, end) = scene.repair().await;
    assert_eq!(made, Repair::Download);
    let checks = scene.bench.checks.clone();
    let before = checks.count(MODEL);
    let _checked = checks.hold_next(MODEL);
    end.send(Some(HoldReason::Network)).unwrap();
    wait_until("the look at the model", || checks.count(MODEL) > before).await;
    checks.found().says = Some(silent());
    scene.bench.break_part(&host, OLLAMA);
    let (made, end) = scene.repair().await;
    assert_eq!(made, Repair::Start);

    checks.found().says = Some(missing);
    checks.works(OLLAMA);
    end.send(None).unwrap();
    let (made, end) = scene.repair().await;
    assert_eq!(made, Repair::Download);
    checks.works(MODEL);
    end.send(None).unwrap();
    let told = host.fixed().await.text;
    let did = "EVY downloaded the model EVY thinks with. The model EVY thinks with works again.";
    assert!(told.contains(did), "{told}");
    scene.end(host).await;
}
