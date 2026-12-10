//! Engine with two fake adapters via `Engine::start_with` (owner: Task 10).
//!
//! Fake adapters: `FakeAdapter::new(kind, state_dir, env!("CARGO_BIN_EXE_evy-fake-agent"))`.
//! Fault injection into the store (e.g. a failing `selected_runtime` write): install a trigger
//! through a second `rusqlite::Connection` on `<data-dir>/evy.db` (see `tests/store.rs`).
