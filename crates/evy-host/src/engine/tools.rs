//! Looks at the tools of this computer, checks for new versions, and installs, updates and removes
//! them, one job at a time ([`Tools`]).
//!
//! An update begins only while nothing else runs: no turn, no switch, no start. What runs from the
//! tool is stopped for it and started again after it, however it ended: the runtime through a stop and
//! a launch that prepares it again, the model server by its manager. The messages in line go first, and
//! one sent meanwhile waits, as in a switch.
//!
//! [`Tools`]: super::tools_state::Tools

use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow};
use evy_contracts::fill;
use evy_contracts::installs::{ToolAction, UpdateState};
use evy_contracts::messages::HoldReason;

use super::fixes_state::Stopper;
use super::tools_state::{Answer, Change, ChangeBy, Job, Running, ToolMsg, Uses};
use super::{AfterStop, Core, Preparation, Runtime, StartReason, TaskMsg};
use crate::api::model::ModelState;
use crate::channel;
use crate::config::Component;
use crate::deps::installs::MESSAGES;
use crate::deps::manager::{Changed, FailedChange, Looked, ToolManager, WantedUpdate};
use crate::deps::progress::ProgressSink;
use crate::deps::provider::{Resolved, Servers, UpdateProgress, UpdateWay};

impl Core {
    /// Begins the next job that can begin. Called after every input, so a job that waits for a turn,
    /// a switch or a start begins as soon as that ended.
    pub(super) fn start_tool_work(&mut self) {
        if self.closing.is_some() || self.stop.get().is_some() {
            return;
        }
        let Some(manager) = self.tools.manager.clone() else {
            return;
        };
        self.judge_updates();
        loop {
            // What a stopped installer left may still change a tool.
            let settled = self.settled() && !self.fixes.stopping();
            let idle = settled && self.turn.is_none() && self.switch.is_none();
            let Some(job) = self.tools.next(settled, idle, self.quiet()) else {
                return;
            };
            match job {
                Job::Look | Job::Check => self.look_at_tools(job, &manager),
                Job::Do(change) => self.answer_tool_change(change, &manager),
                Job::Accept(tool) => self.accept_update(tool, &manager),
                Job::PutBack(tool, by) => self.begin_put_back(tool, by),
                Job::Try(kind) => self.try_agent(kind),
            }
        }
    }

    /// Begins `change`, or says why EVY does not.
    fn answer_tool_change(&mut self, change: Change, manager: &Arc<ToolManager>) {
        let Change { action, tool, by } = change;
        let asked = change.asked();
        if asked {
            self.tools.entry_mut(tool).failure = None;
        }
        // What is in use is installed by its own preparation, unless that did not do.
        if by == ChangeBy::Fix {
            return self.begin_tool_change(change, manager);
        }
        match self.tools.answer(action, tool, &self.tool_uses()) {
            Answer::Does if asked || self.may_update(tool) => {
                self.begin_tool_change(change, manager);
            }
            Answer::Does | Answer::Nothing => {}
            Answer::Refuses(refused) => {
                self.log.info(Component::Engine, refused.clone());
                self.tools.entry_mut(tool).failure = Some(refused);
            }
        }
    }

    /// EVY may update `tool` by itself: its latest version did not fail, its update does not wait for me,
    /// and an agent that runs from it is in use, or is my own and EVY looks whether it can return to it.
    /// Nothing needs the new version of any other yet.
    pub(super) fn may_update(&self, tool: usize) -> bool {
        let managed = &self.tools.all()[tool];
        let used = managed.runtimes.is_empty()
            || managed.runtimes.contains(&self.kind)
            || self.returns_by(managed);
        let holds = self.folder.local.holds();
        let held = holds
            .iter()
            .any(|hold| hold.update && hold.tool == managed.name);
        used && !held && self.tools.entry(tool).is_untried()
    }

    /// Queues every update that is known, in the order of the tools, so each is made after those it needs.
    pub(super) fn queue_updates(&mut self) {
        let uses = self.tool_uses();
        for tool in 0..self.tools.all().len() {
            if self.tools.update_state(tool, &uses) == UpdateState::Available
                && self.may_update(tool)
            {
                self.tools.queue_update(tool);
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
        runtime && model && self.choosing.change.is_none()
    }

    pub(super) fn tool_uses(&self) -> Uses {
        let switch = self.switch.as_ref().map(|s| s.to);
        Uses {
            in_use: self.kind,
            runtimes: [Some(self.selected), Some(self.kind), switch],
            served: self.snap.model.version.clone(),
        }
    }

    /// Shows the tools as they are now.
    pub(super) fn show_tools(&mut self) {
        let uses = self.tool_uses();
        if let Some(views) = self.tools.new_views(uses) {
            self.snap.tools = views;
        }
    }

    pub(super) fn begin_tool_job(
        &mut self,
        job: Job,
        stops_runtime: bool,
        stops_model: bool,
    ) -> u64 {
        let op = self.next_op();
        self.tools.begin(Running {
            op,
            job,
            step: MESSAGES.beginning.clone(),
            going_back: false,
            stops_runtime,
            stops_model,
            stopper: Stopper::default(),
        });
        op
    }

    /// The first look puts back what an update that never ended left. Any later one only reads.
    fn look_at_tools(&mut self, job: Job, manager: &Arc<ToolManager>) {
        let op = self.begin_tool_job(job, false, false);
        let first = !self.tools.looked();
        let manager = manager.clone();
        let work = async move {
            let newest = async {
                match job {
                    Job::Check => manager.newest().await,
                    _ => Vec::new(),
                }
            };
            let look = async {
                if first {
                    manager.look().await
                } else {
                    manager.observe().await
                }
            };
            let (looked, newest) = tokio::join!(look, newest);
            let looked = looked.map_err(|e| format!("{e:#}"));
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

    fn begin_tool_change(&mut self, change: Change, manager: &Arc<ToolManager>) {
        let managed = &manager.tools()[change.tool];
        let updates = change.action == ToolAction::Update;
        let stops_runtime = updates && managed.runtimes.contains(&self.kind);
        let stops_model = updates && managed.serves_model;
        let op = self.begin_tool_job(Job::Do(change), stops_runtime, stops_model);
        let (name, label) = (managed.name.clone(), &managed.label);
        let line = match change.action {
            ToolAction::Install => format!("installing {label}"),
            ToolAction::Remove => format!("removing {label}"),
            ToolAction::Update => {
                let latest = self.tools.entry(change.tool).known.latest.as_deref();
                format!("updating {label} to {}", latest.unwrap_or_default())
            }
        };
        self.log.info(Component::Engine, line);
        let work = manager.clone();
        match change.action {
            ToolAction::Install => {
                let progress = self.steps_of(op, false);
                self.change_tool(op, async move { work.install(&name, &progress).await });
            }
            ToolAction::Remove => {
                self.change_tool(op, async move { work.remove(&name).await });
            }
            ToolAction::Update => {
                if stops_runtime {
                    let conn = self.take_conn();
                    self.stop(conn, self.kind, AfterStop::Update);
                } else {
                    self.update_tool();
                }
            }
        }
    }

    /// The runtime ended for the update in hand, or for the way back from one; `failed` says why it may not
    /// have.
    pub(super) fn on_stopped_for_update(&mut self, failed: Option<String>) {
        let failed = failed.map(|why| anyhow!("stopping {}: {why}", self.kind));
        let job = self.tools.running().map(|running| running.job);
        match (job, failed) {
            (Some(Job::PutBack(tool, _)), failed) => self.put_back(tool, failed),
            (_, None) => self.update_tool(),
            (_, Some(error)) => self.give_up_update(error),
        }
    }

    /// `error` kept the update in hand from beginning.
    fn give_up_update(&mut self, error: anyhow::Error) {
        if let Some(Job::Do(change)) = self.tools.running().map(|running| running.job) {
            let label = self.tools.label(change.tool);
            self.on_tool_changed(Changed::not_updated(label, error));
        }
    }

    /// Makes the update in hand, while nothing runs from its tool but the model server.
    fn update_tool(&mut self) {
        let (Some(running), Some(manager)) = (self.tools.running(), self.tools.manager.clone())
        else {
            return;
        };
        let (op, stops_model) = (running.op, running.stops_model);
        let Job::Do(Change { tool, .. }) = running.job else {
            return;
        };
        let entry = self.tools.entry(tool);
        let (Some(program), Some(latest)) = (entry.program(), entry.known.latest.clone()) else {
            return self.give_up_update(anyhow!("it is not known what to update"));
        };
        let uses = self.tool_uses();
        let wanted = WantedUpdate {
            current: Resolved {
                // Only the server itself says it, and the update may need it to go back.
                version: self.tools.version(tool, &uses).map(str::to_owned),
                ..program.clone()
            },
            latest,
        };
        let servers = entry.way().and_then(UpdateWay::servers);
        let progress = UpdateProgress {
            updating: self.steps_of(op, false),
            going_back: self.steps_of(op, true),
        };
        let model = stops_model.then(|| self.model.clone());
        let label = self.tools.label(tool).to_owned();
        self.change_tool(op, async move {
            let Some(model) = model else {
                return manager.update(&wanted, &progress).await;
            };
            model.pause(MESSAGES.beginning.clone()).await;
            let program = &wanted.current.program;
            if servers == Some(Servers::EndBefore)
                && let Err(error) = model.end_servers(program).await
            {
                return Changed::not_updated(&label, error);
            }
            let mut changed = manager.update(&wanted, &progress).await;
            if servers == Some(Servers::EndAfter)
                && changed.result.is_ok()
                && let Err(error) = model.end_servers(program).await
            {
                let message = format!("{error:#}");
                changed.result = Err(FailedChange::new(error, message));
            }
            changed
        });
    }

    pub(super) fn steps_of(&self, op: u64, going_back: bool) -> ProgressSink {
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
        self.run_change(change, move |changed| ToolMsg::Changed { op, changed });
    }

    /// Makes `change` for the job in hand, whose stopper ends it.
    pub(super) fn run_change<T: Send + 'static>(
        &mut self,
        change: impl Future<Output = Changed<T>> + Send + 'static,
        told: impl Fn(Changed<T>) -> ToolMsg + Clone + Send + 'static,
    ) {
        let done = move |changed| TaskMsg::Tools(told(changed));
        let panicked = done.clone();
        let stopper = self.tools.running().map(|running| running.stopper.clone());
        let stopper = stopper.unwrap_or_default();
        let change = async move {
            let changed = stopper.run(change).await;
            changed.unwrap_or_else(|| {
                let why = stopper.why();
                Changed::failed(anyhow!(why.clone()), why)
            })
        };
        let change = async move {
            let changed = change.await;
            done(changed)
        };
        self.spawn_task(change, move |panic| {
            panicked(Changed::failed(anyhow!(panic.clone()), panic))
        });
    }

    pub(super) fn on_tools(&mut self, msg: ToolMsg) {
        let op = msg.op();
        if self.tools.running().is_none_or(|running| running.op != op) {
            return;
        }
        match msg {
            ToolMsg::Step {
                step, going_back, ..
            } => {
                self.log.info(Component::Engine, step.clone());
                if let Some(running) = self.tools.running_mut() {
                    running.step.clone_from(&step);
                    running.going_back = going_back;
                    if running.stops_model {
                        self.model.show_update(step.clone());
                    }
                    if let Some(tool) = running.fixes() {
                        let tool = self.tools.all()[tool].name.clone();
                        self.hear_tool(&tool, step);
                    }
                }
            }
            ToolMsg::Looked { looked, newest, .. } => {
                self.tools.end();
                self.on_tools_looked_at(looked, newest);
            }
            ToolMsg::Changed { changed, .. } => self.on_tool_changed(changed),
            ToolMsg::Settled { changed, .. } => self.on_settled(changed),
            ToolMsg::Tried { ran, .. } => self.on_tried(&ran),
        }
    }

    fn on_tools_looked_at(
        &mut self,
        looked: Result<Vec<Looked>, String>,
        newest: Vec<Result<String, String>>,
    ) {
        match looked {
            Ok(looked) => self.found_tools(looked),
            Err(e) => {
                let why = format!("looking at the installed tools: {e}");
                self.log.error(Component::Engine, why.clone());
                // Nothing is installed before every tool was looked at.
                self.no_library(why);
            }
        }
        if newest.is_empty() {
            return;
        }
        self.tools.judge_again();
        let now = self.clock.now_ms();
        let mut checked = Vec::new();
        for (tool, newest) in newest.into_iter().enumerate() {
            let entry = self.tools.entry_mut(tool);
            match newest {
                Ok(latest) => {
                    entry.known.latest = Some(latest);
                    entry.known.checked_at_ms = Some(now);
                    entry.check_failure = None;
                    checked.push(entry.known.clone());
                }
                Err(message) => {
                    self.log.warn(Component::Engine, message.clone());
                    entry.check_failure = Some(message);
                }
            }
        }
        self.standing.look_again();
        self.queue_updates();
        self.tools_saved(self.store.save_tool_updates(&checked));
    }

    /// Saves where the tools are, and shows it. A server that was found keeps the version it said. One
    /// whose place cannot be saved has failed.
    pub(super) fn found_tools(&mut self, mut looked: Vec<Looked>) {
        for looked in &mut looked {
            let Some(found) = looked.program.clone() else {
                continue;
            };
            let saved = self.store.remember_program(found);
            match saved.with_context(|| format!("saving where {} is", looked.tool)) {
                Ok(saved) => looked.program = Some(saved),
                Err(e) => {
                    self.chat_store_said(Component::Engine, &e);
                    looked.failure = Some(format!("{e:#}"));
                }
            }
        }
        self.tools.found(looked);
        self.note_browser_server();
        self.note_mine_changed();
    }

    /// Saves what is known of the updates of `tool`.
    pub(super) fn save_known(&self, tool: usize) {
        let known = self.tools.entry(tool).known.clone();
        self.tools_saved(self.store.save_tool_updates(&[known]));
    }

    pub(super) fn tools_saved(&self, saved: Result<()>) {
        if let Err(e) = saved.context("saving what is known of the tools") {
            self.chat_store_said(Component::Engine, &e);
        }
    }

    /// The change in hand ended: what was stopped for it starts again.
    fn on_tool_changed(&mut self, Changed { result, now }: Changed) {
        let Some(running) = self.tools.end() else {
            return;
        };
        let Job::Do(change) = running.job else {
            return;
        };
        let Change { action, tool, .. } = change;
        let label = self.tools.label(tool).to_owned();
        let latest = self.tools.entry(tool).known.latest.clone();
        if action == ToolAction::Remove && result.is_ok() {
            let name = self.tools.all()[tool].name.clone();
            self.tools_saved(self.store.forget_program(&name));
        }
        self.found_tools(now);
        let entry = self.tools.entry_mut(tool);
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
            self.save_known(tool);
        }
        if running.stops_model {
            self.model.resume();
        }
        if running.stops_runtime {
            self.launch(self.in_use(), StartReason::Manual, Preparation::Ensure);
        }
        self.tool_change_ended(change, result);
    }

    /// Tells the fix that asked for `change` how it ended, and me what only I can let go on.
    fn tool_change_ended(&mut self, change: Change, result: Result<(), FailedChange>) {
        let name = self.tools.all()[change.tool].name.clone();
        if change.by == ChangeBy::Fix {
            // One that was stopped may have changed something, and did not look.
            self.tools.ask_look();
            self.on_checker_installed(&name, result.as_ref().copied());
            return self.on_tool_installed(&name, result);
        }
        if change.action == ToolAction::Install && result.is_ok() {
            self.look_at_held(&name);
        }
        if change.action != ToolAction::Update {
            return;
        }
        match result.map_err(|failed| failed.held.filter(HoldReason::lasts)) {
            Ok(()) => self.release_update(&name),
            Err(Some(reason)) => self.hold_update(&name, reason),
            Err(None) => {}
        }
    }

    /// The step the runtime's status shows while it is stopped for an update.
    pub(super) fn update_step(&self) -> Option<String> {
        let running = self.tools.running().filter(|r| r.stops_runtime)?;
        let label = self.tools.holding()?;
        let values = [("tool", label), ("step", running.step.as_str())];
        Some(fill(&MESSAGES.updating, &values))
    }
}
