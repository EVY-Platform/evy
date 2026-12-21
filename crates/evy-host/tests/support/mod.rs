//! Helpers shared by the engine test binaries (`engine`, `live_engine`, `live_tools`,
//! `live_approvals`, `live_browser`, `live_hermes_files`).

pub mod approval_probe;
pub mod engine_events;
/// SQLite's checks on a database file a test wrote, shared with the store and sync tests.
pub mod integrity;
pub mod live;
pub mod permission_capture;
#[allow(unused_imports, reason = "each binary uses a different part")]
pub use evy_test_support::{processes, timing};
pub mod scripted_model;
