//! Sending to a reader that may have stopped.
//!
//! A closed channel here means that its reader wants nothing more: it gave up, timed out or
//! stopped with the engine. Whoever must know that the value arrived checks the send
//! itself instead.

use tokio::sync::{mpsc, oneshot};

/// Sends `value` to `reader`, unless it stopped reading.
#[expect(
    clippy::let_underscore_must_use,
    reason = "the error only says that the reader stopped, and then nobody wants the value"
)]
pub(crate) fn tell<T>(reader: &mpsc::UnboundedSender<T>, value: T) {
    let _ = reader.send(value);
}

/// Answers `asker` with `value`, unless it stopped waiting.
#[expect(
    clippy::let_underscore_must_use,
    reason = "the error only says that the asker stopped waiting, and then nobody wants the value"
)]
pub(crate) fn answer<T>(asker: oneshot::Sender<T>, value: T) {
    let _ = asker.send(value);
}
