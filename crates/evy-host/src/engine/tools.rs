//! Looks at the tools of this computer, checks for new versions, and installs, updates and removes
//! them, one job at a time ([`Tools`]).
//!
//! An update begins only while nothing else runs: no turn, no switch, no start. What runs from the
//! tool is stopped for it and started again after it, however it ended: the runtime through a stop and
//! a launch that prepares it again, the model server by its manager. The messages in line go first, and
//! meanwhile EVY takes no other, as in a switch.
//!
//! [`Tools`]: super::tools_state::Tools

use anyhow::{Context as _, Result, anyhow};
use evy_contracts::fill;
use evy_contracts::installs::{Source, ToolAction, ToolView, UpdateState};

use super::tools_state::{Job, Running, ToolMsg};
use super::{AfterStop, Core, Preparation, Runtime, StartReason, TaskMsg};
use crate::api::ModelState;
use crate::channel;
use crate::config::Component;
use crate::deps::installs::MESSAGES;
use crate::deps::manager::{Changed, FailedChange, Looked, ToolManager, WantedUpdate};
use crate::deps::progress::ProgressSink;
use crate::deps::provider::{UpdateProgress, UpdateWay};
use crate::model::ModelManager;

impl Core {
    /// Begins the next job that can begin. Called after every input, so a job that waits for a turn,
    /// a switch or a start begins as soon as that ended.
    pub(super) fn start_tool_work(&mut self) {
        if self.closing.is_some() || self.stop.is_some() {
            return;
        }
        loop {
            let settled = self.settled();
            let idle = settled && self.turn.is_none() && self.switch.is_none();
            let Some(job) = self.tools.next(settled, idle) else {
                return;
            };
            match job {
                Job::Look | Job::Check => self.look_at_tools(job),
                Job::Do {
                    action,
                    tool,
                    asked,
                } => {
                    let view = self.tool_view(tool);
                    let entry = self.tools.entry(tool);
                    if asked {
                        entry.failure = None;
                    }
                    if let Some(refused) = refused(action, &view) {
                        self.log.info(Component::Engine, refused.clone());
                        self.tools.entry(tool).failure = Some(refused);
                    } else if possible(action, &view) && (asked || entry.may_try()) {
                        self.begin_tool_change(job, action, tool, &view);
                    }
                }
            }
        }
    }

    /// Neither the runtime nor the model server is on its way up or down, so neither installs its
    /// tool.
    fn settled(&self) -> bool {
        let runtime = matches!(self.runtime, Runtime::Running(_) | Runtime::Failed { .. });
        let model = match self.snap.model.state {
            ModelState::Ready | ModelState::Pulling { .. } | ModelState::Failed(_) => true,
            ModelState::Checking
            | ModelState::Installing { .. }
            | ModelState::Updating { .. }
            | ModelState::Starting => self.model_rx.is_none(),
        };
        runtime && model
    }

    pub(super) fn tool_views(&self) -> Vec<ToolView> {
        let tools = 0..self.tools.manager.tools().len();
        tools.map(|tool| self.tool_view(tool)).collect()
    }

    fn tool_view(&self, tool: usize) -> ToolView {
        let manager = &self.tools.manager;
        let name = &manager.tools()[tool].name;
        let serves_model = manager.serves_model(name);
        let switch = self.switch.as_ref().map(|s| s.to);
        let in_use = serves_model
            || ([Some(self.selected), Some(self.kind), switch].into_iter())
                .flatten()
                .any(|kind| manager.runs(kind, name));
        let served = self.snap.model.version.as_deref();
        self.tools
            .view(tool, in_use, served.filter(|_| serves_model))
    }

    fn begin_tool_job(&mut self, job: Job) -> u64 {
        let op = self.next_op();
        self.tools.running = Some(Running {
            op,
            job,
            step: MESSAGES.beginning.clone(),
            going_back: false,
            stops_runtime: false,
            stops_model: false,
        });
        op
    }

    fn look_at_tools(&mut self, job: Job) {
        let op = self.begin_tool_job(job);
        let manager = self.tools.manager.clone();
        let work = async move {
            let looked = manager.look().await.map_err(|e| format!("{e:#}"));
            let newest = if job == Job::Check {
                manager.newest().await
            } else {
                Vec::new()
            };
            TaskMsg::Tools(ToolMsg::Looked { op, looked, newest })
        };
        self.spawn_task(work, move |panic| {
            TaskMsg::Tools(ToolMsg::Looked {
                op,
                looked: Err(panic),
                newest: Vec::new(),
            })
        });
    }

    fn begin_tool_change(&mut self, job: Job, action: ToolAction, tool: usize, view: &ToolView) {
        let op = self.begin_tool_job(job);
        let name = view.tool.clone();
        let label = &view.label;
        let line = match action {
            ToolAction::Install => format!("installing {label}"),
            ToolAction::Remove => format!("removing {label}"),
            ToolAction::Update => {
                let latest = view.latest.as_deref().unwrap_or_default();
                format!("updating {label} to {latest}")
            }
        };
        self.log.info(Component::Engine, line);
        let manager = self.tools.manager.clone();
        match action {
            ToolAction::Install => {
                let progress = self.steps_of(op, false);
                self.change_tool(op, async move { manager.install(&name, &progress).await });
            }
            ToolAction::Remove => {
                self.change_tool(op, async move { manager.remove(&name).await });
            }
            ToolAction::Update => {
                let stops_runtime = manager.runs(self.kind, &name);
                if let Some(running) = &mut self.tools.running {
                    running.stops_runtime = stops_runtime;
                    running.stops_model = manager.serves_model(&name);
                }
                if stops_runtime {
                    let conn = self.take_conn();
                    self.stop(conn, self.kind, AfterStop::Update);
                } else {
                    self.update_tool(op, tool);
                }
            }
        }
    }

    /// The runtime ended for the update in hand; `failed` says why it may not have.
    pub(super) fn on_stopped_for_update(&mut self, failed: Option<String>) {
        let Some(running) = &self.tools.running else {
            return;
        };
        let (op, job) = (running.op, running.job);
        let Job::Do { tool, .. } = job else {
            return;
        };
        match failed {
            None => self.update_tool(op, tool),
            Some(why) => {
                let label = self.tools.label(tool);
                let error = anyhow!("stopping {}: {why}", self.kind);
                let message = FailedChange::not_updated(label, &error);
                let result = Err(FailedChange::new(error, message));
                self.on_tool_changed(Changed {
                    result,
                    now: Vec::new(),
                });
            }
        }
    }

    /// Updates `tool`, from which nothing runs any more but the model server.
    fn update_tool(&mut self, op: u64, tool: usize) {
        let view = self.tool_view(tool);
        let entry = self.tools.entry(tool);
        let official = entry.way() == Some(&UpdateWay::Official);
        let wanted = entry.program().cloned().zip(view.latest);
        let manager = self.tools.manager.clone();
        let progress = UpdateProgress {
            updating: self.steps_of(op, false),
            going_back: self.steps_of(op, true),
        };
        let serves_model = manager.serves_model(&view.tool);
        let model = serves_model.then(|| self.model.clone());
        let label = view.label;
        self.change_tool(op, async move {
            let Some((current, latest)) = wanted else {
                let error = anyhow!("it is not known what to update");
                let message = FailedChange::not_updated(&label, &error);
                return Changed {
                    result: Err(FailedChange::new(error, message)),
                    now: Vec::new(),
                };
            };
            let mut wanted = WantedUpdate { current, latest };
            // Only the server itself says it, and the update may need it to go back.
            wanted.current.version = view.version;
            match model {
                Some(model) => update_server(&manager, &*model, &wanted, &progress, official).await,
                None => manager.update(&wanted, &progress).await,
            }
        });
    }

    fn steps_of(&self, op: u64, going_back: bool) -> ProgressSink {
        let tasks = self.tasks_tx.clone();
        ProgressSink::new(move |step| {
            let step = ToolMsg::Step {
                op,
                step,
                going_back,
            };
            channel::tell(&tasks, TaskMsg::Tools(step));
        })
    }

    fn change_tool(&mut self, op: u64, change: impl Future<Output = Changed> + Send + 'static) {
        let done = move |changed| TaskMsg::Tools(ToolMsg::Changed { op, changed });
        self.spawn_task(async move { done(change.await) }, move |panic| {
            done(Changed {
                result: Err(FailedChange::new(anyhow!(panic.clone()), panic)),
                now: Vec::new(),
            })
        });
    }

    pub(super) fn on_tools(&mut self, msg: ToolMsg) {
        let (ToolMsg::Step { op, .. } | ToolMsg::Looked { op, .. } | ToolMsg::Changed { op, .. }) =
            &msg;
        let Some(running) = (self.tools.running.as_mut()).filter(|running| running.op == *op)
        else {
            return;
        };
        match msg {
            ToolMsg::Step {
                step, going_back, ..
            } => {
                running.step.clone_from(&step);
                running.going_back = going_back;
                let stops_model = running.stops_model;
                self.log.info(Component::Engine, step.clone());
                if stops_model {
                    self.model.show_update(step);
                }
            }
            ToolMsg::Looked { looked, newest, .. } => {
                self.tools.running = None;
                self.on_tools_looked_at(looked, newest);
            }
            ToolMsg::Changed { changed, .. } => self.on_tool_changed(changed),
        }
    }

    fn on_tools_looked_at(
        &mut self,
        looked: Result<Vec<Looked>, String>,
        newest: Vec<(String, Result<String, String>)>,
    ) {
        match looked {
            Ok(looked) => {
                self.found_tools(looked);
                self.tools.all_looked_at();
            }
            Err(e) => (self.log).error(
                Component::Engine,
                format!("looking at the installed tools: {e}"),
            ),
        }
        if newest.is_empty() {
            return;
        }
        let now = self.clock.now_ms();
        let mut newer = Vec::new();
        // In the order of the tools.
        for (tool, (name, newest)) in newest.into_iter().enumerate() {
            let entry = self.tools.entry(tool);
            let checked = match newest {
                Ok(latest) => {
                    entry.known.latest = Some(latest);
                    entry.known.checked_at_ms = Some(now);
                    entry.check_failure = None;
                    true
                }
                Err(message) => {
                    self.log.warn(Component::Engine, message.clone());
                    entry.check_failure = Some(message);
                    false
                }
            };
            let known = entry.known.clone();
            if checked {
                self.save_tools(&name, |core| core.store.save_tool_update(&known));
            }
            newer.push(checked && self.tool_view(tool).update == UpdateState::Available);
        }
        self.tools.queue_updates(&newer);
    }

    /// Saves where the tools are, and shows it. A server that was found keeps the version it said.
    fn found_tools(&mut self, mut looked: Vec<Looked>) {
        for looked in &mut looked {
            if let Some(program) = &mut looked.program {
                let found = program.clone();
                let name = looked.tool.clone();
                let saved = self.save_tools(&name, |core| core.store.remember_program(found));
                if let Some(saved) = saved {
                    *program = saved;
                }
            }
        }
        self.tools.found(looked);
    }

    /// What `save` returned about `tool`. A failure is logged and shown with the tool: the next look
    /// saves it again.
    fn save_tools<T>(&mut self, tool: &str, save: impl FnOnce(&Core) -> Result<T>) -> Option<T> {
        let saved = save(self).with_context(|| format!("saving what is known of {tool}"));
        saved
            .inspect_err(|e| self.log.error(Component::Engine, format!("{e:#}")))
            .ok()
    }

    /// The change in hand ended: what was stopped for it starts again.
    fn on_tool_changed(&mut self, Changed { result, now }: Changed) {
        let Some(running) = self.tools.running.take() else {
            return;
        };
        let Job::Do { action, tool, .. } = running.job else {
            return;
        };
        let label = self.tools.label(tool).to_owned();
        let latest = self.tools.entry(tool).known.latest.clone();
        if action == ToolAction::Remove && result.is_ok() {
            let name = self.tools.manager.tools()[tool].name.clone();
            self.save_tools(&name, |core| core.store.forget_program(&name));
            self.snap.programs.remove(&name);
        }
        self.found_tools(now);
        let entry = self.tools.entry(tool);
        match &result {
            Ok(()) => {
                let done = match action {
                    ToolAction::Install => "installed",
                    ToolAction::Update => "updated",
                    ToolAction::Remove => "removed",
                };
                self.log
                    .info(Component::Engine, format!("{label} is {done}"));
                if action == ToolAction::Update {
                    entry.updated();
                }
            }
            Err(failed) => {
                let line = format!("{} ({:#})", failed.message, failed.error);
                self.log.error(Component::Engine, line);
                match latest {
                    Some(latest) if action == ToolAction::Update => {
                        entry.update_failed(failed, &latest);
                    }
                    _ => entry.failure = Some(failed.message.clone()),
                }
            }
        }
        if action == ToolAction::Update {
            let known = entry.known.clone();
            self.save_tools(&known.tool, |core| core.store.save_tool_update(&known));
        }
        if running.stops_model {
            self.model.resume();
        }
        if running.stops_runtime {
            self.launch(self.selected, StartReason::Manual, Preparation::Ensure);
        }
    }

    /// The step the runtime's status shows while it is stopped for an update.
    pub(super) fn update_step(&self) -> Option<String> {
        let running = self.tools.running.as_ref().filter(|r| r.stops_runtime)?;
        let label = self.tools.holding()?;
        let values = [("tool", label), ("step", running.step.as_str())];
        Some(fill(&MESSAGES.updating, &values))
    }
}

/// Why EVY does not do what I ask, to tell me: only for a removal, which the app offers for no such
/// tool.
fn refused(action: ToolAction, view: &ToolView) -> Option<String> {
    if action != ToolAction::Remove {
        return None;
    }
    if view.in_use {
        return Some(fill(&MESSAGES.still_in_use, &[("tool", &view.label)]));
    }
    let program = view.program.as_ref()?;
    let evys = view.source == Some(Source::InstalledByEvy);
    let program = program.display().to_string();
    (!evys).then(|| fill(&MESSAGES.not_removed, &[("program", &program)]))
}

/// Whether there is something to do. What EVY uses, its own preparation installs.
fn possible(action: ToolAction, view: &ToolView) -> bool {
    match action {
        ToolAction::Install => view.program.is_none() && !view.in_use,
        ToolAction::Update => view.update == UpdateState::Available,
        ToolAction::Remove => view.program.is_some(),
    }
}

/// Updates the model server's tool. Its official installer needs the server stopped before, and
/// starts what it installed. Homebrew leaves the old one running, which then ends after it.
async fn update_server(
    manager: &ToolManager,
    model: &dyn ModelManager,
    wanted: &WantedUpdate,
    progress: &UpdateProgress,
    official: bool,
) -> Changed {
    let program = &wanted.current.program;
    model.pause(MESSAGES.beginning.clone()).await;
    if official && let Err(error) = model.end_servers(program).await {
        let label = manager.label(&wanted.current.tool);
        let message = FailedChange::not_updated(label, &error);
        return Changed {
            result: Err(FailedChange::new(error, message)),
            now: Vec::new(),
        };
    }
    let mut changed = manager.update(wanted, progress).await;
    if !official
        && changed.result.is_ok()
        && let Err(error) = model.end_servers(program).await
    {
        let message = format!("{error:#}");
        changed.result = Err(FailedChange::new(error, message));
    }
    changed
}
