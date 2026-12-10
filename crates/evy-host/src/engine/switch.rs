//! Runtime hot-swap (owner: Task 10). One switch at a time; a second request during a switch is
//! refused with a log line; a request for the already selected runtime is a no-op.
//!
//! | Step | What happens |
//! | --- | --- |
//! | Prepare | Target `prepare()` while the current runtime keeps answering. Failure → nothing changes. |
//! | Drain | Close prompt admission (new prompts are refused with a clear message). Wait until the active turn is **durably finalized** (commit done or failure recorded). The user can still cancel it. |
//! | Start | Shut the current connection down gracefully and `stop()` it, then `start()` the target. Failure → stop the target, restart the previous runtime, keep the previous selection. |
//! | Commit | Save `settings.selected_runtime`. If that write fails, roll back as in Start. Otherwise the runtime is `Ready` and admission reopens. |
//!
//! Progress is published as `HostSnapshot::switch` (`SwitchStatus` / `SwitchStep`).
