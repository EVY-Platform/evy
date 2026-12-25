//! The tools of this computer as the engine knows them, and what is asked for and done with them.
//! [`super::tools`] does it.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use evy_contracts::installs::{ToolAction, ToolActivity, ToolView, UpdateState};
use evy_contracts::version;
use tokio::time::Instant;

use crate::deps::manager::{Changed, FailedChange, Looked, ToolManager, ToolUpdate};
use crate::deps::provider::{Resolved, UpdateWay};

pub(super) struct Tools {
    pub manager: Arc<ToolManager>,
    entries: Vec<Entry>,
    queue: VecDeque<Job>,
    pub running: Option<Running>,
    /// When the next check of EVY's own is due. `None`: there is no tool.
    pub check_at: Option<Instant>,
    /// Every tool was looked at once, so what is there is known.
    looked: bool,
}

/// One tool.
pub(super) struct Entry {
    looked: Option<Looked>,
    pub known: ToolUpdate,
    /// What to tell me of anything that failed but an update, which `known` has, or a check.
    pub failure: Option<String>,
    pub check_failure: Option<String>,
    /// I closed the password prompt of its update: EVY does not ask again by itself.
    pub declined: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Job {
    /// Only what is there.
    Look,
    /// Also the latest versions.
    Check,
    /// `asked`: by me, not after a check of EVY's own.
    Do {
        action: ToolAction,
        tool: usize,
        asked: bool,
    },
}

/// The job in hand. One runs at a time.
pub(super) struct Running {
    pub op: u64,
    pub job: Job,
    /// What it does now, for an install or an update.
    pub step: String,
    pub going_back: bool,
    /// The runtime is stopped for it.
    pub stops_runtime: bool,
    /// The model server is.
    pub stops_model: bool,
}

/// What a task tells of the job `op`.
pub(super) enum ToolMsg {
    Step {
        op: u64,
        step: String,
        going_back: bool,
    },
    Looked {
        op: u64,
        looked: Result<Vec<Looked>, String>,
        /// The latest version of each tool, when they were asked for.
        newest: Vec<(String, Result<String, String>)>,
    },
    Changed {
        op: u64,
        changed: Changed,
    },
}

impl Running {
    /// EVY takes no message while it runs.
    pub(super) fn holds_prompts(&self) -> bool {
        self.stops_runtime || self.stops_model
    }
}

impl Tools {
    /// The tools of `manager`, of which `known` was saved. EVY first checks at `first_check`.
    pub(super) fn new(
        manager: Arc<ToolManager>,
        known: &[ToolUpdate],
        first_check: Instant,
    ) -> Tools {
        let entries: Vec<Entry> = (manager.tools().iter())
            .map(|tool| Entry {
                looked: None,
                known: (known.iter().find(|known| known.tool == tool.name))
                    .cloned()
                    .unwrap_or_else(|| ToolUpdate {
                        tool: tool.name.clone(),
                        ..ToolUpdate::default()
                    }),
                failure: None,
                check_failure: None,
                declined: false,
            })
            .collect();
        let any = !entries.is_empty();
        Tools {
            manager,
            entries,
            queue: any.then_some(Job::Look).into_iter().collect(),
            running: None,
            check_at: any.then_some(first_check),
            looked: false,
        }
    }

    pub(super) fn entry(&mut self, tool: usize) -> &mut Entry {
        &mut self.entries[tool]
    }

    pub(super) fn label(&self, tool: usize) -> &str {
        &self.manager.tools()[tool].label
    }

    /// The tool whose update holds my messages back.
    pub(super) fn holding(&self) -> Option<&str> {
        let running = self.running.as_ref().filter(|r| r.holds_prompts())?;
        match running.job {
            Job::Do { tool, .. } => Some(self.label(tool)),
            Job::Look | Job::Check => None,
        }
    }

    pub(super) fn ask_check(&mut self) {
        if !self.entries.is_empty() {
            self.queue(Job::Check);
        }
    }

    /// I ask for `action` on the tool named `name`. Whether EVY can do it is decided as it begins.
    pub(super) fn ask(&mut self, name: &str, action: ToolAction) {
        let tool = self.manager.tools().iter().position(|t| t.name == name);
        if let Some(tool) = tool {
            self.queue(Job::Do {
                action,
                tool,
                asked: true,
            });
        }
    }

    pub(super) fn check_when_due(&mut self, now: Instant, every: Duration) {
        if self.check_at.is_some_and(|at| at <= now) {
            self.check_at = Some(now + every);
            self.queue(Job::Check);
        }
    }

    /// Mine replaces the same job of EVY's own, which may not try what I ask for.
    fn queue(&mut self, job: Job) {
        let runs = self.running.as_ref().is_some_and(|r| r.job.same(job));
        if runs {
            return;
        }
        match self.queue.iter_mut().find(|waiting| waiting.same(job)) {
            Some(Job::Do { asked, .. }) => *asked |= job.is_asked(),
            Some(_) => {}
            None => self.queue.push_back(job),
        }
    }

    /// Queues the updates that EVY makes by itself after a check that found `newer` versions, in the
    /// order of the tools: each after those it needs. A version whose update failed is not tried
    /// again.
    pub(super) fn queue_updates(&mut self, newer: &[bool]) {
        for (tool, newer) in newer.iter().enumerate() {
            if *newer && self.entries[tool].may_try() {
                self.queue(Job::Do {
                    action: ToolAction::Update,
                    tool,
                    asked: false,
                });
            }
        }
    }

    /// The first job that can begin, off the queue. `settled`: nothing is starting or stopping, so
    /// no tool is being installed. `idle`: nothing runs from a tool in the middle of its work.
    pub(super) fn next(&mut self, settled: bool, idle: bool) -> Option<Job> {
        if self.running.is_some() || !settled {
            return None;
        }
        let looked = self.looked;
        let can_begin = |job: &Job| match job {
            Job::Look | Job::Check => true,
            Job::Do { action, .. } => looked && (idle || *action != ToolAction::Update),
        };
        let at = self.queue.iter().position(can_begin)?;
        self.queue.remove(at)
    }

    /// What was found of some tools.
    pub(super) fn found(&mut self, looked: Vec<Looked>) {
        for looked in looked {
            let tools = self.manager.tools();
            if let Some(at) = tools.iter().position(|tool| tool.name == looked.tool) {
                self.entries[at].looked = Some(looked);
            }
        }
    }

    pub(super) fn all_looked_at(&mut self) {
        self.looked = true;
    }

    fn activity(&self, tool: usize) -> ToolActivity {
        let of_it = |job: Job| match job {
            Job::Look | Job::Check => true,
            Job::Do { tool: of, .. } => of == tool,
        };
        if let Some(running) = self.running.as_ref().filter(|r| of_it(r.job)) {
            let step = running.step.clone();
            return match running.job {
                Job::Look | Job::Check => ToolActivity::Checking,
                Job::Do { action, .. } => match action {
                    ToolAction::Install => ToolActivity::Installing { step },
                    ToolAction::Update if running.going_back => ToolActivity::GoingBack { step },
                    ToolAction::Update => ToolActivity::Updating { step },
                    ToolAction::Remove => ToolActivity::Removing,
                },
            };
        }
        match self.queue.iter().find(|job| of_it(**job)) {
            Some(Job::Do { .. }) => ToolActivity::Waiting,
            Some(Job::Look | Job::Check) if !self.looked => ToolActivity::Checking,
            _ => ToolActivity::Idle,
        }
    }

    /// The tool as the app sees it. `served` is the version its running server says it is of.
    pub(super) fn view(&self, tool: usize, in_use: bool, served: Option<&str>) -> ToolView {
        let managed = &self.manager.tools()[tool];
        let entry = &self.entries[tool];
        let program = entry.program();
        let version = served.or_else(|| program.and_then(|p| p.version.as_deref()));
        let update = entry.update(version);
        let activity = self.activity(tool);
        let mut actions = Vec::new();
        if self.looked && activity == ToolActivity::Idle {
            if program.is_none() && !in_use {
                actions.push(ToolAction::Install);
            }
            if update == UpdateState::Available {
                actions.push(ToolAction::Update);
            }
            if !in_use && entry.looked.as_ref().is_some_and(Looked::is_evys) {
                actions.push(ToolAction::Remove);
            }
        }
        ToolView {
            tool: managed.name.clone(),
            label: managed.label.clone(),
            purposes: managed.purposes.iter().map(|p| p.as_str()).collect(),
            program: program.map(|program| program.program.clone()),
            version: version.map(str::to_owned),
            source: program.map(|program| program.source),
            in_use,
            latest: entry.known.latest.clone(),
            checked_at_ms: entry.known.checked_at_ms,
            update,
            activity,
            failure: entry.shown_failure(),
            actions,
        }
    }
}

impl Entry {
    pub(super) fn program(&self) -> Option<&Resolved> {
        self.looked.as_ref()?.program.as_ref()
    }

    pub(super) fn way(&self) -> Option<&UpdateWay> {
        self.looked.as_ref()?.way.as_ref()
    }

    /// EVY may update it by itself to the latest version.
    pub(super) fn may_try(&self) -> bool {
        !self.declined
            && self.known.latest.is_some()
            && self.known.failed_version != self.known.latest
    }

    fn update(&self, version: Option<&str>) -> UpdateState {
        let compared = version
            .zip(self.known.latest.as_deref())
            .and_then(|(found, latest)| version::at_least(found, latest).ok());
        match (compared, self.way()) {
            (None, _) | (Some(false), None) => UpdateState::Unknown,
            (Some(true), _) => UpdateState::UpToDate,
            (Some(false), Some(UpdateWay::NotByEvy(reason))) => UpdateState::NotByEvy {
                reason: reason.clone(),
            },
            (Some(false), Some(UpdateWay::Official | UpdateWay::Homebrew)) => {
                UpdateState::Available
            }
        }
    }

    fn shown_failure(&self) -> Option<String> {
        let looked = self.looked.as_ref();
        (self.failure.clone())
            .or_else(|| looked.and_then(|looked| looked.failure.clone()))
            .or_else(|| self.known.failure.clone())
            .or_else(|| self.check_failure.clone())
    }

    /// The update to `latest` failed.
    pub(super) fn update_failed(&mut self, failed: &FailedChange, latest: &str) {
        if failed.closed {
            self.declined = true;
            self.failure = Some(failed.message.clone());
        } else {
            self.known.failed_version = Some(latest.to_owned());
            self.known.failure = Some(failed.message.clone());
        }
    }

    pub(super) fn updated(&mut self) {
        self.declined = false;
        self.known.failed_version = None;
        self.known.failure = None;
    }
}

impl Job {
    /// Whether doing one does the other.
    fn same(self, other: Job) -> bool {
        match (self, other) {
            (
                Job::Do { action, tool, .. },
                Job::Do {
                    action: other,
                    tool: of,
                    ..
                },
            ) => action == other && tool == of,
            _ => self == other,
        }
    }

    pub(super) fn is_asked(self) -> bool {
        matches!(self, Job::Do { asked: true, .. })
    }
}
