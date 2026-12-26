//! What the engine keeps of the checks of its parts. [`super::health`] runs them and works out the
//! health of each part from the results and from what the part's owner reports.

use std::collections::BTreeMap;
use std::sync::Arc;

use evy_contracts::parts::{PartId, SubCheck};
use evy_contracts::runtime_names::RuntimeKind;
use tokio::time::Instant;

use super::checks::{CheckFault, PartChecks};
use super::turn_state::AbortOnDrop;
use crate::model::check::{ModelFault, ModelTarget};

pub(super) struct Health {
    pub checks: Arc<dyn PartChecks>,
    full: BTreeMap<Subject, FullCheck>,
    /// When the next quick looks are due.
    pub look_at: Instant,
    /// How often the model server was brought up, or was given up on.
    pub server_run: u64,
    /// How often its manager said that EVY's model is there.
    pub model_run: u64,
    /// The parts whose full check I wait for, once for each time I asked.
    pub askers: Vec<PartId>,
    /// Why each agent does not work, until it does.
    pub failed_agents: BTreeMap<RuntimeKind, String>,
}

/// What a full check is asked for. A result for anything that is not there any more is dropped.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Subject {
    /// The model server, as its manager brought it up the `n`th time.
    Server(u64),
    /// EVY's own model, likewise.
    EvysModel(u64),
    /// The agent of this launch.
    Agent(u64),
    /// The model only the agent's profile names.
    AgentsModel {
        launch: u64,
        /// [`Health::server_run`] when it is on the server EVY manages.
        server: Option<u64>,
        target: ModelTarget,
    },
}

/// The full check of one [`Subject`], and the quick looks after it.
#[derive(Default)]
pub(super) struct FullCheck {
    /// It is to run, and when.
    pub wanted: Option<When>,
    pub running: Option<Run>,
    /// The last result, or why a quick look failed after it.
    pub last: Option<Result<(), String>>,
    pub looking: bool,
    /// The last quick look failed.
    pub look_failed: bool,
    pub sub_checks: Vec<SubCheck>,
}

/// When a full check that is wanted runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum When {
    /// Once what it asks is not busy with a turn.
    Free,
    /// Also during a turn: a held call got no answer.
    AtOnce,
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
    /// A use of the part failed. Only its health learns how the check ended.
    Health,
    /// A held call, which the part did not answer. It is refused at its own deadline whether or not
    /// this ends first: only the part's health learns how it ended.
    HeldCall,
    /// I do, with [`Command::CheckPart`](crate::api::Command::CheckPart).
    Owner,
}

/// What a task tells of a check.
pub(super) enum HealthMsg {
    Looked {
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
            server_run: 0,
            model_run: 0,
            askers: Vec::new(),
            failed_agents: BTreeMap::new(),
        }
    }

    /// Keeps the checks of `subjects`, which are all there is now. One that is new is to be checked.
    pub(super) fn keep(&mut self, subjects: &[Subject]) {
        self.full.retain(|subject, _| subjects.contains(subject));
        for subject in subjects {
            (self.full.entry(subject.clone())).or_insert_with(|| FullCheck {
                wanted: Some(When::Free),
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
        matches!(self, Subject::EvysModel(_) | Subject::AgentsModel { .. })
    }
}

impl FullCheck {
    /// It runs, or is about to.
    pub(super) fn is_due(&self) -> bool {
        self.wanted.is_some() || self.running.is_some()
    }

    pub(super) fn end(&mut self, result: Result<(), CheckFault>) {
        self.running = None;
        // A quick look sees these too, so the first look that does not is a reason to check again.
        // The others would only fail again.
        self.look_failed = matches!(
            result,
            Err(CheckFault::Gone(_)
                | CheckFault::Model(ModelFault::Silent { .. } | ModelFault::NotListed { .. }))
        );
        self.last = Some(result.map_err(|fault| fault.reason()));
    }

    /// Asks for it, unless it runs: that result is as good.
    pub(super) fn ask(&mut self, when: When) {
        if self.running.is_none() {
            self.wanted = self.wanted.max(Some(when));
        }
    }

    /// Takes the result of a quick look. The full check follows when it failed, and when it finds
    /// again what a look before it missed: only that check makes the part ready.
    pub(super) fn looked(&mut self, result: Result<Vec<SubCheck>, String>) {
        self.looking = false;
        let failed_before = std::mem::replace(&mut self.look_failed, result.is_err());
        match result {
            Ok(sub_checks) => self.sub_checks = sub_checks,
            Err(reason) if !failed_before => self.last = Some(Err(reason)),
            Err(_) => return,
        }
        if failed_before != self.look_failed {
            self.ask(When::Free);
        }
    }
}
