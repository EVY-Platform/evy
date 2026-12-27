//! Test-only stand-ins between the engine and a real runtime's hook, for the live suites that
//! break what a hook relies on. The engine, the adapters, the runtimes and their hooks are the
//! production ones ([`Engine::start_observed_wrapped`]).
//!
//! - [`Hooked`]: wraps a production adapter and changes one thing about each launch's hook
//!   ([`Fault`]) around the real launch.
//! - [`RouteProxy`]: sits between a hook and the engine's permission route. It passes every
//!   request on until the test cuts it, after which the route is unreachable, or tells it to
//!   answer each check itself, after which the runtime runs calls EVY never checked.
//!
//! Names and wire constants are the `probe` section of
//! `config/fixtures/host/live_approvals.json`.
//!
//! [`Engine::start_observed_wrapped`]: evy_host::engine::Engine::start_observed_wrapped

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

use anyhow::Result;
use async_trait::async_trait;
use axum::body::Bytes;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use evy_contracts::{PREFLIGHT, Verb};
use evy_host::acp::AcpConnection;
use evy_host::config::endpoints::permission_url;
use evy_host::config::{HostConfig, ModelSettings};
use evy_host::deps::InstallHolds;
use evy_host::deps::progress::ProgressSink;
use evy_host::deps::provider::Resolved;
use evy_host::log::LogSink;
use evy_host::runtime::browser::ServerInstall;
use evy_host::runtime::endpoints::{HookEndpoint, LaunchEndpoints};
use evy_host::runtime::process::LeftRunning;
use evy_host::runtime::{HistoryTurn, PutBack, RuntimeAdapter, RuntimeDescription, StartedRuntime};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::{CancellationToken, DropGuard};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Probe {
    pub host_name: String,
    /// Where a [`RouteProxy`] listens.
    proxy: SocketAddr,
    /// What a hook file holds that its runtime cannot load.
    broken_hook: String,
    /// How a [`RouteProxy`] that answers checks itself allows a call.
    allow: Allow,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Allow {
    decision: String,
    operation: String,
    /// How many bytes of the call's result the allow asks the report for.
    result: u64,
}

pub(crate) static PROBE: LazyLock<Probe> = LazyLock::new(|| {
    let fixture: Value = super::live::fixture(
        "live_approvals.json",
        include_str!("../../../../config/fixtures/host/live_approvals.json"),
    );
    serde_json::from_value(fixture["probe"].clone())
        .unwrap_or_else(|e| panic!("fixture live_approvals.json probe is invalid: {e}"))
});

/// What [`Hooked`] changes about every launch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Fault {
    /// The hook asks the engine through a [`RouteProxy`], kept in the wrapper's slot.
    Proxied,
    /// The hook is given a token the engine never issued, so its attach is refused.
    WrongToken,
    /// Hermes: the hook is given no token, so the plugin raises as Hermes imports it and Hermes
    /// skips it.
    NoToken,
    /// Pi: the hook file is removed once the launch wrote it. pi-acp starts a `pi` for each
    /// session after the launch, which then finds no hook (Pi skips a missing extension).
    NoHookFile,
    /// Pi: the hook file is replaced with one Pi cannot load, the same way.
    BrokenHookFile,
}

impl Fault {
    /// Whether the hook still attaches the sessions, so the runtime passes its check.
    pub(crate) fn attaches(self) -> bool {
        self == Fault::Proxied
    }
}

/// The proxy of the launch that runs now, when the fault is [`Fault::Proxied`].
pub(crate) type ProxySlot = Arc<Mutex<Option<Arc<RouteProxy>>>>;

/// A production adapter with [`Fault`] applied to each launch.
pub(crate) struct Hooked {
    inner: Arc<dyn RuntimeAdapter>,
    fault: Fault,
    /// Where the Pi launch writes its hook.
    hooks: PathBuf,
    proxy: ProxySlot,
}

impl Hooked {
    /// The wrapper [`Engine::start_observed_wrapped`] applies to both adapters, and the slot the
    /// running launch's proxy is in.
    ///
    /// [`Engine::start_observed_wrapped`]: evy_host::engine::Engine::start_observed_wrapped
    pub(crate) fn wrap(
        fault: Fault,
        config: &HostConfig,
    ) -> (
        impl Fn(Arc<dyn RuntimeAdapter>) -> Arc<dyn RuntimeAdapter> + use<>,
        ProxySlot,
    ) {
        let proxy = ProxySlot::default();
        let hooks = config.layout().hooks_dir();
        let slot = proxy.clone();
        let wrap = move |inner| -> Arc<dyn RuntimeAdapter> {
            Arc::new(Hooked {
                inner,
                fault,
                hooks: hooks.clone(),
                proxy: slot.clone(),
            })
        };
        (wrap, proxy)
    }

    fn change_hook_files(&self) {
        for entry in std::fs::read_dir(&self.hooks).unwrap() {
            let path = entry.unwrap().path();
            match self.fault {
                Fault::NoHookFile => std::fs::remove_file(&path).unwrap(),
                _ => std::fs::write(&path, &PROBE.broken_hook).unwrap(),
            }
        }
    }
}

#[async_trait]
impl RuntimeAdapter for Hooked {
    fn kind(&self) -> RuntimeKind {
        self.inner.kind()
    }

    fn check_settings(&self) -> Result<()> {
        self.inner.check_settings()
    }

    fn describe(&self) -> RuntimeDescription {
        self.inner.describe()
    }

    fn stream(&self) -> &'static evy_contracts::runtime_names::StreamFacts {
        self.inner.stream()
    }

    async fn prepare(&self, progress: &ProgressSink) -> Result<()> {
        self.inner.prepare(progress).await
    }

    async fn ensure_reach(&self, model: &ModelSettings, progress: &ProgressSink) -> Result<()> {
        self.inner.ensure_reach(model, progress).await
    }

    fn use_model(&self, model: &ModelSettings) {
        self.inner.use_model(model);
    }

    fn named_model(&self) -> Result<Option<ModelBinding>> {
        self.inner.named_model()
    }

    fn use_google(&self, connected: bool) {
        self.inner.use_google(connected);
    }

    fn write_google(&self, connected: bool) -> Result<()> {
        self.inner.write_google(connected)
    }

    fn write_model(&self, model: &ModelSettings) -> Result<PutBack> {
        self.inner.write_model(model)
    }

    fn install_holds(&self) -> InstallHolds {
        self.inner.install_holds()
    }

    fn browser_install(&self) -> Option<ServerInstall> {
        self.inner.browser_install()
    }

    fn programs(&self) -> Vec<Resolved> {
        self.inner.programs()
    }

    async fn start(&self, log: LogSink, launch: LaunchEndpoints) -> Result<StartedRuntime> {
        let LaunchEndpoints { hook, tools } = launch;
        let given = |hook| LaunchEndpoints { hook, tools };
        match self.fault {
            Fault::Proxied => {
                let proxy = RouteProxy::start(&hook).await;
                let endpoint = proxy.endpoint.clone();
                *self.proxy.lock().unwrap() = Some(proxy);
                self.inner.start(log, given(endpoint)).await
            }
            Fault::WrongToken => {
                let token = uuid::Uuid::new_v4().simple().to_string();
                assert_ne!(token, hook.token());
                (self.inner)
                    .start(log, given(HookEndpoint::new(hook.url(), token)))
                    .await
            }
            Fault::NoToken => {
                (self.inner)
                    .start(log, given(HookEndpoint::new(hook.url(), String::new())))
                    .await
            }
            Fault::NoHookFile | Fault::BrokenHookFile => {
                assert_eq!(self.inner.kind(), RuntimeKind::Pi, "Pi loads its hook late");
                let started = self.inner.start(log, given(hook)).await?;
                self.change_hook_files();
                Ok(started)
            }
        }
    }

    async fn condemn_install(&self) -> Result<()> {
        self.inner.condemn_install().await
    }

    async fn import_history(&self, session_id: &str, turns: &[HistoryTurn]) -> Result<()> {
        self.inner.import_history(session_id, turns).await
    }

    async fn give_up_lost_turn(&self, session_id: &str) -> Result<()> {
        self.inner.give_up_lost_turn(session_id).await
    }

    async fn discard_session(&self, conn: &AcpConnection, session_id: &str) {
        self.inner.discard_session(conn, session_id).await;
    }

    fn file_home(&self) -> Option<PathBuf> {
        self.inner.file_home()
    }

    async fn stop(&self) -> Result<LeftRunning> {
        self.inner.stop().await
    }

    async fn cleanup(&self, log: LogSink) -> Result<LeftRunning> {
        self.inner.cleanup(log).await
    }
}

struct ProxyState {
    /// The engine's route.
    target: String,
    client: reqwest::Client,
    answer_checks: AtomicBool,
}

/// A pass-through to the engine's permission route on its own port, with the launch's token.
pub(crate) struct RouteProxy {
    /// What the hook is given in place of the engine's route.
    pub endpoint: HookEndpoint,
    state: Arc<ProxyState>,
    /// Dropping it takes the proxy down.
    stop: Mutex<Option<DropGuard>>,
    down: Mutex<std::sync::mpsc::Receiver<()>>,
}

impl RouteProxy {
    pub(crate) async fn start(target: &HookEndpoint) -> Arc<RouteProxy> {
        let listener = tokio::net::TcpListener::bind(PROBE.proxy).await.unwrap();
        let addr = listener.local_addr().unwrap();
        let state = Arc::new(ProxyState {
            target: target.url().to_owned(),
            client: reqwest::Client::builder().no_proxy().build().unwrap(),
            answer_checks: AtomicBool::default(),
        });
        let router = Router::new()
            .route(&PREFLIGHT.route, post(pass))
            .with_state(state.clone());
        let stop = CancellationToken::new();
        let stopped = stop.clone().cancelled_owned();
        let (went_down, down) = std::sync::mpsc::channel();
        tokio::spawn(async move {
            axum::serve(listener, router)
                .with_graceful_shutdown(stopped)
                .await
                .unwrap();
            #[expect(clippy::let_underscore_must_use, reason = "only cut waits for it")]
            let _ = went_down.send(());
        });
        Arc::new(RouteProxy {
            endpoint: HookEndpoint::new(permission_url(addr).to_string(), target.token()),
            state,
            stop: Mutex::new(Some(stop.drop_guard())),
            down: Mutex::new(down),
        })
    }

    /// From now on every check is allowed here, and the engine never sees it.
    pub(crate) fn answer_checks(&self) {
        self.state.answer_checks.store(true, Ordering::SeqCst);
    }

    /// Stops listening and closes every connection, and returns once the route is unreachable.
    /// It blocks, so a scripted model can cut the route between two steps of one turn.
    pub(crate) fn cut(&self) {
        drop(self.stop.lock().unwrap().take());
        let down = self.down.lock().unwrap();
        tokio::task::block_in_place(|| down.recv()).expect("the proxy says when it is down");
    }
}

/// Passes a hook's request on as it came, or (answering checks itself) allows a check.
async fn pass(State(state): State<Arc<ProxyState>>, headers: HeaderMap, body: Bytes) -> Response {
    if state.answer_checks.load(Ordering::SeqCst) {
        let request: Value = serde_json::from_slice(&body).unwrap_or_default();
        if request[&PREFLIGHT.envelope.verb] == Verb::Check.as_str() {
            let allow = &PROBE.allow;
            return Json(json!({
                "decision": allow.decision,
                "operation": allow.operation,
                "result": allow.result,
            }))
            .into_response();
        }
    }
    let mut forward = state.client.post(&state.target).body(body.to_vec());
    for name in [header::AUTHORIZATION, header::CONTENT_TYPE] {
        if let Some(value) = headers.get(&name) {
            forward = forward.header(name.as_str(), value.as_bytes());
        }
    }
    match forward.send().await {
        Ok(reply) => {
            let status = StatusCode::from_u16(reply.status().as_u16()).unwrap();
            (status, reply.bytes().await.unwrap_or_default()).into_response()
        }
        Err(_) => StatusCode::BAD_GATEWAY.into_response(),
    }
}
