//! The runtime switch in progress, as `switch` drives it and other steps ask about it, and what
//! keeps another from beginning.

use evy_contracts::runtime_names::RuntimeKind;
use tokio::time::Instant;

use super::fixes_state::Stopper;
use crate::api::{SwitchStatus, SwitchStep};

pub(super) struct Switch {
    pub from: RuntimeKind,
    pub to: RuntimeKind,
    pub step: SwitchStep,
    pub started_at_ms: i64,
    pub prepare_op: u64,
    /// Ends the preparation.
    pub stopper: Stopper,
    /// What the preparation said last, and when it last said something or began. No time: nothing waits
    /// for its next word.
    pub doing: Option<String>,
    pub heard_at: Option<Instant>,
    /// Why the switch is rolling back; published by [`Switch::ended`].
    pub error: Option<String>,
    pub by: SwitchBy,
    /// Why it is to go back, once the step it is in is over.
    pub stopped: Option<String>,
}

/// Who has the agent changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SwitchBy {
    Me,
    /// A fix of the agent that is left.
    Fix,
    /// My agent, which another stood in for, works again.
    Return,
}

impl SwitchBy {
    /// What I chose stays.
    pub(super) fn keeps_choice(self) -> bool {
        self != SwitchBy::Me
    }
}

/// What EVY does that no other start, stop or switch of a runtime may come between.
pub(super) enum Held<'a> {
    Switch(&'a Switch),
    /// The update of the tool that messages name so. What runs from it is stopped.
    Update(&'a str),
    /// The pair I chose is checked, to be used.
    Model,
}

impl Switch {
    /// While the switch runs: never an error, since the app reads an error as "the switch is
    /// over" and unlocks the switcher.
    pub(super) fn status(&self) -> SwitchStatus {
        SwitchStatus {
            from: self.from,
            to: self.to,
            keeps_choice: self.by.keeps_choice(),
            step: self.step,
            started_at_ms: self.started_at_ms,
            error: None,
        }
    }

    /// Once the switch has ended (failed, rollback done): with its error.
    pub(super) fn ended(self) -> SwitchStatus {
        let status = self.status();
        SwitchStatus {
            error: self.error,
            ..status
        }
    }

    /// Prompts are refused from Drain on.
    pub(super) fn admission_closed(&self) -> bool {
        self.step != SwitchStep::Prepare
    }

    pub(super) fn draining(&self) -> bool {
        self.step == SwitchStep::Drain
    }
}
