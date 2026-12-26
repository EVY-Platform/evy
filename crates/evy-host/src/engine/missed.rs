//! Asks about the runs that were missed, one message for each schedule, and acts on the answer. The
//! scan of the schedules (`scheduler.rs`) says which runs those are.

use anyhow::Result;
use evy_contracts::messages::{EvyMessage, MessageKind};
use evy_contracts::record::short_id;

use super::Core;
use super::missed_state::{MissedChoice, Question, Wording};
use crate::api::PeerState;
use crate::config::Component;

impl Core {
    pub(super) fn missed_wording(&self) -> Wording {
        let limits = &self.config.settings.engine().limits;
        let unreached = (self.snap.peers.iter())
            .filter(|peer| peer.state != PeerState::Connected)
            .map(|peer| {
                let name = peer.name.as_deref();
                name.unwrap_or_else(|| short_id(&peer.id)).to_owned()
            });
        Wording {
            prompt_chars: limits.title_chars,
            listed: self.scheduler.settings.limits.missed_listed,
            unreached: unreached.collect(),
        }
    }

    /// Asks `questions` and no others: an open message about anything else is closed.
    pub(super) fn ask_about_missed(&mut self, questions: Vec<Question>) -> Result<()> {
        let asked = |message: &EvyMessage| {
            (questions.iter()).any(|question| question.saying.subject == message.subject)
        };
        let gone: Vec<EvyMessage> = (self.snap.messages.iter())
            .filter(|m| m.kind == MessageKind::MissedRun && !asked(m))
            .cloned()
            .collect();
        for message in gone {
            self.close_message(message);
        }
        for Question { since_ms, saying } in questions {
            // It was asked about these runs before, and closed while my other computers were
            // still to say what they ran.
            let earlier = if self.open_message(saying.kind, &saying.subject).is_none() {
                self.store.message(saying.kind, &saying.subject)?
            } else {
                None
            };
            match earlier.filter(|earlier| earlier.created_at_ms >= since_ms) {
                Some(earlier) => self.keep_message(saying.over(&earlier)),
                None => self.say(saying),
            }
        }
        Ok(())
    }

    pub(super) fn answer_missed(&mut self, message: EvyMessage, choice: &str) {
        match self.settle_missed(&message, choice) {
            Ok(Some(changed)) => self.say(changed.saying),
            Ok(None) => self.close_message(message),
            Err(error) => {
                let error = error.context("recording a missed-run decision");
                self.chat_store_said(Component::Scheduler, &error);
            }
        }
    }

    /// Looks at the missed runs again and does what I chose when `message` is still the question about
    /// them. Else returns the question to ask instead, if any was missed.
    fn settle_missed(&mut self, message: &EvyMessage, choice: &str) -> Result<Option<Question>> {
        let schedules = self.store.schedules()?;
        let Some(schedule) = (schedules.iter()).find(|s| s.version == message.subject) else {
            return Ok(None);
        };
        let now = self.clock.now_ms();
        let (missed, _) = self.scheduler.due(&self.store, schedule, now, false)?;
        let question = self.missed_wording().question(schedule, &missed)?;
        let Some(question) = question else {
            return Ok(None);
        };
        if question.saying.text != message.text {
            return Ok(Some(question));
        }
        let run = choice == MissedChoice::Run.as_str();
        self.decide_missed(&schedule.id, &schedule.version, run)?;
        Ok(None)
    }
}
