//! What a task does when the view that started it may already be gone.

use gpui::{AsyncApp, Context, WeakEntity};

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
