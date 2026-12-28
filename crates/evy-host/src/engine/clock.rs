//! The engine's clock: the system's, which a test may move forward.
//!
//! Every deadline the engine loop keeps (a question's expiry, the scheduler's tick, a restart
//! delay) and every time it stamps is read from here, so a test waits for none of them: it
//! moves the clock past the deadline and the loop looks again at once.

use std::time::Duration;

use evy_contracts::schedule::time_zone;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::fresh;

/// The time zone this computer is set to.
pub(super) fn host_time_zone() -> Option<TimeZone> {
    time_zone(&iana_time_zone::get_timezone().ok()?)
}

#[derive(Clone, Debug)]
pub struct Clock {
    /// How far this clock is ahead of the system's.
    ahead: watch::Receiver<Duration>,
}

impl Default for Clock {
    fn default() -> Self {
        Clock::system()
    }
}

impl Clock {
    pub(super) fn system() -> Clock {
        Clock {
            ahead: watch::channel(Duration::default()).1,
        }
    }

    /// A clock that runs with the system's until its hand moves it forward.
    #[cfg(feature = "test-support")]
    pub fn manual() -> (Clock, ClockHand) {
        let (hand, ahead) = watch::channel(Duration::default());
        (Clock { ahead }, ClockHand(hand))
    }

    fn ahead(&self) -> Duration {
        *self.ahead.borrow()
    }

    pub(super) fn now(&self) -> Instant {
        Instant::now() + self.ahead()
    }

    /// Unix time in milliseconds.
    pub(super) fn now_ms(&self) -> i64 {
        let ahead = i64::try_from(self.ahead().as_millis()).unwrap_or(i64::MAX);
        fresh::now_ms().saturating_add(ahead)
    }

    /// The day it is where this computer is. `None` when it does not say where.
    pub(super) fn today(&self) -> Option<Date> {
        let now = Timestamp::from_millisecond(self.now_ms()).ok()?;
        Some(host_time_zone()?.to_datetime(now).date())
    }

    /// Unix time in milliseconds at `deadline`: now's once it has passed.
    pub(super) fn ms_at(&self, deadline: Instant) -> i64 {
        self.now_ms() + deadline.saturating_duration_since(self.now()).as_millis() as i64
    }

    /// Resolves once `deadline` has passed on this clock (`None`: never), however it was moved
    /// meanwhile.
    pub(super) async fn wait(&mut self, deadline: Option<Instant>) {
        let Some(deadline) = deadline else {
            return std::future::pending().await;
        };
        loop {
            let due = (deadline.checked_sub(self.ahead())).unwrap_or_else(Instant::now);
            let moved = async {
                if self.ahead.changed().await.is_err() {
                    // Nobody can move the system's clock.
                    std::future::pending::<()>().await;
                }
            };
            match tokio::time::timeout_at(due, moved).await {
                // The deadline is nearer than it was.
                Ok(()) => {}
                Err(_due) => return,
            }
        }
    }
}

/// Moves a [`Clock::manual`] forward. Dropping it leaves the clock where it is.
#[cfg(feature = "test-support")]
#[derive(Debug)]
pub struct ClockHand(watch::Sender<Duration>);

#[cfg(feature = "test-support")]
impl ClockHand {
    pub fn advance(&self, by: Duration) {
        self.0.send_modify(|ahead| *ahead += by);
    }
}

#[cfg(test)]
mod tests {
    use evy_test_support::timing::TIMING;
    use futures::FutureExt as _;

    use super::*;

    #[tokio::test(start_paused = true)]
    async fn a_wait_ends_at_its_deadline_however_the_clock_moves() {
        let wait = TIMING.timeout();
        let (mut clock, hand) = Clock::manual();
        let deadline = clock.now() + wait;
        let mut waiting = Box::pin(clock.wait(Some(deadline)));
        assert!(waiting.as_mut().now_or_never().is_none());
        hand.advance(wait / 2);
        assert!(waiting.as_mut().now_or_never().is_none(), "moved, not due");
        hand.advance(wait / 2);
        assert!(waiting.now_or_never().is_some(), "due");
    }
}
