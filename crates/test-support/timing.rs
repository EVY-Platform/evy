//! Shared test waits (`config/fixtures/defaults.json`), included by both crates' test trees with
//! `#[path = "…/test-support/timing.rs"] mod timing;`.
//!
//! Only generic deadlines ("wait up to N for X") and the interval of polling helpers live here.
//! A scenario input, a race window, a timestamp, a deadline under test or an elapsed-time
//! assertion stays in its own fixture, independent of these values, and so do production
//! defaults and expected values. A scenario that needs a different value on purpose says so with
//! [`Exceptions`] in its own fixture.

#![allow(dead_code, reason = "each including test tree uses a different part")]

use std::sync::LazyLock;
use std::time::Duration;

use serde::{Deserialize, Serialize};

const DEFAULTS: &str = include_str!("../../config/fixtures/defaults.json");

/// The shared waits; every field is required.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Timing {
    /// Interval of a polling wait.
    poll_ms: u64,
    /// Time given to an unwanted action to happen before asserting it did not.
    settle_ms: u64,
    /// Bound on a wait for something quick: a log line, a closed session, a refreshed count.
    short_timeout_ms: u64,
    /// Bound on an ordinary wait: an event, a state, a connection.
    timeout_ms: u64,
    /// Bound on a graceful shutdown or a cancelled turn ending.
    shutdown_ms: u64,
    /// Bound on two hosts syncing a backlog or after a restart.
    sync_ms: u64,
    /// Bound on a live runtime starting or a live model generating a reply.
    live_ms: u64,
}

/// A scenario's own values where it differs from the shared ones on purpose. Every field is
/// optional; the reader documents why each one it sets differs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Exceptions {
    poll_ms: Option<u64>,
    settle_ms: Option<u64>,
    short_timeout_ms: Option<u64>,
    timeout_ms: Option<u64>,
    shutdown_ms: Option<u64>,
    sync_ms: Option<u64>,
    live_ms: Option<u64>,
}

impl Timing {
    pub fn parse(text: &str) -> serde_json::Result<Timing> {
        serde_json::from_str(text)
    }

    /// These waits with a scenario's exceptions applied.
    pub fn except(&self, own: &Exceptions) -> Timing {
        Timing {
            poll_ms: own.poll_ms.unwrap_or(self.poll_ms),
            settle_ms: own.settle_ms.unwrap_or(self.settle_ms),
            short_timeout_ms: own.short_timeout_ms.unwrap_or(self.short_timeout_ms),
            timeout_ms: own.timeout_ms.unwrap_or(self.timeout_ms),
            shutdown_ms: own.shutdown_ms.unwrap_or(self.shutdown_ms),
            sync_ms: own.sync_ms.unwrap_or(self.sync_ms),
            live_ms: own.live_ms.unwrap_or(self.live_ms),
        }
    }

    pub fn poll(&self) -> Duration {
        Duration::from_millis(self.poll_ms)
    }

    pub fn settle(&self) -> Duration {
        Duration::from_millis(self.settle_ms)
    }

    pub fn short_timeout(&self) -> Duration {
        Duration::from_millis(self.short_timeout_ms)
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_millis(self.timeout_ms)
    }

    pub fn shutdown(&self) -> Duration {
        Duration::from_millis(self.shutdown_ms)
    }

    pub fn sync(&self) -> Duration {
        Duration::from_millis(self.sync_ms)
    }

    pub fn live(&self) -> Duration {
        Duration::from_millis(self.live_ms)
    }
}

pub static TIMING: LazyLock<Timing> =
    LazyLock::new(|| Timing::parse(DEFAULTS).expect("config/fixtures/defaults.json is valid"));

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Map, Value};

    fn defaults() -> Map<String, Value> {
        serde_json::from_str(DEFAULTS).unwrap()
    }

    #[test]
    fn the_defaults_load_and_every_field_is_read() {
        let timing = Timing::parse(DEFAULTS).unwrap();
        assert_eq!(
            Value::Object(defaults()),
            serde_json::to_value(timing).unwrap()
        );
        assert_eq!(*TIMING, timing);
    }

    #[test]
    fn a_missing_default_fails_to_load() {
        for key in defaults().keys() {
            let mut fields = defaults();
            fields.remove(key);
            let err = Timing::parse(&Value::Object(fields).to_string()).unwrap_err();
            assert!(err.to_string().contains("missing field"), "{key}: {err}");
        }
    }

    #[test]
    fn an_unknown_default_fails_to_load() {
        for key in defaults().keys() {
            let mut fields = defaults();
            let value = fields[key].clone();
            fields.insert(format!("{key}_typo"), value);
            let err = Timing::parse(&Value::Object(fields).to_string()).unwrap_err();
            assert!(err.to_string().contains("unknown field"), "{key}: {err}");
        }
    }

    #[test]
    fn a_scenario_keeps_its_own_value_and_shares_the_rest() {
        let base = defaults();
        assert_eq!(TIMING.except(&Exceptions::default()), *TIMING);
        for key in base.keys() {
            let own = base[key].as_u64().unwrap() + 1;
            let mut fields = Map::new();
            fields.insert(key.clone(), own.into());
            let exceptions: Exceptions = serde_json::from_value(Value::Object(fields)).unwrap();
            let mut want = base.clone();
            want.insert(key.clone(), own.into());
            assert_eq!(
                serde_json::to_value(TIMING.except(&exceptions)).unwrap(),
                Value::Object(want),
                "{key}"
            );
        }
    }

    #[test]
    fn an_unknown_exception_fails_to_load() {
        let mut fields = defaults();
        let value = fields["poll_ms"].clone();
        fields.insert("pol_ms".to_owned(), value);
        let err = serde_json::from_value::<Exceptions>(Value::Object(fields)).unwrap_err();
        assert!(err.to_string().contains("unknown field"), "{err}");
    }

    #[test]
    fn a_poll_is_shorter_than_every_wait_it_serves() {
        let t = *TIMING;
        assert!(t.poll() < t.settle() && t.settle() < t.short_timeout());
        assert!(t.short_timeout() < t.timeout() && t.timeout() < t.shutdown());
        assert!(t.shutdown() < t.sync() && t.sync() < t.live());
    }
}
