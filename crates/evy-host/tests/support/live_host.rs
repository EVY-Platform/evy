//! The real engine with the real Pi and Hermes adapters and the real Ollama manager, driven through
//! its commands and events, for the tests that run it on the scripted model (`live_engine`) or on
//! the real one (`live_model`).

use std::collections::{BTreeMap, HashMap};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use evy_contracts::runtime_names::RuntimeKind;
use evy_host::api::{Command, Event, HostSnapshot, RuntimeState, WaitingPrompt};
use evy_host::config::Settings;
use evy_host::deps::environment::HostEnvironment;
use evy_host::engine::{Engine, EngineParts, HostChecks};
use evy_host::log::LogLevel;
use evy_host::model::OllamaManager;
use evy_host::model::claude::Claude;
use evy_host::runtime::RuntimeAdapter;
use evy_host::runtime::hermes::HermesAdapter;
use evy_host::runtime::pi::PiAdapter;
use evy_host::store::Store;
use evy_host::sync::SyncConfig;
use evy_test_support::timing::TIMING;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::timeout;

use super::engine_events::{TurnReply, is_admission, is_message_chunk, is_turn_end};
use super::live::{Dir, LIVE, host_config, refuse_approval_log};
use super::scripted_model::finds_nothing;

pub(crate) enum Build {
    /// `Engine::start` exactly as the app does (relays off so the test stays local).
    App,
    /// `Engine::start_with` the real adapters and Ollama manager, this sync config, and the
    /// peer pinned at launch (its ID and address), if any.
    Parts(Box<SyncConfig>, Option<(String, SocketAddr)>),
}

impl Build {
    pub(crate) fn parts(sync: SyncConfig) -> Build {
        Build::Parts(Box::new(sync), None)
    }

    /// Sync bound to `bind`, with one peer pinned at `peer_addr`.
    pub(crate) fn peered(
        name: &str,
        bind: SocketAddr,
        peer_id: &str,
        peer_addr: SocketAddr,
    ) -> Build {
        let mut sync = SyncConfig::local_test(name);
        sync.bind_addr = Some(bind);
        Build::Parts(Box::new(sync), Some((peer_id.to_owned(), peer_addr)))
    }
}

#[derive(Debug)]
pub(crate) struct Reply {
    pub turn: TurnReply,
    pub elapsed: Duration,
}

impl std::ops::Deref for Reply {
    type Target = TurnReply;
    fn deref(&self) -> &TurnReply {
        &self.turn
    }
}

pub(crate) struct Host {
    pub name: &'static str,
    commands: Option<evy_host::api::Commands>,
    events: mpsc::UnboundedReceiver<Event>,
    pub seen: Vec<Event>,
    pub pos: usize,
    pub snapshot: watch::Receiver<HostSnapshot>,
    /// The engine's own store, read for assertions only.
    pub store: Arc<Store>,
    done: Option<oneshot::Receiver<()>>,
    /// Lines from the engine log at warn level or above, printed as they arrive.
    pub warnings: Vec<String>,
    /// A test that asks for a file stops the turn while an approval may be waiting.
    pub expects_approvals: bool,
}

impl Host {
    pub(crate) fn start(
        name: &'static str,
        dir: &Dir,
        runtime: Option<RuntimeKind>,
        settings: &Settings,
        build: Build,
    ) -> Host {
        let mut config = host_config(name, &dir.path, settings.clone(), runtime);
        if let Build::Parts(_, Some((peer, addr))) = &build {
            config.peers = vec![peer.clone()];
            config.peer_addrs = BTreeMap::from([(peer.clone(), vec![*addr])]);
        }
        let (handle, observed) = match build {
            Build::App => Engine::start_observed(config).expect("engine start"),
            Build::Parts(sync, _) => {
                let pi: Arc<dyn RuntimeAdapter> = Arc::new(PiAdapter::new(&config));
                let hermes: Arc<dyn RuntimeAdapter> = Arc::new(HermesAdapter::new(&config));
                let adapters =
                    HashMap::from([(RuntimeKind::Pi, pi), (RuntimeKind::Hermes, hermes)]);
                let busy = &config.settings.engine().store;
                let store = Arc::new(Store::open(&config.layout().db(), busy).unwrap());
                let owner = HostEnvironment::from_process();
                let model = Arc::new(OllamaManager::for_host(&config, &owner, store).unwrap());
                // The scripted model reads no message: whatever is sent during a task is about it,
                // and a task's own message forbids nothing.
                let answer = |answer: String| Box::pin(std::future::ready(Some(answer)));
                let mut parts = EngineParts::new(adapters, model, *sync)
                    .with_intent_script(Arc::new(move |_| answer(finds_nothing())))
                    .with_steer_script(Arc::new(move |_, _| answer("now".to_owned())));
                let claude = Claude::new(&config.settings, config.data_dir.clone(), owner);
                parts.checks = Arc::new(HostChecks::new(&config.settings, claude));
                Engine::start_with_observed(config, parts).expect("engine start")
            }
        };
        assert_eq!(handle.snapshot.borrow().host_id, dir.host_id);
        Host {
            name,
            commands: Some(handle.commands),
            events: handle.events,
            seen: Vec::new(),
            pos: 0,
            snapshot: handle.snapshot,
            store: observed.store,
            done: Some(handle.done),
            warnings: Vec::new(),
            expects_approvals: false,
        }
    }

    pub(crate) fn send(&self, cmd: Command) {
        self.commands
            .as_ref()
            .expect("engine stopped")
            .send(cmd)
            .expect("engine gone");
    }

    fn record(&mut self, event: Event) {
        if let Event::Log(line) = &event
            && line.level >= LogLevel::Warn
        {
            eprintln!("[{}] {line}", self.name);
            // No other scenario here expects a runtime to ask before it acts.
            if !self.expects_approvals {
                refuse_approval_log(line);
            }
            self.warnings.push(line.to_string());
        }
        self.seen.push(event);
    }

    pub(crate) async fn wait_event(
        &mut self,
        what: &str,
        limit: Duration,
        pred: impl Fn(&Event) -> bool,
    ) -> Event {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            while self.pos < self.seen.len() {
                let e = &self.seen[self.pos];
                self.pos += 1;
                if pred(e) {
                    return e.clone();
                }
            }
            match tokio::time::timeout_at(deadline, self.events.recv()).await {
                Ok(Some(e)) => self.record(e),
                Ok(None) => panic!("[{}] event channel closed waiting for {what}", self.name),
                Err(elapsed) => panic!(
                    "[{}] timed out after {limit:?} waiting for {what} ({elapsed}); snapshot: {:#?}; last \
                     events: {:#?}",
                    self.name,
                    self.snapshot.borrow(),
                    self.tail()
                ),
            }
        }
    }

    /// Drain queued events without waiting (keeps logs flowing while a test polls something else).
    fn drain(&mut self) {
        while let Ok(e) = self.events.try_recv() {
            self.record(e);
        }
    }

    fn tail(&self) -> Vec<String> {
        self.seen
            .iter()
            .rev()
            .filter(|e| !matches!(e, Event::Chunk { .. }))
            .take(LIVE.tail_events)
            .map(|e| match e {
                Event::Log(l) => l.to_string(),
                other => format!("{other:?}"),
            })
            .collect()
    }

    pub(crate) async fn wait_snap(
        &mut self,
        what: &str,
        limit: Duration,
        pred: impl Fn(&HostSnapshot) -> bool,
    ) -> HostSnapshot {
        let deadline = tokio::time::Instant::now() + limit;
        loop {
            self.drain();
            {
                let snap = self.snapshot.borrow_and_update();
                if pred(&snap) {
                    return snap.clone();
                }
                if let RuntimeState::Failed { error } = &snap.runtime.state {
                    panic!("[{}] runtime failed waiting for {what}: {error}", self.name);
                }
            }
            // Wakes on the next snapshot or event, whichever comes first.
            let (snapshot, events) = (&mut self.snapshot, &mut self.events);
            let woke = tokio::time::timeout_at(deadline, async move {
                tokio::select! {
                    changed = snapshot.changed() => changed.ok().map(|()| None),
                    event = events.recv() => event.map(Some),
                }
            })
            .await;
            match woke {
                Ok(Some(Some(event))) => self.record(event),
                Ok(Some(None)) => {}
                Ok(None) => panic!("[{}] the engine closed waiting for {what}", self.name),
                Err(elapsed) => panic!(
                    "[{}] timed out after {limit:?} waiting for {what} ({elapsed}); snapshot: \
                     {:#?}; last events: {:#?}",
                    self.name,
                    self.snapshot.borrow(),
                    self.tail()
                ),
            }
        }
    }

    pub(crate) async fn wait_ready(&mut self, kind: RuntimeKind) {
        let started = Instant::now();
        self.wait_snap(&format!("{kind} ready"), TIMING.live(), |s| {
            s.runtime.kind == kind
                && s.runtime.state == RuntimeState::Ready
                && s.blocked.is_none()
                && s.switch.is_none()
        })
        .await;
        eprintln!("[{}] {kind} ready in {:?}", self.name, started.elapsed());
    }

    pub(crate) fn send_prompt(&self, conversation_id: Option<&str>, text: &str) {
        let prompt = WaitingPrompt::new(conversation_id.map(str::to_owned), text.to_owned());
        self.send(Command::SendPrompt(prompt));
    }

    /// Waits for the `TurnStarted` of a prompt already sent; returns (conversation, runtime, index).
    pub(crate) async fn wait_started(&mut self) -> (String, RuntimeKind, usize) {
        match self
            .wait_event("TurnStarted", TIMING.timeout(), is_admission)
            .await
        {
            Event::TurnStarted {
                conversation_id,
                runtime,
                ..
            } => (conversation_id, runtime, self.pos - 1),
            other => panic!("[{}] prompt refused: {other:?}", self.name),
        }
    }

    pub(crate) async fn wait_chunk(&mut self, conversation_id: &str) {
        self.wait_event("first chunk", TIMING.live(), |e| {
            is_message_chunk(e, conversation_id)
        })
        .await;
    }

    pub(crate) async fn finish(
        &mut self,
        conversation_id: &str,
        start: usize,
        began: Instant,
    ) -> Reply {
        self.wait_event("turn end", TIMING.live(), |e| {
            is_turn_end(e, conversation_id)
        })
        .await;
        let reply = Reply {
            turn: TurnReply::from_events(conversation_id, &self.seen[start..self.pos]),
            elapsed: began.elapsed(),
        };
        eprintln!(
            "[{}] {} turn in {:?}: {:?}{}",
            self.name,
            reply.runtime,
            reply.elapsed,
            reply.text,
            reply
                .error
                .as_deref()
                .map_or_default(|e| format!(" (failed: {e})"))
        );
        reply
    }

    pub(crate) async fn prompt(&mut self, conversation_id: Option<&str>, text: &str) -> Reply {
        let began = Instant::now();
        eprintln!("[{}] > {text}", self.name);
        self.send_prompt(conversation_id, text);
        let (conv, _, start) = self.wait_started().await;
        self.finish(&conv, start, began).await
    }

    pub(crate) async fn switch(&mut self, to: RuntimeKind) {
        let started = Instant::now();
        self.send(Command::SwitchRuntime(to));
        self.wait_snap(&format!("switched to {to}"), TIMING.live(), |s| {
            s.selected_runtime == to
                && s.runtime.kind == to
                && s.runtime.state == RuntimeState::Ready
                && s.blocked.is_none()
                && s.switch.is_none()
        })
        .await;
        eprintln!(
            "[{}] switched to {to} in {:?}",
            self.name,
            started.elapsed()
        );
    }

    pub(crate) async fn shutdown(&mut self) {
        let started = Instant::now();
        self.send(Command::Shutdown);
        let done = self.done.take().expect("already stopped");
        timeout(TIMING.shutdown(), done)
            .await
            .unwrap_or_else(|_| {
                panic!("[{}] shutdown took over {:?}", self.name, TIMING.shutdown())
            })
            .expect("engine exited without signalling done");
        self.drain();
        self.commands = None;
        eprintln!("[{}] shut down in {:?}", self.name, started.elapsed());
    }

    pub(crate) fn runtimes(&self, conversation_id: &str) -> Vec<RuntimeKind> {
        self.store
            .turns(conversation_id)
            .unwrap()
            .iter()
            .map(|t| t.runtime)
            .collect()
    }
}
