//! What a view does when the engine, or the view itself, may already be gone.

use evy_host::api::Command;
use gpui::{AsyncApp, Context, WeakEntity};
use tokio::sync::mpsc::UnboundedSender;

/// Sends `command` to the engine, unless it stopped.
#[expect(
    clippy::let_underscore_must_use,
    reason = "a stopped engine takes no command; the views learn that it stopped when its events end"
)]
pub(crate) fn command(engine: &UnboundedSender<Command>, command: Command) {
    let _ = engine.send(command);
}

/// Updates `view` from a task it started, unless it was closed meanwhile.
#[expect(
    clippy::let_underscore_must_use,
    reason = "the error only says that the view was closed, and then there is nothing to update"
)]
pub(crate) fn update<V: 'static>(
    view: &WeakEntity<V>,
    cx: &mut AsyncApp,
    change: impl FnOnce(&mut V, &mut Context<V>),
) {
    let _ = view.update(cx, change);
}
