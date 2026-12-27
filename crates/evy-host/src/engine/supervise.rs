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
//! - **Repair:** a runtime that failed for good is for the fixes of its agent ([`super::agent_fixes`]).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow};
use evy_contracts::answers::Source;
use evy_contracts::fill;
use evy_contracts::parts::{PartId, REPAIR_TEXT};
use evy_contracts::runtime_names::{ModelBinding, RuntimeKind};
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::fixes_state::Stopper;
use super::switch_state::{Held, Switch};
use super::texts::TEXT;
use super::turn_state::{PauseCause, TurnEnd};
use super::{Core, TaskMsg};
use crate::acp::{AcpConnection, Stopped, UnfitInstall};
use crate::api::{RuntimeState, StoreName};
use crate::channel;
use crate::config::{Component, EngineSettings, ModelSettings};
use crate::deps::progress::ProgressSink;
use crate::disk::{blocking, remove_path};
use crate::log::LogSink;
use crate::runtime::process::LeftRunning;
use crate::runtime::{ProgramsChanged, RuntimeAdapter, StartedRuntime, profiles};
use crate::store::{Store, settings_keys};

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
        /// When the preparation last said something, or began. `None` once it ended or was ended.
        heard_at: Option<Instant>,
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
    /// Prepares an install it marked for a rebuild ([`Core::reinstall`]).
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
                    if reason == StartReason::Switch
                        && let Some(why) = self.switch.as_mut().and_then(|s| s.stopped.take())
                    {
                        return self.on_switch_started(Err(anyhow!(why)));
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
            heard_at: prepares.then(|| self.clock.now()),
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

    /// A step of the preparation of the operation `op`, told by its installer.
    pub(super) fn on_progress(&mut self, op: u64, step: String) {
        self.log.info(Component::Engine, step.clone());
        let now = self.clock.now();
        if let Runtime::Starting {
            op: current,
            step: Some(s),
            heard_at,
            ..
        } = &mut self.runtime
            && *current == op
        {
            *s = step;
            *heard_at = heard_at.and(Some(now));
            return self.hear_launch();
        }
        if let Some(trial) = self.trial.as_mut().filter(|trial| trial.op == op) {
            trial.heard_at = trial.heard_at.and(Some(now));
            trial.doing = Some(step);
            return;
        }
        if let Some(switch) = self.switch.as_mut().filter(|s| s.prepare_op == op) {
            switch.doing = Some(step.clone());
            switch.heard_at = switch.heard_at.and(Some(now));
        }
        self.hear_switch(op, step);
    }

    /// The launch or the try `op` finished preparing; it starts the runtime now.
    pub(super) fn on_prepared(&mut self, op: u64) {
        if let Some(trial) = self.trial.as_mut().filter(|trial| trial.op == op) {
            trial.heard_at = None;
        }
        if let Runtime::Starting {
            op: current,
            step,
            heard_at,
            ..
        } = &mut self.runtime
            && *current == op
        {
            *step = None;
            *heard_at = None;
        }
    }

    /// A preparation ended, and may have installed tools.
    pub(super) fn on_programs(&mut self) {
        self.describe_runtime();
        self.read_profiles();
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
            && let Some(LaunchEnded(ended)) = e.downcast_ref()
        {
            let ended = ended.clone();
            if why == StartReason::Switch {
                return self.on_switch_started(Err(anyhow!(ended)));
            }
            if !prepared {
                return self.set_failed(ended);
            }
            // What the start began is ended first.
            return self.stop(None, self.kind, AfterStop::Fail { why: ended });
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
            Some(unfit) if why == StartReason::Switch && self.reinstalls_target(&unfit) => return,
            Some(unfit) => {
                let error = self.does_not_fit(self.kind, &unfit);
                // Starting the same build again would not help.
                if why == StartReason::Supervised {
                    return self.fail_start(&error);
                }
                Err(error)
            }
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

    fn fail_start(&mut self, error: &anyhow::Error) {
        let error = format!("{error:#}");
        self.log.error(Component::Engine, error.clone());
        self.set_failed(error);
    }

    pub(super) fn set_failed(&mut self, error: String) {
        self.runtime = Runtime::Failed { error };
    }

    /// Ends the launch that runs or is due, for `why`. The runtime is failed once it ended.
    pub(super) fn end_launch(&mut self, why: String) {
        match &mut self.runtime {
            Runtime::Starting {
                stopper, heard_at, ..
            } => {
                *heard_at = None;
                stopper.stop(why);
            }
            Runtime::Stopping { then, .. } => *then = AfterStop::Fail { why },
            Runtime::Backoff { .. } => self.set_failed(why),
            Runtime::Stopped | Runtime::Running(_) | Runtime::Failed { .. } => {}
        }
    }

    /// Settles which model the agent's cached sessions are for, before any is used: another than
    /// the last launch's marks them dirty, so its chats are imported again, and a paused task does not go
    /// on in one.
    fn settle_model(&mut self, agents: &ModelBinding) {
        let kind = self.kind;
        let (key, digest) = (
            profiles::identity_key(kind),
            profiles::identity_digest(kind, agents),
        );
        match (self.store).reconcile_runtime_identity(kind, &key, &digest) {
            Ok(false) => {}
            Ok(true) => {
                self.log.info(
                    Component::Engine,
                    format!(
                        "{kind} now uses {} ({}): its chats are re-imported on their next turn",
                        agents.model, agents.provider
                    ),
                );
                self.leave_own_chat();
            }
            Err(e) => {
                let error = e.context(format!("recording the {kind} model identity"));
                self.store_failed(StoreName::Chat, &error);
            }
        }
        self.snap.runtime.model = Some(agents.clone());
        self.note_model(agents);
        self.read_profiles();
    }

    pub(super) fn set_running(&mut self, started: StartedRuntime) {
        // A start that nothing prepared looked for the programs itself.
        self.describe_runtime();
        let StartedRuntime {
            conn,
            info,
            model,
            first_step,
        } = started;
        self.settle_model(&model);
        let programs = self.adapter(self.kind).programs();
        if let Some(launched) = self.launched.as_mut() {
            launched.programs = programs;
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
            Held::Model => "another model is checked".to_owned(),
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
                        preparation: Preparation::Ensure | Preparation::Reinstall,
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
pub(super) struct LaunchEnded(pub(super) String);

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
        Preparation::Reinstall => target.condemn_install().await?,
    }
    settle_chat_model(target, model, store)?;
    let progress_tasks = tasks.clone();
    let progress = ProgressSink::new(move |step| {
        channel::tell(&progress_tasks, TaskMsg::Progress { op, step });
    });
    let prepared = target.prepare(&progress).await;
    let saved = store
        .remember_programs(target.programs())
        .map(|_| channel::tell(tasks, TaskMsg::Programs));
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
    if saved.as_deref().unwrap_or(Source::Local.as_str()) == chosen {
        return Ok(());
    }
    let put_back = (target.write_model(model)).context("setting the model it chats with")?;
    store.set_setting(&key, &chosen).or_else(|unsaved| {
        put_back().with_context(|| format!("{unsaved:#}"))?;
        Err(unsaved)
    })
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
