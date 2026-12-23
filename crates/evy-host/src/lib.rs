//! EVY host engine (headless; no GPUI).
//!
//! The UI contract lives in [`api`]: the app sends [`api::Command`]s, receives [`api::Event`]s,
//! watches a [`api::HostSnapshot`] and asks for saved chats with [`api::HistoryRequest`]s, all
//! through an [`engine::EngineHandle`] returned by [`engine::Engine::start`].

pub mod acp;
pub mod api;
pub mod config;
pub mod contracts;
pub mod engine;
pub mod host_rank;
pub mod model;
pub mod record;
pub mod runtime;
pub mod schedule;
pub mod store;
pub mod sync;
mod tools;

/// The model benchmark's narrow entry point (`examples/model_benchmark`): the host's local intent
/// extractor and matcher over JSON. See `engine::intent::benchmark`.
#[cfg(feature = "test-support")]
pub use engine::intent::benchmark as intent_benchmark;

/// What a hook shows the model for a denial's reason word (`tests/engine.rs`).
#[cfg(feature = "test-support")]
pub use tools::permissions::{Denial as HookDenial, denial as hook_denial};

/// Version shown in the debug panel (`HostSnapshot::app_version`).
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
