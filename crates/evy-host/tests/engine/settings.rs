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

/// `opts` for a host on which the full check of `part` keeps its packaged limit, for the test that
/// moves the clock past it. No other check can run out of time there.
pub(super) fn limited(part: PartId, opts: Opts) -> Opts {
    let entry = packaged().iter().find(|entry| entry.id == part).unwrap();
    Opts {
        settings: Some(unhurried_but(&entry.full.limit, |_| {})),
        ..opts
    }
}

fn unhurried_but(kept: &[Limit], adjust: impl FnOnce(&mut Operational)) -> Settings {
    Settings::defaults_with(|o| {
        let checks = &mut o.timing.checks;
        let limits = [
            (Limit::ServerAnswers, &mut checks.server_answer),
            (Limit::ModelLoads, &mut checks.model_load),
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
