//! The runtime's life: one [`Runtime`] state, and the launches, stops and supervised restarts that
//! move it.
//!
//! - **Starting and stopping** run in tasks of their own, tagged with an operation id, so an answer
//!   for an abandoned one is recognised and dropped. Nothing starts before a stop ended.
//! - **Supervision:** if the *current* connection exits unasked (`closed()` is only watched for the
//!   connection in [`Runtime::Running`]; a planned stop moves it out of that state first), fail any
//!   active turn and restart after each [`EngineSettings::restart_backoff`] delay in turn, then
//!   [`Runtime::Failed`]. `RestartRuntime` resets the counter.
//! - **Repair:** an agent that lacks a feature the contract gives its runtime is reinstalled once,
//!   then the runtime fails ([`Core::repair`]).

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use evy_contracts::fill;
use evy_contracts::runtime_names::RuntimeKind;
use tokio::time::Instant;

use super::switch_state::Switch;
use super::texts::TEXT;
use super::turn_state::TurnEnd;
use super::{Core, TaskMsg};
use crate::acp::{AcpConnection, MissingFeature, Stopped};
use crate::api::RuntimeState;
use crate::channel;
use crate::config::{Component, EngineSettings};
use crate::runtime::StartedRuntime;
use crate::runtime::install::progress::ProgressSink;
use crate::runtime::process::LeftRunning;

pub(super) enum Runtime {
    Stopped,
    /// `op`'s task ends a connection and stops the runtime `kind` ([`Core::stop`]); `then`
    /// follows once it ended. Nothing starts before.
    Stopping {
        op: u64,
        kind: RuntimeKind,
        then: AfterStop,
    },
    /// A launch task is running (optionally stopping a previous connection, then preparing
    /// and/or starting). `step` is `Some` while preparing.
    Starting {
        op: u64,
        why: StartReason,
        step: Option<String>,
    },
    Running(Arc<AcpConnection>),
    Backoff {
        until: Instant,
    },
    Failed {
        error: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StartReason {
    Initial,
    /// `RestartRuntime`.
    Manual,
    /// After an unplanned exit.
    Supervised,
    Switch,
    /// Restarting the previous runtime after a failed switch.
    RollBack,
}

/// What follows a stop.
pub(super) enum AfterStop {
    /// The runtime stays failed for a reason of EVY's own ([`Core::stop_runtime_itself`]), told
    /// with how the stop went.
    Fail { why: String },
    /// `kind` starts, prepared first when `prepare`. A stop that failed starts nothing in a
    /// switch: the old runtime may still be running.
    Start {
        kind: RuntimeKind,
        reason: StartReason,
        prepare: bool,
    },
}

impl Core {
    /// The connection in `Running`.
    pub(super) fn conn(&self) -> Option<&Arc<AcpConnection>> {
        match &self.runtime {
            Runtime::Running(conn) => Some(conn),
            _ => None,
        }
    }

    /// Take the current connection out of `Running` (a planned stop: its exit is never
    /// supervised). The runtime becomes `Stopped` until the caller sets something else.
    pub(super) fn take_conn(&mut self) -> Option<Arc<AcpConnection>> {
        self.forget_hook();
        match std::mem::replace(&mut self.runtime, Runtime::Stopped) {
            Runtime::Running(conn) => Some(conn),
            _ => None,
        }
    }

    /// The snapshot shows `kind` about to start, with nothing known of its run yet.
    fn show_starting(&mut self, kind: RuntimeKind) {
        if kind != self.kind {
            self.kind = kind;
            self.snap.runtime.description = Some(self.adapter(kind).describe());
        }
        let status = &mut self.snap.runtime;
        status.agent = None;
        status.session_id = None;
        status.context_used = None;
        status.context_size = None;
        status.started_at_ms = None;
    }

    /// Ends `conn` (when there is one) and stops `kind`'s adapter in a task of its own; `then`
    /// follows once that ended ([`Core::on_stopped`]).
    pub(super) fn stop(
        &mut self,
        conn: Option<Arc<AcpConnection>>,
        kind: RuntimeKind,
        then: AfterStop,
    ) {
        self.forget_hook();
        let op = self.next_op();
        match &then {
            AfterStop::Start { kind, .. } => self.show_starting(*kind),
            AfterStop::Fail { .. } => {
                self.snap.runtime.agent = None;
                self.snap.runtime.started_at_ms = None;
            }
        }
        self.runtime = Runtime::Stopping { op, kind, then };
        let adapter = self.adapter(kind);
        let grace = self.config.settings.engine().stop_grace;
        self.spawn_task(
            async move {
                let stopped = match conn {
                    Some(conn) => Some(conn.shutdown(grace).await),
                    None => None,
                };
                let (left, cleanup) = match adapter.stop().await {
                    Ok(left) => (left, None),
                    Err(e) => (LeftRunning::default(), Some(format!("{e:#}"))),
                };
                TaskMsg::Stopped {
                    op,
                    stopped,
                    left,
                    cleanup,
                }
            },
            move |panic| TaskMsg::Stopped {
                op,
                stopped: None,
                left: LeftRunning::default(),
                cleanup: Some(panic),
            },
        );
    }

    /// The stop `op` ended: what was to follow it does.
    pub(super) fn on_stopped(
        &mut self,
        op: u64,
        stopped: Option<Stopped>,
        left: &LeftRunning,
        cleanup: Option<String>,
    ) {
        if !matches!(self.runtime, Runtime::Stopping { op: current, .. } if current == op) {
            return;
        }
        let Runtime::Stopping {
            kind: stopped_kind,
            then,
            ..
        } = std::mem::replace(&mut self.runtime, Runtime::Stopped)
        else {
            return;
        };
        match then {
            AfterStop::Fail { why } => {
                let text = self.stopped_text(&why, &how_it_stopped(stopped, left, cleanup));
                self.log.warn(Component::Engine, text.clone());
                self.runtime = Runtime::Failed { error: text };
            }
            AfterStop::Start {
                kind,
                reason,
                prepare,
            } => match cleanup {
                // A switch must not start the target while the old runtime may still be
                // running: the selection would move to the target and quitting would stop only
                // the target.
                Some(e) if reason == StartReason::Switch => {
                    self.on_switch_started(Err(anyhow!("stopping {stopped_kind}: {e}")));
                }
                cleanup => {
                    if let Some(e) = cleanup {
                        let line = format!("stopping {stopped_kind}: {e}");
                        self.log.warn(Component::Engine, line);
                    }
                    self.launch(kind, reason, prepare);
                }
            },
        }
    }

    /// Starts `kind` (prepared first when `prepare`) in a task of its own.
    pub(super) fn launch(&mut self, kind: RuntimeKind, why: StartReason, prepare: bool) {
        let op = self.next_op();
        self.show_starting(kind);
        self.runtime = Runtime::Starting {
            op,
            why,
            step: prepare.then(|| preparing(kind)),
        };

        let target = self.adapter(kind);
        let hook = self.issue_hook(kind);
        let tx = self.tasks_tx.clone();
        let log = self.log.clone();
        let work = async move {
            // Every start passes here, a rollback to a runtime that never ran included.
            if let Err(e) = target.check_settings() {
                let result = Err(e.context(format!("preparing {kind}")));
                return TaskMsg::Started { op, result };
            }
            if prepare {
                let progress_tx = tx.clone();
                let progress = ProgressSink::new(move |step| {
                    channel::tell(&progress_tx, TaskMsg::Progress { op, step });
                });
                if let Err(e) = target.prepare(&progress).await {
                    let result = Err(e.context(format!("preparing {kind}")));
                    return TaskMsg::Started { op, result };
                }
                channel::tell(&tx, TaskMsg::Prepared { op });
            }
            let result = target
                .start(log, hook)
                .await
                .with_context(|| format!("starting {kind}"));
            TaskMsg::Started { op, result }
        };
        self.spawn_task(work, move |panic| TaskMsg::Started {
            op,
            result: Err(anyhow!("starting {kind} panicked: {panic}")),
        });
    }

    /// A step of the launch `op`, or of a switch's preparation, told by its installer.
    pub(super) fn on_progress(&mut self, op: u64, step: String) {
        self.log.info(Component::Engine, step.clone());
        if let Runtime::Starting {
            op: current,
            step: Some(s),
            ..
        } = &mut self.runtime
            && *current == op
        {
            *s = step;
        }
    }

    /// The launch `op` finished preparing; it starts the runtime now.
    pub(super) fn on_prepared(&mut self, op: u64) {
        if let Runtime::Starting {
            op: current, step, ..
        } = &mut self.runtime
            && *current == op
        {
            *step = None;
        }
    }

    pub(super) fn on_started(&mut self, op: u64, result: Result<StartedRuntime>) {
        let why = match &self.runtime {
            Runtime::Starting {
                op: current, why, ..
            } if *current == op => *why,
            _ => {
                if result.is_ok() {
                    // Dropping it kills the child.
                    self.log.warn(
                        Component::Engine,
                        "discarding a runtime that started after it was abandoned",
                    );
                }
                return;
            }
        };
        if result.is_err() {
            self.forget_hook();
        }
        let missing = (result.as_ref().err())
            .and_then(|e| e.downcast_ref::<MissingFeature>())
            .cloned();
        let result = match missing {
            Some(missing) if self.reinstalled != Some(self.kind) => {
                self.repair(&missing, why);
                return;
            }
            Some(missing) => {
                let kind = self.kind;
                let e =
                    anyhow!("{missing} of {kind}. EVY reinstalled {kind} and it still does not.");
                if why == StartReason::Supervised {
                    self.fail_start(&e);
                    return;
                }
                Err(e)
            }
            None => result,
        };
        match why {
            StartReason::Initial | StartReason::Manual | StartReason::Supervised => match result {
                Ok(started) => {
                    self.restart_failures = 0;
                    self.set_running(started);
                }
                Err(e) if why == StartReason::Supervised => {
                    self.restart_failures += 1;
                    self.log.warn(Component::Engine, format!("{e:#}"));
                    self.schedule_restart(&format!("{e:#}"));
                }
                Err(e) => self.fail_start(&e),
            },
            StartReason::Switch => self.on_switch_started(result),
            StartReason::RollBack => self.on_rollback_started(result),
        }
    }

    /// Prepares and starts the runtime again, for `why`. Its adapter marked the install for a
    /// rebuild before it reported `missing`, so preparing reinstalls it.
    fn repair(&mut self, missing: &MissingFeature, why: StartReason) {
        let kind = self.kind;
        self.log.warn(
            Component::Engine,
            format!("{missing} of {kind}; reinstalling {kind}"),
        );
        self.reinstalled = Some(kind);
        self.launch(kind, why, true);
    }

    fn fail_start(&mut self, error: &anyhow::Error) {
        let error = format!("{error:#}");
        self.log.error(Component::Engine, error.clone());
        self.runtime = Runtime::Failed { error };
    }

    pub(super) fn set_running(&mut self, started: StartedRuntime) {
        self.reinstalled = None;
        let StartedRuntime {
            conn,
            info,
            first_step,
        } = started;
        if let Some(launched) = self.launched.as_mut() {
            launched.first_step = Some(first_step);
        }
        self.log.info(
            Component::Engine,
            format!(
                "{} is ready ({} {}, connection {})",
                self.kind,
                info.name,
                info.version,
                conn.id()
            ),
        );
        self.snap.runtime.agent = Some(info);
        self.snap.runtime.started_at_ms = Some(self.clock.now_ms());
        self.runtime = Runtime::Running(Arc::new(conn));
    }

    /// The current connection exited. Only the connection in `Running` is watched, so this is
    /// never a planned stop.
    pub(super) fn on_conn_closed(&mut self, conn_id: u64, reason: &str) {
        if self.conn().is_none_or(|conn| conn.id() != conn_id) {
            return;
        }
        let kind = self.kind;
        self.log.warn(
            Component::Engine,
            format!("{kind} stopped unexpectedly: {reason}"),
        );
        self.forget_hook();
        self.snap.runtime.agent = None;
        self.snap.runtime.started_at_ms = None;
        if self.closing.is_some() {
            self.runtime = Runtime::Stopped;
        } else {
            self.schedule_restart(reason);
        }
        if self.turn.is_some() {
            self.fail_turn(format!(
                "EVY stopped unexpectedly while answering ({reason})."
            ));
        }
    }

    fn backoff(&self) -> Vec<Duration> {
        restart_delays(
            self.hooks.restart_backoff.as_deref(),
            self.config.settings.engine(),
        )
    }

    fn schedule_restart(&mut self, error: &str) {
        let delays = self.backoff();
        let kind = self.kind;
        if let Some(delay) = delays.get(self.restart_failures) {
            self.log.info(
                Component::Engine,
                format!(
                    "restarting {kind} in {} ms (attempt {} of {})",
                    delay.as_millis(),
                    self.restart_failures + 1,
                    delays.len()
                ),
            );
            self.runtime = Runtime::Backoff {
                until: self.clock.now() + *delay,
            };
        } else {
            self.log.error(
                Component::Engine,
                format!(
                    "{kind} could not be restarted after {} attempts",
                    delays.len()
                ),
            );
            self.runtime = Runtime::Failed {
                error: format!("{kind} keeps stopping: {error}"),
            };
        }
    }

    /// Starts the runtime again once its restart delay passed.
    pub(super) fn end_backoff(&mut self, now: Instant) {
        if let Runtime::Backoff { until } = self.runtime
            && until <= now
        {
            self.snap.runtime.restart_count += 1;
            self.log.info(
                Component::Engine,
                format!("restarting {} after it stopped", self.kind),
            );
            // An install marked for a rebuild that did not end yet is only built by preparing.
            let prepare = self.reinstalled == Some(self.kind);
            self.launch(self.kind, StartReason::Supervised, prepare);
        }
    }

    pub(super) fn restart_runtime(&mut self) {
        if self.closing.is_some() {
            return;
        }
        if self.switch.is_some() {
            self.log.warn(
                Component::Engine,
                "restart refused: a runtime switch is running",
            );
            return;
        }
        if matches!(self.runtime, Runtime::Starting { .. }) {
            self.log.info(
                Component::Engine,
                format!("{} is already starting", self.kind),
            );
            return;
        }
        let kind = self.kind;
        let restart = AfterStop::Start {
            kind,
            reason: StartReason::Manual,
            prepare: true,
        };
        self.restart_failures = 0;
        self.reinstalled = None;
        self.snap.runtime.restart_count = 0;
        if let Runtime::Stopping { then, .. } = &mut self.runtime {
            *then = restart;
            return;
        }
        self.log
            .info(Component::Engine, format!("restarting {kind} on request"));
        if self.turn.is_some() {
            self.cancel_turn();
            self.finish_turn(TurnEnd::Failed {
                error: "EVY restarted before finishing this reply.".to_owned(),
                cancelled: true,
            });
        }
        let conn = self.take_conn();
        self.stop(conn, kind, restart);
    }

    pub(super) fn runtime_state(&self) -> RuntimeState {
        match &self.runtime {
            Runtime::Stopped
            | Runtime::Stopping {
                then: AfterStop::Fail { .. },
                ..
            } => RuntimeState::Stopped,
            Runtime::Stopping {
                then:
                    AfterStop::Start {
                        kind,
                        prepare: true,
                        ..
                    },
                ..
            } => RuntimeState::Preparing {
                step: preparing(*kind),
            },
            Runtime::Stopping { .. } => RuntimeState::Starting,
            Runtime::Starting { step: Some(s), .. } => RuntimeState::Preparing { step: s.clone() },
            Runtime::Starting { step: None, .. } | Runtime::Backoff { .. } => {
                RuntimeState::Starting
            }
            Runtime::Failed { error } => RuntimeState::Failed {
                error: error.clone(),
            },
            Runtime::Running(_) => {
                if self.switch.as_ref().is_some_and(Switch::draining) {
                    RuntimeState::Draining
                } else if self.turn.is_some() {
                    RuntimeState::Busy
                } else {
                    RuntimeState::Ready
                }
            }
        }
    }
}

/// The step the owner is shown until `kind`'s own preparation names one.
fn preparing(kind: RuntimeKind) -> String {
    format!("preparing {kind}…")
}

fn restart_delays(hook: Option<&[Duration]>, settings: &EngineSettings) -> Vec<Duration> {
    hook.map_or_else(|| settings.restart_backoff.clone(), <[Duration]>::to_vec)
}

/// How a stop went: exited, killed or unknown, what its commands left running, and whether
/// cleaning up failed.
fn how_it_stopped(stopped: Option<Stopped>, left: &LeftRunning, cleanup: Option<String>) -> String {
    let stops = &TEXT.runtime_stops;
    let mut stop = match stopped {
        Some(Stopped::Killed) => stops.killed.clone(),
        Some(Stopped::Exited) => stops.exited.clone(),
        None => stops.unknown.clone(),
    };
    if !left.0.is_empty() {
        let ids: Vec<String> = left.0.iter().map(u32::to_string).collect();
        stop = fill(
            &stops.left_running,
            &[("stop", &stop), ("ids", &ids.join(", "))],
        );
    }
    if let Some(error) = cleanup {
        stop = fill(&stops.cleanup_failed, &[("stop", &stop), ("error", &error)]);
    }
    stop
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_delays_take_precedence_over_derived_ones() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../config/fixtures/host/operational.json"
        ))
        .unwrap();
        let millis = |key: &str| -> Vec<Duration> {
            serde_json::from_value::<Vec<u64>>(fixture[key].clone())
                .unwrap()
                .into_iter()
                .map(Duration::from_millis)
                .collect()
        };
        let settings = crate::config::Settings::defaults();
        let engine = settings.engine();
        assert_eq!(restart_delays(None, engine), millis("restart_delays_ms"));
        let hook = millis("hook_restart_delays_ms");
        assert_eq!(restart_delays(Some(&hook), engine), hook);
    }
}
