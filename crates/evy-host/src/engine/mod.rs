//! The engine (owner: Task 10): one `select!` loop that owns all host state.
//!
//! - **Startup:** take the lock → open the store → load or create the secret key → start sync →
//!   `cleanup()` both adapters → start the model manager → `prepare` + `start` the saved runtime
//!   (`settings.selected_runtime`, overridden by `HostConfig::runtime`, default Pi). Sending is
//!   refused until the runtime is `Ready`.
//! - **One turn at a time per host.** A prompt sent while `Busy` is rejected with `TurnFailed`.
//! - **One loop owns all state**: commands, the active turn's stream, the current connection's
//!   `closed()`, store commits (→ `Event::StoreChanged`), progress, sync/model status and timers.
//!   Long work (prepare, start, import) runs in spawned tasks that report back as messages, so
//!   `CancelTurn` is always handled promptly.
//! - **Supervision:** if the *current* connection exits unasked (compare `AcpConnection::id`),
//!   fail any active turn, restart with backoff 1, 2, 4, 8, 16 s (5 attempts), then `Failed`.
//!   `RestartRuntime` resets the counter.
//! - **Switch** (`switch.rs`): Prepare → Drain → Start → Commit, with rollback.
//! - **Turn** (`turn.rs`): ensure-session (new / none / load / import per the `seen_hash` table),
//!   mark dirty, prompt, `Store::commit_turn`, then `TurnFinished`.
//! - **Logs:** every `LogLine` goes to `logs/host.log` and `Event::Log`.
//! - **Sync:** writes `SyncService::bound_addrs` to `<data-dir>/sync.addr`; `AddPeer`/`RemovePeer`
//!   update `settings.peers` and call the service.
//! - **Model:** mirrors `ModelManager::status` into the snapshot; logs a warning when the served
//!   context is below `model::CONTEXT_LENGTH` while Hermes is selected.
//! - **Shutdown:** cancel the active turn and wait up to 5 s → shut down the ACP connection →
//!   `stop()` the adapter → close sync → release the lock → resolve `done`. Ollama keeps running.

#![allow(unused_variables, dead_code)] // stub: remove when implemented

mod switch;
mod turn;

use std::collections::HashMap;
use std::sync::Arc;

use anyhow::Result;
use tokio::sync::{mpsc, oneshot, watch};

use crate::api::{Command, Event, HostSnapshot};
use crate::config::HostConfig;
use crate::model::ModelManager;
use crate::runtime::{RuntimeAdapter, RuntimeKind};
use crate::store::Store;
use crate::sync::SyncConfig;

/// What the app holds while the engine runs.
pub struct EngineHandle {
    pub commands: mpsc::UnboundedSender<Command>,
    pub events: mpsc::UnboundedReceiver<Event>,
    /// Published on every change.
    pub snapshot: watch::Receiver<HostSnapshot>,
    /// The same store the engine writes; safe to read from the UI thread.
    pub store: Arc<Store>,
    /// Resolves when shutdown has fully finished (also if the engine loop ends for any reason).
    pub done: oneshot::Receiver<()>,
}

/// Injectable parts, for tests.
pub struct EngineParts {
    /// One adapter per runtime kind the host may select (both kinds in practice).
    pub adapters: HashMap<RuntimeKind, Arc<dyn RuntimeAdapter>>,
    /// Real Ollama (`OllamaManager`) or `NoopModelManager`.
    pub model: Arc<dyn ModelManager>,
    pub sync: SyncConfig,
}

pub struct Engine;

impl Engine {
    /// Start with the real parts: `PiAdapter::new(&config, &host_id)`,
    /// `HermesAdapter::new(&config, &host_id)`, `OllamaManager::new(OllamaConfig::for_host(..))`,
    /// `SyncConfig::from_host_config(&config)`.
    ///
    /// Synchronous setup errors (data dir locked, store cannot open, bad key) are returned here;
    /// everything after that is reported through events and the snapshot. Must be called inside a
    /// tokio runtime (it spawns the engine loop).
    pub fn start(config: HostConfig) -> Result<EngineHandle> {
        todo!("Task 10")
    }

    /// Like [`Engine::start`] with injected parts.
    pub fn start_with(config: HostConfig, parts: EngineParts) -> Result<EngineHandle> {
        todo!("Task 10")
    }
}
