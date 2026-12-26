//! The runtime's life: one [`Runtime`] state, and the launches, stops and supervised restarts that
//! move it.
//!
//! - **Starting and stopping** run in tasks of their own, tagged with an operation id, so an answer
//!   for an abandoned one is recognised and dropped. Nothing starts before a stop ended.
//! - **Supervision:** if the *current* connection exits unasked (`closed()` is only watched for the
//!   connection in [`Runtime::Running`]; a planned stop moves it out of that state first), pause any
//!   active turn and restart after each [`EngineSettings::restart_backoff`] delay in turn, then
//!   [`Runtime::Failed`]. A run of [`EngineSettings::restart_settled`] and `RestartRuntime` reset the
//!   counter.
//! - **Repair:** a runtime that failed for good is for the fixes ([`super::fixes`]). An agent that is not
//!   one EVY can use ([`UnfitInstall`]) is reinstalled once ([`Core::repair`]).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use evy_contracts::fill;
use evy_contracts::installs::Source;
use evy_contracts::parts::{PartId, REPAIR_TEXT};
use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::fixes_state::{Stopper, Target};
use super::switch_state::{Held, Switch};
use super::texts::TEXT;
use super::turn_state::{PauseCause, TurnEnd};
use super::{Core, TaskMsg};
use crate::acp::{AcpConnection, Stopped, UnfitInstall};
use crate::api::{OtherModel, RuntimeState, StoreName};
use crate::channel;
use crate::config::{Component, EngineSettings, ModelSettings, claude};
use crate::deps::installs::MESSAGES;
use crate::deps::progress::ProgressSink;
use crate::deps::provider::Resolved;
use crate::disk::{blocking, remove_path};
use crate::log::LogSink;
use crate::runtime::process::LeftRunning;
use crate::runtime::{ProgramsChanged, RuntimeAdapter, StartedRuntime, profiles};
use crate::store::{Store, database_failed, settings_keys};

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
        stopper: Stopper,
    },
    Running(Arc<AcpConnection>),
    /// The next supervised restart is due at `until`, after `preparation`.
    Backoff {
        until: Instant,
        preparation: Preparation,
    },
    Failed {
        error: String,
        /// The agent does not fit, which showed at a start for this reason.
        unfit: Option<(UnfitInstall, StartReason)>,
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

/// What a launch does before it starts the runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Preparation {
    Skip,
    /// [`RuntimeAdapter::prepare`].
    Ensure,
    /// Prepares an install it marked for a rebuild ([`Core::repair`]).
    Reinstall,
}

/// What follows a stop.
pub(super) enum AfterStop {
    /// The runtime stays failed for a reason of EVY's own ([`Core::stop_runtime_itself`]), told
    /// with how the stop went.
    Fail { why: String },
    /// It stopped by itself, for `reason`, in the middle of a turn: it starts again after its delay.
    Retry { reason: String },
    /// A tool it runs from is updated ([`Core::on_stopped_for_update`]), and then it starts again.
    Update,
    /// `kind` starts, after `preparation`. A stop that failed starts nothing in a switch: the old
    /// runtime may still be running.
    Start {
        kind: RuntimeKind,
        reason: StartReason,
        preparation: Preparation,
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
        self.revoke_launch();
        match std::mem::replace(&mut self.runtime, Runtime::Stopped) {
            Runtime::Running(conn) => Some(conn),
            _ => None,
        }
    }

    /// The snapshot shows `kind` about to start, with nothing known of its run yet.
    fn show_starting(&mut self, kind: RuntimeKind) {
        if kind != self.kind {
            self.kind = kind;
            self.describe_runtime();
        }
        let status = &mut self.snap.runtime;
        status.agent = None;
        status.other_model = None;
        status.model = None;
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
        self.revoke_launch();
        let op = self.next_op();
        match &then {
            AfterStop::Start { kind, .. } => self.show_starting(*kind),
            AfterStop::Fail { .. } | AfterStop::Retry { .. } | AfterStop::Update => {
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
                self.set_failed(text);
            }
            AfterStop::Update => self.on_stopped_for_update(cleanup),
            // What is left could go on with a step while the next launch does it again.
            AfterStop::Retry { .. }
            | AfterStop::Start {
                reason: StartReason::Initial | StartReason::Manual | StartReason::Supervised,
                ..
            } if cleanup.is_some() || !left.0.is_empty() => {
                self.fail_start(&still_running(left, cleanup));
            }
            AfterStop::Retry { reason } => self.schedule_restart(&reason, Preparation::Skip),
            AfterStop::Start {
                kind,
                reason,
                preparation,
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
                    self.launch(kind, reason, preparation);
                }
            },
        }
    }

    /// Starts `kind`, after `preparation`, in a task of its own.
    pub(super) fn launch(&mut self, kind: RuntimeKind, why: StartReason, preparation: Preparation) {
        let prepares = preparation != Preparation::Skip;
        let op = self.next_op();
        self.show_starting(kind);
        let stopper = Stopper::default();
        self.runtime = Runtime::Starting {
            op,
            why,
            step: prepares.then(|| preparing(kind)),
            stopper: stopper.clone(),
        };

        let target = self.adapter(kind);
        let endpoints = self.issue_launch(kind);
        let tx = self.tasks_tx.clone();
        let log = self.log.clone();
        let model = self.config.settings.model().clone();
        let store = self.store.clone();
        let pinned = self.config.layout().pinned_installs_dir();
        let work = async move {
            // Every start passes here, a rollback to a runtime that never ran included.
            if let Err(e) = target.check_settings() {
                let result = Err(e.context(format!("preparing {kind}")));
                return TaskMsg::Started { op, result };
            }
            if prepares {
                if let Err(e) = prepare(&*target, preparation, &model, &store, &tx, op).await {
                    let result = Err(e.context(format!("preparing {kind}")));
                    return TaskMsg::Started { op, result };
                }
                remove_pinned_installs(pinned, &log).await;
                channel::tell(&tx, TaskMsg::Prepared { op });
            }
            let result = target
                .start(log, endpoints)
                .await
                .with_context(|| format!("starting {kind}"));
            let result = result.map(Box::new);
            TaskMsg::Started { op, result }
        };
        let work = async move {
            let started = stopper.run(work).await;
            started.unwrap_or_else(|| TaskMsg::Started {
                op,
                result: Err(LaunchEnded(stopper.why()).into()),
            })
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
            self.hear_launch();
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

    /// A preparation ended, and may have installed tools.
    pub(super) fn on_programs(&mut self) {
        self.describe_runtime();
        self.tools.ask_look();
    }

    pub(super) fn describe_runtime(&mut self) {
        self.snap.runtime.description = Some(self.adapter(self.kind).describe());
        self.snap.features = (RuntimeKind::ALL.into_iter())
            .map(|kind| (kind, self.adapter(kind).describe().features))
            .collect();
    }

    pub(super) fn on_started(&mut self, op: u64, result: Result<StartedRuntime>) {
        let (why, prepared) = match &self.runtime {
            Runtime::Starting {
                op: current,
                why,
                step,
                ..
            } if *current == op => (*why, step.is_none()),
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
            self.revoke_launch();
        }
        if let Err(e) = &result
            && let Some(LaunchEnded(why)) = e.downcast_ref()
        {
            if !prepared {
                return self.set_failed(why.clone());
            }
            // What the start began is ended first.
            let why = why.clone();
            return self.stop(None, self.kind, AfterStop::Fail { why });
        }
        if let Err(e) = &result
            && e.is::<ProgramsChanged>()
        {
            let line = format!("{e:#}; preparing {} again", self.kind);
            self.log.warn(Component::Engine, line);
            return self.launch(self.kind, why, Preparation::Ensure);
        }
        let result = match unfit_install(&result) {
            None => result,
            Some(unfit) => match self.beyond_repair(self.kind, &unfit) {
                // A switch has steps of its own around its launches, and ends by itself.
                None if matches!(why, StartReason::Switch | StartReason::RollBack) => {
                    return self.repair(&unfit, why);
                }
                None => {
                    self.fail_start(&anyhow!(unfit.to_string()));
                    if let Runtime::Failed { unfit: found, .. } = &mut self.runtime {
                        *found = Some((unfit, why));
                    }
                    return;
                }
                // Starting the same build again would not help.
                Some(e) if why == StartReason::Supervised => return self.fail_start(&e),
                Some(e) => Err(e),
            },
        };
        match why {
            StartReason::Initial | StartReason::Manual | StartReason::Supervised => match result {
                Ok(started) => self.set_running(started),
                Err(e) if why == StartReason::Supervised => {
                    self.log.warn(Component::Engine, format!("{e:#}"));
                    // What preparing left unfinished, only preparing again completes.
                    let preparation = if prepared {
                        Preparation::Skip
                    } else {
                        Preparation::Ensure
                    };
                    self.schedule_restart(&format!("{e:#}"), preparation);
                }
                Err(e) => self.fail_start(&e),
            },
            StartReason::Switch => self.on_switch_started(result),
            StartReason::RollBack => self.on_rollback_started(result),
        }
    }

    /// Why `kind`, whose agent is `unfit`, is not reinstalled: its install waits for me, or it was, and has
    /// not run since, or EVY did not install it. `None` when it can be.
    pub(super) fn beyond_repair(
        &self,
        kind: RuntimeKind,
        unfit: &UnfitInstall,
    ) -> Option<anyhow::Error> {
        let why = || -> Result<Option<String>> {
            if self.hold_of(&Target::Part(PartId::agent(kind))).is_some() {
                return Ok(Some(format!("{unfit}. {}", MESSAGES.stopped)));
            }
            if self.reinstalled(kind)? {
                let why = format!("{unfit}. EVY reinstalled {kind} and it still does not fit.");
                return Ok(Some(why));
            }
            let owners = self.owners_program(kind)?;
            Ok(owners.map(|program| {
                let program = program.display().to_string();
                let unfit = unfit.to_string();
                let values = [("unfit", unfit.as_str()), ("program", &program)];
                fill(&MESSAGES.owners, &values)
            }))
        };
        match why() {
            Ok(why) => why.map(anyhow::Error::msg),
            Err(e) => {
                if database_failed(&e) {
                    self.store_failed(StoreName::Chat, &e);
                }
                Some(e.context(unfit.to_string()))
            }
        }
    }

    /// The program `kind`'s agent is, when EVY did not install it.
    fn owners_program(&self, kind: RuntimeKind) -> Result<Option<PathBuf>> {
        let agent = agent(&*self.adapter(kind)).context("the agent was not found")?;
        let saved = self.store.installed_program(&agent.tool)?;
        let evys = saved.is_some_and(|saved| {
            saved.program == agent.program && saved.source == Source::InstalledByEvy
        });
        Ok((!evys).then_some(agent.program))
    }

    /// Reinstalls the runtime, whose agent is `unfit`, and starts it again, for `why`.
    pub(super) fn repair(&mut self, unfit: &UnfitInstall, why: StartReason) {
        let kind = self.kind;
        self.log
            .warn(Component::Engine, format!("{unfit}; reinstalling {kind}"));
        self.launch(kind, why, Preparation::Reinstall);
    }

    /// Whether EVY reinstalled `kind` because its agent did not fit, and it has not run since. A
    /// program elsewhere, or of another version, is another one.
    fn reinstalled(&self, kind: RuntimeKind) -> Result<bool> {
        let saved = self.store.get_setting(&settings_keys::reinstalled(kind));
        let saved = saved.context("reading what EVY reinstalled")?;
        let agent = agent(&*self.adapter(kind));
        Ok(saved
            .zip(agent)
            .is_some_and(|(saved, agent)| [begun(&agent), ended(&agent)].contains(&saved)))
    }

    /// The runtime runs, so its install fits. Stops the host if that cannot be saved: a later
    /// repair would not be made.
    fn forget_reinstall(&self) {
        let key = settings_keys::reinstalled(self.kind);
        if let Err(e) = self.store.remove_setting(&key) {
            self.store_failed(StoreName::Chat, &e);
        }
    }

    fn fail_start(&mut self, error: &anyhow::Error) {
        let error = format!("{error:#}");
        self.log.error(Component::Engine, error.clone());
        self.set_failed(error);
    }

    pub(super) fn set_failed(&mut self, error: String) {
        self.runtime = Runtime::Failed { error, unfit: None };
    }

    /// Ends the launch that runs or is due, for `why`. The runtime is failed once it ended.
    pub(super) fn end_launch(&mut self, why: String) {
        match &mut self.runtime {
            Runtime::Starting { stopper, .. } => stopper.stop(why),
            Runtime::Stopping { then, .. } => *then = AfterStop::Fail { why },
            Runtime::Backoff { .. } => self.set_failed(why),
            Runtime::Stopped | Runtime::Running(_) | Runtime::Failed { .. } => {}
        }
    }

    /// Settles which model the agent's cached sessions are for, before any is used: another than
    /// the last launch's marks them dirty, so its chats are imported again.
    fn settle_model(&mut self, agents: &ModelBinding) {
        let kind = self.kind;
        let (key, digest) = (
            profiles::identity_key(kind),
            profiles::identity_digest(kind, agents),
        );
        match (self.store).reconcile_runtime_identity(kind, &key, &digest) {
            Ok(false) => {}
            Ok(true) => self.log.info(
                Component::Engine,
                format!(
                    "{kind} now uses {} ({}): its chats are re-imported on their next turn",
                    agents.model, agents.provider
                ),
            ),
            Err(e) => {
                let error = e.context(format!("recording the {kind} model identity"));
                self.store_failed(StoreName::Chat, &error);
            }
        }
        self.snap.runtime.model = Some(agents.clone());
        let evys = profiles::binding(kind, self.config.settings.model());
        self.snap.runtime.other_model = (evys != *agents).then(|| OtherModel {
            agents: agents.clone(),
            evys,
        });
    }

    pub(super) fn set_running(&mut self, started: StartedRuntime) {
        self.forget_reinstall();
        // A start that nothing prepared looked for the programs itself.
        self.describe_runtime();
        let StartedRuntime {
            conn,
            info,
            model,
            first_step,
        } = started;
        self.settle_model(&model);
        if let Some(launched) = self.launched.as_mut() {
            launched.first_step = Some(first_step);
            launched.model = Some(model.model);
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
        self.revoke_launch();
        self.snap.runtime.agent = None;
        let started_at_ms = self.snap.runtime.started_at_ms.take();
        let settled = self.config.settings.engine().restart_settled.as_millis();
        let ran = started_at_ms.map_or(0, |at| self.clock.now_ms().saturating_sub(at));
        if u128::try_from(ran).is_ok_and(|ran| ran >= settled) {
            self.restart_failures = 0;
        }
        self.runtime = Runtime::Stopped;
        if self.closing.is_some() {
            let error = format!("EVY stopped unexpectedly while answering ({reason}).");
            return self.fail_turn(error);
        }
        let Some(turn) = self.turn.as_ref().filter(|turn| !turn.paused()) else {
            return self.schedule_restart(reason, Preparation::Skip);
        };
        let cancelling = turn.cancelling;
        let again = AfterStop::Retry {
            reason: reason.to_owned(),
        };
        self.stop(None, kind, again);
        if cancelling {
            self.fail_reply(&format!("connection closed: {reason}"));
        } else {
            self.pause_turn(PauseCause::Part(PartId::agent(kind)), None);
        }
    }

    fn backoff(&self) -> Vec<Duration> {
        restart_delays(
            self.hooks.restart_backoff.as_deref(),
            self.config.settings.engine(),
        )
    }

    /// Starts the runtime again after the next delay and `preparation`, or fails it with `error`
    /// when no delay is left.
    fn schedule_restart(&mut self, error: &str, preparation: Preparation) {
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
                preparation,
            };
        } else {
            self.log.error(
                Component::Engine,
                format!(
                    "{kind} could not be restarted after {} attempts",
                    delays.len()
                ),
            );
            self.set_failed(format!("{kind} keeps stopping: {error}"));
        }
    }

    /// Starts the runtime again once its restart delay passed.
    pub(super) fn end_backoff(&mut self, now: Instant) {
        if let Runtime::Backoff { until, preparation } = self.runtime
            && until <= now
        {
            self.restart_failures += 1;
            self.snap.runtime.restart_count += 1;
            self.log.info(
                Component::Engine,
                format!("restarting {} after it stopped", self.kind),
            );
            self.launch(self.kind, StartReason::Supervised, preparation);
        }
    }

    pub(super) fn restart_runtime(&mut self) {
        if self.closing.is_some() {
            return;
        }
        let held = self.held_by().map(|held| match held {
            Held::Switch(_) => "a runtime switch is running".to_owned(),
            Held::Update(tool) => format!("EVY is updating {tool}"),
        });
        if let Some(why) = held {
            let line = format!("restart refused: {why}");
            self.log.warn(Component::Engine, line);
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
            preparation: Preparation::Ensure,
        };
        self.restart_failures = 0;
        self.snap.runtime.restart_count = 0;
        if let Runtime::Stopping { then, .. } = &mut self.runtime {
            *then = restart;
            return;
        }
        self.log
            .info(Component::Engine, format!("restarting {kind} on request"));
        if self.turn.as_ref().is_some_and(|turn| !turn.paused()) {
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
        if let Some(step) = self.update_step() {
            return RuntimeState::Preparing { step };
        }
        match &self.runtime {
            Runtime::Stopped
            | Runtime::Stopping {
                then: AfterStop::Fail { .. } | AfterStop::Update,
                ..
            } => RuntimeState::Stopped,
            Runtime::Stopping {
                then:
                    AfterStop::Start {
                        kind,
                        preparation: Preparation::Ensure,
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
            Runtime::Failed { error, .. } => RuntimeState::Failed {
                error: error.clone(),
            },
            Runtime::Running(_) => {
                if self.switch.as_ref().is_some_and(Switch::draining) {
                    RuntimeState::Draining
                } else if self.turn.as_ref().is_some_and(|turn| !turn.paused()) {
                    RuntimeState::Busy
                } else {
                    RuntimeState::Ready
                }
            }
        }
    }
}

/// A launch that was ended before it was done, and why.
#[derive(Debug)]
struct LaunchEnded(String);

impl std::fmt::Display for LaunchEnded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for LaunchEnded {}

/// Why nothing starts after a stop that ended not all of the last launch.
pub(super) fn still_running(left: &LeftRunning, error: Option<String>) -> anyhow::Error {
    let reasons = &REPAIR_TEXT.reasons;
    anyhow!(if let Some(error) = error {
        fill(&reasons.not_stopped, &[("error", &error)])
    } else {
        let ids: Vec<String> = left.0.iter().map(ToString::to_string).collect();
        fill(&reasons.left_running, &[("ids", &ids.join(", "))])
    })
}

/// The step the owner is shown until `kind`'s own preparation names one.
fn preparing(kind: RuntimeKind) -> String {
    format!("preparing {kind}…")
}

/// The agent of a preparation or a start that failed because EVY cannot use it.
pub(super) fn unfit_install<T>(result: &Result<T>) -> Option<UnfitInstall> {
    let error = result.as_ref().err()?;
    error.downcast_ref::<UnfitInstall>().cloned()
}

/// The program of `adapter` that speaks ACP, as it was last looked for.
fn agent(adapter: &dyn RuntimeAdapter) -> Option<Resolved> {
    let tool = adapter.kind().features_program();
    (adapter.programs().into_iter()).find(|program| program.tool == tool)
}

/// What is saved of a reinstall of `agent` until it is known which version it brought.
fn begun(agent: &Resolved) -> String {
    agent.program.display().to_string()
}

/// What is saved of the reinstall that brought `agent`.
fn ended(agent: &Resolved) -> String {
    let version = agent.version.as_deref().unwrap_or_default();
    format!("{} {version}", agent.program.display())
}

/// Saves which version a reinstall of `target` that began has brought, if it has.
fn end_reinstall(target: &dyn RuntimeAdapter, store: &Store) -> Result<()> {
    let key = settings_keys::reinstalled(target.kind());
    if let Some(agent) = agent(target)
        && store
            .get_setting(&key)?
            .is_some_and(|saved| saved == begun(&agent))
    {
        store.set_setting(&key, &ended(&agent))?;
    }
    Ok(())
}

/// Does what `preparation` says for `target`, in the operation `op`, and saves which programs it
/// then has, also when it failed: one may have been installed before another failed.
pub(super) async fn prepare(
    target: &dyn RuntimeAdapter,
    preparation: Preparation,
    model: &ModelSettings,
    store: &Store,
    tasks: &mpsc::UnboundedSender<TaskMsg>,
    op: u64,
) -> Result<()> {
    match preparation {
        Preparation::Skip => return Ok(()),
        Preparation::Ensure => {}
        Preparation::Reinstall => {
            let agent = agent(target).context("the agent to reinstall was not found")?;
            target.condemn_install().await?;
            // Only once the install is marked: a host that dies in between reinstalls again.
            let key = settings_keys::reinstalled(target.kind());
            store.set_setting(&key, &begun(&agent))?;
        }
    }
    settle_chat_model(target, model, store)?;
    let progress_tasks = tasks.clone();
    let progress = ProgressSink::new(move |step| {
        channel::tell(&progress_tasks, TaskMsg::Progress { op, step });
    });
    let prepared = target.prepare(&progress).await;
    let saved = store
        .remember_programs(target.programs())
        .map(|_| channel::tell(tasks, TaskMsg::Programs))
        .and_then(|()| end_reinstall(target, store));
    match (prepared, saved) {
        (Err(failed), Err(unsaved)) => Err(unsaved.context(format!("{failed:#}"))),
        (prepared, saved) => prepared.and(saved),
    }
}

/// Puts the model I chose for the chat in `target`'s profile, once for each time the choice changes: a
/// model I set in the profile myself stays until then.
fn settle_chat_model(
    target: &dyn RuntimeAdapter,
    model: &ModelSettings,
    store: &Store,
) -> Result<()> {
    let key = settings_keys::chat_model(target.kind());
    let saved = store.get_setting(&key)?;
    let chosen = model.layers().chat_choice();
    if saved.as_deref().unwrap_or(claude::Source::Local.as_str()) == chosen {
        return Ok(());
    }
    (target.write_model(model)).context("setting the model it chats with")?;
    store.set_setting(&key, &chosen)
}

/// Frees what the pinned copies in `folder` take: the runtimes run from the programs found. One that
/// cannot be removed stops nothing, and the next start tries again.
async fn remove_pinned_installs(folder: PathBuf, log: &LogSink) {
    if let Err(e) = blocking("removing the pinned installs", move || remove_path(&folder)).await {
        log.warn(Component::Engine, format!("{e:#}"));
    }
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
