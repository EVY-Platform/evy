//! The question about the runs of a schedule that were missed: what it says, and its answers.

use anyhow::{Context as _, Result};
use evy_contracts::fill;
use evy_contracts::messages::{MessageButton, MessageKind};
use evy_contracts::parts::REPAIR_TEXT;
use evy_contracts::record::title_from_prompt;
use evy_contracts::schedule::{Occurrence, Schedule, time_zone};
use jiff::Timestamp;
use jiff::fmt::strtime;

use super::messages_state::Saying;

evy_contracts::wire_enum! {
    /// An answer to the question.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub(super) enum MissedChoice {
        /// One run now makes up for all that were missed.
        Run => "run",
        Skip => "skip",
    }
}

/// What the question says beside the missed runs themselves.
pub(super) struct Wording {
    /// At most so many characters of the prompt.
    pub(super) prompt_chars: usize,
    /// As many missed runs as a scan lists: there can be more.
    pub(super) listed: usize,
    /// I have other computers.
    pub(super) others: bool,
    /// The names of those that are not connected, and so did not say what they ran.
    pub(super) unreached: Vec<String>,
}

#[derive(Debug)]
pub(super) struct Question {
    /// When the first missed run was due.
    pub(super) since_ms: i64,
    pub(super) saying: Saying,
}

impl Wording {
    /// The question about the `missed` runs of `schedule`, oldest first. `None`: none was missed.
    pub(super) fn question(
        &self,
        schedule: &Schedule,
        missed: &[Occurrence],
    ) -> Result<Option<Question>> {
        let (Some(first), Some(last)) = (missed.first(), missed.last()) else {
            return Ok(None);
        };
        let texts = &REPAIR_TEXT.missed_run;
        let (text, shown) = match missed.len() {
            1 => (&texts.one, first),
            count if count >= self.listed => (&texts.many, first),
            _ => (&texts.several, last),
        };
        let zone = &schedule.recurrence.timezone;
        let zone = time_zone(zone).with_context(|| format!("unknown IANA time zone {zone:?}"))?;
        let when = Timestamp::from_millisecond(shown.due_ms)?.to_zoned_datetime(zone);
        let when = strtime::format(&texts.when, &when)?;
        let runs = missed.len();
        let count = runs.to_string();
        let prompt = title_from_prompt(&schedule.prompt, self.prompt_chars);
        // The prompt comes last: it is mine, and can hold what looks like a place to fill.
        let values = [("count", &*count), ("when", &when), ("prompt", &prompt)];
        let mut text = fill(text, &values);
        if !self.unreached.is_empty() {
            let computers = self.unreached.join(", ");
            let values = [("run", &*texts.run), ("computers", &computers)];
            text.push(' ');
            text.push_str(&fill(texts.unreached.of(runs), &values));
        } else if self.others {
            text.push(' ');
            text.push_str(texts.none_ran.of(runs));
        }
        let button = |choice: MissedChoice, label| MessageButton::answer(choice.as_str(), label);
        Ok(Some(Question {
            since_ms: first.due_ms,
            saying: Saying {
                kind: MessageKind::MissedRun,
                subject: schedule.version.clone(),
                conversation: Some(schedule.conversation_id.clone()),
                text,
                progress: None,
                buttons: vec![
                    button(MissedChoice::Run, &texts.run),
                    button(MissedChoice::Skip, &texts.skip),
                ],
                details: None,
                open: true,
            },
        }))
    }
}
