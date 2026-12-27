//! The settings of a test host: the packaged ones, with checks of the parts that no stall fails.

use evy_host::config::Settings;
use evy_host::config::parts::{Limit, packaged};

use super::*;

/// How long a check of a part may take on a test host: longer than a test waits for anything. The
/// engine's clock runs with the system's, so under a packaged limit of a second a computer that
/// stalls fails a check that a test holds open, or one whose answer the loop has yet to read.
pub(super) fn check_limit() -> Duration {
    TIMING.live()
}

/// The packaged settings as `adjust` changes them, with [`check_limit`] for every check of a part.
pub(super) fn unhurried(adjust: impl FnOnce(&mut Operational)) -> Settings {
    unhurried_but(&[], adjust)
}

/// `opts` for a host that is [`limited_to`] `part`.
pub(super) fn limited(part: PartId, opts: Opts) -> Opts {
    Opts {
        settings: Some(limited_to(part)),
        ..opts
    }
}

/// Another model than the packaged one, and another place of it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ModelChange {
    /// The documented overrides of each.
    pub(super) variable: String,
    pub(super) address_variable: String,
    pub(super) model: String,
    /// The address of a server on this computer, at `{addr}`.
    pub(super) here: String,
    /// The address of another computer. Nothing is asked there.
    pub(super) remote: String,
    /// The address of a third.
    pub(super) other_remote: String,
}

/// The settings for the test that moves the clock past the limit of the full check of `part`. That
/// limit is the packaged one, but for a server's answer: a test holds that open, and the packaged
/// second would run out by itself. No other check can run out of time there.
pub(super) fn limited_to(part: PartId) -> Settings {
    let entry = packaged().iter().find(|entry| entry.id == part).unwrap();
    unhurried_but(&entry.full.limit, |o| {
        if entry.full.limit.contains(&Limit::ServerAnswers) {
            o.timing.checks.server_answer = TIMING.timeout();
        }
    })
}

fn unhurried_but(kept: &[Limit], adjust: impl FnOnce(&mut Operational)) -> Settings {
    Settings::defaults_with(|o| {
        let (checks, model) = (&mut o.timing.checks, &mut o.timing.model);
        let limits = [
            (Limit::ServerAnswers, &mut checks.server_answer),
            (Limit::ModelLoads, &mut model.warm_timeout),
            (Limit::AgentSession, &mut checks.agent_session),
        ];
        for (limit, of) in limits {
            if !kept.contains(&limit) {
                *of = check_limit();
            }
        }
        adjust(o);
    })
    .unwrap()
}
