//! Whether each part EVY needs works, and what holds back everything that goes out to an agent.
//!
//! Health is worked out each time it is asked for, from what the part's owner reports ([`Runtime`],
//! [`ModelState`], [`ClassifierStatus`]) and from the part's last full check, which is kept with
//! what it was asked for ([`Subject`]). [`Core::run_checks`] is called after every input: it drops
//! the checks of what is gone and starts those that nothing holds up. Each runs in a task, inside its
//! own limit, so none holds up the loop or another check.
//!
//! [`Core::blocked`] is the one answer to whether work may go out. It only reads.

use evy_contracts::fill;
use evy_contracts::model_failure::ModelFailure;
use evy_contracts::parts::{Blocked, PartHealth, PartId, PartStatus, REPAIR_TEXT};
use evy_contracts::runtime_names::RuntimeKind;
use tokio::time::{Duration, Instant};

use super::checks::{CheckFault, Checked};
use super::health_state::{Asker, FullCheck, HealthMsg, Run, Subject};
use super::switch_state::Held;
use super::texts::TEXT;
use super::turn_state::AbortOnDrop;
use super::{AfterStop, Core, Runtime, TaskMsg};
use crate::api::model::ModelState;
use crate::api::{ClassifierStatus, Event, SwitchStep};
use crate::config::parts::{self, Check, Limit, Part, Required};
use crate::config::{Component, ModelSettings, server_of};
use crate::model::check::ModelTarget;

/// The health of a part, with what is done for it now.
struct Found {
    health: PartHealth,
    step: Option<String>,
    waits_for: Option<PartId>,
}

impl Found {
    fn of(health: PartHealth) -> Found {
        Found {
            health,
            step: None,
            waits_for: None,
        }
    }

    fn checking() -> Found {
        Found::of(PartHealth::Checking)
    }

    fn failed(reason: impl Into<String>) -> Found {
        let reason = reason.into();
        Found::of(PartHealth::Failed { reason })
    }

    fn step(step: impl Into<String>) -> Found {
        Found {
            step: Some(step.into()),
            ..Found::checking()
        }
    }

    fn waiting_for(part: PartId) -> Found {
        Found {
            waits_for: Some(part),
            ..Found::checking()
        }
    }
}

/// The model manager is done with the server itself, one way or the other.
fn server_settled(state: &ModelState) -> bool {
    match state {
        ModelState::Pulling { .. } | ModelState::Ready | ModelState::Failed(_) => true,
        ModelState::Checking
        | ModelState::Installing { .. }
        | ModelState::Updating { .. }
        | ModelState::Starting => false,
    }
}

/// No server answers its manager, which starts none by itself any more.
fn gave_up(state: &ModelState) -> bool {
    let unreachable =
        |failure: &ModelFailure| matches!(failure, ModelFailure::ServerUnreachable { .. });
    matches!(state, ModelState::Failed(failure) if unreachable(failure))
}

impl Core {
    fn is_required(&self, part: &Part) -> bool {
        match part.required {
            Required::Always => true,
            Required::AgentInUse => part.id == PartId::agent(self.kind),
            Required::ModelOnThisComputer => self.snap.model.local,
            Required::ClaudeCodeInUse => {
                (self.config.settings.model().layers()).use_claude_code(self.kind)
            }
        }
    }

    fn required_parts(&self) -> impl Iterator<Item = &'static Part> {
        (parts::packaged().iter()).filter(|part| self.is_required(part))
    }

    /// Every part that is required now, in the order of the list.
    pub(super) fn part_health(&self) -> Vec<PartStatus> {
        self.required_parts()
            .map(|part| self.status_of(part))
            .collect()
    }

    fn status_of(&self, part: &Part) -> PartStatus {
        let Found {
            health,
            step,
            waits_for,
        } = self.found(part);
        let subject = self.subject(part);
        let check = (subject.as_ref()).and_then(|subject| self.health.of(subject));
        let mut sub_checks = check.map_or_default(|check| check.sub_checks.clone());
        sub_checks.extend((part.id.as_agent()).and_then(|kind| self.browser_row(kind)));
        PartStatus {
            id: part.id,
            name: part.name.clone(),
            health,
            step,
            waits_for,
            sub_checks,
            checked: (subject.as_ref())
                .filter(|_| check.is_some_and(|check| check.last.is_some()))
                .map(|subject| self.asked_for(subject)),
        }
    }

    /// The first part `part` needs that is not ready.
    fn waits_for(&self, part: &Part) -> Option<PartId> {
        let needed = |other: &&Part| part.needs.contains(&other.id);
        self.required_parts()
            .filter(needed)
            .find(|other| self.found(other).health != PartHealth::Ready)
            .map(|other| other.id)
    }

    fn found(&self, part: &Part) -> Found {
        if let Some(need) = self.waits_for(part) {
            return Found::waiting_for(need);
        }
        match part.full.check {
            // A part that does not open stops the start, and one that fails later stops EVY.
            Check::Start => Found::of(PartHealth::Ready),
            Check::Classifier => match &self.snap.classifier {
                ClassifierStatus::Starting => {
                    (self.checker_step()).map_or_else(Found::checking, Found::step)
                }
                ClassifierStatus::Ready => Found::of(PartHealth::Ready),
                ClassifierStatus::Failed(reason) => Found::failed(reason),
            },
            Check::Ollama => self.server_found(part),
            Check::Model => self.model_found(part),
            Check::Claude => self.last_check(part),
            Check::AgentSession => self.agent_found(part),
        }
    }

    /// What the last full check of `part` says.
    fn last_check(&self, part: &Part) -> Found {
        let subject = self.subject(part);
        let check = subject.and_then(|subject| self.health.of(&subject));
        match check.and_then(|check| check.last.as_ref()) {
            None => Found::checking(),
            Some(Ok(())) => Found::of(PartHealth::Ready),
            Some(Err(fault)) => Found::failed(fault.reason()),
        }
    }

    fn server_found(&self, part: &Part) -> Found {
        if let Some(failure) = self.tools.look_failure(|tool| tool.serves_model) {
            return Found::failed(failure);
        }
        match &self.snap.model.state {
            ModelState::Checking | ModelState::Starting => Found::checking(),
            ModelState::Installing { step } | ModelState::Updating { step } => Found::step(step),
            ModelState::Pulling { .. } | ModelState::Ready => self.last_check(part),
            ModelState::Failed(failure) => {
                let found = self.last_check(part);
                // Its manager says more than that nothing answers.
                let failed = matches!(found.health, PartHealth::Failed { .. });
                if failed && gave_up(&self.snap.model.state) {
                    Found::failed(failure.text())
                } else {
                    found
                }
            }
        }
    }

    fn model_found(&self, part: &Part) -> Found {
        match &self.snap.model.state {
            ModelState::Checking | ModelState::Starting => Found::checking(),
            ModelState::Installing { step } | ModelState::Updating { step } => Found::step(step),
            ModelState::Pulling {
                completed, total, ..
            } => Found::step(REPAIR_TEXT.steps.download(*completed, *total)),
            // Its server is not at fault: that is a part of its own, or on another computer.
            ModelState::Failed(failure) => Found::failed(failure.text()),
            ModelState::Ready => self.last_check(part),
        }
    }

    fn agent_found(&self, part: &Part) -> Found {
        match &self.runtime {
            Runtime::Failed { error, .. } => return Found::failed(error),
            Runtime::Stopping {
                then: AfterStop::Fail { why },
                ..
            } => {
                let stopping = &TEXT.runtime_stops.stopping;
                return Found::failed(self.stopped_text(why, stopping));
            }
            Runtime::Starting { step: Some(s), .. } => return Found::step(s),
            // A stop of EVY's own is always followed by a start, or by the end of EVY.
            Runtime::Stopped
            | Runtime::Stopping { .. }
            | Runtime::Starting { .. }
            | Runtime::Backoff { .. } => return Found::checking(),
            Runtime::Running(_) => {}
        }
        let kind = self.kind;
        if let Some(failure) = (self.tools).look_failure(|tool| tool.judges.contains(&kind)) {
            return Found::failed(failure);
        }
        let agent = self.last_check(part);
        // Its session is an open like a turn's: no turn starts meanwhile.
        let opening = (self.subject(part)).is_some_and(|subject| {
            self.health
                .of(&subject)
                .is_some_and(|c| c.running.is_some())
        });
        if agent.health != PartHealth::Ready {
            return agent;
        }
        if opening {
            return Found::checking();
        }
        let Some(target) = self.agents_target() else {
            return agent;
        };
        if let Some(server) = self.server_awaited_by(&target) {
            return Found::waiting_for(server);
        }
        let subject = self.agents_model(target.clone());
        let check = subject.and_then(|subject| self.health.of(&subject));
        match check.and_then(|check| check.last.as_ref()) {
            None => Found::checking(),
            Some(Ok(())) => agent,
            Some(Err(fault)) => {
                let values = [("model", &*target.model), ("reason", &*fault.reason())];
                Found::failed(fill(&REPAIR_TEXT.reasons.agents_model, &values))
            }
        }
    }

    /// What the full check of `part` would be of, as things are. `None`: there is nothing to check
    /// yet, or its owner says how it is.
    fn subject(&self, part: &Part) -> Option<Subject> {
        let state = &self.snap.model.state;
        match part.full.check {
            Check::Start | Check::Classifier => None,
            Check::Ollama => server_settled(state).then_some(Subject::Server {
                gave_up: gave_up(state),
            }),
            Check::Model => (*state == ModelState::Ready).then_some(Subject::EvysModel),
            Check::Claude => Some(Subject::Claude),
            Check::AgentSession => {
                self.conn()?;
                Some(Subject::Agent(self.launched.as_ref()?.number))
            }
        }
    }

    /// Everything there is to check now, with its part.
    fn subjects(&self) -> Vec<(&'static Part, Subject)> {
        let mut all = Vec::new();
        for part in self.required_parts() {
            if self.waits_for(part).is_some() {
                continue;
            }
            all.extend(self.subject(part).map(|subject| (part, subject)));
            if part.full.check == Check::AgentSession
                && let Some(target) = self.agents_target()
                && self.server_awaited_by(&target).is_none()
            {
                let model = self.agents_model(target);
                all.extend(model.map(|subject| (part, subject)));
            }
        }
        all
    }

    /// The server EVY manages, when `target` is on it and it is not ready.
    fn server_awaited_by(&self, target: &ModelTarget) -> Option<PartId> {
        if !self.is_on_evys_server(target) {
            return None;
        }
        self.required_parts()
            .find(|part| part.full.check == Check::Ollama)
            .filter(|part| self.found(part).health != PartHealth::Ready)
            .map(|part| part.id)
    }

    fn evys_target(&self) -> ModelTarget {
        target_of(self.config.settings.model())
    }

    fn is_on_evys_server(&self, target: &ModelTarget) -> bool {
        target.address == self.config.settings.model().ollama().base()
    }

    /// The model the running agent's profile names, when it is another than EVY's: with the same
    /// address, model and context, one check serves both. A provider EVY did not write has a key
    /// that only the agent knows, so EVY cannot ask its model anything.
    fn agents_target(&self) -> Option<ModelTarget> {
        let other = self.snap.runtime.other_model.as_ref()?;
        let (agents, evys) = (&other.agents, &other.evys);
        let address = agents.address.as_deref()?;
        if agents.provider != evys.provider {
            return None;
        }
        let ours = self.evys_target();
        let target = ModelTarget {
            address: server_of(address).to_owned(),
            model: agents.model.clone(),
            context: agents.context.unwrap_or(ours.context),
        };
        (target != ours).then_some(target)
    }

    fn agents_model(&self, target: ModelTarget) -> Option<Subject> {
        self.conn()?;
        Some(Subject::AgentsModel {
            launch: self.launched.as_ref()?.number,
            gave_up: self.is_on_evys_server(&target) && gave_up(&self.snap.model.state),
            target,
        })
    }

    /// What is asked of `subject`, as it is there now.
    pub(super) fn as_checked(&self, subject: &Subject) -> Checked {
        match subject {
            Subject::Server { .. } => Checked::Server {
                address: self.snap.model.endpoint.clone(),
                program: self.tools.server_program().map(|p| p.program.clone()),
            },
            Subject::EvysModel => Checked::EvysModel(self.evys_target()),
            Subject::Claude => Checked::Claude,
            Subject::AgentsModel { target, .. } => Checked::Model(target.clone()),
            Subject::Agent(_) => Checked::agent(self.kind, self.adapter(self.kind).programs()),
        }
    }

    /// `subject` in words, for the debug panel.
    fn asked_for(&self, subject: &Subject) -> String {
        match subject {
            Subject::Server { .. } => {
                let version = self.snap.model.version.as_deref().unwrap_or_default();
                format!("{} {version}", self.snap.model.endpoint)
            }
            Subject::EvysModel => said(&self.evys_target()),
            Subject::Claude => {
                let layers = self.config.settings.model().layers();
                layers.claude_model().to_owned()
            }
            Subject::AgentsModel { target, .. } => said(target),
            Subject::Agent(launch) => match &self.snap.runtime.agent {
                Some(agent) => format!("{} {}, launch {launch}", agent.name, agent.version),
                None => format!("launch {launch}"),
            },
        }
    }

    /// Drops the checks of what is gone and starts the ones that nothing holds up. Called after
    /// every input.
    pub(super) fn run_checks(&mut self) {
        if self.closing.is_some() {
            return;
        }
        if self.model_is_in_use() {
            self.health.put_off_models();
        }
        loop {
            let subjects = self.subjects();
            let all: Vec<Subject> = (subjects.iter()).map(|(_, s)| s.clone()).collect();
            self.health.keep(&all);
            let next = (subjects.into_iter()).find(|(_, subject)| self.may_check(subject));
            let Some((part, subject)) = next else {
                break;
            };
            self.start_check(part, &subject);
        }
        self.note_agent();
        self.answer_askers();
    }

    /// A check of a model or an agent waits for the turn's end, since both answer one question at a
    /// time.
    fn may_check(&self, subject: &Subject) -> bool {
        let Some(check) = self.health.of(subject) else {
            return false;
        };
        check.wanted
            && check.running.is_none()
            && match subject {
                Subject::Server { .. } | Subject::Claude => true,
                Subject::Agent(_) => !self.agent_answers(),
                Subject::EvysModel | Subject::AgentsModel { .. } => {
                    !self.model_is_in_use() && !self.health.asks_a_model()
                }
            }
    }

    /// Something else than a check of [`Health`] asks the model: the agent, or the check of the pair I chose.
    fn model_is_in_use(&self) -> bool {
        self.agent_answers() || self.choosing.changes_pair()
    }

    /// A turn has the agent. A paused one has none.
    fn agent_answers(&self) -> bool {
        self.turn.as_ref().is_some_and(|turn| !turn.paused())
    }

    /// Has every required part checked in full.
    pub(super) fn check_every_part(&mut self) {
        let parts: Vec<PartId> = self.required_parts().map(|part| part.id).collect();
        for part in parts {
            self.request_full_check(part, Asker::Health);
        }
    }

    /// Forgets how `part` and what needs it were, and has them checked in full.
    pub(super) fn check_anew(&mut self, id: PartId) {
        for (part, subject) in self.subjects() {
            if (part.id == id || part.needs.contains(&id))
                && let Some(check) = self.health.of_mut(&subject)
            {
                check.begin_again();
            }
        }
    }

    /// The part `id` as its checks left it. `None`: it is not required, or a check of it is due.
    pub(super) fn settled_part(&self, id: PartId) -> Option<PartStatus> {
        let part = self.required_parts().find(|part| part.id == id)?;
        let due = (self.subjects().iter())
            .filter(|(of, _)| of.id == id)
            .any(|(_, subject)| self.health.of(subject).is_none_or(FullCheck::is_due));
        Some(self.status_of(part)).filter(|status| !due && status.health != PartHealth::Checking)
    }

    /// The part `id` as it is now. `None`: it is not required.
    pub(super) fn part_now(&self, id: PartId) -> Option<PartStatus> {
        let part = self.required_parts().find(|part| part.id == id)?;
        Some(self.status_of(part))
    }

    /// A check that was asked for has not ended.
    pub(super) fn checks_due(&self) -> bool {
        (self.subjects().iter())
            .any(|(_, subject)| self.health.of(subject).is_none_or(FullCheck::is_due))
    }

    /// How long the full check of the part `id` takes at most.
    pub(super) fn check_limit(&self, id: PartId) -> Duration {
        (parts::packaged().iter())
            .find(|part| part.id == id)
            .map_or_default(|part| Limit::total(&part.full.limit, &self.config.settings))
    }

    /// How long the full check of a model takes at most, whoever names the model.
    pub(super) fn model_check_limit(&self) -> Duration {
        self.check_limit(PartId::LocalModel)
    }

    /// How long the full check of the agent in use takes at most.
    pub(super) fn agent_check_limit(&self) -> Duration {
        let agent = PartId::agent(self.kind);
        (parts::packaged().iter())
            .find(|part| part.id == agent)
            .map_or_default(|part| Limit::total(&part.full.limit, &self.config.settings))
    }

    fn start_check(&mut self, part: &Part, subject: &Subject) {
        let op = self.next_op();
        let limit = if subject.is_model() {
            self.model_check_limit()
        } else {
            Limit::total(&part.full.limit, &self.config.settings)
        };
        let (checks, of) = (self.health.checks.clone(), self.as_checked(subject));
        let answer = {
            let subject = subject.clone();
            move |result| {
                TaskMsg::Health(HealthMsg::Checked {
                    op,
                    subject,
                    result,
                })
            }
        };
        let panicked = answer.clone();
        let task = if let Subject::Agent(launch) = *subject {
            self.open_check_session(op, launch)
        } else {
            self.spawn_task(async move { answer(checks.check(&of).await) }, |panic| {
                panicked(Err(CheckFault::Broke(panic)))
            })
        };
        let until = self.clock.now() + limit;
        if let Some(check) = self.health.of_mut(subject) {
            check.wanted = false;
            check.running = Some(Run {
                op,
                until,
                attaching: None,
                _task: AbortOnDrop(task),
            });
        }
    }

    pub(super) fn on_health(&mut self, msg: HealthMsg) {
        match msg {
            HealthMsg::Looked {
                op,
                subject,
                result,
            } => {
                if let Some(check) = self.health.of_mut(&subject) {
                    check.looked(op, result);
                }
            }
            HealthMsg::Checked {
                op,
                subject,
                result,
            } => {
                if let Some(check) = self.health.running(&subject, op) {
                    check.end(&subject, result);
                    if subject == Subject::EvysModel {
                        self.on_model_checked();
                    }
                }
            }
            HealthMsg::Opened { op, launch, result } => self.on_check_opened(op, launch, *result),
        }
    }

    /// A model that found no server on this computer says nothing of itself: that is a part of its own,
    /// which is checked anew, once. The model is checked after it.
    fn on_model_checked(&mut self) {
        self.health.idled = false;
        let last = (self.health.of(&Subject::EvysModel)).and_then(|check| check.last.as_ref());
        let no_server = matches!(
            last,
            Some(Err(CheckFault::Model(
                ModelFailure::ServerUnreachable { .. }
            )))
        );
        let doubts = no_server && self.snap.model.local && !self.health.server_doubted;
        self.health.server_doubted = doubts;
        if doubts {
            self.check_anew(PartId::Ollama);
        }
    }

    /// EVY's model was loaded or not before the last report of its manager. One that is loaded again
    /// after it was not is checked again.
    pub(super) fn note_loaded(&mut self, was_loaded: bool) {
        let is_loaded = self.snap.model.loaded;
        if was_loaded && !is_loaded {
            self.health.idled = true;
        } else if is_loaded && std::mem::take(&mut self.health.idled) {
            self.request_full_check(PartId::LocalModel, Asker::Health);
        }
    }

    /// Fails the checks that ran out of time, and looks at each part that was checked when a look
    /// is due.
    pub(super) fn end_checks(&mut self, now: Instant) {
        for subject in self.health.overdue(now) {
            if matches!(subject, Subject::Agent(_)) {
                self.agent_overdue(&subject);
            } else if let Some(check) = self.health.of_mut(&subject) {
                check.end(&subject, Err(CheckFault::Late));
            }
        }
        if self.health.look_at > now {
            return;
        }
        self.health.look_at = now + self.config.settings.model().timing().poll_interval;
        for (part, subject) in self.subjects() {
            self.look_at_part(part, subject);
        }
    }

    fn agent_overdue(&mut self, subject: &Subject) {
        let run = (self.health.of(subject)).and_then(|check| check.running.as_ref());
        if run.is_some_and(|run| run.attaching.is_some()) {
            let why = format!("{}'s hook did not attach the session in time", self.kind);
            return self.stop_not_attached(&why);
        }
        self.end_check_session(subject, CheckFault::Late);
    }

    fn look_at_part(&mut self, part: &Part, subject: Subject) {
        // The models an agent names have no look of their own: the part's is of its programs.
        let own = self.subject(part).as_ref() == Some(&subject);
        let Some(quick) = part.quick.as_ref().filter(|_| own) else {
            return;
        };
        let (checks, of) = (self.health.checks.clone(), self.as_checked(&subject));
        let op = self.next_op();
        let Some(check) = (self.health.of_mut(&subject))
            .filter(|check| check.last.is_some() && !check.is_due() && check.looking.is_none())
        else {
            return;
        };
        check.looking = Some(op);
        let limit = Limit::total(&quick.limit, &self.config.settings);
        let answer = move |result| {
            TaskMsg::Health(HealthMsg::Looked {
                op,
                subject,
                result,
            })
        };
        let panicked = answer.clone();
        self.spawn_task(
            async move {
                let looked = tokio::time::timeout(limit, checks.look(&of)).await;
                answer(looked.unwrap_or(Err(CheckFault::Late)))
            },
            |panic| panicked(Err(CheckFault::Broke(panic))),
        );
    }

    /// Runs the full check of `part` for what is there now, also when the part is ready. Whoever
    /// asks while it runs gets the result of that check.
    pub(super) fn request_full_check(&mut self, part: PartId, asker: Asker) {
        let known = self.required_parts().any(|required| required.id == part);
        if !known {
            let line = format!("{} is not needed now, so it is not checked", part.as_str());
            self.log.info(Component::Engine, line);
            return;
        }
        for (of, subject) in self.subjects() {
            if of.id == part
                && let Some(check) = self.health.of_mut(&subject)
            {
                check.ask();
            }
        }
        if asker == Asker::Owner {
            self.health.askers.push(part);
        }
    }

    /// Tells who asked for a full check how the part is, once no check of it is left to run.
    fn answer_askers(&mut self) {
        if self.health.askers.is_empty() {
            return;
        }
        let subjects = self.subjects();
        for id in std::mem::take(&mut self.health.askers) {
            let due = (subjects.iter())
                .filter(|(part, _)| part.id == id)
                .filter_map(|(_, subject)| self.health.of(subject))
                .any(FullCheck::is_due);
            let status = self.part_health().into_iter().find(|part| part.id == id);
            match status {
                Some(status) if due || status.health == PartHealth::Checking => {
                    self.health.askers.push(id);
                }
                Some(status) => self.emit(Event::PartChecked(status)),
                // Another agent is in use by now, and has a check of its own.
                None => {}
            }
        }
    }

    /// Keeps why the agent in use does not work, for when EVY is on the other one.
    fn note_agent(&mut self) {
        let kind = self.kind;
        let agent = self
            .required_parts()
            .find(|part| part.id == PartId::agent(kind));
        match agent.map(|part| self.found(part).health) {
            Some(PartHealth::Failed { reason }) => self.agent_failed(kind, reason),
            Some(PartHealth::Ready) => drop(self.health.failed_agents.remove(&kind)),
            Some(PartHealth::Checking) | None => {}
        }
    }

    pub(super) fn agent_failed(&mut self, kind: RuntimeKind, reason: String) {
        self.health.failed_agents.insert(kind, reason);
    }

    /// The whole reason why nothing goes out to an agent. A running turn and messages that wait are
    /// none: whoever asks tests those itself.
    pub(super) fn blocked(&self) -> Option<Blocked> {
        if self.closing.is_some() {
            return Some(Blocked::Closing);
        }
        match self.held_by() {
            Some(Held::Switch(s)) if s.step == SwitchStep::RollBack => {
                return Some(Blocked::SwitchingBack { to: s.from });
            }
            Some(Held::Switch(s)) if s.admission_closed() => {
                return Some(Blocked::Switching { to: s.to });
            }
            Some(Held::Update(tool)) => {
                let tool = tool.to_owned();
                return Some(Blocked::Updating { tool });
            }
            Some(Held::Model) => return Some(Blocked::ChangingModel),
            Some(Held::Switch(_)) | None => {}
        }
        self.blocked_by_parts()
    }

    /// The required parts that hold the work back: those that failed, or else those that are
    /// checked. A step is refused for these also in a task that a switch lets finish.
    pub(super) fn blocked_by_parts(&self) -> Option<Blocked> {
        let parts = self.part_health();
        let failed = |part: &&PartStatus| matches!(part.health, PartHealth::Failed { .. });
        let mut broken: Vec<PartStatus> = parts.iter().filter(failed).cloned().collect();
        if !broken.is_empty() {
            broken.extend(self.other_agent_failed(&broken));
            return Some(Blocked::Failed { parts: broken });
        }
        let checking: Vec<PartStatus> = (parts.into_iter())
            .filter(|part| part.health == PartHealth::Checking)
            .collect();
        (!checking.is_empty()).then_some(Blocked::GettingReady { parts: checking })
    }

    /// The agent EVY is not on, when both do not work.
    fn other_agent_failed(&self, broken: &[PartStatus]) -> Option<PartStatus> {
        broken.iter().find(|part| part.id.as_agent().is_some())?;
        let (kind, reason) =
            (self.health.failed_agents.iter()).find(|(kind, _)| **kind != self.kind)?;
        let id = PartId::agent(*kind);
        let part = parts::packaged().iter().find(|part| part.id == id)?;
        Some(PartStatus {
            id,
            name: part.name.clone(),
            health: PartHealth::Failed {
                reason: reason.clone(),
            },
            step: None,
            waits_for: None,
            sub_checks: Vec::new(),
            checked: None,
        })
    }

    /// Tells the fixes of the model why it does not work now.
    pub(super) fn note_model_failure(&self) {
        let checked = || {
            let last = self.health.of(&Subject::EvysModel)?.last.as_ref()?;
            match last {
                Err(CheckFault::Model(failure)) => Some(failure.clone()),
                Ok(()) | Err(_) => None,
            }
        };
        let failure = match &self.snap.model.state {
            ModelState::Failed(failure) => Some(failure.clone()),
            _ => checked(),
        };
        self.model_failure.send_replace(failure);
    }
}

/// `model` as EVY calls it.
pub(super) fn target_of(model: &ModelSettings) -> ModelTarget {
    ModelTarget {
        address: model.ollama().base(),
        model: model.id().to_owned(),
        context: model.ollama_context(),
    }
}

fn said(target: &ModelTarget) -> String {
    let ModelTarget {
        address,
        model,
        context,
    } = target;
    format!("{model} at {address}, context {context}")
}
