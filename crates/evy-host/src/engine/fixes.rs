//! The fix runner. Each part that failed goes through its list of `config/parts.json`: each fix is made
//! once, the part's full check says whether it helped, and the list ends at telling me.
//!
//! [`Core::start_fixes`] is called after every input and takes every fix as far as it goes. The work of
//! one runs in a task, in the manager's queue or as a launch of the runtime ([`By`]). A call of a tool
//! can ask for a fix that is of no part ([`Core::request_fix`]).
//!
//! My Stop, and a password I did not enter, are kept in `local.json` before anything else happens
//! ([`super::fixes_held`]). EVY does nothing for what they hold until I press the button of its message
//! ([`Core::answer_fix`]).

use std::sync::Arc;

use anyhow::Result;
use evy_contracts::messages::{EvyMessage, HoldReason, MessageKind};
use evy_contracts::parts::{FixKind, PartHealth, PartId, PartStatus, REPAIR_TEXT};

use super::checks::CheckFault;
use super::fixes_state::{
    AfterHand, Applies, By, End, Fix, FixFailed, FixHandler, FixMsg, FixWork, Fixes, Hand, How,
    Mend, State, Stopper, Target, silent,
};
use super::parts::EngineHooks;
use super::switch_state::SwitchBy;
use super::tools_state::{ChangeBy, Running};
use super::turn_state::{FixRequest, PauseCause, TurnPhase};
use super::{Core, Runtime, TaskMsg};
use crate::api::model::ModelState;
use crate::channel;
use crate::config::{Component, parts};
use crate::deps;
use crate::deps::installs::MESSAGES;
use crate::deps::manager::FailedChange;
use crate::deps::progress::ProgressSink;
use crate::store::Store;

/// What a call of a tool has to wait for.
pub(super) enum Wanted {
    Nothing,
    Waits(PauseCause),
    /// EVY does nothing more by itself. The text says why.
    Refused(String),
}

impl Fixes {
    /// The fixes of the last run, as the open ones of `messages` tell of them. What makes
    /// a fix is in `own`, unless `hooks` has another.
    pub(super) fn open(
        own: Vec<(PartId, FixKind, FixHandler)>,
        hooks: &EngineHooks,
        store: &Store,
        messages: &[EvyMessage],
    ) -> Result<Fixes> {
        let mut fixes = Fixes::new();
        for (part, kind, handler) in own.into_iter().chain(hooks.fixes.clone()) {
            fixes.handlers.register(part, kind, handler);
        }
        for need in &hooks.needs {
            fixes.handlers.register_need(need.clone());
        }
        for message in messages.iter().filter(|m| m.kind == MessageKind::Fix) {
            let record = store.fix_record(&message.id)?;
            (fixes.open).push(Fix::restored(message.subject.clone(), record)?);
        }
        Ok(fixes)
    }

    /// `own` are all the fixes of `parts` from now on, but for those `hooks` has.
    pub(super) fn replace(
        &mut self,
        parts: &[PartId],
        own: Vec<(PartId, FixKind, FixHandler)>,
        hooks: &EngineHooks,
    ) {
        self.handlers.forget(parts);
        let scripted = hooks.fixes.iter().filter(|(part, ..)| parts.contains(part));
        for (part, kind, handler) in own.into_iter().chain(scripted.cloned()) {
            self.handlers.register(part, kind, handler);
        }
    }
}

fn name_of(part: PartId) -> String {
    let entry = parts::packaged().iter().find(|entry| entry.id == part);
    entry.map_or_else(|| part.as_str().to_owned(), |entry| entry.name.clone())
}

impl Core {
    /// Nothing runs, waits or is asked: EVY may update a tool by itself.
    pub(super) fn quiet(&self) -> bool {
        let asks = |m: &EvyMessage| m.kind == MessageKind::UnsureAction;
        self.turn.is_none()
            && self.switch.is_none()
            && self.choosing.change.is_none()
            && !self.fixes.in_hand()
            && !self.snap.messages.iter().any(asks)
    }

    pub(super) fn fix_deadline(&self) -> Option<tokio::time::Instant> {
        let limit = self.config.settings.engine().fixes.silent_timeout;
        self.fixes
            .deadline(limit)
            .filter(|_| self.closing.is_none())
    }

    /// Takes every fix as far as it goes now, and begins one for each part that failed. Called after
    /// every input.
    pub(super) fn start_fixes(&mut self) {
        if self.closing.is_some() || self.stop.get().is_some() {
            return;
        }
        self.note_holds();
        // A switch and an update start and stop what the parts run from, and end by themselves.
        let busy = self.held_by().is_some();
        if !busy {
            self.take_failed_parts();
        }
        self.note_model_failure();
        self.note_absent_model();
        self.tend_browser_server();
        for target in self.fixes.targets() {
            while self.stop.get().is_none() && self.go_on_with(&target, busy) {}
        }
        if self.stop.get().is_none() {
            self.show_fixes();
        }
    }

    pub(super) fn add_mend(&mut self, target: Target, state: State) {
        let (name, trouble) = match &target {
            Target::Part(part) => {
                let trouble = self.part_now(*part).and_then(|status| status.trouble());
                let name = name_of(*part);
                (name.clone(), trouble.unwrap_or(name))
            }
            Target::Tool(tool) => (self.fixes.handlers.need(tool)).map_or_default(|need| {
                let missing = need.need.missing();
                (need.name.clone(), missing.unwrap_or_default())
            }),
            Target::Update(tool) => {
                let label = deps::registry().and_then(|registry| registry.label(tool));
                let label = label.unwrap_or(tool).to_owned();
                (label.clone(), label)
            }
        };
        let joins = matches!(target, Target::Part(_));
        let mut mend = Mend::new(target, name, trouble);
        mend.state = state;
        self.fixes.add(mend, joins);
    }

    /// Begins a fix of each part whose full check failed. Those that failed in one round of checks
    /// share a message.
    fn take_failed_parts(&mut self) {
        let now = self.clock.now();
        for status in self.part_health() {
            if self.failed_reason(status.id).is_none() {
                continue;
            }
            let target = Target::Part(status.id);
            let mend = self.fixes.mend(&target);
            if mend.is_some_and(|mend| !mend.end().is_some_and(End::works)) {
                continue;
            }
            let is_new = mend.is_none();
            let limits = &self.config.settings.engine().fixes;
            let repeated = self.fixes.broke_again(status.id, now, limits);
            if is_new {
                self.add_mend(target.clone(), State::Waiting);
            }
            if let Some(mend) = self.fixes.mend_mut(&target) {
                mend.begin_again();
                mend.trouble = status.trouble().unwrap_or_default();
                if repeated {
                    mend.repeated = true;
                    mend.state = State::Ended(End::Told { because: None });
                }
            }
        }
        let still_checked = self.part_health().into_iter().any(|status| {
            status.health == PartHealth::Checking
                && status.waits_for.is_none()
                && self.fixes.mend(&Target::Part(status.id)).is_none()
        });
        if !still_checked {
            self.fixes.round = None;
        }
    }

    /// Why the full check of `part` failed. `None`: it did not, or it is still to end.
    fn failed_reason(&self, part: PartId) -> Option<String> {
        match self.settled_part(part)?.health {
            PartHealth::Failed { reason } => Some(reason),
            PartHealth::Ready | PartHealth::Checking => None,
        }
    }

    /// What `target` needs failed its check, so no fix of `target` can help before that works.
    fn need_broke(&self, target: &Target) -> bool {
        let Target::Part(part) = *target else {
            return false;
        };
        let need = self.part_now(part).and_then(|status| status.waits_for);
        need.is_some_and(|need| self.failed_reason(need).is_some())
    }

    /// Takes the work on `target` one step on. Whether another can follow at once.
    fn go_on_with(&mut self, target: &Target, busy: bool) -> bool {
        let Some(mend) = self.fixes.mend(target) else {
            return false;
        };
        match &mend.state {
            State::Stopping { .. } => self.look_at_stopped(target),
            State::Working(_) => self.look_at_hand(target),
            _ if busy => false,
            // It failed with what it needs, before EVY saw that break.
            State::Judging {
                failed: Some(_), ..
            } if self.need_broke(target) => {
                self.set_state(target, State::Waiting);
                true
            }
            State::Judging { op: Some(_), .. } => false,
            State::Judging { kind, failed, .. } => {
                let (kind, failed) = (*kind, failed.clone());
                self.judge(target, kind, failed)
            }
            State::Waiting | State::Parked => self.take_next(target),
            State::Ended(_) => {
                self.look_again(target);
                self.fixes.mend(target).is_some_and(Mend::goes_on)
            }
        }
    }

    pub(super) fn set_state(&mut self, target: &Target, state: State) {
        if let Some(mend) = self.fixes.mend_mut(target) {
            mend.state = state;
        }
    }

    /// The work on `target` is over, and the message with it when it was the last.
    pub(super) fn drop_mend(&mut self, target: &Target) {
        let Some(at) = (self.fixes.open.iter())
            .position(|fix| fix.mends.iter().any(|mend| mend.target == *target))
        else {
            return;
        };
        let fix = &mut self.fixes.open[at];
        fix.mends.retain(|mend| mend.target != *target);
        if fix.mends.is_empty() {
            let fix = self.fixes.open.remove(at);
            let message = self.open_message(MessageKind::Fix, &fix.subject).cloned();
            if let Some(message) = message {
                self.close_message(message);
            }
        }
    }

    /// The work on `target` ended by itself. What EVY gave up on or was told to leave can work again, or
    /// not be needed any more.
    fn look_again(&mut self, target: &Target) {
        let Target::Part(part) = *target else {
            return;
        };
        let Some(end) = self.fixes.mend(target).and_then(Mend::end).cloned() else {
            return;
        };
        if end.works() {
            return;
        }
        let Some(status) = self.settled_part(part) else {
            let held = matches!(end, End::Held { .. });
            if self.is_out_of_use(part) || (self.part_now(part).is_none() && !held) {
                self.drop_mend(target);
            }
            return;
        };
        if status.health != PartHealth::Ready
            && matches!(end, End::Told { .. })
            && let Some(kind) = self.applies_by_now(target)
        {
            let list = self.fixes.handlers.list(target);
            if let Some(mend) = self.fixes.mend_mut(target) {
                mend.go_back_to(kind, &list);
            }
            return;
        }
        match (&status.health, end) {
            (PartHealth::Ready, end) => {
                if let End::Held { tool, reason, .. } = end
                    && !self.clear_hold(&tool, &reason)
                {
                    return;
                }
                self.set_state(target, State::Ended(End::Ready(None)));
            }
            (_, End::Told { because: None }) => {
                if let Some(mend) = self.fixes.mend_mut(target) {
                    mend.trouble = status.trouble().unwrap_or_default();
                }
            }
            _ => {}
        }
    }

    /// A fix that was passed over, and could be made now.
    fn applies_by_now(&self, target: &Target) -> Option<FixKind> {
        self.fixes.mend(target)?.passed_over().find(|kind| {
            let handler = self.fixes.handlers.of(target, *kind);
            handler.is_some_and(|handler| self.applies(&handler) == Applies::Yes)
        })
    }

    /// What says whether `handler` applies is still to come.
    fn is_early_for(&self, handler: &FixHandler) -> bool {
        match handler {
            FixHandler::Reinstall | FixHandler::PutBack => self.tools.is_first_look_due(),
            // It would start the agent that is tried now.
            FixHandler::OtherAgent => self.trial.is_some(),
            FixHandler::TellMe | FixHandler::Tool(_) | FixHandler::Work(_) => false,
        }
    }

    /// Whether `handler` can help now.
    pub(super) fn applies(&self, handler: &FixHandler) -> Applies {
        let or_not = |may: Result<(), String>| may.map_or_else(Applies::Skip, |()| Applies::Yes);
        match handler {
            FixHandler::TellMe => Applies::Yes,
            FixHandler::Reinstall => or_not(self.may_reinstall(self.kind)),
            FixHandler::PutBack => {
                let no_update = &REPAIR_TEXT.fix.record.no_update;
                let tool = self.to_put_back(self.kind);
                or_not(tool.map(drop).ok_or_else(|| no_update.clone()))
            }
            FixHandler::OtherAgent => or_not(self.may_change_agent()),
            FixHandler::Tool(tool) => self.another_copy_of(tool),
            FixHandler::Work(work) => work.applies(),
        }
    }

    /// Begins the next fix of `target`, once its check failed and what it needs works.
    fn take_next(&mut self, target: &Target) -> bool {
        let Target::Part(part) = *target else {
            let tool = target.subject();
            let need = self.fixes.handlers.need(&tool);
            if need.is_some_and(|need| need.need.missing().is_none()) {
                self.set_state(target, State::Ended(End::Ready(None)));
                return false;
            }
            return !self.meets_refusal(target, None) && self.begin_next(target);
        };
        let Some(status) = self.part_now(part) else {
            self.drop_mend(target);
            return false;
        };
        if let Some(need) = status.waits_for {
            let given_up = (self.fixes.mend(&Target::Part(need))).is_some_and(|m| !m.goes_on());
            let state = if given_up {
                State::Parked
            } else {
                State::Waiting
            };
            self.set_state(target, state);
            return false;
        }
        self.set_state(target, State::Waiting);
        let Some(status) = self.settled_part(part) else {
            return false;
        };
        if status.health == PartHealth::Ready {
            self.set_state(target, State::Ended(End::Ready(None)));
            return false;
        }
        if self.meets_refusal(target, None) {
            return false;
        }
        if let Some(mend) = self.fixes.mend_mut(target) {
            mend.trouble = status.trouble().unwrap_or_default();
        }
        self.begin_next(target)
    }

    /// Begins the fix at the place in the list of `target`, or goes past it.
    fn begin_next(&mut self, target: &Target) -> bool {
        let list = self.fixes.handlers.list(target);
        let Some(mend) = self.fixes.mend(target) else {
            return false;
        };
        let told = |because| State::Ended(End::Told { because });
        let Some(kind) = list.get(mend.at).copied() else {
            self.set_state(target, told(None));
            return false;
        };
        if mend.is_spent(kind) {
            if let Some(mend) = self.fixes.mend_mut(target) {
                mend.at += 1;
            }
            return true;
        }
        let Some(handler) = self.fixes.handlers.of(target, kind) else {
            self.spend(target, kind, How::NotAvailable);
            return true;
        };
        if self.is_early_for(&handler) {
            return false;
        }
        match self.applies(&handler) {
            Applies::Yes => {}
            Applies::Skip(reason) => {
                self.spend(target, kind, How::Skipped(reason));
                return true;
            }
            Applies::TellMe(reason) => {
                self.spend(target, kind, How::Skipped(reason.clone()));
                self.set_state(target, told(Some(reason)));
                return false;
            }
        }
        let stopper = Stopper::default();
        let by = match handler {
            FixHandler::TellMe => {
                self.set_state(target, told(None));
                return false;
            }
            FixHandler::Reinstall => {
                self.reinstall();
                Some(By::Launch)
            }
            FixHandler::PutBack => self.to_put_back(self.kind).map(|tool| {
                self.tools.settle(tool, Some(ChangeBy::Fix));
                By::Tool(self.tools.all()[tool].name.clone())
            }),
            FixHandler::OtherAgent => {
                self.begin_switch(self.other_agent(), SwitchBy::Fix, stopper.clone());
                Some(By::OtherAgent)
            }
            FixHandler::Tool(tool) => self.tools.ask_for_fix(&tool).then_some(By::Tool(tool)),
            FixHandler::Work(work) => {
                let op = self.next_op();
                self.begin_work(op, &work, &stopper);
                Some(By::Work { op, work })
            }
        };
        let Some(by) = by else {
            self.spend(target, kind, How::NotAvailable);
            return true;
        };
        let line = format!("fixing {}: {}", target.subject(), kind.as_str());
        self.log.info(Component::Engine, line);
        let hand = Hand {
            kind,
            by,
            stopper,
            step: None,
            heard_at: self.clock.now(),
        };
        self.set_state(target, State::Working(hand));
        false
    }

    /// The fix of `kind` was made for `target`, or is none for it.
    fn spend(&mut self, target: &Target, kind: FixKind, how: How) {
        let list = self.fixes.handlers.list(target);
        let other = (kind == FixKind::OtherAgent)
            .then(|| self.other_trouble())
            .flatten();
        if let Some(mend) = self.fixes.mend_mut(target) {
            let next = list.get(mend.at) == Some(&kind);
            mend.spend(kind, how, next);
            mend.other = other.or(mend.other.take());
        }
    }

    fn begin_work(&mut self, op: u64, work: &Arc<dyn FixWork>, stopper: &Stopper) {
        let (work, stopper, tasks) = (work.clone(), stopper.clone(), self.tasks_tx.clone());
        let progress = ProgressSink::new(move |step| {
            channel::tell(&tasks, TaskMsg::Fix(FixMsg::Step { op, step }));
        });
        let ended = move |result| TaskMsg::Fix(FixMsg::Ended { op, result });
        self.spawn_task(
            async move { ended(stopper.run(work.run(progress)).await) },
            move |panic| {
                ended(Some(Err(FixFailed {
                    reason: panic,
                    held: None,
                })))
            },
        );
    }

    /// The launch of the runtime has not ended.
    fn launches(&self) -> bool {
        matches!(
            self.runtime,
            Runtime::Starting { .. } | Runtime::Stopping { .. } | Runtime::Backoff { .. }
        )
    }

    /// Looks whether the work in hand ended where nothing tells so, went silent or lost what it needs.
    fn look_at_hand(&mut self, target: &Target) -> bool {
        let limit = self.config.settings.engine().fixes.silent_timeout;
        let now = self.clock.now();
        let (launches, switches) = (self.launches(), self.switch.is_some());
        let in_manager = self.tools.running().and_then(Running::fixes);
        let queued = |tool: &str| in_manager.is_none_or(|at| self.tools.all()[at].name != tool);
        let waits_in_line = match self.fixes.mend(target).map(|mend| &mend.state) {
            Some(State::Working(hand)) => matches!(&hand.by, By::Tool(tool) if queued(tool)),
            _ => return false,
        };
        let Some(State::Working(hand)) = self.fixes.mend_mut(target).map(|mend| &mut mend.state)
        else {
            return false;
        };
        let ended = match hand.by {
            By::Launch => !launches,
            By::OtherAgent => !switches,
            By::Work { .. } | By::Tool(_) | By::Switch(_) => false,
        };
        if ended {
            let kind = Some(hand.kind);
            self.set_state(target, State::judging(kind, None, None));
            return true;
        }
        if waits_in_line {
            hand.heard_at = now;
        }
        if hand.heard_at + limit <= now {
            self.end_hand(target, AfterHand::Failed(silent(limit)));
            return true;
        }
        if self.need_broke(target) {
            self.end_hand(target, AfterHand::Again);
            return true;
        }
        false
    }

    /// Ends what runs for `target`. What follows does so once all of it ended.
    pub(super) fn end_hand(&mut self, target: &Target, then: AfterHand) {
        let why = match &then {
            AfterHand::Held(_) => MESSAGES.by_me.clone(),
            AfterHand::Failed(why) => why.clone(),
            AfterHand::Again => REPAIR_TEXT.fix.record.needs.clone(),
        };
        let own = self.own_start_of(target);
        let got = match &self.snap.model.state {
            ModelState::Pulling {
                completed, total, ..
            } => REPAIR_TEXT.steps.gigabytes(*completed, *total),
            _ => None,
        };
        let Some(mend) = self.fixes.mend_mut(target) else {
            return;
        };
        if mend.target == Target::Part(PartId::LocalModel) {
            mend.got = got;
        }
        let (kind, by, stopper) = match &mend.state {
            State::Working(hand) => (Some(hand.kind), hand.by.clone(), hand.stopper.clone()),
            State::Judging { kind, .. } if let Some(by) = &own => {
                (*kind, by.clone(), Stopper::default())
            }
            State::Waiting if let Some(by) = &own => {
                (Some(FixKind::Install), by.clone(), Stopper::default())
            }
            State::Judging { .. } | State::Waiting => {
                if let AfterHand::Held(tool) = then {
                    let kind = match mend.state {
                        State::Judging { kind, .. } => kind,
                        _ => None,
                    };
                    self.held_by_me(target, tool, kind);
                }
                return;
            }
            State::Parked | State::Stopping { .. } | State::Ended(_) => return,
        };
        let mut left = None;
        let stopper = match &by {
            By::Work { .. } | By::Switch(_) => {
                stopper.stop(why);
                stopper
            }
            By::OtherAgent => {
                stopper.stop(why.clone());
                self.end_switch(why);
                stopper
            }
            By::Tool(tool) => self.tools.end_for_fix(tool, why).unwrap_or_else(|| {
                left = Some((Vec::new(), self.clock.now()));
                self.withdrew(tool);
                // Another part that waited for the same install asks again, or is held too.
                for mend in self.fixes.works_with(tool) {
                    mend.state = State::Waiting;
                }
                stopper
            }),
            By::Launch => {
                let running = match &self.runtime {
                    Runtime::Starting { stopper, .. } => stopper.clone(),
                    _ => stopper,
                };
                self.end_launch(why);
                running
            }
        };
        let stopping = State::Stopping {
            kind,
            by,
            stopper,
            then,
            left,
        };
        self.set_state(target, stopping);
    }

    /// `target` is the agent in use, and its runtime is on its way up outside of a switch.
    pub(super) fn launch_of(&self, target: &Target) -> bool {
        *target == Target::Part(PartId::agent(self.kind))
            && self.switch.is_none()
            && self.launches()
    }

    /// Looks whether all of what was ended is gone, and goes on when it is.
    fn look_at_stopped(&mut self, target: &Target) -> bool {
        let (now, launches) = (self.clock.now(), self.launches());
        let switches = self.switch.is_some();
        let again_at = now + self.config.settings.install().lock_poll;
        let Some(mend) = self.fixes.mend_mut(target) else {
            return false;
        };
        let State::Stopping {
            kind,
            by,
            stopper,
            then,
            left,
        } = &mut mend.state
        else {
            return false;
        };
        match left {
            None if !launches
                && (matches!(by, By::Launch) || matches!(by, By::OtherAgent) && !switches) =>
            {
                *left = Some((stopper.running(by), again_at));
                return true;
            }
            None => return false,
            Some((names, _)) if names.is_empty() => {}
            Some((_, at)) if *at > now => return false,
            Some(left) => {
                *left = (stopper.running(by), again_at);
                return left.0.is_empty();
            }
        }
        let (kind, then) = (*kind, then.clone());
        match (then, kind) {
            (AfterHand::Held(tool), kind) => {
                self.held_by_me(target, tool, kind);
                false
            }
            (AfterHand::Failed(why), Some(kind)) => {
                self.check_after(target, kind, Some(why));
                true
            }
            (AfterHand::Again | AfterHand::Failed(_), _) => {
                self.set_state(target, State::Waiting);
                true
            }
        }
    }

    /// I stopped the work on `target`, and all of it ended. The task that waited for it ends too.
    fn held_by_me(&mut self, target: &Target, tool: String, kind: Option<FixKind>) {
        let end = End::stopped(tool, kind);
        self.set_state(target, State::Ended(end.clone()));
        let told = self.fixes.mend(target).map_or_default(|m| m.told(&end));
        let waited = match self.turn.as_ref().map(|turn| &turn.phase) {
            Some(TurnPhase::Paused {
                cause, then: None, ..
            }) => !matches!(cause, PauseCause::Fix(_)),
            _ => false,
        };
        let Target::Part(part) = *target else {
            // The task asks for the fix again, and is refused with this text.
            return;
        };
        let broken = |status: PartStatus| status.health != PartHealth::Ready;
        if waited && self.part_now(part).is_some_and(broken) {
            self.fail_turn(told);
        }
    }

    /// The fix of `kind` ended, with `failed` when it says so itself: the full check decides.
    fn check_after(&mut self, target: &Target, kind: FixKind, failed: Option<String>) {
        let op = match target {
            Target::Part(_) if kind == FixKind::OtherAgent => None,
            Target::Part(part) => self.prove(*part),
            Target::Tool(tool) => self.check_need(tool),
            Target::Update(_) => None,
        };
        self.set_state(target, State::judging(Some(kind), failed, op));
    }

    fn check_need(&mut self, tool: &str) -> Option<u64> {
        let need = self.fixes.handlers.need(tool)?.need.clone();
        let op = self.next_op();
        let mut clock = self.clock.clone();
        let late = clock.now() + self.agent_check_limit();
        let judged = move |result| TaskMsg::Fix(FixMsg::Judged { op, result });
        let check = async move {
            tokio::select! {
                checked = need.check() => judged(checked),
                () = clock.wait(Some(late)) => judged(Err(CheckFault::Late.reason())),
            }
        };
        self.spawn_task(check, move |panic| judged(Err(panic)));
        Some(op)
    }

    /// Has `part` and what needs it checked anew, after it was brought up again when it is down. Returns
    /// the operation that comes first.
    pub(super) fn prove(&mut self, part: PartId) -> Option<u64> {
        if let Some(model) = &self.model_rx {
            // A fix of the model may have ended before its last report is read here.
            self.snap.model = model.borrow().clone();
        }
        self.check_anew(part);
        if part == PartId::Classifier {
            self.restart_checker();
            return None;
        }
        if part == PartId::agent(self.kind) {
            if matches!(self.runtime, Runtime::Failed { .. }) {
                self.restart_runtime();
            }
            return None;
        }
        let its = matches!(part, PartId::Ollama | PartId::LocalModel);
        let gave_up = matches!(self.snap.model.state, ModelState::Failed(_));
        if !its || !gave_up || self.model_rx.is_none() {
            return None;
        }
        // Its manager looks again at once, not at its next turn.
        let (op, model) = (self.next_op(), self.model.clone());
        let judged = move |result| TaskMsg::Fix(FixMsg::Judged { op, result });
        let step = MESSAGES.beginning.clone();
        let work = async move {
            model.pause(step).await;
            model.resume();
            judged(Ok(()))
        };
        self.spawn_task(work, move |panic| judged(Err(panic)));
        Some(op)
    }

    /// The full check after the fix of `kind` says how `target` is.
    fn judge(&mut self, target: &Target, kind: Option<FixKind>, failed: Option<String>) -> bool {
        let Target::Part(part) = *target else {
            self.set_state(target, State::Waiting);
            return true;
        };
        let moves = kind == Some(FixKind::OtherAgent);
        let judged = if moves {
            PartId::agent(self.kind)
        } else {
            part
        };
        if self.part_now(judged).is_none() {
            self.drop_mend(target);
            return false;
        }
        let Some(status) = self.settled_part(judged) else {
            return false;
        };
        let reason = match status.health {
            PartHealth::Failed { reason } => reason,
            PartHealth::Checking | PartHealth::Ready => {
                let end = if moves && judged == part {
                    // It works after all.
                    End::Ready(None)
                } else if moves {
                    End::OtherAgent(self.kind)
                } else {
                    End::Ready(kind)
                };
                self.set_state(target, State::Ended(end));
                if kind.is_some() && !moves {
                    self.fixes.note_mended(part);
                }
                return false;
            }
        };
        if !moves && self.meets_refusal(target, kind) {
            return false;
        }
        if let Some(kind) = kind {
            let stayed = (self.snap.switch.as_ref())
                .filter(|_| moves && judged == part)
                .and_then(|switch| switch.error.clone());
            let why = failed.or(stayed).unwrap_or(reason);
            self.spend(target, kind, How::Failed(why));
        }
        self.set_state(target, State::Waiting);
        true
    }

    pub(super) fn on_fix(&mut self, msg: FixMsg) {
        let of = |op: u64| move |by: &By| matches!(by, By::Work { op: its, .. } if *its == op);
        match msg {
            FixMsg::Step { op, step } => {
                self.log.info(Component::Engine, step.clone());
                self.heard(of(op), Some(step));
            }
            FixMsg::Ended { op, result } => {
                let mend = self.fixes.find(|mend| mend.works_by(of(op)));
                let Some(target) = mend.map(|mend| mend.target.clone()) else {
                    return;
                };
                let result = result.unwrap_or(Ok(()));
                let key = target.subject();
                self.hand_ended(&target, &key, result.map_err(|f| (f.reason, f.held)));
            }
            FixMsg::Judged { op, result } => {
                let judged = |mend: &Mend| matches!(mend.state, State::Judging { op: Some(its), .. } if its == op);
                let Some(mend) = self.fixes.find(judged) else {
                    return;
                };
                let State::Judging { kind, failed, op } = &mut mend.state else {
                    return;
                };
                if let Target::Part(_) = mend.target {
                    *op = None;
                    self.snap.model = self.model.status().borrow().clone();
                    return;
                }
                let (target, kind, failed) = (mend.target.clone(), *kind, failed.clone());
                match (result, kind) {
                    (Ok(()), kind) => {
                        self.set_state(&target, State::Ended(End::Ready(kind)));
                    }
                    (Err(reason), Some(kind)) => {
                        let why = failed.unwrap_or(reason);
                        self.spend(&target, kind, How::Failed(why));
                        self.set_state(&target, State::Waiting);
                    }
                    (Err(_), None) => self.set_state(&target, State::Waiting),
                }
            }
        }
    }

    /// The work in hand for `target` ended with `result`. `key` names what it leaves held.
    pub(super) fn hand_ended(
        &mut self,
        target: &Target,
        key: &str,
        result: Result<(), (String, Option<HoldReason>)>,
    ) {
        let again_at = self.clock.now() + self.config.settings.install().lock_poll;
        let Some(mend) = self.fixes.mend_mut(target) else {
            return;
        };
        let kind = match &mut mend.state {
            State::Stopping {
                by, stopper, left, ..
            } => {
                *left = Some((stopper.running(by), again_at));
                return;
            }
            State::Working(hand) => hand.kind,
            _ => return,
        };
        let failed = match result {
            Ok(()) => None,
            Err((_, Some(reason))) if reason.lasts() => {
                return self.hold(target, key, reason, Some(kind));
            }
            Err((why, held)) => {
                mend.no_network |= held == Some(HoldReason::Network);
                Some(why)
            }
        };
        self.check_after(target, kind, failed);
    }

    fn heard(&mut self, by: impl Fn(&By) -> bool, step: Option<String>) {
        let now = self.clock.now();
        let mend = self.fixes.find(|mend| mend.works_by(&by));
        if let Some(State::Working(hand)) = mend.map(|mend| &mut mend.state) {
            hand.heard_at = now;
            hand.step = step;
        }
    }

    /// The launch of the runtime said what it does.
    pub(super) fn hear_launch(&mut self) {
        self.heard(|by| matches!(by, By::Launch), None);
    }

    /// The preparation `op` of a switch's target did.
    pub(super) fn hear_switch(&mut self, op: u64, step: String) {
        let its = self.switch.as_ref().is_some_and(|s| s.prepare_op == op);
        let is = |by: &By| {
            matches!(by, By::Switch(of) if *of == op) || its && matches!(by, By::OtherAgent)
        };
        self.heard(is, Some(step));
    }

    pub(super) fn hear_tool(&mut self, tool: &str, step: String) {
        let its = |by: &By| matches!(by, By::Tool(name) if name == tool);
        self.heard(its, Some(step));
    }

    /// The manager installed `tool` for a fix or put it back, or did not.
    pub(super) fn on_tool_installed(&mut self, tool: &str, result: Result<(), FailedChange>) {
        let result = result.map_err(|failed| (format!("{:#}", failed.error), failed.held));
        let waiting = self.fixes.works_with(tool);
        let targets: Vec<Target> = waiting.map(|mend| mend.target.clone()).collect();
        for target in targets {
            self.hand_ended(&target, tool, result.clone());
        }
    }

    /// I restart the runtime: when EVY gave up on it, its list begins again.
    pub(super) fn restart_by_me(&mut self) {
        self.restart_runtime();
        let agent = Target::Part(PartId::agent(self.kind));
        if self.launches()
            && let Some(mend) = self.fixes.mend_mut(&agent)
            && matches!(mend.end(), Some(End::Told { .. }))
        {
            mend.begin_again();
        }
    }

    /// The fix that a call of `tool` has to wait for. It begins now when there is none.
    pub(super) fn request_fix(&mut self, tool: &str) -> Wanted {
        let target = Target::Tool(tool.to_owned());
        let Some(need) = self.fixes.handlers.need(tool) else {
            return Wanted::Nothing;
        };
        let missing = need.need.missing();
        if missing.is_none() {
            self.works_after_all(&target);
        } else if self.fixes.mend(&target).is_none() {
            self.add_mend(target, State::Waiting);
        }
        self.wanted_fix(tool)
    }

    /// `target` works, though I may have brought it myself since EVY gave up: nothing of it waits for me.
    pub(super) fn works_after_all(&mut self, target: &Target) {
        let Some(end) = self.fixes.mend(target).and_then(Mend::end).cloned() else {
            return;
        };
        if let End::Held { tool, reason, .. } = &end
            && !self.clear_hold(tool, reason)
        {
            return;
        }
        if !end.works() {
            self.set_state(target, State::Ended(End::Ready(None)));
        }
    }

    /// How the fix is that a call of `tool` asked for.
    pub(super) fn wanted_fix(&self, tool: &str) -> Wanted {
        match self.fixes.mend(&Target::Tool(tool.to_owned())) {
            None => Wanted::Nothing,
            Some(mend) => match mend.end() {
                None => Wanted::Waits(PauseCause::Fix(FixRequest {
                    tool: tool.to_owned(),
                    why: mend.trouble.clone(),
                })),
                Some(end) if end.works() => Wanted::Nothing,
                Some(end) => Wanted::Refused(mend.told(end)),
            },
        }
    }
}
