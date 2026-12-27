//! What becomes of an update that was made: it is pending until it is judged, with the version before it
//! kept ([`Pending`](crate::deps::provider::Pending)). [`Core::judge_updates`] is called after every input.
//!
//! The full check of an agent judges what that agent itself runs from, when it ran on the new version. A
//! check that fails is for the fixes of the agent ([`Core::to_put_back`]). An agent that is not in use is
//! tried ([`Core::try_agent`]): it starts beside the one in use, opens one session and ends again. What no
//! agent on this computer judges was judged by its own check.

use std::sync::Arc;

use anyhow::anyhow;
use evy_contracts::parts::PartId;
use evy_contracts::runtime_names::RuntimeKind;
use tokio::sync::mpsc;

use super::fixes_state::Stopper;
use super::health_state::Subject;
use super::messages_state::Saying;
use super::supervise::prepare;
use super::tools_state::{ChangeBy, Job, ToolMsg};
use super::updates_state::{Trial, Trying};
use super::{AfterStop, Core, Preparation, StartReason, TaskMsg};
use crate::channel;
use crate::config::Component;
use crate::config::parts::{self, Limit};
use crate::deps::manager::{Changed, ToolManager};
use crate::deps::provider::{Resolved, WentBack};
use crate::tools::ingress::Stamp;

impl Core {
    /// Settles every pending update that can be judged now.
    pub(super) fn judge_updates(&mut self) {
        let unjudged: Vec<usize> = (0..self.tools.all().len())
            .filter(|tool| self.tools.entry(*tool).unjudged().is_some())
            .collect();
        for &tool in &unjudged {
            let judges = self.judges_of(tool);
            if judges.is_empty() {
                // One that does not run was not found.
                let fails = self.tools.entry(tool).program().is_none();
                self.tools.settle(tool, fails.then_some(ChangeBy::Evy));
            } else if judges.contains(&self.kind)
                && self
                    .proved()
                    .is_some_and(|ran| self.is_pending_in(tool, ran))
            {
                self.tools.settle(tool, None);
            }
        }
        for kind in RuntimeKind::ALL {
            let judges = |tool: &usize| {
                let judges = self.judges_of(*tool);
                judges.contains(&kind) && !judges.contains(&self.kind)
            };
            let its: Vec<usize> = unjudged.iter().copied().filter(judges).collect();
            // What EVY runs on instead may not work either.
            let free = self.blocked_by_parts().is_none() || self.standing.is_for(kind);
            if !its.is_empty() && self.quiet() && free {
                self.tools.ask_try(kind, &its);
            }
        }
    }

    /// The tools that the agent `kind` itself runs from.
    pub(super) fn agent_tools(&self, kind: RuntimeKind) -> Vec<usize> {
        let its = |tool: &usize| self.tools.all()[*tool].judges.contains(&kind);
        (0..self.tools.all().len()).filter(its).collect()
    }

    /// The agents whose full check says whether an update of `tool` works: the one in use, and one that is
    /// on this computer. None is installed for it.
    fn judges_of(&self, tool: usize) -> Vec<RuntimeKind> {
        let there = |tool: &usize| self.tools.entry(*tool).program().is_some();
        let judges =
            |kind: &RuntimeKind| *kind == self.kind || self.agent_tools(*kind).iter().all(there);
        let its = self.tools.all()[tool].judges.iter().copied();
        its.filter(judges).collect()
    }

    /// The programs of the launch in use, once its hook attached.
    pub(super) fn proved(&self) -> Option<&[Resolved]> {
        let launched = self.launched.as_ref()?;
        let check = self.health.of(&Subject::Agent(launched.number))?;
        matches!(check.last, Some(Ok(()))).then_some(&launched.programs)
    }

    /// `ran` has the new version of the pending update of `tool`.
    fn is_pending_in(&self, tool: usize, ran: &[Resolved]) -> bool {
        let name = &self.tools.all()[tool].name;
        let pending = self.tools.entry(tool).pending();
        pending.is_some_and(|pending| {
            ran.iter().any(|program| {
                program.tool == *name && program.version.as_ref() == Some(&pending.version)
            })
        })
    }

    /// The tool the agent `kind` runs from whose pending update can be put back: of several, the one that
    /// needs the others. One that no agent is judged by is not at fault.
    pub(super) fn to_put_back(&self, kind: RuntimeKind) -> Option<usize> {
        let its = |tool: &usize| {
            let managed = &self.tools.all()[*tool];
            let its = managed.runtimes.contains(&kind) && !managed.judges.is_empty();
            its && self.tools.entry(*tool).pending().is_some()
        };
        (0..self.tools.all().len()).rfind(its)
    }

    pub(super) fn accept_update(&mut self, tool: usize, manager: &Arc<ToolManager>) {
        let Some(id) = self.tools.entry(tool).judged().map(str::to_owned) else {
            return;
        };
        let op = self.begin_tool_job(Job::Accept(tool), false, false);
        let (manager, name) = (manager.clone(), self.tools.all()[tool].name.clone());
        let accept = async move {
            let Changed { result, now } = manager.accept(&name, &id).await;
            Changed {
                result: result.map(|()| None),
                now,
            }
        };
        self.run_change(accept, move |changed| ToolMsg::Settled { op, changed });
    }

    /// Ends what runs from `tool`, and then puts its earlier version back.
    pub(super) fn begin_put_back(&mut self, tool: usize, by: ChangeBy) {
        let stops_runtime = self.tools.all()[tool].runtimes.contains(&self.kind);
        self.begin_tool_job(Job::PutBack(tool, by), stops_runtime, false);
        let line = format!("going back from the update of {}", self.tools.label(tool));
        self.log.info(Component::Engine, line);
        // Before anything changes: EVY can end before it knows how this ends.
        self.tools.entry_mut(tool).goes_back();
        self.save_known(tool);
        if stops_runtime {
            let conn = self.take_conn();
            self.stop(conn, self.kind, AfterStop::Update);
        } else {
            self.put_back(tool, None);
        }
    }

    /// Puts the earlier version of `tool` back, unless what runs from it could not be ended.
    pub(super) fn put_back(&mut self, tool: usize, failed: Option<anyhow::Error>) {
        if let Some(error) = failed {
            let message = format!("{error:#}");
            return self.on_settled(Changed::failed(error, message));
        }
        let (Some(op), Some(manager)) = (
            self.tools.running().map(|running| running.op),
            self.tools.manager.clone(),
        ) else {
            return;
        };
        let id = self
            .tools
            .entry(tool)
            .judged()
            .unwrap_or_default()
            .to_owned();
        let name = self.tools.all()[tool].name.clone();
        let progress = self.steps_of(op, true);
        let back = async move { manager.put_back(&name, &id, &progress).await };
        self.run_change(back, move |changed| ToolMsg::Settled { op, changed });
    }

    /// The pending update in hand is settled, or it could not be.
    pub(super) fn on_settled(&mut self, Changed { result, now }: Changed<Option<WentBack>>) {
        let Some(running) = self.tools.end() else {
            return;
        };
        let (tool, by) = match running.job {
            Job::PutBack(tool, by) => (tool, Some(by)),
            Job::Accept(tool) => (tool, None),
            _ => return,
        };
        self.found_tools(now);
        let label = self.tools.label(tool).to_owned();
        let entry = self.tools.entry_mut(tool);
        let fixes = by == Some(ChangeBy::Fix);
        let mut told = None;
        let result = match result {
            Ok(back) => {
                let line = if let Some(back) = back {
                    let text = back.message(&label);
                    entry.went_back(text.clone());
                    told = Some(text.clone());
                    text
                } else {
                    format!("the update of {label} is settled")
                };
                self.log.info(Component::Engine, line);
                Ok(())
            }
            Err(failed) => {
                let line = format!("{} ({:#})", failed.message, failed.error);
                self.log.error(Component::Engine, line);
                entry.failure = Some(failed.message.clone());
                Err(failed)
            }
        };
        self.save_known(tool);
        let name = self.tools.all()[tool].name.clone();
        if running.stops_runtime {
            match &result {
                // The fix goes on from there, or I stopped it and nothing is to start.
                Err(failed) if fixes => self.set_failed(failed.message.clone()),
                _ => self.launch(self.in_use(), StartReason::Manual, Preparation::Ensure),
            }
        }
        if fixes {
            if let Some(told) = told {
                self.fixes.note_did(&name, &told);
            }
            self.on_tool_installed(&name, result);
        } else if let Some(told) = told {
            self.say(Saying::news(name, told));
        }
    }

    /// Starts the agent `kind`, which is not in use, beside the one that is, to see whether it works.
    pub(super) fn try_agent(&mut self, kind: RuntimeKind) {
        if kind == self.kind {
            return;
        }
        let op = self.begin_tool_job(Job::Try(kind), false, false);
        let launch = self.next_op();
        let (attached, sessions) = mpsc::unbounded_channel();
        let stopper = Stopper::default();
        self.trial = Some(Trial {
            kind,
            launch,
            op,
            doing: None,
            heard_at: Some(self.clock.now()),
            stopper: stopper.clone(),
            attached,
        });
        self.log.info(
            Component::Engine,
            format!("trying {kind}, which is not in use"),
        );
        let settings = self.config.settings.clone();
        let part = parts::packaged()
            .iter()
            .find(|part| part.id == PartId::agent(kind));
        let trying = Trying {
            adapter: self.adapter(kind),
            checks: self.health.checks.clone(),
            endpoints: self.tool_server.issue_trial(launch),
            attached: sessions,
            log: self.log.clone(),
            clock: self.clock.clone(),
            limit: part.map_or_default(|part| Limit::total(&part.full.limit, &settings)),
            grace: settings.engine().stop_grace,
        };
        let (store, tasks) = (self.store.clone(), self.tasks_tx.clone());
        let work = async move {
            let (adapter, model) = (&*trying.adapter, settings.model());
            let prepared = prepare(adapter, Preparation::Ensure, model, &store, &tasks, op);
            let prepared = stopper.run(prepared).await;
            channel::tell(&tasks, TaskMsg::Prepared { op });
            let ran = match prepared.unwrap_or_else(|| Err(anyhow!(stopper.why()))) {
                Ok(()) => trying.run().await,
                Err(error) => Err(error),
            };
            let ran = ran.map_err(|error| format!("{error:#}"));
            TaskMsg::Tools(ToolMsg::Tried { op, ran })
        };
        self.spawn_task(work, move |panic| {
            TaskMsg::Tools(ToolMsg::Tried {
                op,
                ran: Err(panic),
            })
        });
    }

    /// Whether `stamp` is of the agent that is tried, whose hook attached from `session_id`.
    pub(super) fn attaches_trial(&self, stamp: Stamp, session_id: &str) -> bool {
        let Some(trial) = self.trial.as_ref().filter(|t| t.launch == stamp.launch) else {
            return false;
        };
        channel::tell(&trial.attached, session_id.to_owned());
        true
    }

    /// The agent that was tried ended. Its pending updates are settled: it works on `ran`, or does not.
    pub(super) fn on_tried(&mut self, ran: &Result<Vec<Resolved>, String>) {
        self.trial = None;
        self.tool_server.revoke_trial();
        let Some(Job::Try(kind)) = self.tools.end().map(|running| running.job) else {
            return;
        };
        let how = match ran {
            Ok(_) => format!("{kind} works"),
            Err(why) => format!("{kind} does not work: {why}"),
        };
        self.log.info(Component::Engine, how);
        if ran.is_ok() {
            self.health.failed_agents.remove(&kind);
        }
        for tool in self.agent_tools(kind) {
            if self.tools.entry(tool).pending().is_none() {
                continue;
            }
            match ran {
                Ok(ran) if self.is_pending_in(tool, ran) => self.tools.settle(tool, None),
                // It ran from another version, which says nothing about this one.
                Ok(_) => {}
                Err(_) => self.tools.settle(tool, Some(ChangeBy::Evy)),
            }
        }
        self.on_mine_tried(kind, ran);
    }
}
