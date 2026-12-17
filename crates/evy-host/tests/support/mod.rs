//! Helpers shared by the engine test binaries (`engine`, `live_engine`, `live_tools`,
//! `live_approvals`, `live_browser`, `live_hermes_files`).

pub mod approval_probe;
pub mod engine_events;
/// SQLite's checks on a database file a test wrote, shared with the store and sync tests.
pub mod integrity;
pub mod live;
pub mod permission_capture;
/// Runtime process discovery and cleanup, shared with the desktop tests.
#[path = "../../../test-support/processes.rs"]
pub mod processes;
pub mod scripted_model;
/// The shared test waits (`config/fixtures/defaults.json`).
#[path = "../../../test-support/timing.rs"]
pub mod timing;
