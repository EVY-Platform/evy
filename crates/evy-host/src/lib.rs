//! EVY host engine (headless; no GPUI).
//!
//! The UI contract lives in [`api`]: the app sends [`api::Command`]s, receives [`api::Event`]s and
//! watches a [`api::HostSnapshot`], all through an [`engine::EngineHandle`] returned by
//! [`engine::Engine::start`].

pub mod acp;
pub mod api;
pub mod config;
pub mod contracts;
pub mod engine;
pub mod model;
pub mod record;
pub mod runtime;
pub mod schedule;
pub mod store;
pub mod sync;
mod tools;

/// Version shown in the debug panel (`HostSnapshot::app_version`).
pub const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
