//! Runtime hot-swap. One switch at a time; a second request during a switch is refused, for
//! the reason the snapshot has; a request for the already selected runtime is a no-op.
//!
//! The steps are `SwitchStep`: Prepare (`request_switch`), Drain (`on_switch_prepared`), Start
//! (`continue_switch`), Commit (`on_switch_started`) and, if one of the last two fails, `RollBack`
//! (`roll_back`).
//!
//! Progress is published as `HostSnapshot::switch`. A failed switch's error is published once it
//! has ended, rollback included, and stays there until the next switch starts.

use anyhow::Result;
use evy_contracts::fill;
use evy_contracts::parts::{Blocked, REPAIR_TEXT};
use evy_contracts::runtime_names::RuntimeKind;

use super::fixes_state::Stopper;
use super::supervise::{LaunchEnded, prepare, unfit_install};
use super::switch_state::{Held, Switch, SwitchBy};
use super::turn::Turn;
use super::{AfterStop, Core, Preparation, Runtime, StartReason, TaskMsg};
use crate::api::{StoreName, SwitchStep};
use crate::config::Component;
use crate::runtime::StartedRuntime;
use crate::store::settings_keys;

impl Core {
    /// Prepare: checks the target's settings and prepares it in a task, while the current runtime
    /// keeps answering. A failure changes nothing.
    pub(super) fn request_switch(&mut self, to: RuntimeKind) {
        if self.standing.agent().is_some() && self.switch.is_none() && self.closing.is_none() {
            return self.choose_while_standing_in(to);
        }
        if let Some(why) = self.no_switch(self.blocked().as_ref()) {
            let line = format!("switch to {to} refused: {why}");
            self.log.warn(Component::Engine, line);
            return;
        }
        if to == self.selected {
            self.log.info(
                Component::Engine,
                format!("{to} is already selected; nothing to switch"),
            );
            return;
        }
        self.begin_switch(to, SwitchBy::Me, Stopper::default());
    }

    /// [`Self::request_switch`], when nothing is in its way. `stopper` ends its preparation.
    pub(super) fn begin_switch(&mut self, to: RuntimeKind, by: SwitchBy, stopper: Stopper) {
        let from = self.in_use();
        self.log.info(
            Component::Engine,
            format!("switching from {from} to {to}: preparing {to}"),
        );
        let prepare_op = self.prepare_switch(to, Preparation::Ensure, stopper.clone());
        self.switch = Some(Switch {
            from,
            to,
            step: SwitchStep::Prepare,
            started_at_ms: self.clock.now_ms(),
            prepare_op,
            stopper,
            doing: None,
            heard_at: Some(self.clock.now()),
            error: None,
            by,
            stopped: None,
        });
    }

    /// Ends the switch for `why`: at once, or once the step it is in is over. A
    /// preparation that is not over yet is ended by its own stopper.
    pub(super) fn end_switch(&mut self, why: String) {
        let Some(switch) = self.switch.as_mut() else {
            return;
        };
        match switch.step {
            SwitchStep::Commit | SwitchStep::RollBack => {}
            SwitchStep::Prepare => switch.stopped = Some(why),
            SwitchStep::Drain => self.fail_switch(why),
            SwitchStep::Start => {
                switch.stopped = Some(why.clone());
                if let Runtime::Starting { stopper, .. } = &self.runtime {
                    stopper.stop(why);
                }
            }
        }
    }

    /// Why no switch begins now, in the words I read. `blocked` is what holds the work back. A part that
    /// failed is no reason: it can be the agent I switch from.
    pub(super) fn no_switch(&self, blocked: Option<&Blocked>) -> Option<String> {
        let texts = &REPAIR_TEXT.no_switch;
        let agent = |text, kind: RuntimeKind| fill(text, &[("agent", kind.display_name())]);
        match blocked {
            Some(Blocked::Closing) => return Some(texts.closing.clone()),
            Some(Blocked::SwitchingBack { to }) => return Some(agent(&texts.switching_back, *to)),
            _ => {}
        }
        // It holds no message back while it only prepares.
        if let Some(Held::Switch(s)) = self.held_by() {
            return Some(agent(&texts.switching, s.to));
        }
        if self.turn.as_ref().is_some_and(Turn::paused) {
            return Some(texts.paused.clone());
        }
        // Both would start the same agent.
        if let Some(tried) = self.trial.as_ref().map(|trial| trial.kind) {
            return Some(agent(&texts.trying, tried));
        }
        match blocked {
            Some(Blocked::Updating { tool }) => Some(fill(&texts.updating, &[("tool", tool)])),
            Some(Blocked::ChangingModel) => Some(texts.changing_model.clone()),
            Some(Blocked::GettingReady { .. }) => Some(texts.getting_ready.clone()),
            // Next to another part that failed, the agent can still be starting.
            _ => matches!(self.runtime, Runtime::Starting { .. })
                .then(|| texts.getting_ready.clone()),
        }
    }

    /// Does what `preparation` says for `to` in a task that `stopper` ends, and returns its operation.
    pub(super) fn prepare_switch(
        &mut self,
        to: RuntimeKind,
        preparation: Preparation,
        stopper: Stopper,
    ) -> u64 {
        let op = self.next_op();
        let adapter = self.adapter(to);
        let tx = self.tasks_tx.clone();
        let model = self.config.settings.model().clone();
        let store = self.store.clone();
        let work = async move {
            // Before the current runtime is stopped for one that would refuse to start.
            let prepared = stopper.run(async {
                adapter.check_settings()?;
                prepare(&*adapter, preparation, &model, &store, &tx, op).await
            });
            let result = (prepared.await).unwrap_or_else(|| Err(LaunchEnded(stopper.why()).into()));
            TaskMsg::SwitchPrepared { op, result }
        };
        self.spawn_task(work, move |panic| TaskMsg::SwitchPrepared {
            op,
            result: Err(anyhow::anyhow!("panicked: {panic}")),
        });
        op
    }

    /// Drain: new prompts wait, and the active turn runs to its end. The user can still cancel it. A
    /// target whose agent EVY cannot use is installed again first ([`Core::reinstalls_target`]).
    pub(super) fn on_switch_prepared(&mut self, op: u64, result: Result<()>) {
        let Some(s) = self.switch.as_mut() else {
            return;
        };
        if s.prepare_op != op || s.step != SwitchStep::Prepare {
            return;
        }
        let to = s.to;
        s.heard_at = None;
        let result = match s.stopped.take() {
            Some(why) => Err(anyhow::anyhow!(why)),
            None => result,
        };
        self.end_reinstall_of_target(op, &result);
        let result = match unfit_install(&result) {
            None => result,
            Some(unfit) if self.reinstalls_target(&unfit) => return,
            Some(unfit) => Err(self.does_not_fit(to, &unfit)),
        };
        match result {
            Ok(()) => {
                if let Some(s) = self.switch.as_mut() {
                    s.step = SwitchStep::Drain;
                }
                if self.turn.is_some() {
                    self.log.info(
                        Component::Engine,
                        format!("{to} is prepared; waiting for the active turn to finish"),
                    );
                }
                // `continue_switch` (after every input) moves on once nothing is in flight.
                // Not started yet when the runtime EVY opened with refused its settings.
                self.start_model();
            }
            Err(e) => {
                self.fail_switch(format!("preparing {to}: {e:#}"));
            }
        }
    }

    /// Leaves Drain once the active turn is durably finalized ([`Core::finish_turn`] has run, so its
    /// commit is done or its failure recorded) and no launch is in flight. Called after every
    /// input, so it is the one place Drain ends. The switch of a fix takes a paused turn along: it has no
    /// agent, and goes on with the other one.
    ///
    /// Start: takes the current connection out of `Running`, so its exit is never supervised, and
    /// stops that runtime. The target starts after a stop that succeeded, and only then.
    pub(super) fn continue_switch(&mut self) {
        let Some(s) = &self.switch else {
            return;
        };
        if !s.draining()
            || self.closing.is_some()
            || (self.turn.as_ref()).is_some_and(|turn| !(s.by.keeps_choice() && turn.paused()))
            || matches!(
                self.runtime,
                Runtime::Starting { .. } | Runtime::Stopping { .. }
            )
        {
            return;
        }
        let (from, to) = (s.from, s.to);
        if let Some(s) = self.switch.as_mut() {
            s.step = SwitchStep::Start;
        }
        self.log.info(
            Component::Engine,
            format!("stopping {from} and starting {to}"),
        );
        let conn = self.take_conn();
        let start = AfterStop::Start {
            kind: to,
            reason: StartReason::Switch,
            preparation: Preparation::Skip,
        };
        self.stop(conn, from, start);
    }

    /// Commit: saves the selection. The runtime is then `Ready` and takes prompts again. A failed
    /// start or a failed save rolls back, and a failed save also stops EVY.
    pub(super) fn on_switch_started(&mut self, result: Result<StartedRuntime>) {
        let Some(s) = self.switch.as_mut() else {
            return;
        };
        let to = s.to;
        let started = match result {
            Ok(started) => match s.stopped.take() {
                None => started,
                Some(why) => {
                    let conn = std::sync::Arc::new(started.conn);
                    return self.roll_back(Some(conn), why);
                }
            },
            Err(e) => {
                self.roll_back(None, format!("{e:#}"));
                return;
            }
        };
        s.step = SwitchStep::Commit;
        let (from, by) = (s.from, s.by);
        let saved = if by.keeps_choice() {
            self.stand_in(from, to)
        } else {
            (self.store).set_setting(settings_keys::selected_runtime(), to.as_str())
        };
        if let Err(e) = saved {
            let e = e.context("saving the selection");
            let conn = std::sync::Arc::new(started.conn);
            self.roll_back(Some(conn), format!("{e:#}"));
            return self.store_failed(StoreName::Chat, &e);
        }
        match by {
            SwitchBy::Me => self.selected = to,
            // Its check comes only now.
            SwitchBy::Fix => {}
            SwitchBy::Return => self.tell_back(to),
        }
        self.switch = None;
        self.snap.switch = None;
        self.restart_failures = 0;
        self.snap.runtime.restart_count = 0;
        self.set_running(started);
        self.log
            .info(Component::Engine, format!("switched from {from} to {to}"));
        self.move_turn();
        // Its own updates waited until it is in use.
        self.queue_updates();
    }

    /// `RollBack`: stops the target and starts the previous runtime, which stays selected.
    fn roll_back(
        &mut self,
        target_conn: Option<std::sync::Arc<crate::acp::AcpConnection>>,
        error: String,
    ) {
        let Some(s) = self.switch.as_mut() else {
            return;
        };
        let (from, to) = (s.from, s.to);
        self.log.error(
            Component::Engine,
            format!("switch to {to} failed ({error}); going back to {from}"),
        );
        s.step = SwitchStep::RollBack;
        s.error = Some(error.clone());
        self.end_start_of_target(to, &error);
        self.agent_failed(to, error);
        let start = AfterStop::Start {
            kind: from,
            reason: StartReason::RollBack,
            preparation: Preparation::Skip,
        };
        self.stop(target_conn, to, start);
    }

    pub(super) fn on_rollback_started(&mut self, result: Result<StartedRuntime>) {
        if let Some(s) = self.switch.take() {
            self.snap.switch = Some(s.ended());
        }
        match result {
            Ok(started) => self.set_running(started),
            Err(e) => {
                self.log
                    .error(Component::Engine, format!("going back failed too: {e:#}"));
                self.set_failed(format!("{e:#}"));
            }
        }
    }

    /// The switch ended before Start: nothing changed.
    fn fail_switch(&mut self, error: String) {
        let Some(mut s) = self.switch.take() else {
            return;
        };
        self.log.error(
            Component::Engine,
            format!("switch to {} failed: {error}; staying on {}", s.to, s.from),
        );
        if s.by.keeps_choice() {
            self.agent_failed(s.to, error.clone());
        }
        s.error = Some(error);
        self.snap.switch = Some(s.ended());
    }
}
