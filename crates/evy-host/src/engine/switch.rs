//! Runtime hot-swap. One switch at a time; a second request during a switch is refused with a log
//! line; a request for the already selected runtime is a no-op.
//!
//! The steps are `SwitchStep`: Prepare (`request_switch`), Drain (`on_switch_prepared`), Start
//! (`continue_switch`), Commit (`on_switch_started`) and, if one of the last two fails, `RollBack`
//! (`roll_back`).
//!
//! Progress is published as `HostSnapshot::switch`. A failed switch's error is published once it
//! has ended, rollback included, and stays there until the next switch starts.

use anyhow::Result;

use super::{AfterStop, Core, Runtime, StartReason, TaskMsg};
use crate::api::{SwitchStatus, SwitchStep};
use crate::channel;
use crate::config::Component;
use crate::runtime::StartedRuntime;
use crate::runtime::install::ProgressSink;
use crate::runtime_names::RuntimeKind;
use crate::store::settings_keys;

pub(super) struct Switch {
    pub from: RuntimeKind,
    pub to: RuntimeKind,
    pub step: SwitchStep,
    pub started_at_ms: i64,
    pub prepare_op: u64,
    /// Why the switch is rolling back; published by [`Switch::ended`].
    pub error: Option<String>,
}

impl Switch {
    /// While the switch runs: never an error, since the app reads an error as "the switch is
    /// over" and unlocks the switcher.
    pub(super) fn status(&self) -> SwitchStatus {
        SwitchStatus {
            from: self.from,
            to: self.to,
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

impl Core {
    /// Prepare: checks the target's settings and prepares it in a task, while the current runtime
    /// keeps answering. A failure changes nothing.
    pub(super) fn request_switch(&mut self, to: RuntimeKind) {
        if self.closing.is_some() {
            self.log.info(
                Component::Engine,
                format!("switch to {to} refused: closing"),
            );
            return;
        }
        if let Some(s) = &self.switch {
            self.log.warn(
                Component::Engine,
                format!(
                    "switch to {to} refused: a switch to {} is already running",
                    s.to
                ),
            );
            return;
        }
        if to == self.selected {
            self.log.info(
                Component::Engine,
                format!("{to} is already selected; nothing to switch"),
            );
            return;
        }
        if matches!(self.runtime, Runtime::Starting { .. }) {
            self.log.warn(
                Component::Engine,
                format!(
                    "switch to {to} refused: {} is still starting; try again when it is ready",
                    self.kind
                ),
            );
            return;
        }
        let op = self.next_op();
        let from = self.selected;
        self.log.info(
            Component::Engine,
            format!("switching from {from} to {to}: preparing {to}"),
        );
        self.switch = Some(Switch {
            from,
            to,
            step: SwitchStep::Prepare,
            started_at_ms: self.clock.now_ms(),
            prepare_op: op,
            error: None,
        });
        let adapter = self.adapter(to);
        let tx = self.tasks_tx.clone();
        let work = async move {
            let progress = ProgressSink::new(move |step| {
                channel::tell(&tx, TaskMsg::Progress { op, step });
            });
            // Before the current runtime is stopped for one that would refuse to start.
            let result = match adapter.check_settings() {
                Ok(()) => adapter.prepare(&progress).await,
                Err(e) => Err(e),
            };
            TaskMsg::SwitchPrepared { op, result }
        };
        self.spawn_task(work, move |panic| TaskMsg::SwitchPrepared {
            op,
            result: Err(anyhow::anyhow!("panicked: {panic}")),
        });
    }

    /// Drain: new prompts are refused with a clear message, and the active turn runs to its end. The
    /// user can still cancel it.
    pub(super) fn on_switch_prepared(&mut self, op: u64, result: Result<()>) {
        let Some(s) = self.switch.as_mut() else {
            return;
        };
        if s.prepare_op != op || s.step != SwitchStep::Prepare {
            return;
        }
        match result {
            Ok(()) => {
                s.step = SwitchStep::Drain;
                let to = s.to;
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
                let to = s.to;
                self.fail_switch(format!("preparing {to}: {e:#}"));
            }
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
            prepare: false,
        };
        self.stop(conn, from, start);
    }

    /// Commit: saves the selection. The runtime is then `Ready` and takes prompts again. A failed
    /// start or a failed save rolls back.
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
            self.log.error(
                Component::Engine,
                format!("saving the runtime selection failed: {e:#}"),
            );
            let conn = std::sync::Arc::new(started.conn);
            self.roll_back(Some(conn), format!("saving the selection: {e:#}"));
            return;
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
        s.error = Some(error);
        let start = AfterStop::Start {
            kind: from,
            reason: StartReason::RollBack,
            prepare: false,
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
                self.runtime = Runtime::Failed {
                    error: format!("{e:#}"),
                };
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
