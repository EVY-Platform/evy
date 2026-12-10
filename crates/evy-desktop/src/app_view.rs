//! Root layout (owner: Task 5): sidebar · chat · debug panel, and the engine event pump.
//!
//! Driven only by `evy_host::api::Event`s, the `HostSnapshot` watch and `Store` reads. On
//! `StoreChanged` both the sidebar **and the open conversation** reload from the store; a streaming
//! reply in progress stays below the stored turns. Quitting (Cmd-Q, last window, SIGINT/SIGTERM)
//! sends `Command::Shutdown`, shows "Closing…", awaits `done` (hard cap 20 s), then `cx.quit()`.
