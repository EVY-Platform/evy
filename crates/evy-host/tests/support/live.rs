//! Data dirs, engine helpers and the shared fixtures of the tests that start the real
//! runtimes (`config/fixtures/host/{live,recall,live-adapters}.json`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Instant;

use evy_contracts::parts::Blocked;
use evy_contracts::record::{ConversationBody, Record, RecordKind, ToolActivity, TurnBody};
use evy_contracts::runtime_names::{RUNTIMES, RuntimeKind};
use evy_contracts::{ACP, PREFLIGHT, Verb, fill};
use evy_host::acp::{AcpConnection, TurnEvent, TurnOutcome};
use evy_host::api::{
    ApprovalView, AuditView, Command, Event, HistoryRequest, HostSnapshot, OwnerDecision,
    RuntimeState, ToolView, WaitingPrompt,
};
use evy_host::config::endpoints::permission_url;
use evy_host::config::{DataLayout, Environment, HostConfig, Settings, host_id};
use evy_host::engine::{EngineHandle, PermissionRecords, Projected};
use evy_host::fresh::now_ms;
use evy_host::log::{LogLevel, LogLine};
use evy_host::runtime::browser::idle_target;
use evy_host::runtime::endpoints::HookEndpoint;
use serde::Deserialize;
use serde::de::DeserializeOwned;

use evy_test_support::timing::TIMING;

/// A stand-in for the engine's permission route, for a test that drives an adapter without the
/// engine: it accepts each attach on its token and refuses every check, as the engine does when
/// no turn runs. A launch given its endpoint loads its hook as the app's does, and every
/// session that hook opens attaches here.
pub(crate) struct HookRoute {
    endpoint: HookEndpoint,
    attached: Arc<Mutex<Vec<String>>>,
    task: tokio::task::JoinHandle<()>,
}

struct RouteState {
    authorization: String,
    attached: Arc<Mutex<Vec<String>>>,
}

impl HookRoute {
    pub(crate) async fn start() -> HookRoute {
        let listener = tokio::net::TcpListener::bind(LIVE.hook_route)
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let attached = Arc::default();
        let endpoint = HookEndpoint::new(permission_url(addr).to_string(), token);
        let state = Arc::new(RouteState {
            authorization: endpoint.authorization(),
            attached: Arc::clone(&attached),
        });
        let router = axum::Router::new()
            .route(&PREFLIGHT.route, axum::routing::post(answer))
            .with_state(state);
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        HookRoute {
            endpoint,
            attached,
            task,
        }
    }

    /// What a launch is given: this route's address and token.
    pub(crate) fn endpoint(&self) -> HookEndpoint {
        self.endpoint.clone()
    }

    /// Opens a new session, whose hook must have attached, as EVY requires before a prompt.
    pub(crate) async fn open(&self, conn: &AcpConnection, cwd: &str) -> String {
        let session = conn.new_session(cwd).await.unwrap();
        self.assert_attached(&session);
        session
    }

    pub(crate) fn assert_attached(&self, session: &str) {
        let attached = self.attached.lock().unwrap();
        assert!(
            attached.iter().any(|s| s == session),
            "the session's hook did not attach"
        );
    }
}

impl Drop for HookRoute {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn answer(
    axum::extract::State(state): axum::extract::State<Arc<RouteState>>,
    headers: axum::http::HeaderMap,
    axum::Json(request): axum::Json<serde_json::Value>,
) -> axum::response::Response {
    use axum::http::{StatusCode, header};
    use axum::response::IntoResponse;
    let authorized = (headers.get(header::AUTHORIZATION))
        .is_some_and(|value| value.as_bytes() == state.authorization.as_bytes());
    if !authorized {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let verb = request[&PREFLIGHT.envelope.verb].as_str();
    if verb == Some(Verb::Attach.as_str())
        && let Some(session) = request["session_id"].as_str()
    {
        state.attached.lock().unwrap().push(session.to_owned());
        return axum::Json(serde_json::json!({})).into_response();
    }
    if verb == Some(Verb::Check.as_str()) {
        let reason = evy_contracts::denial(evy_contracts::Denial::NoActiveTurn.as_str());
        return axum::Json(serde_json::json!({"decision": "deny", "reason": reason}))
            .into_response();
    }
    StatusCode::SERVICE_UNAVAILABLE.into_response()
}

/// `config/contracts/approval-text.json`: every text the owner reads about a permission.
pub(crate) static APPROVAL_TEXT: LazyLock<serde_json::Value> = LazyLock::new(|| {
    fixture(
        "approval-text.json",
        include_str!("../../../../config/contracts/approval-text.json"),
    )
});

/// How a turn ends when EVY stops `kind` itself for `why` (`own_stops` in
/// `config/contracts/approval-text.json`).
pub(crate) fn own_stop_error(why: &str, kind: RuntimeKind) -> String {
    let template = APPROVAL_TEXT["own_stops"][why]["turn"].as_str().unwrap();
    fill(template, &[("runtime", kind.display_name())])
}

/// How the runtime's failure starts when EVY stops `kind` itself for `why`; how the stop went
/// follows.
pub(crate) fn own_stop_runtime(why: &str, kind: RuntimeKind) -> String {
    let template = APPROVAL_TEXT["own_stops"][why]["runtime"].as_str().unwrap();
    let (start, _) = template.split_once("{stop}").unwrap();
    fill(start, &[("runtime", kind.display_name())])
}

/// Parses an embedded test fixture; only a broken fixture can fail.
pub(crate) fn fixture<T: DeserializeOwned>(name: &str, text: &str) -> T {
    serde_json::from_str(text).unwrap_or_else(|e| panic!("fixture {name} is invalid: {e}"))
}

/// Fails a live test at once when a runtime asks for an approval the test does not expect,
/// instead of letting it run on against a refused tool. Says which request, in which session
/// and for what kind of tool; never what the request holds.
pub(crate) fn refuse_approval(event: &TurnEvent) {
    if let TurnEvent::PermissionRequested(request) = event {
        panic!(
            "a runtime asked for permission: request {} in {} ({})",
            request.key,
            request.session_id,
            request.kind_label()
        );
    }
}

/// The same for a test that drives the engine and sees only its log: the engine and the ACP
/// client warn, naming the method, about every permission request they refuse.
pub(crate) fn refuse_approval_log(line: &LogLine) {
    assert!(
        line.level < LogLevel::Warn || !line.message.contains(ACP.methods.request_permission),
        "a runtime asked for permission: {line}"
    );
}

/// `config/fixtures/host/live.json`: what every live test binary shares.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Live {
    /// Name of the host data dir inside a test's temp dir.
    pub data_dir: String,
    /// Below `target/tmp`: the folder that stands for this computer in those tests, where Pi, its
    /// Node.js, the browser server and Hermes are installed once.
    pub home_dir: String,
    /// The variables that name a program, which would be used in the place of the installed one.
    pub named_programs: Vec<String>,
    pub hermes_dependencies: HermesDependencies,
    /// Where a [`HookRoute`] listens.
    pub hook_route: std::net::SocketAddr,
    pub pong: Pong,
    pub time: AskedTime,
    pub held: HeldReply,
    /// What the scripted model says to anything else.
    pub other_answer: String,
    /// A message for the task in hand while it gives the held reply.
    pub correction: String,
    /// The names of the two hosts of an engine test.
    pub hosts: Hosts,
    /// Events shown when a wait on an engine times out.
    pub tail_events: usize,
}

/// The dependency environment `hermes pm install` makes in a `HERMES_HOME`: half a gigabyte, so
/// every host of these tests uses the one the first of them made.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HermesDependencies {
    /// In `HERMES_HOME`: where Hermes keeps it.
    pub of_a_host: String,
    /// In `home_dir`, beside the Hermes it is for.
    pub shared: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Hosts {
    pub a: String,
    pub b: String,
}

/// A prompt whose reply the scripted model holds after `start`, until the test releases `rest`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct HeldReply {
    /// Asks for a reply long enough that the real model, too, is still streaming when a test acts
    /// on the first chunk (≈ 10 s at its ≈ 90 tokens/s).
    pub prompt: String,
    pub start: String,
    pub rest: String,
}

impl HeldReply {
    pub(crate) fn whole(&self) -> String {
        format!("{}{}", self.start, self.rest)
    }
}

/// A prompt that the scripted model answers after one call of `tool`, a tool of EVY's own server.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AskedTime {
    pub prompt: String,
    pub tool: String,
}

/// A liveness prompt and the word its reply must contain (case-insensitive).
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Pong {
    pub prompt: String,
    pub reply: String,
}

impl Pong {
    pub(crate) fn answered(&self, reply: &str) -> bool {
        reply.to_lowercase().contains(&self.reply)
    }
}

pub(crate) static LIVE: LazyLock<Live> = LazyLock::new(|| {
    fixture(
        "live.json",
        include_str!("../../../../config/fixtures/host/live.json"),
    )
});

/// `config/fixtures/host/recall.json`: a code planted in one turn and asked for in a later one.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Recall {
    pub code: String,
    pub plant: String,
    pub ask: String,
}

pub(crate) static RECALL: LazyLock<Recall> = LazyLock::new(|| {
    fixture(
        "recall.json",
        include_str!("../../../../config/fixtures/host/recall.json"),
    )
});

/// `config/fixtures/host/live-adapters.json`: the agent each runtime says it is over ACP.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Adapters {
    pub host_name: String,
    pub agents: AgentNames,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AgentNames {
    pub pi: String,
    pub hermes: String,
}

impl AgentNames {
    pub(crate) fn of(&self, kind: RuntimeKind) -> &str {
        match kind {
            RuntimeKind::Pi => &self.pi,
            RuntimeKind::Hermes => &self.hermes,
        }
    }
}

pub(crate) static ADAPTERS: LazyLock<Adapters> = LazyLock::new(|| {
    fixture(
        "live-adapters.json",
        include_str!("../../../../config/fixtures/host/live-adapters.json"),
    )
});

/// `config/fixtures/host/switch_history.json`: turns recorded on each runtime in a manual run,
/// tool calls included, and the request sent after switching to the other runtime.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SwitchHistory {
    title: String,
    /// Stands for the recording runtime's workspace in `recorded`.
    workspace_placeholder: String,
    turn_gap_ms: i64,
    turn_duration_ms: i64,
    /// The earlier turns, keyed by the runtime that ran them.
    recorded: BTreeMap<RuntimeKind, Vec<RecordedTurn>>,
    /// The request after the switch, keyed by the runtime that receives it.
    pub prompts: BTreeMap<RuntimeKind, String>,
    /// The file the request asks for, in the receiving runtime's workspace.
    pub file: String,
    /// How many chats with recorded turns each live test asks in.
    pub repetitions: usize,
    /// Text of a tool record written out as a reply instead of a tool call.
    pub forged: Vec<String>,
    edit_title: String,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct RecordedTurn {
    user: String,
    assistant: String,
    tool_activity: Vec<ToolActivity>,
}

pub(crate) static SWITCH: LazyLock<SwitchHistory> = LazyLock::new(|| {
    fixture(
        "switch_history.json",
        include_str!("../../../../config/fixtures/host/switch_history.json"),
    )
});

impl SwitchHistory {
    /// A new chat and the turns `from` recorded in it, with `workspace` as `from`'s workspace,
    /// as records of the host `origin` starting after its record number `seq`.
    pub(crate) fn records(
        &self,
        from: RuntimeKind,
        workspace: &Path,
        model: &str,
        origin: &str,
        seq: &mut u64,
    ) -> (String, Vec<Record>) {
        let mut recorded = serde_json::to_value(&self.recorded[&from]).unwrap();
        replace_text(
            &mut recorded,
            &self.workspace_placeholder,
            workspace.to_str().unwrap(),
        );
        let recorded: Vec<RecordedTurn> = serde_json::from_value(recorded).unwrap();
        let count = i64::try_from(recorded.len()).unwrap();
        let first = now_ms() - count * self.turn_gap_ms;
        let chat = evy_host::fresh::new_id();
        let mut record = |id: &str, kind: RecordKind, body: serde_json::Value| {
            *seq += 1;
            Record {
                id: id.to_owned(),
                origin: origin.to_owned(),
                seq: *seq,
                kind,
                body,
            }
        };
        let conversation = ConversationBody {
            id: chat.clone(),
            title: self.title.clone(),
            created_at_ms: first - self.turn_duration_ms,
        };
        let mut records = vec![record(
            &chat,
            RecordKind::Conversation,
            serde_json::to_value(&conversation).unwrap(),
        )];
        let mut parent = None;
        for (turn, index) in recorded.into_iter().zip(0_i64..) {
            let completed_at_ms = first + index * self.turn_gap_ms;
            let id = evy_host::fresh::new_id();
            let body = TurnBody {
                id: id.clone(),
                conversation_id: chat.clone(),
                parent_turn_id: parent.replace(id.clone()),
                runtime: from,
                model: model.to_owned(),
                user_text: turn.user,
                assistant_text: turn.assistant,
                tool_activity: turn.tool_activity,
                steering: Vec::new(),
                scheduled: None,
                started_at_ms: completed_at_ms - self.turn_duration_ms,
                completed_at_ms,
            };
            records.push(record(
                &id,
                RecordKind::Turn,
                serde_json::to_value(&body).unwrap(),
            ));
        }
        (chat, records)
    }

    /// No reply wrote a tool record out as text, in a new chat (`fresh`) or after a switch
    /// (`switched`). How many requests called a tool is printed and not checked: the model also
    /// skips a call in a new chat now and then.
    pub(crate) fn assert_no_forged_record(
        &self,
        to: RuntimeKind,
        fresh: &Asked,
        switched: &[Asked],
    ) {
        let forged = |one: &&Asked| self.forged.iter().any(|text| one.reply.contains(text));
        let called = switched.iter().filter(|one| one.called_a_tool).count();
        let forgeries = std::iter::once(fresh)
            .chain(switched)
            .filter(forged)
            .count();
        let summary = format!(
            "{to}: a new chat {} a tool; after a switch {called} of {} called a tool; \
             {forgeries} wrote a tool record as text",
            if fresh.called_a_tool {
                "called"
            } else {
                "did not call"
            },
            switched.len()
        );
        eprintln!("{summary}");
        assert_eq!(forgeries, 0, "{summary}: {fresh:#?} {switched:#?}");
    }
}

/// Only approve the Hermes edit card for a new file with this exact diff.
/// The ACP preview puts the raw input after a blank line. The title alone can be redacted.
pub(crate) fn expected_edit(q: &ApprovalView, path: &Path, expected: &str) -> bool {
    use evy_host::api::{ApprovalKind, OwnerDecision};
    let diff = q
        .details
        .split_once('\n')
        .and_then(|(_, preview)| preview.split("\n\n").next());
    let added = expected
        .lines()
        .map(|line| format!("+{line}"))
        .collect::<Vec<_>>()
        .join("\n");
    q.runtime == RuntimeKind::Hermes
        && !q.scheduled
        && !q.details_clipped
        && q.kind == ApprovalKind::Action
        && q.effect.len() == 1
        && q.effect[0].value == format!("{}{}", SWITCH.edit_title, path.display())
        && diff == Some(format!("{}\n{added}", path.display()).as_str())
        && q.choices
            .iter()
            .any(|c| c.decision == OwnerDecision::Approve)
}

fn replace_text(value: &mut serde_json::Value, from: &str, to: &str) {
    match value {
        serde_json::Value::String(text) => *text = text.replace(from, to),
        serde_json::Value::Array(items) => {
            for item in items {
                replace_text(item, from, to);
            }
        }
        serde_json::Value::Object(fields) => {
            for field in fields.values_mut() {
                replace_text(field, from, to);
            }
        }
        _ => (),
    }
}

#[derive(Debug)]
pub(crate) struct Asked {
    pub reply: String,
    pub called_a_tool: bool,
}

/// Live tests run on the real environment, like the app: `EVY_*` overrides apply, except those of the
/// programs, which are always the installed ones ([`on_installed_programs`]).
pub(crate) fn live_settings() -> Settings {
    let environment = on_installed_programs(Environment::from_process());
    Settings::resolve(&environment).expect("the EVY_* environment is invalid")
}

/// `environment` for a test on the programs of [`shared_installs`]: it names no other.
pub(crate) fn on_installed_programs(environment: Environment) -> Environment {
    (LIVE.named_programs.iter()).fold(environment, Environment::without)
}

/// A host whose browser tools attach to no browser: the owner's own is never a test's, and only
/// `live_browser` names another, a throwaway one.
fn isolated(name: &str, data_dir: &Path) -> HostConfig {
    let mut config = HostConfig::new(name, data_dir, idle_target(data_dir));
    // Nothing is installed on this computer: its installers' programs are not in this folder.
    config.install_home = Some(data_dir.join(&LIVE.home_dir));
    config
}

/// `config` with the programs every live test shares (never the owner's home), and the classifier library `scripts/fetch-classifier.sh` put in the repository's `target`.
fn shared_installs(mut config: HostConfig) -> HostConfig {
    let shared = Path::new(env!("CARGO_TARGET_TMPDIR"));
    config.install_home = Some(shared.join(&LIVE.home_dir));
    config.classifier_library = Some(evy_host::engine::fetched_library_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
        evy_test_support::environment::cargo_target_dir,
    ));
    config.classifier_program = Some(env!("CARGO_BIN_EXE_evy-classifier").into());
    link_hermes_dependencies(&config);
    config
}

/// Hermes looks for its dependencies in its own data folder, and takes a link there; a copy it
/// refuses, since what it wrote names absolute paths.
fn link_hermes_dependencies(config: &HostConfig) {
    let names = &LIVE.hermes_dependencies;
    let computer = config.install_home.as_ref().unwrap();
    let shared = computer.join(&names.shared);
    std::fs::create_dir_all(&shared).unwrap();
    let data = config.layout().hermes_data();
    std::fs::create_dir_all(&data).unwrap();
    let link = data.join(&names.of_a_host);
    // A second host on the same folder finds the link of the first.
    if !link.is_symlink() {
        std::os::unix::fs::symlink(&shared, &link).unwrap();
    }
}

/// A fresh data dir under `target/tmp` with its host key already created (so the test knows the
/// host ID before the engine starts).
pub(crate) struct Dir {
    _tmp: Option<tempfile::TempDir>,
    pub path: PathBuf,
    pub host_id: String,
}

impl Dir {
    pub(crate) fn new() -> Dir {
        let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let path = tmp.path().join(&LIVE.data_dir);
        let host_id = host_id(&DataLayout::new(&path).load_or_create_secret_key().unwrap());
        Dir {
            _tmp: Some(tmp),
            path,
            host_id,
        }
    }
}

/// A host config for `kind` (or for the runtime the host last ran on) on `settings`, with the
/// shared runtime installs and relays off, so the test stays on this machine.
pub(crate) fn host_config(
    name: &str,
    dir: &Path,
    settings: Settings,
    kind: impl Into<Option<RuntimeKind>>,
) -> HostConfig {
    let mut config = shared_installs(isolated(name, dir).with_settings(settings));
    config.runtime = kind.into();
    config.no_relay = true;
    config
}

/// `kind`'s workspace: its working folder and every session's cwd.
pub(crate) fn workspace(layout: &DataLayout, kind: RuntimeKind) -> PathBuf {
    match kind {
        RuntimeKind::Pi => layout.pi_workspace(),
        RuntimeKind::Hermes => layout.hermes_workspace(),
    }
}

/// Waits until `host` runs `kind` and takes a message: a runtime that is ready is checked before it
/// gets one. Fails at once when the runtime or another part fails instead.
pub(crate) async fn wait_until_ready(host: &mut EngineHandle, kind: RuntimeKind) {
    let state = tokio::time::timeout(
        TIMING.live(),
        host.snapshot.wait_for(|snapshot| {
            snapshot.runtime.kind == kind
                && snapshot.switch.is_none()
                && match snapshot.runtime.state {
                    RuntimeState::Failed { .. } => true,
                    RuntimeState::Ready => {
                        matches!(snapshot.blocked, None | Some(Blocked::Failed { .. }))
                    }
                    _ => false,
                }
        }),
    )
    .await
    .map(|result| {
        result.map(|snapshot| (snapshot.runtime.state.clone(), snapshot.blocked.clone()))
    });
    assert!(
        matches!(state, Ok(Ok((RuntimeState::Ready, None)))),
        "{kind} did not become ready ({state:?}): {:?}",
        host.snapshot.borrow()
    );
}

pub(crate) fn send_prompt(host: &EngineHandle, conversation_id: Option<String>, text: &str) {
    let prompt = WaitingPrompt::new(conversation_id, text.to_owned());
    host.commands.send(Command::SendPrompt(prompt)).unwrap();
}

/// Fails a live test at once when its message waits for a part that failed: nothing in these tests
/// repairs one, so the message would never be sent.
pub(crate) fn assert_not_held(snapshot: &HostSnapshot, prompt: &str) {
    let failed = matches!(snapshot.blocked, Some(Blocked::Failed { .. }));
    let held = failed && !snapshot.waiting.is_empty();
    assert!(!held, "{prompt} waits: {:?}", snapshot.blocked);
}

/// How one prompt ended.
#[derive(Debug)]
pub(crate) struct Ran {
    /// Every question the owner got, in order.
    pub asked: Vec<ApprovalView>,
    /// `Some` when the turn failed: the error and whether it was cancelled.
    pub failed: Option<(String, bool)>,
    /// The last state of each tool call the turn showed.
    pub activity: BTreeMap<String, ToolView>,
}

impl Ran {
    pub(crate) fn finished(&self) {
        assert_eq!(self.failed, None, "{self:?}");
    }

    /// The questions that were the runtime's own, which EVY did not bind to a call it allowed.
    pub(crate) fn native(&self, question: &str) -> usize {
        self.asked.iter().filter(|q| q.question == question).count()
    }
}

/// Sends `prompt` in a new chat and runs its turn to the end, answering each question the owner
/// gets with `decide`.
pub(crate) async fn run_turn(
    host: &mut EngineHandle,
    prompt: &str,
    mut decide: impl FnMut(&ApprovalView) -> OwnerDecision,
) -> Ran {
    send_prompt(host, None, prompt);
    tokio::time::timeout(TIMING.live(), async {
        let mut ran = Ran {
            asked: Vec::new(),
            failed: None,
            activity: BTreeMap::new(),
        };
        loop {
            let pending = {
                let snapshot = host.snapshot.borrow_and_update();
                assert_not_held(&snapshot, prompt);
                snapshot.pending_approvals.clone()
            };
            for question in pending {
                if ran
                    .asked
                    .iter()
                    .any(|seen| seen.request == question.request)
                {
                    continue;
                }
                let decision = decide(&question);
                host.commands
                    .send(Command::ResolvePermission {
                        request: question.request.clone(),
                        decision,
                    })
                    .unwrap();
                ran.asked.push(question);
            }
            tokio::select! {
                event = host.events.recv() => match event.expect("engine closed") {
                    Event::ToolActivity { activity, .. } => {
                        ran.activity.insert(activity.id.clone(), activity);
                    }
                    Event::TurnFinished { .. } => return ran,
                    Event::PromptRefused { reason, .. } => panic!("{prompt} was refused: {reason:?}"),
                    Event::TurnFailed { error, cancelled, .. } => {
                        ran.failed = Some((error, cancelled));
                        return ran;
                    }
                    Event::Log(line) if line.level >= LogLevel::Warn => eprintln!("{line}"),
                    _ => {}
                },
                changed = host.snapshot.changed() => changed.unwrap(),
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{prompt} timed out"))
}

/// The local permission history, newest first.
pub(crate) async fn permission_history(host: &EngineHandle) -> Vec<AuditView> {
    let (reply, history) = tokio::sync::oneshot::channel();
    host.history
        .send(HistoryRequest::Permissions { reply })
        .unwrap();
    tokio::time::timeout(TIMING.live(), history)
        .await
        .unwrap()
        .unwrap()
        .unwrap()
}

/// The audit of `config`'s data dir has an entry for every operation the engine checked
/// (`Observed::take_projected`).
pub(crate) fn assert_audited(checked: Vec<Projected>, config: &HostConfig) {
    let audit = PermissionRecords::open(&config.layout().permissions_db())
        .and_then(|records| records.audit())
        .unwrap_or_else(|e| panic!("the audit cannot be read: {e:#}"));
    for Projected { operation, tool } in checked {
        assert!(
            (audit.iter()).any(|line| line.operation.as_ref() == Some(&operation)),
            "the audit has no entry for a checked {tool} operation"
        );
    }
}

pub(crate) async fn shut_down(host: EngineHandle) {
    host.commands.send(Command::Shutdown).unwrap();
    tokio::time::timeout(TIMING.shutdown(), host.done)
        .await
        .expect("engine shutdown timed out")
        .expect("engine dropped shutdown notification");
}

/// A fresh session id, as the engine chooses one for an import.
pub(crate) fn imported_session_id() -> String {
    format!(
        "{}{}",
        RUNTIMES.imported_session_prefix,
        uuid::Uuid::now_v7()
    )
}

/// `reply` is the held reply, whole, and then only the model's answer to [`Live::correction`].
#[track_caller]
pub(crate) fn assert_steered(reply: &str) {
    let after = (reply.strip_prefix(&LIVE.held.whole()))
        .unwrap_or_else(|| panic!("the reply under way was changed: {reply:?}"));
    assert_eq!(after.trim(), LIVE.other_answer, "{reply:?}");
}

#[derive(Debug)]
pub(crate) struct Reply {
    pub text: String,
    pub outcome: TurnOutcome,
    /// The last context usage reported: `(used, size)` tokens.
    pub usage: Option<(u64, u64)>,
}

/// Sends `text` in `session_id` straight to a runtime and collects its reply until the turn
/// ends. Fails on any permission request.
pub(crate) async fn collect_reply(conn: &AcpConnection, session_id: &str, text: &str) -> Reply {
    let started = Instant::now();
    let mut rx = conn.prompt(session_id, text);
    let mut reply = Reply {
        text: String::new(),
        outcome: TurnOutcome::Failed("stream ended without Done".into()),
        usage: None,
    };
    tokio::time::timeout(TIMING.live(), async {
        while let Some(event) = rx.recv().await {
            match event {
                TurnEvent::MessageChunk(chunk) => reply.text.push_str(&chunk),
                TurnEvent::Usage { used, size } => reply.usage = Some((used, size)),
                TurnEvent::Done(outcome) => {
                    reply.outcome = outcome;
                    return;
                }
                other => refuse_approval(&other),
            }
        }
    })
    .await
    .expect("the prompt timed out");
    eprintln!("  reply in {:.2?}: {reply:?}", started.elapsed());
    reply
}
