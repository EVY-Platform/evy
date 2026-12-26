//! What a task asked to do, kept in the chat store until the task ends, so that a step that was done is
//! not done twice. The permission store records each step too, but not of which task it is.
//!
//! When the task pauses, each step it asked for so far is done, not done or unsure ([`Ended`]). I am
//! asked about each unsure change before the agent runs again ([`Core::ask_unsure`]), and a step the
//! agent then asks for again is matched with them by its tool and arguments ([`Core::done_or_skipped`]).
//! A step asked for twice with no pause between is an ordinary one.

use std::sync::atomic::Ordering;

use evy_contracts::messages::{EvyMessage, MessageButton, MessageKind};
use evy_contracts::parts::REPAIR_TEXT;
use evy_contracts::{Denial, fill, wire_name};

use super::Core;
use super::facts::Shown;
use super::grants::Refusal;
use super::messages_state::Saying;
use super::operations::{Outcome, only_reads};
use super::policy::Operation;
use super::recover_state::{
    Again, Ended, REPEAT, SKIP, changes, ended, own_answers, step_digest, step_words,
};
use crate::api::StoreName;
use crate::config::Component;
use crate::store::operations::{Link, TaskStep};

impl Core {
    /// The steps of the task in hand and what became of each. `None`: a store failed, and EVY stops.
    fn steps_so_far(&self) -> Option<Vec<(TaskStep, Ended)>> {
        let turn = self.turn.as_ref()?;
        self.hooks.step_reads.fetch_add(1, Ordering::Relaxed);
        let steps = match self.store.task_steps(&turn.turn_id) {
            Ok(steps) => steps,
            Err(e) => {
                self.store_failed(StoreName::Chat, &e);
                return None;
            }
        };
        let mut all = Vec::with_capacity(steps.len());
        for step in steps {
            match self.approvals.store.state(&step.operation) {
                Ok(recorded) => {
                    let ended = ended(&step, recorded);
                    all.push((step, ended));
                }
                Err(e) => {
                    self.permissions_failed("reading what became of a step", e);
                    return None;
                }
            }
        }
        Some(all)
    }

    /// Why the held step `id` is not to run: the task did the same before it paused, or it may have
    /// and is not to be repeated. A repeat I asked for goes ahead once. `None`: an ordinary step.
    pub(super) fn done_or_skipped(&self, id: &str) -> Option<Denial> {
        let turn = self.turn.as_ref()?;
        let earlier = turn.life.earlier;
        let (tool, op) = turn.approvals.step(id)?;
        if earlier == 0 || only_reads(op) {
            return None;
        }
        let digest = step_digest(tool, op.parameters());
        let Some(mut steps) = self.steps_so_far() else {
            return Some(Denial::StoreUnavailable);
        };
        steps.retain(|(step, _)| step.digest == digest);
        let since = steps.partition_point(|(step, _)| step.position <= earlier);
        let since = steps.split_off(since);
        let again = changes(&steps).first().map(|(_, again)| *again)?;
        match again {
            Again::Open => None,
            Again::Done => Some(Denial::AlreadyDone),
            Again::Skip | Again::Unsure { .. } => Some(Denial::Skipped),
            // One that is under way has its record, and so has one that ended.
            Again::Repeat => (since.iter())
                .any(|(_, ended)| matches!(ended, Ended::Done | Ended::Unsure))
                .then_some(Denial::AlreadyDone),
        }
    }

    /// Asks me about each change of the task that may have happened, unless it is asked already:
    /// whether one still waits for my answer. A scheduled run asks nothing: the step is skipped, and
    /// its report says so. Every step so far is of before the pause from now on. Called after every input,
    /// it reads the stores only when what they say of the steps can have changed.
    pub(super) fn ask_unsure(&mut self) -> bool {
        if let Some(waits) = self.turn.as_ref().and_then(|turn| turn.life.asked) {
            return waits;
        }
        let Some(steps) = self.steps_so_far() else {
            return true;
        };
        let Some(turn) = self.turn.as_mut() else {
            return false;
        };
        turn.life.earlier = steps.last().map_or(0, |(step, _)| step.position);
        turn.life.own_answers = own_answers(&steps);
        let (chat, scheduled) = (turn.conversation_id.clone(), turn.scheduled.is_some());
        let texts = &REPAIR_TEXT.paused;
        let mut waits = false;
        for (step, again) in changes(&steps) {
            let Again::Unsure { operation } = again else {
                continue;
            };
            let values = [("step", step.step.as_str())];
            if scheduled {
                self.save_answer(operation, SKIP);
                self.add_to_reply(&fill(&texts.skipped, &values));
                continue;
            }
            waits = true;
            let question = fill(&texts.unsure, &values);
            self.say(Saying {
                kind: MessageKind::UnsureAction,
                buttons: vec![
                    MessageButton::answer(REPEAT, &texts.repeat),
                    MessageButton::answer(SKIP, &texts.skip),
                ],
                open: true,
                ..Saying::notice(chat.clone(), operation.to_owned(), question)
            });
        }
        if let Some(turn) = self.turn.as_mut() {
            turn.life.asked = Some(waits);
        }
        waits
    }

    /// The stores have something new about the steps, for [`Self::ask_unsure`] to read.
    fn steps_changed(&mut self) {
        if let Some(turn) = self.turn.as_mut() {
            turn.life.asked = None;
        }
    }

    fn save_answer(&mut self, operation: &str, choice: &str) {
        self.steps_changed();
        if let Err(e) = self.store.answer_operation(operation, choice) {
            self.store_failed(StoreName::Chat, &e);
        }
    }

    /// The task goes on once every question has its answer ([`Self::resume_turn`]).
    pub(super) fn answer_unsure(&mut self, message: EvyMessage, choice: &str) {
        self.save_answer(&message.subject, choice);
        self.close_message(message);
    }

    /// The task in the chat `conversation_id` ended: nothing is left to say about its steps.
    pub(super) fn close_unsure(&mut self, conversation_id: &str) {
        let open: Vec<EvyMessage> = (self.snap.messages.iter())
            .filter(|m| m.kind == MessageKind::UnsureAction && m.conversation_id == conversation_id)
            .cloned()
            .collect();
        for message in open {
            self.close_message(message);
        }
    }

    /// What the agent is told when it goes on in its own chat: which steps are done, which of
    /// `not_started` did not run, and what I said about the unsure ones.
    pub(super) fn resume_prompt(&self, not_started: &[String]) -> Option<String> {
        let steps = self.steps_so_far()?;
        let changes = changes(&steps);
        let of = |wanted: Again<'_>| -> Vec<&str> {
            (changes.iter().filter(|(_, again)| *again == wanted))
                .map(|(step, _)| step.step.as_str())
                .collect()
        };
        let texts = &REPAIR_TEXT.resume_prompt;
        let lists = [
            (&texts.done, of(Again::Done)),
            (
                &texts.not_started,
                not_started.iter().map(String::as_str).collect(),
            ),
            (&texts.repeat, of(Again::Repeat)),
            (&texts.skip, of(Again::Skip)),
        ];
        let mut prompt = texts.begin.clone();
        for (about, steps) in lists.iter().filter(|(_, steps)| !steps.is_empty()) {
            prompt.push_str("\n\n");
            prompt.push_str(about);
            for step in steps {
                prompt.push('\n');
                prompt.push_str(&fill(&texts.step, &[("step", step)]));
            }
        }
        Some(prompt)
    }

    /// Records the outcome the hook reported for `operation`: whether it was recorded.
    pub(super) fn record_outcome(
        &mut self,
        operation: &str,
        ended: evy_contracts::Outcome,
    ) -> bool {
        self.steps_changed();
        let outcome = Outcome::from(ended);
        let refusal =
            match (self.approvals.store).record_outcome(operation, &outcome, self.clock.now_ms()) {
                Ok(()) => return true,
                Err(refusal) => refusal,
            };
        let doing = format!("recording the outcome of operation {operation}");
        match refusal {
            Refusal::Refused(code) => {
                let line = format!("{doing} refused: {}", wire_name(&code));
                self.log.warn(Component::Engine, line);
            }
            Refusal::Unavailable(e) => self.permissions_failed(doing, e),
        }
        false
    }

    /// Saves that the running task asked for `op`: whether it is saved. Before the step is recorded as
    /// dispatched, so a step that has no record did not start.
    pub(super) fn link_step(&self, op: &Operation, tool: &str, shown: &Shown) -> bool {
        let Some(turn) = self.turn.as_ref() else {
            return false;
        };
        let max = self.config.settings.engine().acp.limits.clip_bytes;
        let linked = self.store.link_operation(&Link {
            operation: op.id(),
            turn_id: &turn.turn_id,
            tool,
            digest: &step_digest(tool, op.parameters()),
            step: &crate::text::clip(&step_words(tool, shown), max),
            reads: only_reads(op),
        });
        if let Err(e) = &linked {
            self.chat_store_said(Component::Engine, e);
        }
        linked.is_ok()
    }
}
