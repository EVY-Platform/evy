//! The tools of this computer as the engine knows them, and what is asked for and done with them.
//! [`super::tools`] does it.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use evy_contracts::installs::{Source, ToolAction, ToolActivity, ToolView, UpdateState};
use evy_contracts::messages::HoldReason;
use evy_contracts::runtime_names::RuntimeKind;
use evy_contracts::{fill, version};
use tokio::time::Instant;

use super::fixes_state::Stopper;
use crate::deps::Purpose;
use crate::deps::installs::MESSAGES;
use crate::deps::manager::{Changed, FailedChange, Looked, ManagedTool, ToolManager, ToolUpdate};
use crate::deps::provider::{Pending, Resolved, UpdateWay, WentBack};

pub(super) struct Tools {
    /// `None`: this host manages no tools.
    pub manager: Option<Arc<ToolManager>>,
    entries: Vec<Entry>,
    queue: VecDeque<Job>,
    running: Option<Running>,
    /// When the next check of EVY's own is due. `None`: there is no tool.
    pub check_at: Option<Instant>,
    /// What the views were last made for. `None`: something changed here since.
    shown: Option<Uses>,
}

/// What the engine does with the tools: all that their views depend on besides [`Tools`] itself.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Uses {
    /// EVY updates by itself only what this one needs.
    pub in_use: RuntimeKind,
    /// The runtimes that run, start or were chosen.
    pub runtimes: [Option<RuntimeKind>; 3],
    /// The version the model server says it is of.
    pub served: Option<String>,
}

/// One tool.
pub(super) struct Entry {
    looked: Option<Looked>,
    pub known: ToolUpdate,
    /// What to tell me of anything that failed but an update, which `known` has, or a check.
    pub failure: Option<String>,
    pub check_failure: Option<String>,
    /// The pending update that was judged last, or whose agent was tried for it.
    judged: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Job {
    /// Only what is there.
    Look,
    /// Also the latest versions.
    Check,
    Do(Change),
    /// Settles the update of this tool that was judged last: it works.
    Accept(usize),
    /// It does not, so the version before it is put back, for this one.
    PutBack(usize, ChangeBy),
    /// Tries this agent, which is not in use, beside the one that is.
    Try(RuntimeKind),
}

/// Something to do with one tool.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Change {
    pub action: ToolAction,
    pub tool: usize,
    pub by: ChangeBy,
}

/// Who asks for a [`Change`]. A later one takes the place of an earlier one in the queue.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum ChangeBy {
    /// EVY, after a check of its own.
    Evy,
    Me,
    /// The fix of a part, which is told how it ended.
    Fix,
}

impl Change {
    /// Not after a check of EVY's own.
    pub(super) fn asked(self) -> bool {
        self.by != ChangeBy::Evy
    }
}

/// What EVY says to a [`Change`].
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Answer {
    Does,
    /// There is nothing to do. What EVY uses, its own preparation installs.
    Nothing,
    /// To tell me: only for a removal, which the app offers for no such tool.
    Refuses(String),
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
    pub stopper: Stopper,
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
        /// The latest version of each tool, in their order, when they were asked for.
        newest: Vec<Result<String, String>>,
    },
    Changed {
        op: u64,
        changed: Changed,
    },
    /// The update of a tool is accepted (`None`) or its earlier version is back.
    Settled {
        op: u64,
        changed: Changed<Option<WentBack>>,
    },
    /// The programs the agent that was tried ran from, or why it does not work.
    Tried {
        op: u64,
        ran: Result<Vec<Resolved>, String>,
    },
}

impl ToolMsg {
    pub(super) fn op(&self) -> u64 {
        match self {
            ToolMsg::Step { op, .. }
            | ToolMsg::Looked { op, .. }
            | ToolMsg::Changed { op, .. }
            | ToolMsg::Settled { op, .. }
            | ToolMsg::Tried { op, .. } => *op,
        }
    }
}

impl Running {
    /// The tool it changes for a fix.
    pub(super) fn fixes(&self) -> Option<usize> {
        self.job.fixes()
    }

    /// EVY takes no message while it runs.
    pub(super) fn holds_prompts(&self) -> bool {
        self.stops_runtime || self.stops_model
    }
}

impl Tools {
    /// The tools of `manager`, of which `known` was saved. EVY first checks at `first_check`.
    pub(super) fn new(
        manager: Option<Arc<ToolManager>>,
        known: &[ToolUpdate],
        first_check: Instant,
    ) -> Tools {
        let tools = manager.as_deref().map_or_default(ToolManager::tools);
        let entries: Vec<Entry> = (tools.iter())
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
                judged: None,
            })
            .collect();
        let any = !entries.is_empty();
        Tools {
            manager,
            entries,
            queue: any.then_some(Job::Look).into_iter().collect(),
            running: None,
            check_at: any.then_some(first_check),
            shown: None,
        }
    }

    /// One of them is changed now, or is about to be for a fix.
    pub(super) fn changes_one(&self) -> bool {
        let running = self.running.as_ref().map(|running| running.job);
        let for_a_fix = |job: &&Job| matches!(job, Job::Do(change) if change.by == ChangeBy::Fix);
        matches!(running, Some(Job::Do(_))) || self.queue.iter().any(|job| for_a_fix(&job))
    }

    /// `next` in place of these. What I asked for and is still to be done, `next` does.
    pub(super) fn follow(&mut self, mut next: Tools) {
        for job in &self.queue {
            if let Job::Do(change) = job
                && change.by == ChangeBy::Me
            {
                next.ask(&self.all()[change.tool].name, change.action);
            }
        }
        *self = next;
    }

    pub(super) fn all(&self) -> &[ManagedTool] {
        (self.manager.as_deref()).map_or_default(ToolManager::tools)
    }

    pub(super) fn entry(&self, tool: usize) -> &Entry {
        &self.entries[tool]
    }

    pub(super) fn entry_mut(&mut self, tool: usize) -> &mut Entry {
        self.shown = None;
        &mut self.entries[tool]
    }

    pub(super) fn running(&self) -> Option<&Running> {
        self.running.as_ref()
    }

    pub(super) fn running_mut(&mut self) -> Option<&mut Running> {
        self.shown = None;
        self.running.as_mut()
    }

    pub(super) fn begin(&mut self, running: Running) {
        self.shown = None;
        self.running = Some(running);
    }

    pub(super) fn end(&mut self) -> Option<Running> {
        self.shown = None;
        self.running.take()
    }

    /// Why the last look at a tool among `which` failed. What else failed for a tool leaves the copy
    /// that is there as it was.
    pub(super) fn look_failure(&self, which: impl Fn(&ManagedTool) -> bool) -> Option<&str> {
        let tools = self.all().iter().zip(&self.entries);
        (tools.filter(|(tool, _)| which(tool)))
            .find_map(|(_, entry)| entry.looked.as_ref()?.failure.as_deref())
    }

    /// Where the model server's own program was found.
    pub(super) fn server_program(&self) -> Option<&Resolved> {
        let mut tools = self.all().iter().zip(&self.entries);
        // It comes after what it needs.
        (tools.rfind(|(tool, _)| tool.serves_model)).and_then(|(_, entry)| entry.program())
    }

    pub(super) fn label(&self, tool: usize) -> &str {
        &self.all()[tool].label
    }

    /// Every tool was looked at once, so what is there is known.
    pub(super) fn looked(&self) -> bool {
        self.entries.iter().all(|entry| entry.looked.is_some())
    }

    /// Not every tool was looked at once, and they are about to be: an update of one can be pending.
    pub(super) fn is_first_look_due(&self) -> bool {
        !self.looked() && self.is_look_due()
    }

    /// They are looked at, or are about to be.
    pub(super) fn is_look_due(&self) -> bool {
        let running = self.running.iter().map(|running| &running.job);
        let mut jobs = running.chain(&self.queue);
        jobs.any(|job| matches!(job, Job::Look | Job::Check))
    }

    /// The tool whose update holds my messages back.
    pub(super) fn holding(&self) -> Option<&str> {
        let running = self.running.as_ref().filter(|r| r.holds_prompts())?;
        match running.job {
            Job::Do(Change { tool, .. }) | Job::Accept(tool) | Job::PutBack(tool, _) => {
                Some(self.label(tool))
            }
            Job::Look | Job::Check | Job::Try(_) => None,
        }
    }

    pub(super) fn ask_check(&mut self) {
        self.ask_of_all(Job::Check);
    }

    pub(super) fn ask_look(&mut self) {
        self.ask_of_all(Job::Look);
    }

    fn ask_of_all(&mut self, job: Job) {
        if !self.entries.is_empty() {
            self.queue(job);
        }
    }

    /// I ask for `action` on the tool named `name`. Whether EVY can do it is decided as it begins.
    pub(super) fn ask(&mut self, name: &str, action: ToolAction) {
        let tool = self.all().iter().position(|t| t.name == name);
        if let Some(tool) = tool {
            self.queue(Job::Do(Change {
                action,
                tool,
                by: ChangeBy::Me,
            }));
        }
    }

    /// Queues the install of the tool named `name` for a fix. Whether there is such a tool.
    pub(super) fn ask_for_fix(&mut self, name: &str) -> bool {
        let Some(tool) = self.all().iter().position(|t| t.name == name) else {
            return false;
        };
        self.queue(Job::Do(Change {
            action: ToolAction::Install,
            tool,
            by: ChangeBy::Fix,
        }));
        true
    }

    /// Ends the change of the tool named `name` for a fix, for `why`. The one that waits is off the
    /// queue at once: then there is nothing that ends later, and it returns `None`.
    pub(super) fn end_for_fix(&mut self, name: &str, why: String) -> Option<Stopper> {
        let tool = self.all().iter().position(|t| t.name == name);
        let is_it = |job: Job| job.fixes().is_some_and(|its| Some(its) == tool);
        self.shown = None;
        self.queue.retain(|job| !is_it(*job));
        let running = self.running.as_ref().filter(|r| is_it(r.job))?;
        running.stopper.stop(why);
        Some(running.stopper.clone())
    }

    /// The pending update of `tool` is judged: it is accepted (`None`), or put back for this one.
    pub(super) fn settle(&mut self, tool: usize, put_back_by: Option<ChangeBy>) {
        self.judge(tool);
        self.queue(put_back_by.map_or(Job::Accept(tool), |by| Job::PutBack(tool, by)));
    }

    fn judge(&mut self, tool: usize) {
        let entry = &mut self.entries[tool];
        entry.judged = entry.pending().map(|pending| pending.id.clone());
    }

    /// The agent `kind` is tried for the pending updates of `tools`.
    pub(super) fn ask_try(&mut self, kind: RuntimeKind, tools: &[usize]) {
        for tool in tools {
            self.judge(*tool);
        }
        self.queue(Job::Try(kind));
    }

    /// A pending update that could not be settled can be judged again. One that waits to be settled is
    /// judged.
    pub(super) fn judge_again(&mut self) {
        for (tool, entry) in self.entries.iter_mut().enumerate() {
            let settles =
                |job: &Job| matches!(job, Job::Accept(of) | Job::PutBack(of, _) if *of == tool);
            if !self.queue.iter().any(settles) {
                entry.judged = None;
            }
        }
    }

    pub(super) fn check_when_due(&mut self, now: Instant, every: Duration) {
        if self.check_at.is_some_and(|at| at <= now) {
            self.check_at = Some(now + every);
            self.queue(Job::Check);
        }
    }

    /// `job` joins the same one that runs or waits. Mine replaces EVY's own, which may not try what I ask
    /// for, and that of a fix has to tell it how it ended.
    fn queue(&mut self, job: Job) {
        self.shown = None;
        let running = self.running.iter_mut().map(|running| &mut running.job);
        let mut all = running.chain(&mut self.queue);
        match all.find(|other| other.same(job)) {
            Some(Job::Do(Change { by, .. }) | Job::PutBack(_, by)) => {
                *by = (*by).max(job.asked_by());
            }
            Some(_) => {}
            None => self.queue.push_back(job),
        }
    }

    /// Queues the update that EVY makes by itself after a check found a newer version of `tool`.
    pub(super) fn queue_update(&mut self, tool: usize) {
        self.queue(Job::Do(Change {
            action: ToolAction::Update,
            tool,
            by: ChangeBy::Evy,
        }));
    }

    /// The first job that can begin, off the queue. `settled`: nothing is starting or stopping, so
    /// no tool is being installed. `idle`: nothing runs from a tool in the middle of its work. `quiet`:
    /// nothing waits either ([`Core::quiet`](super::Core::quiet)).
    pub(super) fn next(&mut self, settled: bool, idle: bool, quiet: bool) -> Option<Job> {
        if self.running.is_some() {
            return None;
        }
        let looked = self.looked();
        // Whatever it updates, the next one waits until this one is judged.
        let unjudged = self.entries.iter().any(|entry| entry.pending().is_some());
        let can_begin = |job: &Job| match job {
            Job::Look | Job::Check => settled,
            Job::Accept(_) | Job::PutBack(_, ChangeBy::Fix) => looked,
            Job::PutBack(..) | Job::Try(_) => settled && looked && idle && quiet,
            // The manager makes it wait for an installer that runs.
            Job::Do(change) if change.by == ChangeBy::Fix => looked,
            Job::Do(change) if change.action != ToolAction::Update => settled && looked,
            Job::Do(change) => settled && looked && idle && !unjudged && (quiet || change.asked()),
        };
        let at = self.queue.iter().position(can_begin)?;
        self.shown = None;
        self.queue.remove(at)
    }

    /// What was found of some tools.
    pub(super) fn found(&mut self, looked: Vec<Looked>) {
        for looked in looked {
            let at = self.all().iter().position(|tool| tool.name == looked.tool);
            if let Some(at) = at {
                self.entry_mut(at).looked = Some(looked);
            }
        }
    }

    /// EVY uses it now, or something it uses needs it.
    fn in_use(&self, tool: usize, uses: &Uses) -> bool {
        let tool = &self.all()[tool];
        let runs = |kind: &RuntimeKind| uses.runtimes.contains(&Some(*kind));
        // Every step needs it, whatever runs.
        let checks_steps = tool.purposes.contains(&Purpose::StepChecker);
        checks_steps || tool.serves_model || tool.runtimes.iter().any(runs)
    }

    /// The version that is there: what its running server says, for the model server.
    pub(super) fn version<'a>(&'a self, tool: usize, uses: &'a Uses) -> Option<&'a str> {
        let served = uses.served.as_deref();
        let program = self.entries[tool].program();
        (served.filter(|_| self.all()[tool].serves_model))
            .or_else(|| program.and_then(|p| p.version.as_deref()))
    }

    pub(super) fn update_state(&self, tool: usize, uses: &Uses) -> UpdateState {
        let entry = &self.entries[tool];
        let found = |program: &Resolved| program.source == Source::Found;
        if self.all()[tool].serves_model && entry.program().is_some_and(found) {
            return UpdateState::Mine;
        }
        entry.update(self.version(tool, uses))
    }

    /// Whether EVY does `action` with `tool`, once nothing else is done with it.
    pub(super) fn answer(&self, action: ToolAction, tool: usize, uses: &Uses) -> Answer {
        let entry = &self.entries[tool];
        let does = match action {
            ToolAction::Install => entry.program().is_none() && !self.in_use(tool, uses),
            ToolAction::Update => self.update_state(tool, uses) == UpdateState::Available,
            ToolAction::Remove if self.in_use(tool, uses) => {
                let label = self.label(tool);
                return Answer::Refuses(fill(&MESSAGES.still_in_use, &[("tool", label)]));
            }
            ToolAction::Remove => match entry.program() {
                Some(program) if program.source != Source::InstalledByEvy => {
                    let program = program.program.display().to_string();
                    let refused = fill(&MESSAGES.not_removed, &[("program", &program)]);
                    return Answer::Refuses(refused);
                }
                program => program.is_some(),
            },
        };
        if does { Answer::Does } else { Answer::Nothing }
    }

    /// The views, unless those made last still say what is so.
    pub(super) fn new_views(&mut self, uses: Uses) -> Option<Vec<ToolView>> {
        if self.shown.as_ref() == Some(&uses) {
            return None;
        }
        let looked = self.looked();
        let tools = 0..self.entries.len();
        let views = (tools.map(|tool| self.view(tool, &uses, looked))).collect();
        self.shown = Some(uses);
        Some(views)
    }

    /// `looked`: [`Self::looked`].
    fn activity(&self, tool: usize, looked: bool) -> ToolActivity {
        let of_it = |job: Job| match job {
            Job::Look | Job::Check => true,
            Job::Do(change) => change.tool == tool,
            Job::PutBack(of, _) => of == tool,
            // Its version stays as it is.
            Job::Accept(_) | Job::Try(_) => false,
        };
        if let Some(running) = self.running.as_ref().filter(|r| of_it(r.job)) {
            let step = running.step.clone();
            return match running.job {
                Job::Look | Job::Check | Job::Accept(_) | Job::Try(_) => ToolActivity::Checking,
                Job::PutBack(..) => ToolActivity::GoingBack { step },
                Job::Do(change) => match change.action {
                    ToolAction::Install => ToolActivity::Installing { step },
                    ToolAction::Update if running.going_back => ToolActivity::GoingBack { step },
                    ToolAction::Update => ToolActivity::Updating { step },
                    ToolAction::Remove => ToolActivity::Removing,
                },
            };
        }
        match self.queue.iter().find(|job| of_it(**job)) {
            Some(Job::Do(_) | Job::PutBack(..)) => ToolActivity::Waiting,
            Some(Job::Look | Job::Check) if !looked => ToolActivity::Checking,
            _ => ToolActivity::Idle,
        }
    }

    /// The tool as the app sees it.
    fn view(&self, tool: usize, uses: &Uses, looked: bool) -> ToolView {
        let managed = &self.all()[tool];
        let entry = &self.entries[tool];
        let program = entry.program();
        let activity = self.activity(tool, looked);
        let mut actions = Vec::new();
        if looked && activity == ToolActivity::Idle {
            actions = [ToolAction::Install, ToolAction::Update, ToolAction::Remove].into();
            actions.retain(|action| self.answer(*action, tool, uses) == Answer::Does);
        }
        let update = self.update_state(tool, uses);
        let waits = update == UpdateState::Available && !managed.runtimes.contains(&uses.in_use);
        ToolView {
            tool: managed.name.clone(),
            label: managed.label.clone(),
            purposes: managed.purposes.iter().map(|p| p.as_str()).collect(),
            program: program.map(|program| program.program.clone()),
            version: self.version(tool, uses).map(str::to_owned),
            source: program.map(|program| program.source),
            latest: entry.known.latest.clone(),
            checked_at_ms: entry.known.checked_at_ms,
            update,
            waits_for: (managed.runtimes.first().copied()).filter(|_| waits),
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

    /// Its update that is not judged yet.
    pub(super) fn pending(&self) -> Option<&Pending> {
        self.looked.as_ref()?.pending.as_ref()
    }

    /// Its pending update, when nothing was done about that one yet.
    pub(super) fn unjudged(&self) -> Option<&Pending> {
        (self.pending()).filter(|pending| self.judged.as_ref() != Some(&pending.id))
    }

    /// The pending update that is judged, until its settling is over.
    pub(super) fn judged(&self) -> Option<&str> {
        self.judged.as_deref()
    }

    /// The latest version is known, and its update did not fail.
    pub(super) fn is_untried(&self) -> bool {
        self.known.latest.is_some() && self.known.failed_version != self.known.latest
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
            (Some(false), Some(UpdateWay::Official(_) | UpdateWay::Homebrew(_))) => {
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
        if failed.held.as_ref().is_some_and(HoldReason::lasts) {
            self.failure = Some(failed.message.clone());
        } else {
            self.known.failed_version = Some(latest.to_owned());
            self.known.failure = Some(failed.message.clone());
        }
    }

    /// EVY goes back from the version of its pending update, and does not bring it again by itself.
    pub(super) fn goes_back(&mut self) {
        let version = self.pending().map(|pending| pending.version.clone());
        self.known.failed_version = version.or(self.known.failed_version.take());
        self.known.failure = None;
    }

    /// EVY went back, for which `told` is what I read.
    pub(super) fn went_back(&mut self, told: String) {
        self.known.failure = Some(told);
    }

    pub(super) fn updated(&mut self) {
        self.known.failed_version = None;
        self.known.failure = None;
    }
}

impl Job {
    /// Whether doing one does the other.
    fn same(self, other: Job) -> bool {
        match (self, other) {
            (Job::Do(one), Job::Do(other)) => one.action == other.action && one.tool == other.tool,
            (Job::PutBack(one, _), Job::PutBack(other, _)) => one == other,
            _ => self == other,
        }
    }

    fn asked_by(self) -> ChangeBy {
        match self {
            Job::Do(change) => change.by,
            Job::PutBack(_, by) => by,
            Job::Look | Job::Check | Job::Accept(_) | Job::Try(_) => ChangeBy::Evy,
        }
    }

    /// The tool it changes for a fix.
    fn fixes(self) -> Option<usize> {
        match self {
            Job::Do(Change { tool, .. }) | Job::PutBack(tool, _) => {
                (self.asked_by() == ChangeBy::Fix).then_some(tool)
            }
            Job::Look | Job::Check | Job::Accept(_) | Job::Try(_) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::deps::fake::FakeTool;

    fn running(job: Job) -> Running {
        Running {
            op: 0,
            job,
            step: String::new(),
            going_back: false,
            stops_runtime: false,
            stops_model: false,
            stopper: Stopper::default(),
        }
    }

    #[test]
    fn a_tool_offers_what_can_be_done_once_all_were_looked_at_and_none_is_checked() {
        let dir = tempfile::tempdir().unwrap();
        let manager = FakeTool::manager(dir.path(), &[FakeTool::new("hermes")]).unwrap();
        let mut tools = Tools::new(Some(Arc::new(manager)), &[], Instant::now());
        let shown = |tools: &mut Tools| {
            let uses = Uses {
                in_use: RuntimeKind::Pi,
                runtimes: [None; 3],
                served: None,
            };
            let view = tools.new_views(uses).unwrap().remove(0);
            (view.activity, view.actions)
        };
        // Nothing is known of it before the first look, which waits and then runs.
        assert_eq!(shown(&mut tools), (ToolActivity::Checking, vec![]));
        assert_eq!(tools.next(true, true, true), Some(Job::Look));
        tools.begin(running(Job::Look));
        assert_eq!(shown(&mut tools), (ToolActivity::Checking, vec![]));
        tools.found(vec![Looked {
            tool: "hermes".to_owned(),
            program: Some(Resolved {
                tool: "hermes".to_owned(),
                program: PathBuf::from("/hermes"),
                version: Some("1.0.0".to_owned()),
                source: Source::InstalledByEvy,
            }),
            way: None,
            pending: None,
            failure: None,
        }]);
        tools.end();
        let idle = (ToolActivity::Idle, vec![ToolAction::Remove]);
        assert_eq!(shown(&mut tools), idle);
        // A check that waits takes nothing away, and one that runs does.
        tools.ask_check();
        assert_eq!(shown(&mut tools), idle);
        assert_eq!(tools.next(true, true, true), Some(Job::Check));
        tools.begin(running(Job::Check));
        assert_eq!(shown(&mut tools), (ToolActivity::Checking, vec![]));
    }

    /// Every step needs it, so only EVY itself brings it or takes it away.
    #[test]
    fn the_library_of_the_step_checker_offers_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let manager = FakeTool::manager(dir.path(), &[FakeTool::new("catboost")]).unwrap();
        let mut tools = Tools::new(Some(Arc::new(manager)), &[], Instant::now());
        tools.next(true, true, true);
        let there = Resolved {
            tool: "catboost".to_owned(),
            program: PathBuf::from("/library"),
            version: Some("1.0.0".to_owned()),
            source: Source::InstalledByEvy,
        };
        for program in [None, Some(there)] {
            tools.found(vec![Looked {
                tool: "catboost".to_owned(),
                program,
                way: None,
                pending: None,
                failure: None,
            }]);
            let uses = Uses {
                in_use: RuntimeKind::Pi,
                runtimes: [None; 3],
                served: None,
            };
            let view = tools.new_views(uses).unwrap().remove(0);
            assert_eq!((view.activity, view.actions), (ToolActivity::Idle, vec![]));
        }
    }
}
