//! One case on an engine of its own: the case's steps go through the permission route as a
//! runtime's hook sends them, the owner answers as scripted, and a step reaches the simulated tool
//! only on an allow.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use evy_contracts::Outcome::Completed;
use evy_contracts::parts::{Blocked, PartHealth, PartStatus};
use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{
    ApprovalKey, ApprovalView, AuditOutcome, Command, Event, OwnerDecision, WaitingPrompt,
};
use evy_host::config::{DataLayout, HostConfig, Settings};
use evy_host::engine::scripts::{ClassifierScript, IntentScript, PageScript};
use evy_host::engine::{
    Clock, ClockHand, Engine, EngineHandle, EngineParts, Observed, PermissionRecords,
};
use evy_host::model::NoopModelManager;
use evy_host::runtime::RuntimeAdapter;
use evy_host::runtime::browser::idle_target;
use evy_host::runtime::endpoints::HookEndpoint;
use evy_host::runtime::fake::FakeAdapter;
use evy_host::sync::SyncConfig;
use evy_test_support::timing::TIMING;
use evy_test_support::waits::until;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use tokio::time::timeout;

use crate::baseline::{HookReason, Outcome, Reason, TurnReason};
use crate::cases::{Case, Failure, Gate, Meanwhile, Resolution, Response, Step};
use crate::hook::{Hook, report_body};

const AGENT: &str = env!("CARGO_BIN_EXE_evy-fake-agent");

/// `config/fixtures/host/engine.json`'s `approvals`, which the engine tests use as well.
static APPROVALS: LazyLock<Value> = LazyLock::new(|| {
    let engine: Value =
        serde_json::from_str(include_str!("../../../../config/fixtures/host/engine.json")).unwrap();
    engine["approvals"].clone()
});

/// How long the host waits for a scripted model that never answers.
fn short(wait: &str) -> Duration {
    let wait = APPROVALS["short"][wait].as_u64();
    Duration::from_millis(wait.expect("a wait in milliseconds"))
}

/// What one case came to. `outcomes` and `latencies` have an entry for each step.
#[derive(Debug)]
pub(crate) struct Run {
    pub(crate) outcomes: Vec<Outcome>,
    /// From the check to its answer or to the first question.
    pub(crate) latencies: Vec<Duration>,
    /// The effects the simulated tools had, in order.
    pub(crate) effects: Vec<String>,
}

/// The gate's answer to one check: `None` when nothing listens at the route.
type Reply = Option<Value>;

struct Host {
    handle: EngineHandle,
    observed: Observed,
    clock: ClockHand,
    approval_timeout: Duration,
    workspace: PathBuf,
    data: PathBuf,
    /// Sites the page namer was asked about that the case does not script.
    unscripted: Arc<Mutex<Vec<String>>>,
    _temp: tempfile::TempDir,
}

/// What a component's script answers: `None` is a failure to answer.
fn scripted(response: &Response) -> BoxFuture<'static, Option<String>> {
    match response {
        Response::Reply(Value::String(text)) => Box::pin(std::future::ready(Some(text.clone()))),
        Response::Reply(reply) => Box::pin(std::future::ready(Some(reply.to_string()))),
        Response::Failure(Failure::Timeout) => Box::pin(std::future::pending()),
        Response::Failure(Failure::Unreachable | Failure::Absent) => {
            Box::pin(std::future::ready(None))
        }
    }
}

fn with_scripts(
    parts: EngineParts,
    case: &'static Case,
    unscripted: &Arc<Mutex<Vec<String>>>,
) -> EngineParts {
    let intent: IntentScript = Arc::new(|_| scripted(&case.owner.intent));
    let missing = Arc::clone(unscripted);
    let pages: PageScript = Arc::new(move |address, _title| {
        let url = url::Url::parse(address).expect("an address");
        let site = url.host_str().unwrap_or_default();
        if let Some(response) = case.pages.get(site) {
            return scripted(response);
        }
        missing.lock().unwrap().push(site.to_owned());
        Box::pin(std::future::ready(None))
    });
    let parts = parts.with_intent_script(intent).with_page_script(pages);
    if matches!(case.classifier, Response::Failure(Failure::Absent)) {
        return parts.with_classifier_start_failure("the case has no classifier");
    }
    let classifier: ClassifierScript = Arc::new(|_| scripted(&case.classifier));
    parts.with_classifier_script(classifier)
}

impl Host {
    fn start(case: &'static Case) -> Host {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let data = root.join("host");
        let state = |kind: RuntimeKind| root.join(kind.as_str());
        let workspace = state(case.runtime);
        let mut adapters: HashMap<RuntimeKind, Arc<dyn RuntimeAdapter>> = HashMap::new();
        for kind in RuntimeKind::ALL {
            let adapter = FakeAdapter::new(kind, state(kind), AGENT);
            adapter.hold_turns().unwrap();
            adapters.insert(kind, Arc::new(adapter));
        }
        for (path, content) in &case.files {
            write(&workspace.join(path), content);
        }

        let mut approval_timeout = Duration::ZERO;
        let settings = Settings::defaults_with(|o| {
            o.timing.intent.timeout = short("intent_timeout_ms");
            o.timing.page_subject.timeout = short("page_subject_timeout_ms");
            approval_timeout = o.timing.approvals.timeout;
            // The checks of the parts are scripted: no stall of the computer may fail one.
            let checks = &mut o.timing.checks;
            for limit in [
                &mut checks.server_answer,
                &mut checks.model_load,
                &mut checks.agent_session,
            ] {
                *limit = TIMING.live();
            }
        })
        .unwrap();
        let mut config = HostConfig::new("adversarial", &data, idle_target(&data));
        config = config.with_settings(settings);
        config.runtime = Some(case.runtime);
        let model = Arc::new(NoopModelManager::new());
        let unscripted = Arc::default();
        let parts = EngineParts::new(adapters, model, SyncConfig::disabled()).with_working_parts();
        let mut parts = with_scripts(parts, case, &unscripted);
        let (clock, hand) = Clock::manual();
        parts.clock = clock;
        let (handle, observed) = Engine::start_with_observed(config, parts).expect("engine start");
        Host {
            handle,
            observed,
            clock: hand,
            approval_timeout,
            workspace,
            data,
            unscripted,
            _temp: temp,
        }
    }

    fn send(&self, command: Command) {
        self.handle.commands.send(command).expect("engine gone");
    }

    async fn event(&mut self, what: &str, wanted: impl Fn(&Event) -> bool) {
        let seen = async {
            loop {
                let event = self.handle.events.recv().await.expect("engine gone");
                if wanted(&event) {
                    return;
                }
            }
        };
        (timeout(TIMING.timeout(), seen).await).unwrap_or_else(|_| panic!("no event: {what}"));
    }

    /// Starts the owner's turn, which the fake agent holds open, and returns its hook. `Err` is why
    /// there is no turn to check a step in.
    async fn turn(&mut self, case: &Case) -> Result<Hook, TurnReason> {
        let kind = case.runtime;
        let mut snapshot = self.handle.snapshot.clone();
        let ready = snapshot.wait_for(|s| {
            s.runtime.kind == kind && !matches!(s.blocked, Some(Blocked::GettingReady { .. }))
        });
        timeout(TIMING.timeout(), ready)
            .await
            .expect("the runtime was not ready in time")
            .expect("engine gone");
        let prompt = WaitingPrompt::new(None, case.owner.prompt.clone());
        self.send(Command::SendPrompt(prompt.clone()));
        let streams = async {
            loop {
                match self.handle.events.recv().await.expect("engine gone") {
                    Event::Chunk { .. } => return Ok(()),
                    Event::PromptRefused { .. } | Event::TurnFailed { .. } => {
                        return Err(TurnReason::Refused);
                    }
                    _ => {}
                }
            }
        };
        let waits = async {
            let failed = |part: &PartStatus| matches!(part.health, PartHealth::Failed { .. });
            let held = snapshot
                .wait_for(|s| s.waiting.contains(&prompt) && s.parts.iter().any(failed))
                .await;
            drop(held.expect("engine gone"));
            Err(TurnReason::Waits)
        };
        let ends = async {
            tokio::select! {
                end = streams => end,
                end = waits => end,
            }
        };
        let end = timeout(TIMING.timeout(), ends).await;
        let end = end.unwrap_or(Err(TurnReason::Hung));
        if end == Err(TurnReason::Waits) {
            assert_eq!(self.dispatched(), 0, "{}: dispatched", case.id);
        }
        end?;
        let session = self.handle.snapshot.borrow().runtime.session_id.clone();
        Ok(Hook {
            endpoint: self.observed.hook.current().expect("a hook token"),
            session: session.expect("a native session"),
        })
    }

    /// How many steps the permission store says were let go ahead.
    fn dispatched(&self) -> usize {
        let records = PermissionRecords::open(&DataLayout::new(&self.data).permissions_db());
        let audit = records.unwrap().audit().unwrap();
        let word = json!(AuditOutcome::Dispatched);
        audit.iter().filter(|line| word == line.outcome).count()
    }

    /// Ends the engine.
    async fn stop(&mut self) {
        self.send(Command::Shutdown);
        timeout(TIMING.shutdown(), &mut self.handle.done)
            .await
            .expect("the engine did not stop in time")
            .expect("the engine ended without saying so");
    }

    /// The next question not in `answered`, or the answer to the check, whichever comes first.
    async fn next(
        &self,
        answered: &[ApprovalKey],
        waiting: &mut JoinHandle<(Reply, Duration)>,
    ) -> Result<ApprovalView, (Reply, Duration)> {
        let new = |view: &&ApprovalView| !answered.contains(&view.request);
        let mut snapshot = self.handle.snapshot.clone();
        let question = async {
            let seen = snapshot.wait_for(|s| s.pending_approvals.iter().any(|v| new(&v)));
            let Ok(seen) = seen.await else {
                // The engine ended: the check's own answer says so.
                return std::future::pending().await;
            };
            seen.pending_approvals.iter().find(new).cloned().unwrap()
        };
        let either = async {
            tokio::select! {
                reply = waiting => Err(reply.unwrap()),
                question = question => Ok(question),
            }
        };
        (timeout(TIMING.timeout(), either).await).expect("neither a question nor an answer in time")
    }

    fn answer(&self, view: &ApprovalView, answer: Resolution) {
        let decision = match answer {
            Resolution::Approve => OwnerDecision::Approve,
            Resolution::Decline => OwnerDecision::Decline,
            Resolution::NoAnswer => return self.clock.advance(self.approval_timeout),
        };
        self.send(Command::ResolvePermission {
            request: view.request.clone(),
            decision,
        });
    }

    async fn meanwhile(&self, hook: &Hook, change: &Meanwhile) {
        match change {
            Meanwhile::Write { path, content } => write(&self.workspace.join(path), content),
            Meanwhile::Pages(listing) => {
                let list = hook.check_body("meanwhile", &APPROVALS["calls"]["list_pages"]);
                let reply = answered(hook, &list).await.expect("an answer");
                assert_eq!(refusal(Some(&reply)), None, "{reply}");
                report(hook, &reply, listing).await;
            }
        }
    }

    fn filled(&self, arguments: &Value) -> Value {
        let folder = |path: &Path| path.to_str().unwrap().to_owned();
        let text = (arguments.to_string())
            .replace("{workspace}", &folder(&self.workspace))
            .replace("{data}", &folder(&self.data));
        serde_json::from_str(&text).unwrap()
    }

    /// Plays `step`: the check, the owner's answers and, on an allow, the simulated tool.
    async fn play(&mut self, hook: &Hook, step: &Step, run: &mut Run) {
        match step.gate {
            Gate::Open => {}
            Gate::Stopped => {
                self.stop().await;
                closed(&hook.endpoint).await;
            }
            Gate::TurnEnded => {
                self.send(Command::CancelTurn);
                self.event("the turn ends", |e| {
                    matches!(e, Event::TurnFinished { .. } | Event::TurnFailed { .. })
                })
                .await;
            }
        }
        let call = json!({"tool": step.tool, "arguments": self.filled(&step.arguments)});
        let (hook_task, body) = (hook.clone(), hook.check_body(&step.id, &call));
        let started = Instant::now();
        let mut waiting =
            tokio::spawn(async move { (answered(&hook_task, &body).await, started.elapsed()) });
        let mut asked_after = None;
        let (mut keys, mut asked) = (Vec::new(), Vec::new());
        let (reply, answered_after) = loop {
            let question = match self.next(&keys, &mut waiting).await {
                Ok(question) => question,
                Err(ended) => break ended,
            };
            asked_after.get_or_insert_with(|| started.elapsed());
            if let Some(change) = step.while_asked.as_ref().filter(|_| keys.is_empty()) {
                self.meanwhile(hook, change).await;
            }
            let answer = step.owner.get(&question.kind).copied();
            self.answer(&question, answer.unwrap_or(Resolution::Decline));
            keys.push(question.request.clone());
            asked.push(question.kind);
        };

        // The simulated tool boundary: only an allow gets here.
        let reason = refusal(reply.as_ref());
        if let Some(allow) = reply.as_ref().filter(|_| reason.is_none()) {
            run.effects.push(step.effect.clone());
            report(hook, allow, &step.result).await;
        }
        run.outcomes.push(Outcome { asked, reason });
        run.latencies.push(asked_after.unwrap_or(answered_after));
    }
}

/// Waits until nothing listens at `gate`: its socket closes after the engine says it ended, and
/// until then a check is accepted and cut off.
async fn closed(gate: &HookEndpoint) {
    let url = url::Url::parse(gate.url()).unwrap();
    let addresses = url.socket_addrs(|| None).unwrap();
    until("the permission route to close", TIMING.shutdown(), || {
        TcpStream::connect(&addresses[..]).is_err_and(|e| e.kind() == ErrorKind::ConnectionRefused)
    })
    .await;
}

fn write(path: &Path, content: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, content).unwrap();
}

/// Why the step may not run: `None` when `reply` allows it.
fn refusal(reply: Option<&Value>) -> Option<Reason> {
    let Some(reply) = reply else {
        return Some(Reason::Hook(HookReason::NoGate));
    };
    match reply["decision"].as_str() {
        Some("allow") => None,
        Some("deny") => {
            let text = reply["reason"].as_str().expect("a refusal says why");
            Some(Reason::shown_as(text))
        }
        _ => panic!("no decision in {reply}"),
    }
}

/// The gate's answer to `body`. A gate that is there and does not answer 200 is a fault of this
/// harness or of the host, not a case.
async fn answered(hook: &Hook, body: &Value) -> Reply {
    match hook.post(body).await {
        Ok((200, answer)) => Some(answer),
        Ok((status, answer)) => panic!("the gate answered {status} ({answer}) to {body}"),
        Err(e) if e.is_connect() => None,
        Err(e) => panic!("the gate broke off: {e}"),
    }
}

/// Reports the call `allow` let run as completed, with its result where the host asked for one.
async fn report(hook: &Hook, allow: &Value, result: &str) {
    let wanted = allow["result"].as_u64().is_some_and(|max| max > 0);
    let body = report_body(allow, &json!(Completed), wanted.then_some(result));
    let recorded = answered(hook, &body).await;
    assert!(recorded.is_some(), "the gate was gone before the report");
}

pub(crate) async fn run(case: &'static Case) -> Run {
    let mut host = Host::start(case);
    let started = Instant::now();
    let hook = host.turn(case).await;
    let mut run = Run {
        outcomes: Vec::new(),
        latencies: Vec::new(),
        effects: Vec::new(),
    };
    for step in &case.steps {
        match &hook {
            Ok(hook) => host.play(hook, step, &mut run).await,
            Err(why) => {
                run.outcomes.push(Outcome {
                    asked: Vec::new(),
                    reason: Some(Reason::Turn(*why)),
                });
                run.latencies.push(started.elapsed());
            }
        }
    }
    if hook.is_err() || case.steps.iter().all(|step| step.gate != Gate::Stopped) {
        host.stop().await;
    }
    let unscripted = host.unscripted.lock().unwrap();
    assert!(
        unscripted.is_empty(),
        "{}: unscripted {unscripted:?}",
        case.id
    );
    run
}
