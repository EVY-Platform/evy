//! What a task asked to do, kept in the chat store until the task ends, so that a step that was done is
//! not done twice. The permission store records each step too, but not of which task it is.
//!
//! When the task pauses, each step it asked for so far is done, not done or unsure ([`Ended`]). I am
//! asked about each unsure change before the agent runs again ([`Core::ask_unsure`]), and a step the
//! agent then asks for again is matched with them by its tool and arguments ([`Core::done_or_skipped`]).
//! A step asked for twice with no pause between is an ordinary one.

use std::collections::BTreeMap;

use evy_contracts::messages::{EvyMessage, MessageButton, MessageKind};
use evy_contracts::parts::REPAIR_TEXT;
use evy_contracts::{Denial, fill, wire_name};
use serde_json::Value;

use super::Core;
use super::facts::Shown;
use super::grants::Refusal;
use super::messages_state::Saying;
use super::operations::{Outcome, State, only_reads};
use super::policy::Operation;
use crate::api::StoreName;
use crate::config::Component;
use crate::digest::sha256_hex;
use crate::store::{Link, TaskStep};

/// The answers to the question about an unsure change, as they are saved.
const REPEAT: &str = "repeat";
const SKIP: &str = "skip";

/// What tells one step from another: its tool and its arguments, whatever the order of their names.
pub(super) fn step_digest(tool: &str, arguments: &Value) -> String {
    sha256_hex(
        Value::from(vec![Value::from(tool), arguments.clone()])
            .to_string()
            .as_bytes(),
    )
}

/// The step in the words I am asked about it with.
pub(super) fn step_words(tool: &str, shown: &Shown) -> String {
    match shown {
        Shown::Command { command, .. } => command.clone(),
        Shown::File { path } => format!("{tool} {path}"),
        Shown::Page { url, .. } => format!("{tool} {url}"),
        Shown::Tool | Shown::Unknown => tool.to_owned(),
    }
}

/// What became of a step whose agent was stopped.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ended {
    NotStarted,
    Done,
    /// The tool itself said so, and the agent saw it.
    Failed,
    Unsure,
}

fn ended(step: &TaskStep, recorded: Option<State>) -> Ended {
    match recorded {
        _ if step.result.is_some() => Ended::Done,
        _ if step.unsure => Ended::Unsure,
        None => Ended::NotStarted,
        Some(State::Completed) => Ended::Done,
        Some(State::Failed) => Ended::Failed,
        Some(State::Dispatching | State::Unknown) => Ended::Unsure,
    }
}

/// What holds for a change that is asked for again.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Again<'a> {
    /// An ordinary step.
    Open,
    Done,
    /// `operation` may have happened, and I did not say what to do.
    Unsure {
        operation: &'a str,
    },
    Repeat,
    Skip,
}

/// What holds for each change of `steps`, by its digest, in the order each was last asked for.
fn changes(steps: &[(TaskStep, Ended)]) -> Vec<(&TaskStep, Again<'_>)> {
    let mut last: BTreeMap<&str, (&TaskStep, Again<'_>)> = BTreeMap::new();
    for (step, ended) in steps.iter().filter(|(step, _)| !step.reads) {
        let before = last
            .get(step.digest.as_str())
            .map_or(Again::Open, |(_, a)| *a);
        let again = match (ended, step.answer.as_deref()) {
            // The repeat I asked for was made, and the agent saw how it failed.
            (Ended::Failed, _) if before == Again::Repeat => Again::Open,
            (Ended::NotStarted | Ended::Failed, _) => before,
            (Ended::Done, _) => Again::Done,
            (Ended::Unsure, Some(REPEAT)) => Again::Repeat,
            (Ended::Unsure, Some(_)) => Again::Skip,
            (Ended::Unsure, None) => Again::Unsure {
                operation: &step.operation,
            },
        };
        last.insert(&step.digest, (step, again));
    }
    let mut changes: Vec<_> = last.into_values().collect();
    changes.sort_by_key(|(step, _)| step.position);
    changes
}

/// What EVY's own tools answered in `steps`, each with the digest of its call.
fn own_answers(steps: &[(TaskStep, Ended)]) -> Vec<(String, Value)> {
    let answered =
        (steps.iter()).filter_map(|(step, _)| Some((step.digest.clone(), step.result.clone()?)));
    answered.collect()
}

impl Core {
    /// The steps of the task in hand and what became of each. `None`: a store failed, and EVY stops.
    fn steps_so_far(&self) -> Option<Vec<(TaskStep, Ended)>> {
        let turn = self.turn.as_ref()?;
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
            Again::Repeat => (since.iter().rev()).find_map(|(_, ended)| match ended {
                Ended::Done | Ended::Unsure => Some(Denial::AlreadyDone),
                Ended::NotStarted | Ended::Failed => None,
            }),
        }
    }

    /// Asks me about each change of the task that may have happened, unless it is asked already:
    /// whether one still waits for my answer. A scheduled run asks nothing: the step is skipped, and
    /// its report says so. Every step so far is of before the pause from now on.
    pub(super) fn ask_unsure(&mut self) -> bool {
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
        waits
    }

    fn save_answer(&self, operation: &str, choice: &str) {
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
    pub(super) fn record_outcome(&self, operation: &str, ended: evy_contracts::Outcome) -> bool {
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
