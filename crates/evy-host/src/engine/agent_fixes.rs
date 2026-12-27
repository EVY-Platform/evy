//! What the fixes of an agent do ([`super::fixes`] makes them in order): the install EVY made is made
//! again ([`Core::reinstall`]). Going back from an update is in [`super::updates`].
//!
//! A switch installs its target again the same way, before it gives up on it
//! ([`Core::reinstalls_target`]).

use std::path::PathBuf;

use anyhow::{Context as _, Result, anyhow};
use evy_contracts::fill;
use evy_contracts::installs::Source;
use evy_contracts::messages::HoldReason;
use evy_contracts::parts::{FixKind, PartId, REPAIR_TEXT};
use evy_contracts::runtime_names::RuntimeKind;
use tokio::time::Instant;

use super::fixes_state::{By, Hand, Mend, State, Stopper, Target, silent};
use super::{AfterStop, Core, Preparation, Runtime, StartReason};
use crate::acp::UnfitInstall;
use crate::api::{StoreName, SwitchStep};
use crate::config::Component;
use crate::deps::installs::{MESSAGES, is_install_step};
use crate::runtime::browser::{ServerInstall, server_tool};
use crate::store::database_failed;

/// What an agent is prepared for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Prepares {
    Launch,
    Switch,
    /// [`Core::try_agent`].
    Trial,
}

impl Core {
    /// Whether another install of `kind`, which does not work, can help. The error says why not.
    pub(super) fn may_reinstall(&self, kind: RuntimeKind) -> Result<(), String> {
        let mend = self.fixes.mend(&Target::Part(PartId::agent(kind)));
        let went_back = mend.is_some_and(|mend| mend.is_spent(FixKind::PutBack));
        // The same release again proves nothing, and the one before it is as I had it.
        if went_back || self.to_put_back(kind).is_some() {
            return Err(MESSAGES.unjudged.clone());
        }
        let texts = &REPAIR_TEXT.fix.record;
        match self.owners_program(kind) {
            Ok(None) if self.agent_passed(kind) => Err(texts.fits.clone()),
            Ok(None) => Ok(()),
            Ok(Some(program)) => {
                let program = program.display().to_string();
                Err(fill(&texts.not_evys, &[("program", &program)]))
            }
            Err(e) => {
                if database_failed(&e) {
                    self.store_failed(StoreName::Chat, &e);
                }
                Err(format!("{e:#}"))
            }
        }
    }

    /// The program `kind`'s agent is, when this EVY did not install it.
    fn owners_program(&self, kind: RuntimeKind) -> Result<Option<PathBuf>> {
        let tool = kind.features_program();
        let programs = self.adapter(kind).programs();
        let agent = programs.into_iter().find(|program| program.tool == tool);
        let agent =
            agent.with_context(|| fill(&MESSAGES.missing, &[("tool", kind.display_name())]))?;
        let saved = self.store.installed_program(&agent.tool)?;
        let evys = saved.is_some_and(|saved| {
            saved.program == agent.program && saved.source == Source::InstalledByEvy
        });
        Ok((!evys).then_some(agent.program))
    }

    /// The full check of the agent `kind` passed. What fails then is the model it names.
    fn agent_passed(&self, kind: RuntimeKind) -> bool {
        kind == self.kind && self.proved().is_some()
    }

    /// Why `kind` cannot be used: its agent is `unfit`. When it is mine to replace, it says so.
    pub(super) fn does_not_fit(&self, kind: RuntimeKind, unfit: &UnfitInstall) -> anyhow::Error {
        let unfit = unfit.to_string();
        if self.hold_of(&Target::Part(PartId::agent(kind))).is_some() {
            return anyhow!("{unfit}. {}", MESSAGES.stopped);
        }
        match self.owners_program(kind) {
            Ok(Some(program)) => {
                let program = program.display().to_string();
                let values = [("unfit", unfit.as_str()), ("program", &program)];
                anyhow!(fill(&MESSAGES.owners, &values))
            }
            Ok(None) | Err(_) => anyhow!(unfit),
        }
    }

    /// Installs the agent in use again, and then starts it.
    pub(super) fn reinstall(&mut self) {
        let kind = self.kind;
        let again = AfterStop::Start {
            kind,
            reason: StartReason::Manual,
            preparation: Preparation::Reinstall,
        };
        self.restart_failures = 0;
        let conn = self.take_conn();
        self.stop(conn, kind, again);
    }

    /// Installs the target of the switch again when that can help: its agent is `unfit`. Once in a
    /// switch, which goes on when it is done. Whether it does.
    pub(super) fn reinstalls_target(&mut self, unfit: &UnfitInstall) -> bool {
        let Some((to, step)) = self.switch.as_ref().map(|switch| (switch.to, switch.step)) else {
            return false;
        };
        let target = Target::Part(PartId::agent(to));
        if self.fixes.mend(&target).is_some()
            || self.hold_of(&target).is_some()
            || self.may_reinstall(to).is_err()
        {
            return false;
        }
        let line = format!("{unfit}; installing {to} again");
        self.log.warn(Component::Engine, line);
        let mut stopper = Stopper::default();
        let by = if step == SwitchStep::Prepare {
            let op = self.prepare_switch(to, Preparation::Reinstall, stopper.clone());
            if let Some(switch) = self.switch.as_mut() {
                switch.prepare_op = op;
                switch.stopper = stopper.clone();
            }
            By::Switch(op)
        } else {
            self.launch(to, StartReason::Switch, Preparation::Reinstall);
            if let Runtime::Starting { stopper: its, .. } = &self.runtime {
                stopper = its.clone();
            }
            By::Launch
        };
        let hand = Hand {
            kind: FixKind::Reinstall,
            by,
            stopper,
            step: None,
            heard_at: self.clock.now(),
        };
        self.add_mend(target.clone(), State::Working(hand));
        if let Some(mend) = self.fixes.mend_mut(&target) {
            let values = [("name", to.display_name()), ("reason", &unfit.to_string())];
            mend.trouble = fill(&REPAIR_TEXT.states.not_working, &values);
        }
        true
    }

    /// The preparations that run and are waited for, each with when it last said something and what.
    fn preparations(&self) -> impl Iterator<Item = (Prepares, Instant, Option<&str>)> {
        let launch = match &self.runtime {
            Runtime::Starting { step, heard_at, .. } => {
                heard_at.map(|at| (Prepares::Launch, at, step.as_deref()))
            }
            _ => None,
        };
        let switch = (self.switch.as_ref())
            .and_then(|it| Some((Prepares::Switch, it.heard_at?, it.doing.as_deref())));
        let trial = (self.trial.as_ref())
            .and_then(|it| Some((Prepares::Trial, it.heard_at?, it.doing.as_deref())));
        [launch, switch, trial].into_iter().flatten()
    }

    /// The preparation whose installer runs, and what that does.
    fn install_in_hand(&self) -> Option<(Prepares, &str)> {
        let mut installs = self
            .preparations()
            .filter_map(|(of, _, step)| Some((of, step?)));
        installs.find(|(_, step)| is_install_step(step))
    }

    /// What an installer does in a preparation that runs.
    pub(super) fn installing(&self) -> Option<&str> {
        self.install_in_hand().map(|(_, step)| step)
    }

    /// I stop the install of [`Self::installing`]. An agent I chose waits then until I say so, a switch to
    /// another one ends, and one that is only tried does not work.
    pub(super) fn stop_install(&mut self) {
        let Some((of, _)) = self.install_in_hand() else {
            return;
        };
        if self.stop_browser_install(of) {
            return;
        }
        let target = Target::Part(PartId::agent(self.kind));
        let given_up = self.fixes.mend(&target).and_then(Mend::end).is_some();
        // I started it again myself after EVY told me that nothing helps, and that message is still there.
        if of != Prepares::Launch || !self.launch_of(&target) || given_up {
            return self.end_preparation(of, MESSAGES.by_me.clone());
        }
        if self.fixes.mend(&target).is_none() {
            self.add_mend(target.clone(), State::Waiting);
        }
        self.stop_fix(&target);
    }

    /// The install of what the browser tools need, when the preparation `of` is at it.
    fn browser_install(&self, of: Prepares) -> Option<ServerInstall> {
        let kind = match of {
            Prepares::Launch => self.kind,
            Prepares::Switch => self.switch.as_ref()?.to,
            Prepares::Trial => self.trial.as_ref()?.kind,
        };
        self.adapter(kind).browser_install()
    }

    /// I stop the install of what the browser tools need, when the preparation `of` is at it: that goes on
    /// without them. Whether it was.
    fn stop_browser_install(&mut self, of: Prepares) -> bool {
        let Some(install) = self.browser_install(of) else {
            return false;
        };
        let line = "I stopped the install of what the browser tools need";
        self.log.info(Component::Engine, line);
        if self.keep_hold(server_tool(), &HoldReason::Stopped) {
            install.stop(MESSAGES.by_me.clone());
        }
        true
    }

    /// [`Self::stop_browser_install`] of the launch of the agent in use.
    pub(super) fn stop_browser_install_of_launch(&mut self) -> bool {
        let launches = matches!(
            self.runtime,
            Runtime::Starting {
                heard_at: Some(_),
                ..
            }
        );
        launches && self.stop_browser_install(Prepares::Launch)
    }

    /// The preparation `of` goes on, though it said nothing.
    fn hear_preparation(&mut self, of: Prepares, now: Instant) {
        let heard_at = match of {
            Prepares::Launch => match &mut self.runtime {
                Runtime::Starting { heard_at, .. } => Some(heard_at),
                _ => None,
            },
            Prepares::Switch => self.switch.as_mut().map(|switch| &mut switch.heard_at),
            Prepares::Trial => self.trial.as_mut().map(|trial| &mut trial.heard_at),
        };
        if let Some(heard_at) = heard_at {
            *heard_at = Some(now);
        }
        match of {
            Prepares::Launch => self.hear_launch(),
            Prepares::Switch => {
                if let Some((op, doing)) =
                    (self.switch.as_ref()).and_then(|it| Some((it.prepare_op, it.doing.clone()?)))
                {
                    self.hear_switch(op, doing);
                }
            }
            Prepares::Trial => {}
        }
    }

    /// Ends a preparation for `why`, and with it what it is for.
    fn end_preparation(&mut self, of: Prepares, why: String) {
        match of {
            Prepares::Launch => self.end_launch(why),
            Prepares::Switch => {
                if let Some(switch) = self.switch.as_mut() {
                    switch.heard_at = None;
                    switch.stopper.stop(why.clone());
                    self.end_switch(why);
                }
            }
            Prepares::Trial => {
                if let Some(trial) = self.trial.as_mut() {
                    trial.heard_at = None;
                    trial.stopper.stop(why);
                }
            }
        }
    }

    /// When a preparation that goes on saying nothing is ended. One that reports its steps is an install,
    /// however long it takes.
    pub(super) fn preparation_deadline(&self) -> Option<Instant> {
        let limit = self.config.settings.engine().fixes.silent_timeout;
        let ends = self.preparations().map(|(_, heard_at, _)| heard_at + limit);
        ends.min()
    }

    /// The agent whose preparation went silent does not work. When it was at what the browser tools need,
    /// only that ends.
    pub(super) fn end_silent_preparations(&mut self, now: Instant) {
        let limit = self.config.settings.engine().fixes.silent_timeout;
        let silents = self.preparations().filter(|(_, at, _)| *at + limit <= now);
        let silents: Vec<Prepares> = silents.map(|(of, ..)| of).collect();
        for of in silents {
            if let Some(install) = self.browser_install(of) {
                install.stop(silent(limit));
                self.hear_preparation(of, now);
            } else {
                self.end_preparation(of, silent(limit));
            }
        }
    }

    /// The preparation `op` of a switch ended with `result`. When it installed the target again, that is
    /// judged once the switch is over.
    pub(super) fn end_reinstall_of_target(&mut self, op: u64, result: &Result<()>) {
        let its = |by: &By| matches!(by, By::Switch(its) if *its == op);
        let mend = self.fixes.find(|mend| mend.works_by(its));
        let Some(target) = mend.map(|mend| mend.target.clone()) else {
            return;
        };
        let result = match result {
            Ok(()) => Ok(()),
            Err(e) => Err((format!("{e:#}"), None)),
        };
        self.hand_ended(&target, &target.subject(), result);
    }

    /// The switch goes back from `to`, whose launch ended with `error`. No other launch is for it.
    pub(super) fn end_start_of_target(&mut self, to: RuntimeKind, error: &str) {
        let target = Target::Part(PartId::agent(to));
        let launched = |mend: &Mend| matches!(&mend.state, State::Working(hand) if matches!(hand.by, By::Launch));
        if self.fixes.mend(&target).is_some_and(launched) {
            let failed = Some(error.to_owned());
            self.set_state(
                &target,
                State::judging(Some(FixKind::Reinstall), failed, None),
            );
        }
    }
}
