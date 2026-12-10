//! EVY desktop app (GPUI). The views depend only on `evy_host::api` types, channel ends and
//! `evy_host::store::Store` reads, so tests can drive them without an engine.

pub mod app_view;
pub mod chat_view;
pub mod debug_panel;
pub mod sidebar;
pub mod theme;
