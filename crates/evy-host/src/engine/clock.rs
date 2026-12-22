//! The engine's clock: the system's, which a test may move forward.
//!
//! Every deadline the engine loop keeps (a question's expiry, the scheduler's tick, a restart
//! delay) and every time it stamps is read from here, so a test waits for none of them: it
//! moves the clock past the deadline and the loop looks again at once.

use std::time::Duration;

use tokio::sync::watch;
use tokio::time::Instant;

use crate::record;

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
        record::now_ms().saturating_add(ahead)
    }

    /// Unix time in milliseconds at `deadline`: now's once it has passed.
    pub(super) fn ms_at(&self, deadline: Instant) -> i64 {
        self.now_ms() + deadline.saturating_duration_since(self.now()).as_millis() as i64
    }

    /// Resolves once `deadline` has passed on this clock (`None`: never), or as soon as the
    /// clock is moved: the caller reads its deadlines again.
    pub(super) async fn wait(&mut self, deadline: Option<Instant>) {
        let due = deadline.map(|at| at.checked_sub(self.ahead()).unwrap_or_else(Instant::now));
        let moved = async {
            if self.ahead.changed().await.is_err() {
                // Nobody can move the system's clock.
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            () = moved => {}
            () = async {
                match due {
                    Some(at) => tokio::time::sleep_until(at).await,
                    None => std::future::pending().await,
                }
            } => {}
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
