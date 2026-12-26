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

use super::supervise::{prepare, unfit_install};
use super::switch_state::{Held, Switch};
use super::turn::Turn;
use super::{AfterStop, Core, Preparation, Runtime, StartReason, TaskMsg};
use crate::acp::UnfitInstall;
use crate::api::{StoreName, SwitchStep};
use crate::config::Component;
use crate::runtime::StartedRuntime;
use crate::store::settings_keys;

impl Core {
    /// Prepare: checks the target's settings and prepares it in a task, while the current runtime
    /// keeps answering. A failure changes nothing.
    pub(super) fn request_switch(&mut self, to: RuntimeKind) {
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
        let from = self.selected;
        self.log.info(
            Component::Engine,
            format!("switching from {from} to {to}: preparing {to}"),
        );
        let prepare_op = self.prepare_switch(to, Preparation::Ensure);
        self.switch = Some(Switch {
            from,
            to,
            step: SwitchStep::Prepare,
            started_at_ms: self.clock.now_ms(),
            prepare_op,
            error: None,
        });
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
        match blocked {
            Some(Blocked::Updating { tool }) => Some(fill(&texts.updating, &[("tool", tool)])),
            Some(Blocked::GettingReady { .. }) => Some(texts.getting_ready.clone()),
            // Next to another part that failed, the agent can still be starting.
            _ => matches!(self.runtime, Runtime::Starting { .. })
                .then(|| texts.getting_ready.clone()),
        }
    }

    /// Does what `preparation` says for `to` in a task, and returns its operation.
    fn prepare_switch(&mut self, to: RuntimeKind, preparation: Preparation) -> u64 {
        let op = self.next_op();
        let adapter = self.adapter(to);
        let tx = self.tasks_tx.clone();
        let store = self.store.clone();
        let work = async move {
            // Before the current runtime is stopped for one that would refuse to start.
            let result = match adapter.check_settings() {
                Ok(()) => prepare(&*adapter, preparation, &store, &tx, op).await,
                Err(e) => Err(e),
            };
            TaskMsg::SwitchPrepared { op, result }
        };
        self.spawn_task(work, move |panic| TaskMsg::SwitchPrepared {
            op,
            result: Err(anyhow::anyhow!("panicked: {panic}")),
        });
        op
    }

    /// Drain: new prompts wait, and the active turn runs to its end. The user can still cancel it. A
    /// target whose agent EVY cannot use is reinstalled once first.
    pub(super) fn on_switch_prepared(&mut self, op: u64, result: Result<()>) {
        let Some(s) = self.switch.as_mut() else {
            return;
        };
        if s.prepare_op != op || s.step != SwitchStep::Prepare {
            return;
        }
        let to = s.to;
        let result = match unfit_install(&result) {
            None => result,
            Some(unfit) => match self.beyond_repair(to, &unfit) {
                None => return self.repair_target(to, &unfit),
                Some(e) => Err(e),
            },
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

    /// Prepares the switch's target `to` again, with another install of its `unfit` agent.
    fn repair_target(&mut self, to: RuntimeKind, unfit: &UnfitInstall) {
        self.log
            .warn(Component::Engine, format!("{unfit}; reinstalling {to}"));
        let op = self.prepare_switch(to, Preparation::Reinstall);
        if let Some(s) = self.switch.as_mut() {
            s.prepare_op = op;
        }
    }

    /// Leaves Drain once the active turn is durably finalized ([`Core::finish_turn`] has run, so its
    /// commit is done or its failure recorded) and no launch is in flight. Called after every
    /// input, so it is the one place Drain ends.
    ///
    /// Start: takes the current connection out of `Running`, so its exit is never supervised, and
    /// stops that runtime. The target starts after a stop that succeeded, and only then.
    pub(super) fn continue_switch(&mut self) {
        let Some(s) = &self.switch else {
            return;
        };
        if !s.draining()
            || self.closing.is_some()
            || self.turn.is_some()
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
            Ok(started) => started,
            Err(e) => {
                self.roll_back(None, format!("{e:#}"));
                return;
            }
        };
        s.step = SwitchStep::Commit;
        if let Err(e) = self
            .store
            .set_setting(settings_keys::selected_runtime(), to.as_str())
        {
            let e = e.context("saving the selection");
            let conn = std::sync::Arc::new(started.conn);
            self.roll_back(Some(conn), format!("{e:#}"));
            return self.store_failed(StoreName::Chat, &e);
        }
        let from = s.from;
        self.selected = to;
        self.switch = None;
        self.snap.switch = None;
        self.restart_failures = 0;
        self.snap.runtime.restart_count = 0;
        self.set_running(started);
        self.log
            .info(Component::Engine, format!("switched from {from} to {to}"));
        self.context_warned = None;
        self.check_model_context();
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
        s.error = Some(error);
        self.snap.switch = Some(s.ended());
    }
}
