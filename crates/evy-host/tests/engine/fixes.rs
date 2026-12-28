//! What EVY does for a part that failed. The checks ([`Checks`]) and the fixes ([`Bench`]) are scripted:
//! the real ones of each part have tests of their own.

use async_trait::async_trait;
use evy_contracts::messages::{EvyMessage, HoldReason, MessageKind};
use evy_contracts::parts::{FixKind, KindText, REPAIR_TEXT, SubCheck};
use evy_host::config::Settings;
use evy_host::deps::progress::ProgressSink;
use evy_host::engine::{Applies, CheckFault, Checked, FixFailed, FixHandler, FixWork};

use super::*;

#[path = "fixes/asked.rs"]
mod asked;
#[path = "fixes/classifier.rs"]
mod classifier;
#[path = "fixes/ends.rs"]
mod ends;
#[path = "fixes/first_download.rs"]
mod first_download;
#[path = "fixes/first_start.rs"]
mod first_start;
#[path = "fixes/held.rs"]
mod held;
#[path = "fixes/limits.rs"]
mod limits;
#[path = "fixes/model.rs"]
mod model;
#[path = "fixes/restarts.rs"]
mod restarts;

const OLLAMA: PartId = PartId::Ollama;
const MODEL: PartId = PartId::LocalModel;
const PI: PartId = PartId::Pi;
/// The model that a test takes away.
const GONE: &str = "gone:1b";
pub(super) const STOP: &str = "stop";

/// Checks that find what a test says of the server and of EVY's model.
#[derive(Default)]
struct Checks(Mutex<Found>);

#[derive(Default)]
struct Found {
    broken: Vec<PartId>,
    checked: Vec<PartId>,
    /// The next full check of this part waits for the test, and then finds what was so as it began.
    held: Option<(PartId, oneshot::Receiver<()>)>,
    /// What the check of a broken part says, unless it is [`fault`].
    says: Option<ModelFailure>,
}

impl Checks {
    fn found(&self) -> std::sync::MutexGuard<'_, Found> {
        self.0.lock().unwrap()
    }

    fn breaks(&self, part: PartId) {
        self.found().broken.push(part);
    }

    fn works(&self, part: PartId) {
        self.found().broken.retain(|broken| *broken != part);
    }

    /// How many full checks of `part` ran.
    fn count(&self, part: PartId) -> usize {
        let found = self.found();
        found.checked.iter().filter(|of| **of == part).count()
    }

    fn hold_next(&self, part: PartId) -> oneshot::Sender<()> {
        let (end, ended) = oneshot::channel();
        self.found().held = Some((part, ended));
        end
    }

    fn of(&self, part: PartId) -> Result<(), CheckFault> {
        let found = self.found();
        if found.broken.contains(&part) {
            return Err(found.says.clone().map_or_else(fault, CheckFault::from));
        }
        Ok(())
    }
}

fn part_of(asked: &Checked) -> PartId {
    match asked {
        Checked::Server { .. } => OLLAMA,
        Checked::EvysModel(_) | Checked::Model(_) => MODEL,
        Checked::Claude => PartId::Claude,
        Checked::Agent { .. } => PI,
    }
}

#[async_trait]
impl PartChecks for Checks {
    async fn look(&self, asked: &Checked) -> Result<Vec<SubCheck>, CheckFault> {
        self.of(part_of(asked)).map(|()| Vec::new())
    }

    async fn check(&self, asked: &Checked) -> Result<(), CheckFault> {
        let part = part_of(asked);
        let result = self.of(part);
        let held = {
            let mut found = self.found();
            found.checked.push(part);
            found.held.take_if(|(held, _)| *held == part)
        };
        if let Some((_, ended)) = held {
            ended.await.unwrap();
        }
        result
    }

    async fn models(&self, _address: &str) -> Result<Vec<String>, CheckFault> {
        Ok(Vec::new())
    }
}

/// One fix that EVY makes, which ends as the test says.
struct Run {
    of: (PartId, FixKind),
    progress: ProgressSink,
    end: oneshot::Sender<Result<(), FixFailed>>,
}

impl Run {
    fn succeeds(self) {
        self.end.send(Ok(())).unwrap();
    }

    fn fails(self, reason: &str) {
        self.ends_held(reason, None);
    }

    fn ends_held(self, reason: &str, held: Option<HoldReason>) {
        let reason = reason.to_owned();
        self.end.send(Err(FixFailed { reason, held })).unwrap();
    }
}

/// A fix of one kind for one part.
#[derive(Debug)]
struct Scripted {
    of: (PartId, FixKind),
    applies: Arc<Mutex<Applies>>,
    runs: mpsc::UnboundedSender<Run>,
    left: Arc<Mutex<Vec<String>>>,
}

#[async_trait]
impl FixWork for Scripted {
    fn applies(&self) -> Applies {
        self.applies.lock().unwrap().clone()
    }

    async fn run(&self, progress: ProgressSink) -> Result<(), FixFailed> {
        let (end, ended) = oneshot::channel();
        let of = self.of;
        self.runs.send(Run { of, progress, end }).unwrap();
        ended.await.unwrap_or(Ok(()))
    }

    fn still_running(&self) -> Vec<String> {
        self.left.lock().unwrap().clone()
    }
}

/// A computer whose parts break and are fixed as a test says.
struct Bench {
    fixture: HostFixture,
    checks: Arc<Checks>,
    model: Arc<NoopModelManager>,
    handlers: Vec<(PartId, FixKind, FixHandler)>,
    runs_tx: mpsc::UnboundedSender<Run>,
    runs: mpsc::UnboundedReceiver<Run>,
    /// What a fix that is ended leaves running.
    left: Arc<Mutex<Vec<String>>>,
}

impl Bench {
    /// EVY can make these fixes, and no other.
    fn new(fixes: &[(PartId, FixKind)]) -> Bench {
        let (runs_tx, runs) = mpsc::unbounded_channel();
        let mut bench = Bench {
            fixture: HostFixture::new(),
            checks: Arc::default(),
            model: Arc::new(NoopModelManager::new()),
            handlers: Vec::new(),
            runs_tx,
            runs,
            left: Arc::default(),
        };
        for (part, kind) in fixes {
            bench.add(*part, *kind, Applies::Yes);
        }
        bench
    }

    /// The fix of `kind` for `part` can be made as the returned value says.
    fn add(&mut self, part: PartId, kind: FixKind, applies: Applies) -> Arc<Mutex<Applies>> {
        let applies = Arc::new(Mutex::new(applies));
        let handler = FixHandler::Work(self.work(part, kind, applies.clone()));
        self.handlers.push((part, kind, handler));
        applies
    }

    fn work(&self, part: PartId, kind: FixKind, applies: Arc<Mutex<Applies>>) -> Arc<dyn FixWork> {
        Arc::new(Scripted {
            of: (part, kind),
            applies,
            runs: self.runs_tx.clone(),
            left: self.left.clone(),
        })
    }

    fn opts(&self) -> Opts {
        self.tuned(|_| {})
    }

    fn tuned(&self, adjust: impl FnOnce(&mut Operational)) -> Opts {
        let checks: Arc<dyn PartChecks> = self.checks.clone();
        let mut hooks = agents::one_agent();
        hooks.fixes.extend(self.handlers.clone());
        Opts {
            checks: Some(checks),
            model: self.model.clone(),
            hooks,
            ..Opts::tuned(adjust)
        }
    }

    fn start(&self) -> Host {
        self.start_with(self.opts())
    }

    /// EVY starts, and knows only what is on the disk of what waits for me.
    fn start_with(&self, opts: Opts) -> Host {
        self.forget_holds();
        Host::start(&self.fixture.dir, &self.fixture.fakes, opts)
    }

    /// As after EVY has quit.
    fn forget_holds(&self) {
        let fakes = &self.fixture.fakes;
        let agents = [&fakes.pi, &fakes.hermes].map(|agent| agent.install_holds());
        for holds in agents.into_iter().chain([self.model.install_holds()]) {
            for (tool, why) in holds.lasting() {
                assert!(holds.clear_hold(&tool, Some(&why)));
            }
        }
    }

    async fn ready(&self) -> Host {
        self.ready_with(self.opts()).await
    }

    async fn ready_with(&self, opts: Opts) -> Host {
        self.forget_holds();
        let started = Host::ready(&self.fixture.dir, &self.fixture.fakes, opts);
        // The start is a large future: boxed, so each caller's own stays small.
        Box::pin(started).await
    }

    /// The next fix that EVY makes.
    async fn run(&mut self) -> Run {
        (timeout(TIMING.timeout(), self.runs.recv()).await)
            .expect("no fix was made in time")
            .unwrap()
    }

    /// The next fix, which is of `kind` for `part`.
    async fn run_of(&mut self, part: PartId, kind: FixKind) -> Run {
        let run = self.run().await;
        assert_eq!(run.of, (part, kind));
        run
    }

    /// `part` breaks under the running `host`.
    fn break_part(&self, host: &Host, part: PartId) {
        self.checks.breaks(part);
        host.look_now();
    }

    fn holds(&self) -> Value {
        start::local_file(&self.fixture)["holds"].clone()
    }

    /// `held` waits for me as EVY starts, because I pressed Stop. Returns what the file says of it.
    fn stopped_before(&self, held: &str) -> Value {
        let layout = DataLayout::new(&self.fixture.dir);
        std::fs::create_dir_all(&self.fixture.dir).unwrap();
        let holds = json!([{"tool": held, "why": "stopped"}]);
        let mut local = if layout.local_file().exists() {
            start::local_file(&self.fixture)
        } else {
            json!({"stores": {}, "drafts": [], "computers": []})
        };
        local["holds"] = holds.clone();
        std::fs::write(layout.local_file(), local.to_string()).unwrap();
        holds
    }

    async fn end(mut self, mut host: Host) {
        host.shutdown().await;
        assert!(self.runs.try_recv().is_err(), "another fix was made");
        self.fixture.assert_intact();
    }
}

pub(super) fn texts() -> &'static evy_contracts::parts::FixTexts {
    &REPAIR_TEXT.fix
}

pub(super) fn named(text: &str, name: &str) -> String {
    fill(text, &[("name", name)])
}

fn of_kind(kind: FixKind) -> &'static KindText {
    texts().of(kind)
}

/// What EVY says once `did` made the part `name` work.
pub(super) fn fixed(kind: FixKind, name: &str) -> String {
    let did = named(&of_kind(kind).did, name);
    fill(&texts().fixed, &[("did", &did), ("name", name)])
}

pub(super) fn choices(message: &EvyMessage) -> Vec<&str> {
    message.buttons.iter().map(|b| b.choice.as_str()).collect()
}

pub(super) fn fixes_in(snap: &HostSnapshot) -> Vec<EvyMessage> {
    let messages = snap.messages.iter();
    let fixes = messages.filter(|message| message.kind == MessageKind::Fix);
    fixes.cloned().collect()
}

impl Host {
    /// The quick looks are due.
    fn look_now(&self) {
        let mut every = Duration::ZERO;
        Settings::defaults_with(|o| every = o.timing.model.poll_interval).unwrap();
        self.clock.advance(every);
    }

    /// The open message of a fix that is as `is` says.
    pub(super) async fn fix(&mut self, what: &str, is: impl Fn(&EvyMessage) -> bool) -> EvyMessage {
        let snap = self.wait_snap(what, |s| fixes_in(s).iter().any(&is)).await;
        fixes_in(&snap).into_iter().find(is).unwrap()
    }

    /// The message of a fix that offers exactly `wanted`.
    pub(super) async fn offers(&mut self, wanted: &[&str]) -> EvyMessage {
        self.fix(&format!("a fix that offers {wanted:?}"), |m| {
            choices(m) == wanted
        })
        .await
    }

    /// The next message of a fix that is over: the part works.
    pub(super) async fn fixed(&mut self) -> EvyMessage {
        let over = |e: &Event| matches!(e, Event::MessageChanged(m) if m.kind == MessageKind::Fix && !m.open);
        let Event::MessageChanged(message) = self.wait_event(over).await else {
            unreachable!()
        };
        message
    }

    pub(super) fn press(&self, message: &EvyMessage, choice: &str) {
        self.send(Command::AnswerMessage {
            message: message.id.clone(),
            revision: message.revision,
            choice: choice.to_owned(),
        });
    }
}

/// The lines of the details of `message` that tell of its fixes.
pub(super) fn record(message: &EvyMessage) -> Vec<String> {
    let details = message.details.as_deref().unwrap();
    details.lines().skip(1).map(str::to_owned).collect()
}

pub(super) fn line(kind: FixKind, how: &str) -> String {
    let values = [("kind", kind.as_str()), ("how", how)];
    fill(&texts().record.line, &values)
}

pub(super) fn failed(reason: &str) -> String {
    fill(&texts().record.failed, &[("reason", reason)])
}

/// What a quick look sees too, so EVY checks again when a look finds it gone.
fn fault() -> CheckFault {
    let model = GONE.to_owned();
    let address = "the server".to_owned();
    let missing = ModelFailure::ModelMissing { address, model };
    missing.into()
}

/// Why a part whose check says [`fault`] does not work.
fn gone() -> String {
    fault().reason()
}

const OLLAMAS: [FixKind; 4] = [
    FixKind::Install,
    FixKind::StartAgain,
    FixKind::Reinstall,
    FixKind::PutBack,
];

fn all_of_ollama() -> Vec<(PartId, FixKind)> {
    OLLAMAS.map(|kind| (OLLAMA, kind)).into()
}

#[tokio::test]
async fn a_failed_part_goes_through_its_fixes_in_order_one_try_each() {
    let mut bench = Bench::new(&all_of_ollama());
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    for kind in OLLAMAS {
        let run = bench.run_of(OLLAMA, kind).await;
        let message = host.offers(&[STOP]).await;
        let doing = named(&of_kind(kind).doing, "Ollama");
        host.fix("what EVY does", |m| {
            m.progress.as_ref().is_some_and(|p| p.starts_with(&doing))
        })
        .await;
        assert!(message.text.contains(&gone()), "{}", message.text);
        run.succeeds();
    }
    host.offers(&["try_again"]).await;
    host.look_now();
    host.held_then_withdrawn().await;
    bench.end(host).await;
}

#[tokio::test]
async fn the_full_check_after_each_fix_decides() {
    let mut bench = Bench::new(&all_of_ollama());
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    // It says that it did it, and the part does not work.
    bench.run_of(OLLAMA, FixKind::Install).await.succeeds();
    let run = bench.run_of(OLLAMA, FixKind::StartAgain).await;
    let before = bench.checks.count(OLLAMA);
    // It says that it failed, and the part works.
    bench.checks.works(OLLAMA);
    run.fails("it broke");
    assert_eq!(
        host.fixed().await.text,
        fixed(FixKind::StartAgain, "Ollama")
    );
    assert_eq!(bench.checks.count(OLLAMA), before + 1);
    host.wait_ready(RuntimeKind::Pi).await;
    bench.end(host).await;
}

#[tokio::test]
async fn a_fix_that_passes_ends_at_ready_and_says_what_it_did() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install)]);
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    let run = bench.run().await;
    run.progress.report("unpacking");
    let doing = named(&of_kind(FixKind::Install).doing, "Ollama");
    let step = fill(&texts().step, &[("doing", &doing), ("step", "unpacking")]);
    let at_work = |m: &EvyMessage| m.progress.as_ref() == Some(&step);
    let shown = host.fix("its step", at_work).await;
    bench.checks.works(OLLAMA);
    run.succeeds();
    let message = host.fixed().await;
    assert_eq!(message.id, shown.id, "in its place");
    assert_eq!(message.text, "EVY installed Ollama. Ollama works again.");
    assert_eq!((&message.progress, message.buttons.len()), (&None, 0));
    assert!(host.snap().messages.is_empty());
    host.wait_ready(RuntimeKind::Pi).await;
    bench.end(host).await;
}

#[tokio::test]
async fn a_list_that_runs_out_tells_me_what_was_tried_and_each_reason() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install), (OLLAMA, FixKind::Reinstall)]);
    let reason = "I put it there myself".to_owned();
    bench.add(OLLAMA, FixKind::PutBack, Applies::Skip(reason.clone()));
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    bench.run().await.fails("the disk is full");
    bench.run().await.succeeds();
    let message = host.offers(&["try_again"]).await;
    let told = format!(
        "EVY can’t fix this by itself. Ollama is not working: {}. \
         What EVY tried: installed Ollama, installed Ollama again.",
        gone()
    );
    assert_eq!(message.text, told);
    let skipped = fill(&texts().record.skipped, &[("reason", &reason)]);
    let expected = [
        line(FixKind::Install, &failed("the disk is full")),
        line(FixKind::StartAgain, &texts().record.not_available),
        line(FixKind::Reinstall, &failed(&gone())),
        line(FixKind::PutBack, &skipped),
    ];
    assert_eq!(record(&message), expected);
    bench.end(host).await;
}

#[tokio::test]
async fn try_again_starts_the_list_from_its_first_fix() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install), (OLLAMA, FixKind::StartAgain)]);
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    for again in [true, false] {
        for kind in [FixKind::Install, FixKind::StartAgain] {
            bench.run_of(OLLAMA, kind).await.succeeds();
        }
        let told = host.offers(&["try_again"]).await;
        assert_eq!(record(&told).len(), OLLAMAS.len(), "of one time through");
        if again {
            host.press(&told, "try_again");
        }
    }
    bench.end(host).await;
}

#[tokio::test]
async fn a_part_with_no_fix_blocks_and_tells_me_at_once() {
    let mut bench = Bench::new(&[]);
    let nothing = (OLLAMA, FixKind::Install, FixHandler::TellMe);
    bench.handlers.push(nothing);
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    let message = host.offers(&["try_again"]).await;
    assert_eq!(record(&message), [""; 0]);
    let changes = host.seen.iter().filter(|e| {
        matches!(e, Event::MessageChanged(m) if m.kind == MessageKind::Fix && m.progress.is_some())
    });
    assert_eq!(changes.count(), 0);
    let Blocked::Failed { parts } = host.held_then_withdrawn().await else {
        panic!("{:?}", host.snap().blocked)
    };
    assert_eq!(parts[0].id, OLLAMA);
    bench.end(host).await;
}

#[tokio::test]
async fn a_configured_fix_with_no_handler_is_named_not_run_and_the_part_stays_blocked() {
    let bench = Bench::new(&[]);
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    let message = host.offers(&["try_again"]).await;
    let expected = OLLAMAS.map(|kind| line(kind, &texts().record.not_available));
    assert_eq!(record(&message), expected);
    assert!(!message.text.contains("What EVY tried"), "{}", message.text);
    let blocked = host.held_then_withdrawn().await;
    assert!(matches!(blocked, Blocked::Failed { .. }), "{blocked:?}");
    // What works again by itself says so.
    bench.checks.works(OLLAMA);
    host.look_now();
    let message = host.fixed().await;
    assert_eq!(message.text, named(&texts().works_again, "Ollama"));
    bench.end(host).await;
}

#[tokio::test]
async fn what_a_part_depends_on_is_fixed_first() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install), (MODEL, FixKind::Install)]);
    bench.checks.breaks(OLLAMA);
    bench.checks.breaks(MODEL);
    let mut host = bench.start();
    let run = bench.run_of(OLLAMA, FixKind::Install).await;
    bench.checks.works(OLLAMA);
    run.succeeds();
    let run = bench.run_of(MODEL, FixKind::Install).await;

    // It breaks again meanwhile: the model's fix ends, and is made again after it works.
    bench.break_part(&host, OLLAMA);
    let first = bench.run_of(OLLAMA, FixKind::Install).await;
    wait_until("the fix of the model ended", || run.end.is_closed()).await;
    bench.checks.works(OLLAMA);
    first.succeeds();
    let run = bench.run_of(MODEL, FixKind::Install).await;
    bench.checks.works(MODEL);
    run.succeeds();
    host.wait_ready(RuntimeKind::Pi).await;
    bench.end(host).await;
}

#[tokio::test]
async fn independent_parts_are_fixed_together_under_one_message() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install), (PI, FixKind::Install)]);
    bench.checks.breaks(OLLAMA);
    bench.fixture.fakes.pi.fail_next_starts(1);
    let mut host = bench.start();
    let runs = [bench.run().await, bench.run().await];
    let both = |m: &EvyMessage| m.progress.as_ref().is_some_and(|p| p.lines().count() == 2);
    let message = host.fix("both in one message", both).await;
    assert!(message.text.contains("Ollama") && message.text.contains("Pi"));
    assert_eq!(fixes_in(&host.snap()).len(), 1);
    bench.checks.works(OLLAMA);
    for run in runs {
        run.succeeds();
    }
    let mut lines: Vec<String> = host.fixed().await.text.lines().map(str::to_owned).collect();
    lines.sort();
    let expected = ["Ollama", "Pi"].map(|name| fixed(FixKind::Install, name));
    assert_eq!(lines, expected);

    // One that fails later has a message of its own.
    host.wait_ready(RuntimeKind::Pi).await;
    bench.break_part(&host, MODEL);
    let later = host.offers(&["try_again"]).await;
    assert_ne!(later.id, message.id);
    bench.end(host).await;
}

#[tokio::test]
async fn a_fix_writes_in_the_paused_conversation_or_the_first_waiting_one() {
    let mut bench = Bench::new(&[(MODEL, FixKind::Install)]);
    bench.fixture.fakes.pi.hold_turns().unwrap();
    let mut host = bench.ready().await;
    let (chat, _) = host.streaming(&FX.prompts.greeting).await;
    bench.break_part(&host, MODEL);
    let run = bench.run().await;
    assert_eq!(host.offers(&[STOP]).await.conversation_id, chat);
    host.paused(&chat).await;
    bench.checks.works(MODEL);
    run.succeeds();
    host.goes_on(&chat).await;
    assert!(host.stop(&chat).await.cancelled);
    host.shutdown().await;

    bench.checks.breaks(MODEL);
    let release = bench.checks.hold_next(MODEL);
    let mut host = bench.start();
    let waits = waiting::message("the first in line", &FX.prompts.probe);
    host.send_message(&waits);
    host.wait_line(&[&waits]).await;
    release.send(()).unwrap();
    let run = bench.run().await;
    let message = host.offers(&[STOP]).await;
    assert_eq!(message.conversation_id, waits.conversation_id);
    bench.checks.works(MODEL);
    run.succeeds();
    bench.fixture.fakes.pi.release_turns().unwrap();
    host.echoes_next(&waits).await;
    bench.end(host).await;
}

#[tokio::test]
async fn a_fix_with_no_conversation_starts_a_new_one() {
    let bench = Bench::new(&[]);
    let mut host = bench.ready().await;
    let chat = host.plant().await;
    bench.break_part(&host, MODEL);
    let message = host.offers(&["try_again"]).await;
    assert_ne!(message.conversation_id, chat);
    let listed = host.list().await;
    assert!(listed.iter().any(|c| c.id == message.conversation_id));
    assert_eq!(
        host.open(&message.conversation_id).await.messages,
        [message]
    );
    bench.end(host).await;
}

#[tokio::test]
async fn a_fix_that_changed_a_program_checks_again_what_depends_on_it() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install)]);
    let mut host = bench.ready().await;
    let before = bench.checks.count(MODEL);
    bench.break_part(&host, OLLAMA);
    let run = bench.run().await;
    bench.checks.works(OLLAMA);
    let release = bench.checks.hold_next(MODEL);
    run.succeeds();
    host.fixed().await;
    host.wait_snap(
        "the model is checked",
        |s| matches!(&s.blocked, Some(Blocked::GettingReady { parts }) if parts[0].id == MODEL),
    )
    .await;
    release.send(()).unwrap();
    host.wait_ready(RuntimeKind::Pi).await;
    assert_eq!(bench.checks.count(MODEL), before + 1);
    bench.end(host).await;
}

#[tokio::test]
async fn a_fix_that_applies_later_is_made_and_a_spent_one_after_it_is_not_made_again() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::StartAgain)]);
    let skip = Applies::Skip("there is no network".to_owned());
    let applies = bench.add(OLLAMA, FixKind::Install, skip);
    bench.checks.breaks(OLLAMA);
    let mut host = bench.start();
    let run = bench.run_of(OLLAMA, FixKind::StartAgain).await;
    run.fails("nothing answers");
    host.offers(&["try_again"]).await;
    *applies.lock().unwrap() = Applies::Yes;
    host.look_now();
    let run = bench.run_of(OLLAMA, FixKind::Install).await;
    run.fails("the disk is full");
    let told = host.offers(&["try_again"]).await;
    let made: Vec<String> = (record(&told).into_iter())
        .filter(|line| line.contains("tried"))
        .collect();
    let expected = [
        line(FixKind::StartAgain, &failed("nothing answers")),
        line(FixKind::Install, &failed("the disk is full")),
    ];
    assert_eq!(made, expected);
    bench.end(host).await;
}

#[tokio::test]
async fn a_part_whose_need_is_given_up_waits_and_is_fixed_after_it() {
    let mut bench = Bench::new(&[(MODEL, FixKind::Install)]);
    let mut host = bench.ready().await;
    bench.break_part(&host, MODEL);
    let run = bench.run().await;
    let shown = host.offers(&[STOP]).await;
    bench.break_part(&host, OLLAMA);
    host.offers(&["try_again"]).await;
    wait_until("its fix ended", || run.end.is_closed()).await;
    let waits = host
        .fix("it waits", |m| m.id == shown.id && m.buttons.is_empty())
        .await;
    let trouble = "The model EVY thinks with is not working: the server does not have gone:1b";
    assert_eq!(waits.text, fill(&texts().told, &[("trouble", trouble)]));
    assert_eq!(waits.progress, None);
    host.held_then_withdrawn().await;
    assert!(bench.runs.try_recv().is_err(), "a fix was made");

    bench.checks.works(OLLAMA);
    host.look_now();
    let run = bench.run_of(MODEL, FixKind::Install).await;
    bench.checks.works(MODEL);
    run.succeeds();
    host.wait_ready(RuntimeKind::Pi).await;
    bench.end(host).await;
}

/// The check that ran when the fix ended was of what is gone.
#[tokio::test]
async fn a_result_for_a_replaced_handle_is_dropped() {
    let mut bench = Bench::new(&[(OLLAMA, FixKind::Install)]);
    let mut host = bench.ready().await;
    bench.break_part(&host, OLLAMA);
    let run = bench.run().await;
    let old = bench.checks.hold_next(OLLAMA);
    host.send(Command::CheckPart(OLLAMA));
    let before = bench.checks.count(OLLAMA);
    wait_until("the old check runs", || {
        bench.checks.count(OLLAMA) == before + 1
    })
    .await;
    bench.checks.works(OLLAMA);
    let new = bench.checks.hold_next(OLLAMA);
    run.succeeds();
    wait_until("the new check runs", || {
        bench.checks.count(OLLAMA) == before + 2
    })
    .await;
    wait_until("the old check is gone", || old.is_closed()).await;
    host.held_then_withdrawn().await;
    assert!(fixes_in(&host.snap())[0].open);
    new.send(()).unwrap();
    assert_eq!(host.fixed().await.text, fixed(FixKind::Install, "Ollama"));
    host.wait_ready(RuntimeKind::Pi).await;
    bench.end(host).await;
}
