//! The parts EVY needs: when each is checked, how it is, and what holds the work back. The checks
//! are scripted ([`Script`]); the agent's session is the fake agent's own.

use std::collections::BTreeSet;

use async_trait::async_trait;
use evy_contracts::MCP;
use evy_contracts::parts::{PartHealth, PartStatus, SubCheck};
use evy_contracts::runtime_names::mcp_tool_name;
use evy_host::api::{ModelState, PromptRefusal};
use evy_host::config::Settings;
use evy_host::config::parts::{Limit, packaged};
use evy_host::engine::{CheckFault, Checked};
use evy_host::model::check::ModelFault;

use super::approval_models::{held_intent, next_call, unchecked};
use super::tools::{Computer, NEW};
use super::*;

#[path = "parts/agents.rs"]
mod agents;
#[path = "parts/claude.rs"]
mod claude;
#[path = "parts/steps.rs"]
mod steps;

/// What a check is asked of.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Of {
    Server,
    Model,
    Claude,
    /// The model only the agent's profile names.
    AgentsModel,
    Agent,
}

fn of(checked: &Checked) -> Of {
    match checked {
        Checked::Server { .. } => Of::Server,
        Checked::Agent { .. } => Of::Agent,
        Checked::Claude => Of::Claude,
        Checked::Model(target) if target.model == Settings::defaults().model().id() => Of::Model,
        Checked::Model(_) => Of::AgentsModel,
    }
}

type Verdict = oneshot::Sender<Result<(), CheckFault>>;

#[derive(Default)]
struct Said {
    /// The full checks that wait for the test.
    held: BTreeSet<Of>,
    looks: BTreeMap<Of, Result<Vec<SubCheck>, CheckFault>>,
    /// The next quick look at this waits for the test, and then finds what was said as it began.
    held_look: Option<(Of, oneshot::Receiver<()>)>,
    /// Every full check that was asked for, in order.
    checked: Vec<Checked>,
    looked: usize,
}

/// Checks as a test says: each passes unless it is told otherwise.
struct Script {
    said: Mutex<Said>,
    /// Gets each full check that is held.
    asks: mpsc::UnboundedSender<(Of, Verdict)>,
}

impl Script {
    fn holding(held: &[Of]) -> (Arc<Script>, Asks) {
        let (asks, asked) = mpsc::unbounded_channel();
        let script = Arc::new(Script {
            said: Mutex::default(),
            asks,
        });
        script.hold(held);
        (script, Asks(asked))
    }

    /// Full checks of `held` wait for the test from now on.
    fn hold(&self, held: &[Of]) {
        self.said.lock().unwrap().held = held.iter().copied().collect();
    }

    /// Quick looks at `of` find `result` from now on.
    fn look_finds(&self, of: Of, result: Result<Vec<SubCheck>, CheckFault>) {
        self.said.lock().unwrap().looks.insert(of, result);
    }

    /// The next quick look at `of` ends when the test says so.
    fn hold_look(&self, of: Of) -> oneshot::Sender<()> {
        let (end, ended) = oneshot::channel();
        self.said.lock().unwrap().held_look = Some((of, ended));
        end
    }

    /// How many full checks of `what` were asked for.
    fn checks(&self, what: Of) -> usize {
        let said = self.said.lock().unwrap();
        said.checked.iter().filter(|c| of(c) == what).count()
    }

    fn looked(&self) -> usize {
        self.said.lock().unwrap().looked
    }
}

#[async_trait]
impl PartChecks for Script {
    async fn look(&self, asked: &Checked) -> Result<Vec<SubCheck>, CheckFault> {
        let (found, held) = {
            let mut said = self.said.lock().unwrap();
            said.looked += 1;
            let found = said.looks.get(&of(asked)).cloned();
            let held = said.held_look.take_if(|(held, _)| *held == of(asked));
            (found, held)
        };
        if let Some((_, ended)) = held {
            ended.await.unwrap();
        }
        found.unwrap_or_else(|| Ok(Vec::new()))
    }

    async fn check(&self, asked: &Checked) -> Result<(), CheckFault> {
        let what = of(asked);
        let held = {
            let mut said = self.said.lock().unwrap();
            said.checked.push(asked.clone());
            said.held.contains(&what)
        };
        if !held {
            return Ok(());
        }
        let (verdict, answer) = oneshot::channel();
        self.asks.send((what, verdict)).unwrap();
        answer.await.unwrap()
    }
}

struct Asks(mpsc::UnboundedReceiver<(Of, Verdict)>);

impl Asks {
    async fn next(&mut self) -> (Of, Verdict) {
        timeout(TIMING.timeout(), self.0.recv())
            .await
            .expect("no full check was asked for in time")
            .unwrap()
    }

    /// The next one, which is of `what`.
    async fn of(&mut self, what: Of) -> Verdict {
        let (asked, verdict) = self.next().await;
        assert_eq!(asked, what);
        verdict
    }
}

fn checked_by(script: &Arc<Script>) -> Opts {
    let checks: Arc<dyn PartChecks> = script.clone();
    Opts {
        checks: Some(checks),
        ..Opts::default()
    }
}

/// How long the full check of `part` may take.
fn limit(part: PartId) -> Duration {
    let entry = packaged().iter().find(|entry| entry.id == part).unwrap();
    Limit::total(&entry.full.limit, &Settings::defaults())
}

fn silent() -> CheckFault {
    let address = Settings::defaults().model().ollama().base();
    ModelFault::Silent { address }.into()
}

fn not_listed() -> CheckFault {
    let model = Settings::defaults().model().id().to_owned();
    let address = Settings::defaults().model().ollama().base();
    ModelFault::NotListed { address, model }.into()
}

fn part(snap: &HostSnapshot, id: PartId) -> &PartStatus {
    let found = snap.parts.iter().find(|part| part.id == id);
    found.unwrap_or_else(|| panic!("no {id:?} in {:?}", snap.parts))
}

fn ids(parts: &[PartStatus]) -> Vec<PartId> {
    parts.iter().map(|part| part.id).collect()
}

fn failed(reason: impl Into<String>) -> PartHealth {
    let reason = reason.into();
    PartHealth::Failed { reason }
}

/// The parts `snap` says failed.
fn broken(snap: &HostSnapshot) -> Vec<PartId> {
    match &snap.blocked {
        Some(Blocked::Failed { parts }) => ids(parts),
        _ => Vec::new(),
    }
}

/// The parts `snap` waits for.
fn waited_for(snap: &HostSnapshot) -> Vec<PartId> {
    match &snap.blocked {
        Some(Blocked::GettingReady { parts }) => ids(parts),
        _ => Vec::new(),
    }
}

const PI: PartId = PartId::Pi;

impl Host {
    async fn wait_part(&mut self, id: PartId, wanted: PartHealth) -> HostSnapshot {
        self.wait_snap(&format!("{id:?} {wanted:?}"), |s| {
            s.parts.iter().any(|p| p.id == id && p.health == wanted)
        })
        .await
    }

    async fn wait_broken(&mut self, parts: &[PartId]) -> HostSnapshot {
        self.wait_snap(&format!("{parts:?} failed"), |s| broken(s) == parts)
            .await
    }

    /// The next quick looks are due.
    fn look(&self) {
        let mut every = Duration::ZERO;
        Settings::defaults_with(|o| every = o.timing.model.poll_interval).unwrap();
        self.clock.advance(every);
    }

    async fn part_checked(&mut self) -> PartStatus {
        let event = self
            .wait_event(|e| matches!(e, Event::PartChecked(_)))
            .await;
        let Event::PartChecked(status) = event else {
            unreachable!()
        };
        status
    }

    /// The run of `schedule` came due and was not tried: one that is refused fails in its chat.
    async fn leaves_its_run_waiting(&mut self, schedule: &Schedule) {
        // The scheduler is due to look now, and does before the second of these is taken.
        (self.clock).advance(Settings::defaults().engine().scheduler.tick);
        for _ in 0..2 {
            self.refused(None, &FX.prompts.greeting).await;
        }
        assert!(self.snap().active_turn.is_none());
        let tried = |e: &Event| is_turn_end(e, &schedule.conversation_id);
        assert!(!self.seen.iter().any(tried), "the run was tried");
    }
}

/// The session the fake Pi opened, by its file.
fn opened(fixture: &HostFixture) -> Option<String> {
    let folder = fixture.fakes.pi.describe().session_cwd;
    let names = std::fs::read_dir(folder).ok()?;
    names
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with(&FX.session_prefixes.native))
        .find_map(|name| {
            let name = name.strip_suffix(&FAKE.session_files.extension)?;
            Some(name.trim_end_matches('.').to_owned())
        })
}

#[tokio::test]
async fn a_host_with_every_part_ready_is_not_blocked() {
    let fixture = HostFixture::new();
    let mut host = fixture.ready().await;
    let snap = host.snap();
    assert_eq!(snap.blocked, None);
    let required: Vec<PartId> = (packaged().iter())
        .map(|part| part.id)
        .filter(|id| ![PartId::Hermes, PartId::Claude].contains(id))
        .collect();
    assert_eq!(ids(&snap.parts), required);
    for part in &snap.parts {
        assert_eq!(part.health, PartHealth::Ready, "{part:?}");
        assert_eq!((&part.step, part.waits_for), (&None, None), "{part:?}");
    }
    let model = part(&snap, PartId::LocalModel).checked.clone().unwrap();
    assert!(model.contains(Settings::defaults().model().id()), "{model}");
    host.shutdown().await;
}

#[tokio::test]
async fn a_failed_part_is_in_the_snapshot_with_its_reason() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Server]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    asks.of(Of::Server).await.send(Err(silent())).unwrap();
    let snap = host.wait_broken(&[PartId::Ollama]).await;
    let ollama = part(&snap, PartId::Ollama);
    assert_eq!(ollama.health, failed(silent().reason()));
    assert_eq!(ollama.name, "Ollama");
    host.shutdown().await;
}

#[tokio::test]
async fn a_failed_part_blocks_messages_schedules_and_tool_calls() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let (script, mut asks) = Script::holding(&[]);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, checked_by(&script)).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;

    script.hold(&[Of::Model]);
    script.look_finds(Of::Model, Err(not_listed()));
    host.look();
    host.wait_broken(&[PartId::LocalModel]).await;
    // EVY's own tools need neither the model nor the classifier.
    let tool = mcp_tool_name(&MCP.server_name, &MCP.tools[0].name);
    let own = json!({"tool": tool, "arguments": {}});
    assert!(allowed(&hook.check("own", &own).await));
    let reply = hook.check("write", call("workspace_write")).await;
    assert!(denied(&reply, reason("unavailable")), "{reply}");
    let error = host.finish(&chat).await.error.unwrap();
    assert!(error.contains(&not_listed().reason()), "{error}");

    let why = host.refused(None, &FX.prompts.greeting).await;
    assert!(why.contains(&not_listed().reason()), "{why}");
    assert_eq!(host.refusal(), PromptRefusal::RuntimeFailed);
    let now = now_ms();
    let due = now + FX.scheduling.scheduled_tool_due_in_ms;
    let schedule = schedule_for(&host, Frequency::Once, now, due);
    host.pass_ms(FX.scheduling.scheduled_tool_due_in_ms);
    host.leaves_its_run_waiting(&schedule).await;

    // The check waited for the task to end. Once it passes, the schedule goes out.
    script.look_finds(Of::Model, Ok(Vec::new()));
    asks.of(Of::Model).await.send(Ok(())).unwrap();
    host.wait_event(|e| {
        matches!(
            e,
            Event::TurnStarted {
                scheduled: true,
                ..
            }
        )
    })
    .await;
    host.shutdown().await;
}

#[tokio::test]
async fn a_part_that_is_not_required_now_blocks_nothing() {
    let fixture = HostFixture::new();
    fixture.fakes.hermes.fail_next_prepare();
    let mut host = fixture.ready().await;
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let snap = host.wait_rollback_or_stay().await;
    assert_eq!(snap.blocked, None);
    assert!(!ids(&snap.parts).contains(&PartId::Hermes));
    host.send(Command::CheckPart(PartId::Hermes));
    host.wait_logged("agent.hermes is not needed now").await;
    host.shutdown().await;
}

impl Host {
    /// A switch ended with an error and the agent in use never stopped.
    async fn wait_rollback_or_stay(&mut self) -> HostSnapshot {
        self.wait_snap("the switch failed", |s| {
            s.switch.as_ref().is_some_and(|w| w.error.is_some())
        })
        .await
    }
}

#[tokio::test]
async fn independent_checks_at_start_run_together() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Server, Of::Agent]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    // Neither is answered before both were asked.
    let both = [asks.next().await, asks.next().await];
    let asked: BTreeSet<Of> = both.iter().map(|(of, _)| *of).collect();
    assert_eq!(asked, [Of::Server, Of::Agent].into());
    for (_, verdict) in both {
        verdict.send(Ok(())).unwrap();
    }
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

#[tokio::test]
async fn a_dependent_check_starts_when_what_it_needs_passes() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Server, Of::Model]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    let server = asks.of(Of::Server).await;
    let snap = host.wait_part(PI, PartHealth::Ready).await;
    let model = part(&snap, PartId::LocalModel);
    assert_eq!(model.waits_for, Some(PartId::Ollama));
    assert_eq!(script.checks(Of::Model), 0);
    server.send(Ok(())).unwrap();
    asks.of(Of::Model).await.send(Ok(())).unwrap();
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

#[tokio::test]
async fn a_slow_check_delays_no_other_check() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Model]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    let _slow = asks.of(Of::Model).await;
    let snap = host
        .wait_snap("all but the model", |s| {
            waited_for(s) == [PartId::LocalModel]
        })
        .await;
    let ready = |part: &&PartStatus| part.health == PartHealth::Ready;
    assert_eq!(
        snap.parts.iter().filter(ready).count(),
        snap.parts.len() - 1
    );
    host.shutdown().await;
}

#[tokio::test]
async fn the_loop_takes_commands_while_checks_run() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Server, Of::Agent]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    let _running = [asks.next().await, asks.next().await];
    let why = host.refused(None, &FX.prompts.greeting).await;
    assert!(why.contains("getting ready"), "{why}");
    assert_eq!(host.refusal(), PromptRefusal::NotReady);
    assert!(host.list().await.is_empty());
    host.shutdown().await;
}

#[tokio::test]
async fn a_check_that_runs_out_of_time_is_failed() {
    let late = CheckFault::from(ModelFault::Late).reason();
    let model = (Of::Model, PartId::LocalModel);
    for (held, id) in [(Of::Server, PartId::Ollama), model, (Of::Agent, PI)] {
        let fixture = HostFixture::new();
        let (script, mut asks) = Script::holding(&[held]);
        let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
        let mut slow = asks.of(held).await;
        host.clock.advance(limit(id));
        let snap = host.wait_broken(&[id]).await;
        assert_eq!(part(&snap, id).health, failed(&late));
        timeout(TIMING.timeout(), slow.closed())
            .await
            .expect("still checking");
        host.shutdown().await;
    }
}

#[tokio::test]
async fn an_install_that_reports_progress_is_checking_not_failed() {
    let fixture = HostFixture::new();
    let model = Arc::new(NoopModelManager::new());
    let step = "downloading Ollama".to_owned();
    model.say(|s| s.state = ModelState::Installing { step: step.clone() });
    let opts = Opts {
        model: model.clone(),
        ..Opts::default()
    };
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    let snap = host.wait_part(PI, PartHealth::Ready).await;
    let ollama = part(&snap, PartId::Ollama);
    assert_eq!(ollama.health, PartHealth::Checking);
    assert_eq!(ollama.step.as_deref(), Some(step.as_str()));

    host.clock.advance(limit(PartId::Ollama));
    model.say(|s| {
        s.state = ModelState::Pulling {
            status: String::new(),
            completed: Some(41),
            total: Some(100),
        };
    });
    let snap = host
        .wait_snap("the download", |s| {
            part(s, PartId::LocalModel).step.is_some()
        })
        .await;
    assert_eq!(part(&snap, PartId::Ollama).health, PartHealth::Ready);
    let pulled = part(&snap, PartId::LocalModel);
    assert_eq!(pulled.health, PartHealth::Checking);
    assert_eq!(pulled.step.as_deref(), Some("downloading, 41%"));
    assert_eq!(waited_for(&snap), [PartId::LocalModel]);

    model.say(|s| s.state = ModelState::Ready);
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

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

#[tokio::test]
async fn only_a_full_check_makes_a_part_ready() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Model]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    script.look_finds(Of::Model, Err(not_listed()));
    asks.of(Of::Model).await.send(Err(not_listed())).unwrap();
    host.wait_broken(&[PartId::LocalModel]).await;
    // A look that finds it again is only a reason to check.
    script.look_finds(Of::Model, Ok(Vec::new()));
    host.look();
    let verdict = asks.of(Of::Model).await;
    host.refused(None, &FX.prompts.greeting).await;
    assert_eq!(broken(&host.snap()), [PartId::LocalModel]);
    verdict.send(Ok(())).unwrap();
    host.wait_ready(RuntimeKind::Pi).await;

    // What no look can see is not tried again by itself.
    script.hold(&[Of::Model]);
    host.send(Command::CheckPart(PartId::LocalModel));
    let wrong = CheckFault::from(ModelFault::WrongAnswer);
    asks.of(Of::Model).await.send(Err(wrong)).unwrap();
    host.wait_broken(&[PartId::LocalModel]).await;
    let looked = script.looked();
    host.look();
    waits::until("a look", TIMING.timeout(), || script.looked() == looked + 3).await;
    host.refused(None, &FX.prompts.greeting).await;
    assert_eq!(script.checks(Of::Model), 3);
    assert_eq!(broken(&host.snap()), [PartId::LocalModel]);
    host.shutdown().await;
}

#[tokio::test]
async fn a_late_result_for_a_replaced_version_is_dropped() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Server]);
    let model = Arc::new(NoopModelManager::new());
    let opts = Opts {
        model: model.clone(),
        ..checked_by(&script)
    };
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    let mut earlier = asks.of(Of::Server).await;
    let step = "replacing it".to_owned();
    model.say(|s| s.state = ModelState::Updating { step });
    timeout(TIMING.timeout(), earlier.closed())
        .await
        .expect("still checking the earlier version");
    model.say(|s| {
        s.state = ModelState::Ready;
        s.version = Some(NEW.to_owned());
    });
    let current = asks.of(Of::Server).await;
    assert!(earlier.send(Err(silent())).is_err());
    current.send(Ok(())).unwrap();
    let snap = host.wait_ready(RuntimeKind::Pi).await;
    let checked = part(&snap, PartId::Ollama).checked.clone().unwrap();
    assert!(checked.contains(NEW), "{checked}");
    host.shutdown().await;
}

/// A look began, and what it looked at was replaced and checked before it ended.
#[tokio::test]
async fn a_late_look_at_what_was_replaced_is_dropped() {
    for (what, id) in [
        (Of::Server, PartId::Ollama),
        (Of::Model, PartId::LocalModel),
    ] {
        let fixture = HostFixture::new();
        let (script, _asks) = Script::holding(&[]);
        let model = Arc::new(NoopModelManager::new());
        let opts = Opts {
            model: model.clone(),
            ..checked_by(&script)
        };
        let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
        script.look_finds(what, Err(silent()));
        let late = script.hold_look(what);
        host.look();
        let all = "the looks at the server, the model and the agent";
        waits::until(all, TIMING.timeout(), || script.looked() == 3).await;
        script.look_finds(what, Ok(Vec::new()));
        let step = "replacing it".to_owned();
        model.say(|s| s.state = ModelState::Updating { step });
        host.wait_part(id, PartHealth::Checking).await;
        model.say(|s| s.state = ModelState::Ready);
        host.wait_ready(RuntimeKind::Pi).await;
        // Were it taken, the check that follows would wait for the test.
        script.hold(&[what]);
        late.send(()).unwrap();
        for _ in 0..2 {
            host.send(Command::CheckPart(PartId::Settings));
            host.part_checked().await;
        }
        assert_eq!(host.snap().blocked, None, "{what:?}");
        assert_eq!(script.checks(what), 2, "{what:?}");
        host.shutdown().await;
    }
}

#[tokio::test]
async fn a_model_that_answers_late_is_too_slow_not_broken() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Model]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    let limit = Settings::defaults().engine().page_subject.timeout;
    let slow = CheckFault::from(ModelFault::TooSlow {
        took: limit * 2,
        limit,
    });
    asks.of(Of::Model).await.send(Err(slow.clone())).unwrap();
    let snap = host.wait_broken(&[PartId::LocalModel]).await;
    assert_eq!(
        part(&snap, PartId::LocalModel).health,
        failed(slow.reason())
    );
    let took = format!("{:.1} s", (limit * 2).as_secs_f64());
    assert!(slow.reason().contains(&took), "{}", slow.reason());
    let broken = CheckFault::from(ModelFault::WrongAnswer).reason();
    assert_ne!(slow.reason(), broken);
    host.shutdown().await;
}

#[tokio::test]
async fn a_failed_sub_check_is_shown_and_does_not_fail_its_part() {
    let fixture = HostFixture::new();
    let (script, _asks) = Script::holding(&[]);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, checked_by(&script)).await;
    let browser = SubCheck {
        name: "the browser server".to_owned(),
        failure: Some("it could not be installed".to_owned()),
    };
    script.look_finds(Of::Agent, Ok(vec![browser.clone()]));
    host.look();
    let snap = host
        .wait_snap("the sub-check", |s| {
            part(s, PI).sub_checks == std::slice::from_ref(&browser)
        })
        .await;
    assert_eq!(part(&snap, PI).health, PartHealth::Ready);
    assert_eq!(snap.blocked, None);
    host.shutdown().await;
}

#[tokio::test]
async fn a_server_that_does_not_answer_fails_ollama_and_the_model_waits() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Server]);
    let model = Arc::new(NoopModelManager::new());
    let why = "Ollama did not start: port taken";
    model.say(|s| s.state = ModelState::Failed(why.to_owned()));
    let opts = Opts {
        model: model.clone(),
        ..checked_by(&script)
    };
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    asks.of(Of::Server).await.send(Err(silent())).unwrap();
    let snap = host.wait_broken(&[PartId::Ollama]).await;
    assert_eq!(part(&snap, PartId::Ollama).health, failed(why));
    let waiting = part(&snap, PartId::LocalModel);
    assert_eq!(waiting.health, PartHealth::Checking);
    assert_eq!(waiting.waits_for, Some(PartId::Ollama));
    assert_eq!(script.checks(Of::Model), 0);

    // The server its manager brings up after that is another one to check.
    model.say(|s| s.state = ModelState::Ready);
    asks.of(Of::Server).await.send(Ok(())).unwrap();
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

#[tokio::test]
async fn a_model_that_fails_its_check_leaves_ollama_ready() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Model]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    asks.of(Of::Model).await.send(Err(not_listed())).unwrap();
    let snap = host.wait_broken(&[PartId::LocalModel]).await;
    assert_eq!(part(&snap, PartId::Ollama).health, PartHealth::Ready);
    host.shutdown().await;

    // Nor does what its manager says of the model, while the server answers.
    let model = Arc::new(NoopModelManager::new());
    let why = "the download failed";
    model.say(|s| s.state = ModelState::Failed(why.to_owned()));
    let opts = Opts {
        model,
        ..Opts::default()
    };
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    let snap = host.wait_broken(&[PartId::LocalModel]).await;
    assert_eq!(part(&snap, PartId::Ollama).health, PartHealth::Ready);
    assert_eq!(part(&snap, PartId::LocalModel).health, failed(why));
    host.shutdown().await;
}

#[tokio::test]
async fn a_remote_address_that_does_not_answer_fails_the_model() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Model]);
    let model = Arc::new(NoopModelManager::new());
    model.say(|s| s.local = false);
    let opts = Opts {
        model,
        ..checked_by(&script)
    };
    let mut host = Host::start(&fixture.dir, &fixture.fakes, opts);
    asks.of(Of::Model).await.send(Err(silent())).unwrap();
    let snap = host.wait_broken(&[PartId::LocalModel]).await;
    assert_eq!(
        part(&snap, PartId::LocalModel).health,
        failed(silent().reason())
    );
    assert!(!ids(&snap.parts).contains(&PartId::Ollama));
    assert_eq!(script.checks(Of::Server), 0);
    host.shutdown().await;
}

#[tokio::test]
async fn a_full_check_asked_for_answers_its_asker_when_the_part_is_ready() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[]);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, checked_by(&script)).await;
    script.hold(&[Of::Model]);
    host.send(Command::CheckPart(PartId::LocalModel));
    let verdict = asks.of(Of::Model).await;
    // It was ready and stays so until the check says otherwise.
    assert_eq!(host.snap().blocked, None);
    assert!(
        !(host.seen.iter()).any(|e| matches!(e, Event::PartChecked(_))),
        "answered before the check ended"
    );
    verdict.send(Ok(())).unwrap();
    let status = host.part_checked().await;
    assert_eq!(
        (status.id, status.health),
        (PartId::LocalModel, PartHealth::Ready)
    );
    host.shutdown().await;
}

#[tokio::test]
async fn two_askers_of_one_check_get_one_result() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[]);
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, checked_by(&script)).await;
    script.hold(&[Of::Model]);
    host.send(Command::CheckPart(PartId::LocalModel));
    let verdict = asks.of(Of::Model).await;
    host.send(Command::CheckPart(PartId::LocalModel));
    host.refused_nothing().await;
    verdict.send(Err(not_listed())).unwrap();
    for _ in 0..2 {
        let status = host.part_checked().await;
        assert_eq!(status.health, failed(not_listed().reason()));
    }
    assert_eq!(script.checks(Of::Model), 2, "one at the start and one here");
    host.shutdown().await;
}

impl Host {
    /// Every command sent before this was taken.
    async fn refused_nothing(&mut self) {
        self.send(Command::RestartRuntime);
        self.wait_logged("restarting Pi on request").await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn blocked_names_closing_a_switch_a_rollback_and_an_update() {
    let fixture = HostFixture::new();
    let (pi, hermes) = (&fixture.fakes.pi, &fixture.fakes.hermes);
    let mut host = fixture.ready().await;
    let stopping = pi.hold_next_stop();
    let going_back = hermes.hold_next_stop();
    hermes.fail_next_starts(1);
    host.send(Command::SwitchRuntime(RuntimeKind::Hermes));
    let to = RuntimeKind::Hermes;
    host.wait_snap("the switch", |s| {
        s.blocked == Some(Blocked::Switching { to })
    })
    .await;
    stopping.notify_one();
    let to = RuntimeKind::Pi;
    host.wait_snap("the rollback", |s| {
        s.blocked == Some(Blocked::SwitchingBack { to })
    })
    .await;
    going_back.notify_one();
    host.wait_rollback().await;
    pi.hold_turns().unwrap();
    let (_chat, _hook) = host.streaming(&FX.prompts.greeting).await;
    host.shutdown().await;
    assert_eq!(host.snap().blocked, Some(Blocked::Closing));

    let computer = Computer::new();
    let adapter = computer.tool("pi-acp");
    adapter.publish(NEW);
    let gate = adapter.hold_updates();
    let mut host = computer.start().await;
    host.first_check();
    let tool = "Pi's ACP adapter".to_owned();
    host.wait_snap("the update", |s| {
        s.blocked == Some(Blocked::Updating { tool: tool.clone() })
    })
    .await;
    gate.notify_one();
    host.wait_ready(RuntimeKind::Pi).await;
    host.shutdown().await;
}

#[tokio::test]
async fn a_running_task_is_not_a_reason_of_blocked() {
    let (_fixture, mut host) = approval_host(Opts::default()).await;
    let (chat, _hook) = host.streaming(&FX.prompts.greeting).await;
    let next = host.queue_next().await;
    let snap = host.snap();
    assert!(snap.active_turn.is_some());
    assert_eq!(snap.waiting, [next]);
    assert_eq!(snap.blocked, None);
    host.stop(&chat).await;
    host.shutdown().await;
}

#[tokio::test]
async fn a_running_engine_has_its_stores_ready_and_checks_none_of_them() {
    let fixture = HostFixture::new();
    let (script, mut asks) = Script::holding(&[Of::Server, Of::Agent]);
    let mut host = Host::start(&fixture.dir, &fixture.fakes, checked_by(&script));
    let _running = [asks.next().await, asks.next().await];
    let snap = host
        .wait_snap("the checks run", |s| waited_for(s).contains(&PI))
        .await;
    for id in [
        PartId::DataFolder,
        PartId::ChatStore,
        PartId::PermissionStore,
        PartId::Settings,
        PartId::Sync,
    ] {
        let store = part(&snap, id);
        assert_eq!(store.health, PartHealth::Ready, "{id:?}");
        assert_eq!(store.checked, None, "{id:?}");
        // Asked for, it is answered from the start.
        host.send(Command::CheckPart(id));
        assert_eq!(host.part_checked().await.id, id);
    }
    assert_eq!(script.said.lock().unwrap().checked.len(), 2);
    host.shutdown().await;
}

/// The model names no page in time: the call is refused at its deadline, and the check that this
/// set off goes on for the model's health alone.
#[tokio::test]
async fn a_check_for_a_held_call_ends_at_the_calls_deadline() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let (script, mut asks) = Script::holding(&[]);
    let (started, mut names) = mpsc::unbounded_channel();
    let opts = Opts {
        pages: Some(Arc::new(move |_address, _title| {
            let (reply, answer) = oneshot::channel::<String>();
            started.send(reply).unwrap();
            Box::pin(async move { answer.await.ok() })
        })),
        ..checked_by(&script)
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    script.hold(&[Of::Model]);
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let held = hook.ask("page", call("public_page"));
    let name = timeout(TIMING.timeout(), names.recv()).await.unwrap();
    let left = FX.approvals.short.page_subject_timeout_ms;
    let time = approval_models::approval_timeout();
    host.clock.advance(time.checked_sub(left).unwrap());
    drop(name);

    let reply = held.await.unwrap().unwrap();
    assert!(denied(&reply, reason("unavailable")), "{reply}");
    let verdict = asks.of(Of::Model).await;
    let ended = host.finish(&chat).await.error;
    assert_eq!(ended.as_deref(), Some(unchecked("page_in_time")));
    // Nobody waits for the check any more, and it still counts.
    assert_eq!(host.snap().blocked, None);
    verdict.send(Err(not_listed())).unwrap();
    host.wait_broken(&[PartId::LocalModel]).await;
    host.shutdown().await;
}

/// A reading that failed may only mean that the model was busy with the task, which goes on when the
/// second one answers.
#[tokio::test]
async fn a_failed_reading_of_a_request_has_the_model_checked_after_the_task() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let (script, _asks) = Script::holding(&[]);
    let (intent, mut readings) = held_intent();
    let opts = Opts {
        intent,
        ..checked_by(&script)
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let write = hook.ask("write", call("workspace_write"));
    drop(next_call(&mut readings).await);
    let nothing = neutral_intent()(&FX.prompts.greeting).await.unwrap();
    next_call(&mut readings).await.send(nothing).unwrap();
    assert!(allowed(&write.await.unwrap().unwrap()));
    assert_eq!(script.checks(Of::Model), 1, "the task runs");
    host.stop(&chat).await;
    waits::until("the check", TIMING.timeout(), || {
        script.checks(Of::Model) == 2
    })
    .await;
    host.shutdown().await;
}

/// Nothing was sent to it, so nothing was learned of it.
#[tokio::test]
async fn a_model_that_was_not_asked_what_i_allowed_is_not_checked_again() {
    let fixture = HostFixture::new();
    fixture.fakes.pi.hold_turns().unwrap();
    let (script, _asks) = Script::holding(&[]);
    let opts = Opts {
        intent: Arc::new(|_| Box::pin(std::future::ready(Some("not_loopback".to_owned())))),
        ..checked_by(&script)
    };
    let mut host = Host::ready(&fixture.dir, &fixture.fakes, opts).await;
    let (chat, hook) = host.streaming(&FX.prompts.greeting).await;
    let reply = hook.check("write", call("workspace_write")).await;
    assert!(denied(&reply, reason("unavailable")), "{reply}");
    let ended = host.finish(&chat).await.error;
    assert_eq!(ended.as_deref(), Some(unchecked("request_not_asked")));
    waits::never("a check", || script.checks(Of::Model) > 1).await;
    host.shutdown().await;
}
