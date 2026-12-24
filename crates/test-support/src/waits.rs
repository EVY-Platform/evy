//! Waiting in tests. A test waits on the event itself (a channel, an exit, a log line) wherever
//! there is one; [`until`] is for what announces nothing: a file, another process, a counter.

use std::time::Duration;

use crate::timing::TIMING;

/// Looks every poll until `done`; panics with `what` after `limit`.
pub async fn until(what: &str, limit: Duration, done: impl FnMut() -> bool) {
    until_every(TIMING.poll(), what, limit, done).await;
}

/// [`until`], looking every `poll`: for what is over before the shared poll looks again.
pub async fn until_every(poll: Duration, what: &str, limit: Duration, done: impl FnMut() -> bool) {
    assert!(
        reached_every(poll, limit, done).await,
        "timed out after {limit:?} waiting for {what}"
    );
}

/// Looks every poll until `find` finds something; panics with `what` after `limit`.
pub async fn until_some<T>(what: &str, limit: Duration, mut find: impl FnMut() -> Option<T>) -> T {
    let mut found = None;
    until(what, limit, || {
        found = find();
        found.is_some()
    })
    .await;
    found.expect("until returned")
}

/// Looks every poll until `done`, for up to `limit`. Whether it was.
pub async fn reached(limit: Duration, done: impl FnMut() -> bool) -> bool {
    reached_every(TIMING.poll(), limit, done).await
}

/// Looks through the settle time, and fails as soon as the unwanted `happened`.
pub async fn never(what: &str, happened: impl FnMut() -> bool) {
    never_within(what, TIMING.settle(), happened).await;
}

/// [`never()`], for a scenario whose unwanted action needs another `window` to show.
pub async fn never_within(what: &str, window: Duration, happened: impl FnMut() -> bool) {
    assert!(!reached(window, happened).await, "it happened: {what}");
}

async fn reached_every(poll: Duration, limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    while !done() {
        if tokio::time::Instant::now() >= deadline {
            return false;
        }
        elapse(poll).await;
    }
    true
}

/// [`reached`] without a runtime, as in a `Drop`.
pub fn reached_blocking(limit: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + limit;
    while !done() {
        if std::time::Instant::now() >= deadline {
            return false;
        }
        elapse_blocking(TIMING.poll());
    }
    true
}

/// Lets `span` pass, where the passing of time is itself the scenario: a server that is slow, a
/// delay under test. Never a guess at how long something takes: that is [`until`].
#[expect(
    clippy::disallowed_methods,
    reason = "the one place where test time passes by itself; the callers above and the docs say when"
)]
pub async fn elapse(span: Duration) {
    tokio::time::sleep(span).await;
}

/// [`elapse`] on a thread of its own.
#[expect(
    clippy::disallowed_methods,
    reason = "the one place where a test thread waits for time alone; see `elapse`"
)]
pub fn elapse_blocking(span: Duration) {
    std::thread::sleep(span);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn never_looks_until_the_window_ends() {
        let mut looks = 0;
        never("nothing", || {
            looks += 1;
            false
        })
        .await;
        assert!(looks > 1);
    }

    #[tokio::test]
    #[should_panic(expected = "it happened: a second look")]
    async fn never_fails_once_it_happens() {
        let mut looks = 0;
        never_within("a second look", TIMING.timeout(), || {
            looks += 1;
            looks == 2
        })
        .await;
    }
}
