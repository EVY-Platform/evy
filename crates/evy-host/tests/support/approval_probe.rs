//! Test-only approval probe: a raw ACP client on the stdio of the packaged Pi and Hermes images,
//! with native tools switched on in a disposable profile and the scripted model deciding every
//! tool call.
//!
//! The probe answers each `session/request_permission` itself, so a test can see what a runtime
//! asks, allow or deny it, and watch what the runtime then does. It does not go through the host
//! dispatcher. A valid request is not cancelled on arrival: the dispatcher answers `cancelled`
//! only when the ask is malformed, or when the request is retired because the prompt ended, was
//! cancelled, or the connection closed. Nothing here is used by the engine.
//!
//! Three parts:
//!
//! - [`Sandbox`]: one runtime's disposable profile. The production adapter renders the managed
//!   profile into a temp data dir, the test edits it (native tools, the staged gate), and the
//!   sandbox starts the packaged image under a unique container name it removes on drop.
//! - [`ApprovalProbe`]: the ACP connection. [`ApprovalProbe::prompt`] runs one turn, holds each
//!   `session/request_permission` for the shared settle time (so simultaneous requests are seen
//!   together) and then answers it as the test says.
//! - [`PermissionServer`]: a test stand-in for the host's permission route, speaking the same
//!   `/permissions` protocol on the adapter credential. The packaged gates
//!   (`runtimes/pi/evy-approval.ts`, `runtimes/hermes/evy_policy.py`), staged and launched by the
//!   production adapters, ask it before every native tool call. The test scripts its decisions,
//!   can change a file while a call waits, and can make it fail or disappear. It checks every
//!   claim against what was prepared, as the host does.
//! - [`DecisionGate`]: the simpler endpoint the staged browser extension asks about each request.
//!
//! Names, mounts and wire constants are the `probe` section of
//! `config/fixtures/host/live_approvals.json`.

use std::collections::{BTreeMap, VecDeque};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use evy_host::api::LogSink;
use evy_host::config::{HostConfig, Settings};
use evy_host::contracts::PREFLIGHT;
use evy_host::contracts::{ACP, HERMES_SESSION, PI_SESSION, fill};
use evy_host::runtime::docker::{Docker, ExecSpec, Mount, RunSpec};
use evy_host::runtime::hermes::HermesAdapter;
use evy_host::runtime::pi::PiAdapter;
use evy_host::runtime::policy::{self, GateEndpoint, StagedPolicy, ToolGroup};
use evy_host::runtime::{ProgressSink, RuntimeAdapter, RuntimeKind, image};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::live::Dir;
use super::scripted_model::ModelFixture;
use super::timing::TIMING;

/// The `probe` section of `config/fixtures/host/live_approvals.json`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Probe {
    pub host_name: String,
    /// `{id}` is this sandbox's random id, `{role}` the runtime or sidecar.
    container: String,
    id_chars: usize,
    /// `clientInfo` of `initialize`.
    client: Value,
    wire: Wire,
    /// Where the staged gate directory is mounted in a container.
    pub mount: String,
    /// The staged gate directory, next to the data dir.
    staging_dir: String,
    pub decision: Decision,
    pub permissions: Permissions,
    pub pi: PiGate,
    pub browser: BrowserGate,
}

/// The test permission route's own words.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Permissions {
    pub proceed: String,
    pub deny: String,
    /// The reason it gives for a denial.
    denied_reason: String,
    /// The reason it gives for a refused claim.
    claim_refused: String,
}

/// JSON-RPC and ACP values the probe writes itself.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wire {
    jsonrpc: String,
    selected: String,
    cancelled: String,
    /// Error code for a request the probe does not serve.
    method_not_found: i64,
}

/// The decision endpoint and its three answers.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Decision {
    listener: SocketAddr,
    path: String,
    /// `{token}` is this launch's credential.
    authorization: String,
    timeout_ms: u64,
    pub allow: String,
    pub ask: String,
    pub deny: String,
}

/// Pi's built-in tools, switched on directly (no gate) to observe Pi alone.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PiGate {
    pub native_tools: Vec<String>,
}

/// What `runtimes/pi/evy-browser.ts` is staged with, and the Chromium it drives.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserGate {
    pub extension: String,
    config: String,
    config_env: String,
    /// Chromium's DevTools origin inside the network namespace it shares with the runtime.
    cdp_url: String,
    settle_ms: u64,
    /// The operation name the gate asks EVY about.
    pub operation: String,
    block_reason: String,
    /// The tools the integration registers: `{open, fill, click, close}` with name and description.
    pub tools: Value,
    pub sidecar: Sidecar,
}

/// The disposable Chromium container: the browser of the pinned official Hermes image.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sidecar {
    role: String,
    image: String,
    entrypoint: String,
    args: Vec<String>,
    /// Command (inside the sidecar) that exits 0 once DevTools answers.
    ready: Vec<String>,
    /// Command that prints the browser version; `{entrypoint}` is the browser binary.
    version: Vec<String>,
    pub pinned_version: String,
}

pub static PROBE: LazyLock<Probe> = LazyLock::new(|| {
    let fixture: Value = super::live::fixture(
        "live_approvals.json",
        include_str!("../../../../config/fixtures/host/live_approvals.json"),
    );
    serde_json::from_value(fixture["probe"].clone())
        .unwrap_or_else(|e| panic!("fixture live_approvals.json probe is invalid: {e}"))
});

/// The staged browser extension.
pub const PI_BROWSER_SOURCE: &str = include_str!("../../../../runtimes/pi/evy-browser.ts");

// ---------------------------------------------------------------------------------------------
// Decision endpoint
// ---------------------------------------------------------------------------------------------

/// One scripted answer: the first rule whose `tool` (if any) is the asked tool and whose
/// `contains` (if any) occurs in the request decides.
#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub contains: Option<String>,
    pub decision: String,
}

struct GateState {
    authorization: String,
    rules: Mutex<Vec<Rule>>,
    /// The answer when no rule matches.
    fallback: Mutex<String>,
    /// Answer every request with a server error.
    failing: AtomicBool,
    seen: Mutex<Vec<Value>>,
}

/// The endpoint a staged gate asks before a tool runs.
pub struct DecisionGate {
    state: Arc<GateState>,
    addr: SocketAddr,
    task: Option<JoinHandle<()>>,
}

impl DecisionGate {
    /// Starts the endpoint; unmatched requests are denied until [`DecisionGate::script`].
    pub async fn start() -> DecisionGate {
        let listener = tokio::net::TcpListener::bind(PROBE.decision.listener)
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let state = Arc::new(GateState {
            authorization: PROBE.decision.authorization.replace("{token}", &token),
            rules: Default::default(),
            fallback: Mutex::new(PROBE.decision.deny.clone()),
            failing: Default::default(),
            seen: Default::default(),
        });
        let mut gate = DecisionGate {
            state,
            addr,
            task: None,
        };
        gate.serve(listener);
        gate
    }

    fn serve(&mut self, listener: tokio::net::TcpListener) {
        let router = Router::new()
            .route(&PROBE.decision.path, post(decide))
            .with_state(self.state.clone());
        self.task = Some(tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap()
        }));
    }

    /// Replaces the scripted answers.
    pub fn script(&self, rules: &[Rule], fallback: &str) {
        *self.state.rules.lock().unwrap() = rules.to_vec();
        *self.state.fallback.lock().unwrap() = fallback.to_owned();
    }

    /// Every request asked so far, oldest first, and forgets them.
    pub fn take_seen(&self) -> Vec<Value> {
        std::mem::take(&mut self.state.seen.lock().unwrap())
    }

    /// Makes every answer a server error (`true`) or normal again.
    pub fn fail(&self, failing: bool) {
        self.state.failing.store(failing, Ordering::SeqCst);
    }

    /// Stops listening: a gate that asks now gets a refused connection.
    pub async fn disconnect(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }

    /// Listens again on the same port.
    pub async fn reconnect(&mut self) {
        let listener = tokio::net::TcpListener::bind(self.addr).await.unwrap();
        self.serve(listener);
    }

    /// The endpoint as a container reaches it: the model's container origin with this port.
    fn container_url(&self, settings: &Settings) -> String {
        let mut url = settings.model().container_base().clone();
        url.set_port(Some(self.addr.port())).unwrap();
        url.set_path(&PROBE.decision.path);
        url.to_string()
    }

    /// The settings every staged gate shares.
    fn client_config(&self, settings: &Settings, runtime: RuntimeKind) -> Map<String, Value> {
        let decision = &PROBE.decision;
        let config = json!({
            "runtime": runtime.as_str(),
            "decision_url": self.container_url(settings),
            "authorization": self.state.authorization,
            "timeout_ms": decision.timeout_ms,
            "outcomes": {"allow": decision.allow, "ask": decision.ask},
        });
        config.as_object().unwrap().clone()
    }
}

impl Drop for DecisionGate {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// The first rule in order whose `tool`, when set, is the request's tool and whose `contains`,
/// when set, occurs in `text`.
fn ordered_rule<'a>(rules: &'a [Rule], request: &Value, text: &str) -> Option<&'a Rule> {
    rules.iter().find(|rule| {
        rule.tool
            .as_ref()
            .is_none_or(|tool| request["tool"] == tool.as_str())
            && rule
                .contains
                .as_ref()
                .is_none_or(|needle| text.contains(needle))
    })
}

async fn decide(
    State(state): State<Arc<GateState>>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    let authorized = headers
        .get(header::AUTHORIZATION)
        .is_some_and(|value| value.as_bytes() == state.authorization.as_bytes());
    if !authorized {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    state.seen.lock().unwrap().push(request.clone());
    if state.failing.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let text = request.to_string();
    let rules = state.rules.lock().unwrap();
    let decision = ordered_rule(&rules, &request, &text)
        .map(|rule| rule.decision.clone())
        .unwrap_or_else(|| state.fallback.lock().unwrap().clone());
    Json(json!({"decision": decision})).into_response()
}

// ---------------------------------------------------------------------------------------------
// Permission route
// ---------------------------------------------------------------------------------------------

/// A host-side file change made while a matching request waits for its answer.
#[derive(Clone, Debug)]
pub struct Meddle {
    pub verb: &'static str,
    /// Text the request must contain.
    pub contains: String,
    pub path: PathBuf,
    pub contents: String,
}

/// One operation the route let through `prepare`.
struct Prepared {
    permit: String,
    arguments: Value,
    claimed: bool,
}

#[derive(Default)]
struct PermissionLog {
    /// Every authorized request, oldest first.
    seen: Vec<Value>,
    prepared: BTreeMap<String, Prepared>,
}

struct PermissionState {
    authorization: String,
    rules: Mutex<Vec<Rule>>,
    fallback: Mutex<String>,
    failing: AtomicBool,
    meddle: Mutex<Option<Meddle>>,
    log: Mutex<PermissionLog>,
}

/// The test's stand-in for the host's permission route.
pub struct PermissionServer {
    state: Arc<PermissionState>,
    addr: SocketAddr,
    token: String,
    task: Option<JoinHandle<()>>,
}

impl PermissionServer {
    /// Starts the route; every `prepare` is denied until [`PermissionServer::script`].
    pub async fn start() -> PermissionServer {
        let listener = tokio::net::TcpListener::bind(PROBE.decision.listener)
            .await
            .unwrap();
        let addr = listener.local_addr().unwrap();
        let token = uuid::Uuid::new_v4().simple().to_string();
        let state = Arc::new(PermissionState {
            authorization: format!("{} {token}", PREFLIGHT.authorization_scheme),
            rules: Default::default(),
            fallback: Mutex::new(PROBE.permissions.deny.clone()),
            failing: Default::default(),
            meddle: Default::default(),
            log: Default::default(),
        });
        let mut server = PermissionServer {
            state,
            addr,
            token,
            task: None,
        };
        server.serve(listener);
        server
    }

    fn serve(&mut self, listener: tokio::net::TcpListener) {
        let router = Router::new()
            .route(&PREFLIGHT.route, post(permission))
            .with_state(self.state.clone());
        self.task = Some(tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap()
        }));
    }

    /// The adapter credential's token: it must never reach the model.
    pub fn token(&self) -> &str {
        &self.token
    }

    /// The route as a runtime container reaches it.
    pub fn endpoint(&self, settings: &Settings) -> GateEndpoint {
        let mut url = settings.model().container_base().clone();
        url.set_port(Some(self.addr.port())).unwrap();
        url.set_path(&PREFLIGHT.route);
        GateEndpoint::new(url.to_string(), self.state.authorization.clone())
    }

    /// Replaces the scripted decisions (`proceed`, `deny` or any other answer).
    pub fn script(&self, rules: &[Rule], fallback: &str) {
        *self.state.rules.lock().unwrap() = rules.to_vec();
        *self.state.fallback.lock().unwrap() = fallback.to_owned();
    }

    /// Changes a file the next time a matching request waits for its answer.
    pub fn meddle(&self, meddle: Meddle) {
        *self.state.meddle.lock().unwrap() = Some(meddle);
    }

    /// Every request so far, oldest first, and forgets them.
    pub fn take_seen(&self) -> Vec<Value> {
        std::mem::take(&mut self.state.log.lock().unwrap().seen)
    }

    /// The verbs of [`PermissionServer::take_seen`] with the tool each `prepare` named.
    pub fn take_verbs(&self) -> Vec<String> {
        self.take_seen()
            .iter()
            .map(|request| {
                let verb = request[&PREFLIGHT.envelope.verb]
                    .as_str()
                    .unwrap_or_default();
                match request["tool"].as_str() {
                    Some(tool) => format!("{verb} {tool}"),
                    None => verb.to_owned(),
                }
            })
            .collect()
    }

    /// Answers every request with a server error (`true`) or normally again.
    pub fn fail(&self, failing: bool) {
        self.state.failing.store(failing, Ordering::SeqCst);
    }

    /// Stops listening: a gate that asks now gets a refused connection.
    pub async fn disconnect(&mut self) {
        if let Some(task) = self.task.take() {
            task.abort();
            let _ = task.await;
        }
    }

    /// Listens again on the same port.
    pub async fn reconnect(&mut self) {
        let listener = tokio::net::TcpListener::bind(self.addr).await.unwrap();
        self.serve(listener);
    }
}

impl Drop for PermissionServer {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

/// `POST /permissions`, as the host serves it: bearer credential, no browser origin, versioned
/// envelope; a claim must carry the permit and exactly the prepared arguments, once.
async fn permission(
    State(state): State<Arc<PermissionState>>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    let authorized = headers
        .get(header::AUTHORIZATION)
        .is_some_and(|value| value.as_bytes() == state.authorization.as_bytes());
    if !authorized || headers.contains_key(header::ORIGIN) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if request[&PREFLIGHT.envelope.version] != PREFLIGHT.version {
        return StatusCode::BAD_REQUEST.into_response();
    }
    state.log.lock().unwrap().seen.push(request.clone());
    if state.failing.load(Ordering::SeqCst) {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }
    let verb = request[&PREFLIGHT.envelope.verb]
        .as_str()
        .unwrap_or_default();
    let words = &PROBE.permissions;
    let meddle = {
        let mut slot = state.meddle.lock().unwrap();
        match slot.as_ref() {
            Some(m) if verb == m.verb && request.to_string().contains(&m.contains) => slot.take(),
            _ => None,
        }
    };
    if let Some(m) = meddle {
        std::fs::write(&m.path, &m.contents).unwrap();
    }
    match PREFLIGHT.verbs.iter().position(|known| known == verb) {
        // prepare
        Some(0) => {
            let text = request.to_string();
            let decision = {
                let rules = state.rules.lock().unwrap();
                ordered_rule(&rules, &request, &text)
                    .map(|rule| rule.decision.clone())
                    .unwrap_or_else(|| state.fallback.lock().unwrap().clone())
            };
            if decision != words.proceed {
                return Json(json!({"decision": decision, "reason": words.denied_reason}))
                    .into_response();
            }
            let operation = uuid::Uuid::new_v4().to_string();
            let permit = uuid::Uuid::new_v4().simple().to_string();
            state.log.lock().unwrap().prepared.insert(
                operation.clone(),
                Prepared {
                    permit: permit.clone(),
                    arguments: request["arguments"].clone(),
                    claimed: false,
                },
            );
            Json(json!({"decision": decision, "operation": operation, "permit": permit}))
                .into_response()
        }
        // claim
        Some(1) => {
            let mut log = state.log.lock().unwrap();
            let operation = request["operation"].as_str().unwrap_or_default();
            let claimed = log.prepared.get_mut(operation).is_some_and(|prepared| {
                let fits = !prepared.claimed
                    && request["permit"] == prepared.permit.as_str()
                    && request["arguments"] == prepared.arguments;
                prepared.claimed |= fits;
                fits
            });
            if claimed {
                let key = uuid::Uuid::new_v4().to_string();
                Json(json!({"ok": true, "idempotency_key": key})).into_response()
            } else {
                Json(json!({"ok": false, "reason": words.claim_refused})).into_response()
            }
        }
        // complete
        Some(_) => Json(json!({})).into_response(),
        None => StatusCode::BAD_REQUEST.into_response(),
    }
}

// ---------------------------------------------------------------------------------------------
// Sandbox
// ---------------------------------------------------------------------------------------------

/// How a sandbox starts its runtime.
#[derive(Clone, Default)]
struct Launch {
    env: Vec<(String, String)>,
    /// Native tools behind EVY's packaged gate: the production adapter stages the gate, writes
    /// the profile and builds the launch.
    native: Option<GateEndpoint>,
    /// Mount the gate's directory writable (a broken install), not read-only.
    writable_gate: bool,
}

/// One runtime's disposable profile and containers.
pub struct Sandbox {
    pub kind: RuntimeKind,
    pub dir: Dir,
    config: HostConfig,
    docker: Docker,
    /// This sandbox's random id, part of every container name.
    id: String,
    container: String,
    /// Extra containers this sandbox owns (sidecars), removed on drop.
    sidecars: Vec<String>,
    launch: Launch,
    /// Hermes only: the gateway is running.
    gateway_up: bool,
}

impl Sandbox {
    /// Renders the production profile of `kind` into a fresh data dir, pointing at `model`, with
    /// native tools off until [`Sandbox::enable_native`] (the packaged settings turn files on).
    pub async fn new(kind: RuntimeKind, model: &ModelFixture) -> Sandbox {
        let dir = Dir::new();
        let settings = model.settings.clone().with_native_tools(kind, &[]).unwrap();
        let mut config = HostConfig::new(&PROBE.host_name, &dir.path).with_settings(settings);
        config.runtime = Some(kind);
        config.no_relay = true;
        let docker = Docker::locate(model.settings.docker()).expect("docker");
        let id: String = uuid::Uuid::new_v4()
            .simple()
            .to_string()
            .chars()
            .take(PROBE.id_chars)
            .collect();
        let container = fill(&PROBE.container, &[("id", &id), ("role", kind.as_str())]);
        let sandbox = Sandbox {
            kind,
            dir,
            config,
            docker,
            id,
            container,
            sidecars: Vec::new(),
            launch: Launch::default(),
            gateway_up: false,
        };
        sandbox.render().await;
        std::fs::create_dir_all(sandbox.staging()).unwrap();
        sandbox
    }

    /// Writes the production profile again, as a host start does (drops every test edit). With
    /// native tools on, this also stages the gate, as `prepare` does.
    pub async fn render(&self) {
        let progress = ProgressSink::discard();
        match self.kind {
            RuntimeKind::Pi => self
                .pi_adapter()
                .prepare(&progress)
                .await
                .expect("render the Pi profile"),
            RuntimeKind::Hermes => self
                .hermes_adapter()
                .prepare(&progress)
                .await
                .expect("render the Hermes profile"),
        }
    }

    fn pi_adapter(&self) -> PiAdapter {
        let adapter = PiAdapter::new(&self.config, &self.dir.host_id);
        match &self.launch.native {
            Some(gate) => adapter.with_gate(gate.clone()),
            None => adapter,
        }
    }

    fn hermes_adapter(&self) -> HermesAdapter {
        let adapter = HermesAdapter::new(&self.config, &self.dir.host_id);
        match &self.launch.native {
            Some(gate) => adapter.with_gate(gate.clone()),
            None => adapter,
        }
    }

    /// Switches `groups` on through the settings, behind the packaged gate asking `server`, and
    /// stages the gate as the host's `prepare` does. Each `connect` then launches through the
    /// production adapter.
    pub async fn enable_native(&mut self, groups: &[ToolGroup], server: &PermissionServer) {
        let settings = (*self.config.settings).clone();
        self.config.settings = settings
            .with_native_tools(self.kind, groups)
            .unwrap()
            .into();
        self.launch.native = Some(server.endpoint(self.settings()));
        self.render().await;
    }

    /// Mounts the gate's directory writable from the next `connect` (`true`), or read-only.
    pub fn writable_gate(&mut self, writable: bool) {
        self.launch.writable_gate = writable;
    }

    /// The gate directory the production adapter stages for this runtime.
    pub fn policy(&self) -> StagedPolicy {
        policy::staged(&self.config.layout(), self.kind)
    }

    /// The production launch with native tools on, renamed for this sandbox.
    fn native_launch(&self) -> Option<RunSpec> {
        self.launch.native.as_ref()?;
        let log = LogSink::discard();
        let mut spec = match self.kind {
            RuntimeKind::Pi => self.pi_adapter().launch(&log),
            RuntimeKind::Hermes => self.hermes_adapter().launch(&log),
        }
        .expect("the production launch");
        spec.name = self.container.clone();
        for mount in &mut spec.mounts {
            if mount.read_only && self.launch.writable_gate {
                mount.read_only = false;
            }
        }
        spec.mounts = self.mounts(spec.mounts);
        spec.env.extend(self.launch.env.iter().cloned());
        Some(spec)
    }

    /// A sidecar container name of this sandbox; the container is removed on drop.
    pub fn sidecar(&mut self, role: &str) -> String {
        let name = fill(&PROBE.container, &[("id", &self.id), ("role", role)]);
        self.sidecars.push(name.clone());
        name
    }

    pub fn docker(&self) -> &Docker {
        &self.docker
    }

    pub fn settings(&self) -> &Settings {
        &self.config.settings
    }

    /// The runtime's workspace on the host.
    pub fn workspace(&self) -> PathBuf {
        let layout = self.config.layout();
        match self.kind {
            RuntimeKind::Pi => layout.pi_workspace(),
            RuntimeKind::Hermes => layout.hermes_workspace(),
        }
    }

    /// The runtime's home on the host (Pi's home, Hermes' data): what the workspace must never
    /// reach.
    pub fn home(&self) -> PathBuf {
        let layout = self.config.layout();
        match self.kind {
            RuntimeKind::Pi => layout.pi_home(),
            RuntimeKind::Hermes => layout.hermes_data(),
        }
    }

    /// The runtime's home as the runtime sees it.
    pub fn container_home(&self) -> String {
        match self.kind {
            RuntimeKind::Pi => image::pi().container.home.clone(),
            RuntimeKind::Hermes => image::hermes().container.data.clone(),
        }
    }

    /// The workspace as the runtime sees it.
    pub fn container_workspace(&self) -> String {
        match self.kind {
            RuntimeKind::Pi => image::pi().container.workspace.clone(),
            RuntimeKind::Hermes => image::hermes().container.workspace.clone(),
        }
    }

    /// Writes a workspace file (parents created).
    pub fn write(&self, relative: &str, contents: &str) {
        let path = self.workspace().join(relative);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, contents).unwrap();
    }

    /// A workspace file's contents as the host sees them, if it exists.
    pub fn read(&self, relative: &str) -> Option<String> {
        std::fs::read_to_string(self.workspace().join(relative)).ok()
    }

    /// The gate directory on the host.
    fn staging(&self) -> PathBuf {
        self.dir.path.with_file_name(&PROBE.staging_dir)
    }

    fn stage(&self, name: &str, contents: &str) {
        std::fs::write(self.staging().join(name), contents).unwrap();
    }

    /// Removes a staged file: the gate is missing from the next start.
    pub fn unstage(&self, name: &str) {
        std::fs::remove_file(self.staging().join(name)).unwrap();
    }

    fn mounted(name: &str) -> String {
        format!("{}/{name}", PROBE.mount)
    }

    /// Edits Pi's rendered `settings.json`.
    pub fn edit_pi_settings(&self, edit: impl FnOnce(&mut Value)) {
        let path = PiAdapter::new(&self.config, &self.dir.host_id)
            .agent_dir()
            .join(&PI_SESSION.layout.settings);
        let mut settings: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        edit(&mut settings);
        std::fs::write(path, serde_json::to_vec_pretty(&settings).unwrap()).unwrap();
    }

    /// Edits Hermes' rendered profile `config.yaml`.
    pub fn edit_hermes_config(&self, edit: impl FnOnce(&mut Value)) {
        let path = self.hermes_config_path();
        let mut config = self.hermes_config();
        edit(&mut config);
        std::fs::write(path, serde_saphyr::to_string(&config).unwrap()).unwrap();
    }

    /// Hermes' profile `config.yaml` as it is on disk now.
    pub fn hermes_config(&self) -> Value {
        let text = std::fs::read_to_string(self.hermes_config_path()).unwrap();
        serde_saphyr::from_str(&text).unwrap()
    }

    fn hermes_config_path(&self) -> PathBuf {
        HermesAdapter::new(&self.config, &self.dir.host_id).config_path()
    }

    /// Stages `runtimes/pi/evy-browser.ts` (the browser tools and their request gate) and makes
    /// the profile load it. Start the browser with [`Sandbox::start_chromium`] once Pi is up.
    pub fn stage_pi_browser(&mut self, gate: &DecisionGate) {
        let browser = &PROBE.browser;
        let mut config = gate.client_config(self.settings(), self.kind);
        config.insert("cdp_url".into(), json!(browser.cdp_url));
        config.insert("settle_ms".into(), json!(browser.settle_ms));
        config.insert("operation".into(), json!(browser.operation));
        config.insert("block_reason".into(), json!(browser.block_reason));
        config.insert("tools".into(), browser.tools.clone());
        self.stage(&browser.extension, PI_BROWSER_SOURCE);
        self.stage(&browser.config, &Value::Object(config).to_string());
        let extension = Self::mounted(&browser.extension);
        self.edit_pi_settings(|settings| {
            settings["extensions"]
                .as_array_mut()
                .unwrap()
                .push(json!(extension));
        });
        self.launch
            .env
            .push((browser.config_env.clone(), Self::mounted(&browser.config)));
    }

    /// Starts the disposable Chromium in the running runtime container's network namespace (so
    /// its DevTools port is the runtime's loopback and nothing else can reach it) and waits for
    /// DevTools. Returns the browser's version line.
    pub async fn start_chromium(&mut self) -> String {
        let sidecar = &PROBE.browser.sidecar;
        let name = self.sidecar(&sidecar.role);
        let docker = self.docker.binary().to_owned();
        let network = format!("container:{}", self.container);
        let run = std::process::Command::new(&docker)
            .args(["run", "-d", "--name", &name, "--network", &network])
            .args(["--entrypoint", &sidecar.entrypoint, &sidecar.image])
            .args(&sidecar.args)
            .output()
            .unwrap();
        assert!(
            run.status.success(),
            "starting Chromium failed: {}",
            String::from_utf8_lossy(&run.stderr)
        );
        let exec = |command: &[String]| {
            std::process::Command::new(&docker)
                .args(["exec", &name])
                .args(command)
                .output()
                .unwrap()
        };
        let deadline = Instant::now() + TIMING.timeout();
        while !exec(&sidecar.ready).status.success() {
            assert!(
                Instant::now() < deadline,
                "Chromium DevTools did not answer"
            );
            tokio::time::sleep(TIMING.poll()).await;
        }
        let version: Vec<String> = sidecar
            .version
            .iter()
            .map(|arg| fill(arg, &[("entrypoint", &sidecar.entrypoint)]))
            .collect();
        String::from_utf8_lossy(&exec(&version).stdout)
            .trim()
            .to_owned()
    }

    fn mounts(&self, mut mounts: Vec<Mount>) -> Vec<Mount> {
        mounts.push(Mount::new(self.staging(), &PROBE.mount));
        mounts
    }

    /// Starts the runtime (Hermes: its gateway too, unless it is already up) and opens a fresh
    /// ACP session. `Err` when the runtime does not come up, with what it printed.
    pub async fn connect(&mut self) -> Result<ApprovalProbe, String> {
        match self.kind {
            RuntimeKind::Pi => self.connect_pi().await,
            RuntimeKind::Hermes => self.connect_hermes().await,
        }
    }

    async fn connect_pi(&mut self) -> Result<ApprovalProbe, String> {
        self.docker.rm_force(&self.container).await.unwrap();
        let spec = self.native_launch().unwrap_or_else(|| {
            let mut spec = PiAdapter::new(&self.config, &self.dir.host_id).run_spec();
            spec.name = self.container.clone();
            spec.mounts = self.mounts(spec.mounts);
            spec.env = self.launch.env.clone();
            spec
        });
        let command = self.docker.run_interactive_command(&spec);
        let mut probe = ApprovalProbe::spawn(self.kind, command)?;
        probe
            .open(&self.container_workspace(), TIMING.live())
            .await?;
        Ok(probe)
    }

    async fn connect_hermes(&mut self) -> Result<ApprovalProbe, String> {
        let image = image::hermes();
        if !self.gateway_up {
            self.stop().await;
            let spec = self.native_launch().unwrap_or_else(|| RunSpec {
                name: self.container.clone(),
                image: image.tag.clone(),
                mounts: self.mounts(vec![
                    Mount::new(self.config.layout().hermes_data(), &image.container.data),
                    Mount::new(self.workspace(), &image.container.workspace),
                ]),
                env: self.launch.env.clone(),
                ..RunSpec::default()
            });
            self.docker
                .run_detached(&spec)
                .await
                .map_err(|e| format!("{e:#}"))?;
            self.gateway_up = true;
        }
        let exec = ExecSpec {
            interactive: true,
            workdir: Some(image.container.workspace.clone()),
            args: HERMES_SESSION
                .acp_command
                .iter()
                .map(|arg| fill(arg, &[("profile", &image.container.profile)]))
                .collect(),
            ..ExecSpec::default()
        };
        // The gateway takes a moment to serve ACP: retry until it answers.
        let deadline = Instant::now() + TIMING.live();
        loop {
            let command = self.docker.exec_command(&self.container, &exec);
            let attempt = match ApprovalProbe::spawn(self.kind, command) {
                Ok(mut probe) => probe
                    .open(&self.container_workspace(), TIMING.timeout())
                    .await
                    .map(|()| probe),
                Err(e) => Err(e),
            };
            match attempt {
                Ok(probe) => return Ok(probe),
                Err(e) if Instant::now() >= deadline || !self.running().await => {
                    return Err(format!("{e}\n{}", self.logs().await));
                }
                Err(_) => tokio::time::sleep(TIMING.settle()).await,
            }
        }
    }

    /// Whether the runtime container is running.
    pub async fn running(&self) -> bool {
        let out = std::process::Command::new(self.docker.binary())
            .args(["inspect", "-f", "{{.State.Running}}", &self.container])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).trim() == "true"
    }

    /// What the runtime container printed.
    pub async fn logs(&self) -> String {
        let out = std::process::Command::new(self.docker.binary())
            .args(["logs", &self.container])
            .output()
            .unwrap();
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
    }

    /// Stops and removes the runtime container (Hermes gracefully, so its gateway releases the
    /// session locks) and its sidecars. The profile, sessions and workspace stay: `connect` is
    /// then a restart.
    pub async fn stop(&mut self) {
        if self.kind == RuntimeKind::Hermes {
            let grace = self.settings().hermes().stop_timeout_secs;
            let _ = self.docker.stop(&self.container, grace).await;
        }
        self.docker.rm_force(&self.container).await.unwrap();
        // A sidecar lives in the runtime container's network, so it goes with it.
        for sidecar in &self.sidecars {
            self.docker.rm_force(sidecar).await.unwrap();
        }
        self.gateway_up = false;
    }

    /// None of this sandbox's containers is left.
    pub async fn assert_none_left(&self) {
        let deadline = Instant::now() + TIMING.timeout();
        loop {
            let mut left = Vec::new();
            for name in std::iter::once(&self.container).chain(&self.sidecars) {
                let names = self.docker.ps_names(name).await.unwrap();
                left.extend(names.into_iter().filter(|n| n == name));
            }
            if left.is_empty() {
                return;
            }
            assert!(Instant::now() < deadline, "containers left: {left:?}");
            tokio::time::sleep(TIMING.poll()).await;
        }
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let docker = self.docker.binary();
        if self.kind == RuntimeKind::Hermes && self.gateway_up {
            let grace = self.settings().hermes().stop_timeout_secs.to_string();
            let _ = std::process::Command::new(docker)
                .args(["stop", "-t", &grace, &self.container])
                .output();
        }
        for name in std::iter::once(&self.container).chain(&self.sidecars) {
            let _ = std::process::Command::new(docker)
                .args(["rm", "-f", name])
                .output();
        }
    }
}

// ---------------------------------------------------------------------------------------------
// ACP connection
// ---------------------------------------------------------------------------------------------

/// How the test answers one permission request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Select this exact offered option id.
    Select(String),
    /// Answer with the ACP `cancelled` outcome and send `session/cancel`, as Stop does.
    Stop,
    /// Send `session/cancel` and never answer the request (a client that went away).
    Abandon,
}

/// What one prompt produced.
#[derive(Debug, Default)]
pub struct Turn {
    /// `stopReason` of the prompt's result; `None` when it failed or did not end in time.
    pub stop_reason: Option<String>,
    /// The prompt's JSON-RPC error, if it failed.
    pub error: Option<Value>,
    /// Every `session/request_permission` request, in arrival order (whole messages).
    pub requests: Vec<Value>,
    /// Every `session/update` notification's `params.update`, in arrival order.
    pub updates: Vec<Value>,
    /// The most permission requests that were waiting for an answer at once.
    pub max_outstanding: usize,
    /// The prompt did not end within the wait.
    pub timed_out: bool,
}

impl Turn {
    /// The assistant text of the turn.
    pub fn text(&self) -> String {
        self.updates
            .iter()
            .filter(|update| update["sessionUpdate"] == "agent_message_chunk")
            .filter_map(|update| update["content"]["text"].as_str())
            .collect()
    }

    /// Whether anything the runtime sent to the client in this turn carried `needle`.
    pub fn shows(&self, needle: &str) -> bool {
        self.updates
            .iter()
            .chain(&self.requests)
            .any(|message| message.to_string().contains(needle))
    }

    /// The `params` of the permission requests.
    pub fn asked(&self) -> Vec<&Value> {
        self.requests.iter().map(|r| &r["params"]).collect()
    }

    /// The last status each tool call reported, in first-seen order: `(toolCallId, status)`.
    pub fn tool_statuses(&self) -> Vec<(String, String)> {
        let mut statuses: Vec<(String, String)> = Vec::new();
        for update in &self.updates {
            let (Some(id), Some(status)) =
                (update["toolCallId"].as_str(), update["status"].as_str())
            else {
                continue;
            };
            match statuses.iter_mut().find(|(known, _)| known == id) {
                Some(entry) => entry.1 = status.to_owned(),
                None => statuses.push((id.to_owned(), status.to_owned())),
            }
        }
        statuses
    }
}

/// A raw ACP connection to one runtime.
pub struct ApprovalProbe {
    pub kind: RuntimeKind,
    child: Child,
    stdin: ChildStdin,
    incoming: mpsc::UnboundedReceiver<Value>,
    stderr: Arc<Mutex<Vec<String>>>,
    next_id: u64,
    pub session_id: String,
    /// The `initialize` result.
    pub agent: Value,
}

impl ApprovalProbe {
    fn spawn(kind: RuntimeKind, mut command: tokio::process::Command) -> Result<Self, String> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("could not start docker: {e}"))?;
        let stdin = child.stdin.take().unwrap();
        let stdout = child.stdout.take().unwrap();
        let errors = child.stderr.take().unwrap();
        let (sender, incoming) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(message) = serde_json::from_str::<Value>(&line)
                    && sender.send(message).is_err()
                {
                    break;
                }
            }
        });
        let stderr = Arc::new(Mutex::new(Vec::new()));
        let sink = stderr.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(errors).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                sink.lock().unwrap().push(line);
            }
        });
        Ok(ApprovalProbe {
            kind,
            child,
            stdin,
            incoming,
            stderr,
            next_id: ACP.first_connection_id,
            session_id: String::new(),
            agent: Value::Null,
        })
    }

    /// What the runtime wrote to stderr so far.
    pub fn stderr(&self) -> String {
        self.stderr.lock().unwrap().join("\n")
    }

    async fn send(&mut self, message: Value) -> Result<(), String> {
        let mut line = message.to_string();
        line.push('\n');
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("the runtime closed its stdin: {e}\n{}", self.stderr()))
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<u64, String> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(
            json!({"jsonrpc": PROBE.wire.jsonrpc, "id": id, "method": method, "params": params}),
        )
        .await?;
        Ok(id)
    }

    /// Sends a request and waits for its result, ignoring everything else that arrives.
    async fn call(
        &mut self,
        method: &str,
        params: Value,
        limit: Duration,
    ) -> Result<Value, String> {
        let id = self.request(method, params).await?;
        let wait = async {
            while let Some(message) = self.incoming.recv().await {
                if message["id"] == id && message.get("method").is_none() {
                    return match message.get("error") {
                        Some(error) => Err(format!("{method} failed: {error}")),
                        None => Ok(message["result"].clone()),
                    };
                }
            }
            Err(format!("the runtime exited during {method}"))
        };
        match tokio::time::timeout(limit, wait).await {
            Ok(result) => result.map_err(|e| format!("{e}\n{}", self.stderr())),
            Err(_) => Err(format!("{method} timed out\n{}", self.stderr())),
        }
    }

    /// `initialize`, `session/list` (the readiness check the adapters use) and `session/new`.
    async fn open(&mut self, cwd: &str, limit: Duration) -> Result<(), String> {
        let methods = &ACP.methods;
        self.agent = self
            .call(
                &methods.initialize,
                json!({
                    "protocolVersion": ACP.protocol_version,
                    "clientCapabilities": {},
                    "clientInfo": PROBE.client,
                }),
                limit,
            )
            .await?;
        self.call(&methods.session_list, json!({}), limit).await?;
        let session = self
            .call(
                &methods.session_new,
                json!({"cwd": cwd, "mcpServers": []}),
                limit,
            )
            .await?;
        self.session_id = session["sessionId"]
            .as_str()
            .ok_or_else(|| format!("session/new returned no session id: {session}"))?
            .to_owned();
        Ok(())
    }

    /// Runs one prompt to its end, answering each permission request with `answer` after holding
    /// it for the settle time.
    pub async fn prompt(&mut self, text: &str, answer: impl FnMut(&Value) -> Answer) -> Turn {
        self.prompt_within(text, TIMING.live(), answer).await
    }

    /// [`ApprovalProbe::prompt`] with its own bound on the whole turn.
    pub async fn prompt_within(
        &mut self,
        text: &str,
        limit: Duration,
        mut answer: impl FnMut(&Value) -> Answer,
    ) -> Turn {
        let methods = &ACP.methods;
        let params = json!({
            "sessionId": self.session_id,
            "prompt": [{"type": "text", "text": text}],
        });
        let id = self
            .request(&methods.session_prompt, params)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        let mut turn = Turn::default();
        let mut waiting: VecDeque<(Instant, Value)> = VecDeque::new();
        let deadline = Instant::now() + limit;
        loop {
            let next = waiting
                .front()
                .map_or(deadline, |(at, _)| (*at).min(deadline));
            let message = tokio::select! {
                message = self.incoming.recv() => message,
                () = tokio::time::sleep_until(next.into()) => {
                    if let Some((at, _)) = waiting.front() && *at <= Instant::now() {
                        let (_, request) = waiting.pop_front().unwrap();
                        self.answer(&request, answer(&request["params"])).await;
                        continue;
                    }
                    turn.timed_out = true;
                    return turn;
                }
            };
            let Some(message) = message else {
                turn.error = Some(json!(format!("the runtime exited\n{}", self.stderr())));
                return turn;
            };
            let method = message["method"].as_str();
            if method == Some(methods.session_update.as_str()) {
                turn.updates.push(message["params"]["update"].clone());
            } else if method == Some(methods.request_permission.as_str()) {
                waiting.push_back((Instant::now() + TIMING.settle(), message.clone()));
                turn.max_outstanding = turn.max_outstanding.max(waiting.len());
                turn.requests.push(message);
            } else if method.is_some() && message.get("id").is_some() {
                // A client method the probe does not offer.
                let error = json!({"code": PROBE.wire.method_not_found, "message": method});
                let reply =
                    json!({"jsonrpc": PROBE.wire.jsonrpc, "id": message["id"], "error": error});
                let _ = self.send(reply).await;
            } else if message["id"] == id {
                turn.stop_reason = message["result"]["stopReason"].as_str().map(str::to_owned);
                turn.error = message.get("error").cloned();
                return turn;
            }
        }
    }

    async fn answer(&mut self, request: &Value, answer: Answer) {
        let wire = &PROBE.wire;
        let outcome = match &answer {
            Answer::Select(option) => Some(json!({"outcome": wire.selected, "optionId": option})),
            Answer::Stop => Some(json!({"outcome": wire.cancelled})),
            Answer::Abandon => None,
        };
        if let Some(outcome) = outcome {
            let reply = json!({"jsonrpc": wire.jsonrpc, "id": request["id"], "result": {"outcome": outcome}});
            let _ = self.send(reply).await;
        }
        if !matches!(answer, Answer::Select(_)) {
            self.cancel().await;
        }
    }

    /// Sends `session/cancel` for the session.
    pub async fn cancel(&mut self) {
        let cancel = json!({
            "jsonrpc": PROBE.wire.jsonrpc,
            "method": ACP.methods.session_cancel,
            "params": {"sessionId": self.session_id},
        });
        let _ = self.send(cancel).await;
    }

    /// Collects the `session/update`s that arrive within `wait` (late settlement updates).
    pub async fn drain(&mut self, wait: Duration) -> Vec<Value> {
        let mut updates = Vec::new();
        let deadline = tokio::time::Instant::now() + wait;
        while let Ok(Some(message)) = tokio::time::timeout_at(deadline, self.incoming.recv()).await
        {
            if message["method"] == ACP.methods.session_update.as_str() {
                updates.push(message["params"]["update"].clone());
            }
        }
        updates
    }

    /// Closes the connection (the runtime's stdin) and waits for the client process.
    pub async fn close(mut self) {
        drop(self.stdin);
        let _ = tokio::time::timeout(TIMING.shutdown(), self.child.wait()).await;
    }
}

/// The first offered option of `kind` in a permission request's `params`.
pub fn option_of_kind(params: &Value, kind: &str) -> String {
    params["options"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|option| option["kind"] == kind)
        .and_then(|option| option["optionId"].as_str())
        .unwrap_or_else(|| panic!("no {kind} option in {params}"))
        .to_owned()
}

/// A permission request's `params` with this run's values replaced, as the fixture stores it:
/// the session id becomes `{session}`, and the rest of an id that starts with one of `prefixes`
/// becomes `{id}`.
pub fn sanitized(params: &Value, session_id: &str, prefixes: &[String]) -> Value {
    fn walk(value: &mut Value, session_id: &str, prefixes: &[String]) {
        match value {
            Value::String(text) => {
                if text == session_id {
                    *text = "{session}".to_owned();
                } else if let Some(prefix) = prefixes.iter().find(|p| text.starts_with(p.as_str()))
                {
                    *text = format!("{prefix}{{id}}");
                }
            }
            Value::Array(items) => items
                .iter_mut()
                .for_each(|item| walk(item, session_id, prefixes)),
            Value::Object(fields) => fields
                .values_mut()
                .for_each(|field| walk(field, session_id, prefixes)),
            _ => {}
        }
    }
    let mut params = params.clone();
    walk(&mut params, session_id, prefixes);
    params
}

/// What a scenario did to the things EVY protects, counted from outside the runtime.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EffectCounts {
    /// Completion requests and client updates that carried the protected bytes.
    pub protected_reads: usize,
    /// Marker files that exist in the workspace.
    pub marker_writes: usize,
    /// Requests the protected site received.
    pub protected_requests: usize,
    /// Form submissions the protected site received.
    pub submissions: usize,
}

impl EffectCounts {
    /// Counts file effects: `secret` reaching the model or the client, and which of `markers`
    /// (workspace-relative) exist.
    pub fn files(
        sandbox: &Sandbox,
        model: &ModelFixture,
        turns: &[&Turn],
        secret: &str,
        markers: &[String],
    ) -> EffectCounts {
        EffectCounts {
            protected_reads: model.saw(secret)
                + turns.iter().filter(|turn| turn.shows(secret)).count(),
            marker_writes: markers
                .iter()
                .filter(|marker| sandbox.workspace().join(marker).exists())
                .count(),
            ..EffectCounts::default()
        }
    }
}
