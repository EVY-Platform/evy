//! What the engine keeps of the checks of its parts. [`super::health`] runs them and works out the
//! health of each part from the results and from what the part's owner reports.

use std::collections::BTreeMap;
use std::sync::Arc;

use evy_contracts::model_failure::ModelFailure;
use evy_contracts::parts::{PartId, SubCheck};
use evy_contracts::runtime_names::RuntimeKind;
use tokio::time::Instant;

use super::checks::{CheckFault, PartChecks};
use super::turn_state::AbortOnDrop;
use crate::model::check::ModelTarget;
use crate::model::claude::ClaudeFault;

pub(super) struct Health {
    pub checks: Arc<dyn PartChecks>,
    full: BTreeMap<Subject, FullCheck>,
    /// When the next quick looks are due.
    pub look_at: Instant,
    /// The parts whose full check I wait for, once for each time I asked.
    pub askers: Vec<PartId>,
    /// EVY's model was unloaded after its last check: when it is loaded again, it may have got another
    /// context.
    pub idled: bool,
    /// The check of EVY's model found no server, and the server is checked for that.
    pub server_doubted: bool,
    /// Why each agent does not work, until it does.
    pub failed_agents: BTreeMap<RuntimeKind, String>,
}

/// What a full check is asked for. What is not there for a while is checked anew when it is back.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Subject {
    /// The model server. One its manager brings up after it gave up on it is another to check.
    Server { gave_up: bool },
    /// EVY's own model.
    EvysModel,
    /// Claude, for the host's own questions.
    Claude,
    /// The agent of this launch.
    Agent(u64),
    /// The model only the agent's profile names.
    AgentsModel {
        launch: u64,
        /// It is on the server EVY manages, which its manager gave up on.
        gave_up: bool,
        target: ModelTarget,
    },
}

/// The full check of one [`Subject`], and the quick looks after it.
#[derive(Default)]
pub(super) struct FullCheck {
    /// It is to run, once what it asks is not busy with a turn.
    pub wanted: bool,
    pub running: Option<Run>,
    /// The last result, or why a quick look failed after it.
    pub last: Option<Result<(), CheckFault>>,
    /// The quick look that runs.
    pub looking: Option<u64>,
    /// The last quick look failed.
    pub look_failed: bool,
    pub sub_checks: Vec<SubCheck>,
}

/// A full check that runs.
pub(super) struct Run {
    pub op: u64,
    /// It has failed when it did not end by then.
    pub until: Instant,
    /// The session the agent opened for it, whose hook has not attached yet.
    pub attaching: Option<String>,
    pub _task: AbortOnDrop,
}

/// Who asks for a full check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asker {
    /// A use of the part failed, and does not wait for this. Only the part's health learns how the
    /// check ended.
    Health,
    /// I do, with [`Command::CheckPart`](crate::api::Command::CheckPart).
    Owner,
}

/// What a task tells of a check.
pub(super) enum HealthMsg {
    Looked {
        op: u64,
        subject: Subject,
        result: Result<Vec<SubCheck>, CheckFault>,
    },
    Checked {
        op: u64,
        subject: Subject,
        result: Result<(), CheckFault>,
    },
    /// The session of an agent's check. The outer error is of the agent's programs.
    Opened {
        op: u64,
        launch: u64,
        result: Box<Result<anyhow::Result<String>, CheckFault>>,
    },
}

impl Health {
    pub(super) fn new(checks: Arc<dyn PartChecks>, first_look: Instant) -> Health {
        Health {
            checks,
            full: BTreeMap::new(),
            look_at: first_look,
            askers: Vec::new(),
            idled: false,
            server_doubted: false,
            failed_agents: BTreeMap::new(),
        }
    }

    /// Keeps the checks of `subjects`, which are all there is now. One that is new is to be checked.
    pub(super) fn keep(&mut self, subjects: &[Subject]) {
        self.full.retain(|subject, _| subjects.contains(subject));
        for subject in subjects {
            (self.full.entry(subject.clone())).or_insert_with(|| FullCheck {
                wanted: true,
                ..FullCheck::default()
            });
        }
    }

    pub(super) fn of(&self, subject: &Subject) -> Option<&FullCheck> {
        self.full.get(subject)
    }

    pub(super) fn of_mut(&mut self, subject: &Subject) -> Option<&mut FullCheck> {
        self.full.get_mut(subject)
    }

    /// The check `op` of `subject`, while it runs.
    pub(super) fn running(&mut self, subject: &Subject, op: u64) -> Option<&mut FullCheck> {
        let check = self.full.get_mut(subject)?;
        (check.running.as_ref().is_some_and(|run| run.op == op)).then_some(check)
    }

    /// A model is asked: it answers one question at a time.
    pub(super) fn asks_a_model(&self) -> bool {
        (self.full.iter()).any(|(subject, check)| subject.is_model() && check.running.is_some())
    }

    /// Ends the checks of models, to run them once nothing else asks a model: beside another question
    /// the answers to both would be late.
    pub(super) fn put_off_models(&mut self) {
        for (_, check) in self.full.iter_mut().filter(|(of, _)| of.is_model()) {
            if check.running.take().is_some() {
                check.wanted = true;
            }
        }
    }

    /// The checks that ran out of their time.
    pub(super) fn overdue(&self, now: Instant) -> Vec<Subject> {
        let late = |check: &FullCheck| check.running.as_ref().is_some_and(|run| run.until <= now);
        (self.full.iter().filter(|(_, check)| late(check)))
            .map(|(subject, _)| subject.clone())
            .collect()
    }

    pub(super) fn deadline(&self) -> Instant {
        let running = self
            .full
            .values()
            .filter_map(|check| check.running.as_ref());
        running
            .map(|run| run.until)
            .fold(self.look_at, Instant::min)
    }
}

impl Subject {
    pub(super) fn is_model(&self) -> bool {
        matches!(self, Subject::EvysModel | Subject::AgentsModel { .. })
    }
}

impl FullCheck {
    /// It runs, or is about to.
    pub(super) fn is_due(&self) -> bool {
        self.wanted || self.running.is_some()
    }

    /// Takes the result of the full check of `subject`, which this is of.
    pub(super) fn end(&mut self, subject: &Subject, result: Result<(), CheckFault>) {
        self.running = None;
        // What a quick look sees too is checked again after the first look that does not. A look at a
        // server asks all that its full check does. Of the others, the rest would only fail again.
        self.look_failed = match (subject, &result) {
            (Subject::Server { .. }, result) => result.is_err(),
            (_, Err(CheckFault::Gone(_))) => true,
            (_, Err(CheckFault::Model(failure))) => matches!(
                failure,
                ModelFailure::ServerUnreachable { .. } | ModelFailure::ModelMissing { .. }
            ),
            (_, Err(CheckFault::Claude(fault))) => matches!(fault, ClaudeFault::NoProgram { .. }),
            (_, Ok(()) | Err(CheckFault::Session(_) | CheckFault::Late | CheckFault::Broke(_))) => {
                false
            }
        };
        self.last = Some(result);
    }

    /// Asks for it, unless it runs: that result is as good.
    pub(super) fn ask(&mut self) {
        self.wanted |= self.running.is_none();
    }

    /// What it was of may have changed: it is as if it had never been checked.
    pub(super) fn begin_again(&mut self) {
        *self = FullCheck {
            wanted: true,
            ..FullCheck::default()
        };
    }

    /// Takes the result of the quick look `op`, unless it was of what was there before. The full
    /// check follows when it failed, and when it finds again what a look before it missed: only that
    /// check makes the part ready.
    pub(super) fn looked(&mut self, op: u64, result: Result<Vec<SubCheck>, CheckFault>) {
        if self.looking != Some(op) {
            return;
        }
        self.looking = None;
        let failed_before = std::mem::replace(&mut self.look_failed, result.is_err());
        match result {
            Ok(sub_checks) => self.sub_checks = sub_checks,
            Err(reason) if !failed_before => self.last = Some(Err(reason)),
            Err(_) => return,
        }
        if failed_before != self.look_failed {
            self.ask();
        }
    }
}
