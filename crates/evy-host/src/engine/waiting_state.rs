//! The line of messages I sent: host-wide, first in, first out. Every message passes through it.
//!
//! The line is the only writer of the saved messages, apart from the save of a turn. It writes each
//! change before it makes it, so a restart finds the line as it was:
//!
//! | The message | Its row |
//! | --- | --- |
//! | joins the line | there, without a turn |
//! | starts a turn, or is taken by the running one | has that turn's id |
//! | is withdrawn, or its turn ends in any way | removed |
//!
//! Only a host that dies or stops on a failure leaves a row with a turn behind.

use std::collections::VecDeque;
use std::sync::Arc;

use anyhow::{Context as _, Result};

use crate::api::WaitingPrompt;
use crate::fresh::new_id;
use crate::store::Store;

/// A message in the line, with the turn that had it when the last run ended.
type InLine = (WaitingPrompt, Option<String>);

/// What one turn starts with.
pub(super) struct WaitingTask {
    /// A task that starts again keeps its id.
    pub(super) turn_id: String,
    pub(super) message: WaitingPrompt,
    /// What steered it in the last run, in order.
    pub(super) joined: Vec<WaitingPrompt>,
}

pub(super) struct WaitingLine {
    store: Arc<Store>,
    prompts: VecDeque<InLine>,
    /// `prompts` is not what [`Self::changed`] last returned.
    changed: bool,
    /// The most messages that wait for a turn of their own (`engine.max_waiting`).
    limit: usize,
}

impl WaitingLine {
    /// The line the last run left. The messages of a turn that never ended are at the front.
    pub(super) fn open(store: Arc<Store>, limit: usize) -> Result<Self> {
        let prompts = store.restore_waiting();
        let prompts = prompts.context("restoring the waiting messages")?.into();
        Ok(WaitingLine {
            store,
            prompts,
            changed: true,
            limit,
        })
    }

    /// Puts `prompt` at the end. `false`: the line is full. A task that starts again does not count.
    pub(super) fn add(&mut self, prompt: &WaitingPrompt) -> Result<bool> {
        let waiting = (self.prompts.iter()).filter(|(_, turn_id)| turn_id.is_none());
        if waiting.count() >= self.limit {
            return Ok(false);
        }
        self.store.add_waiting(prompt)?;
        self.prompts.push_back((prompt.clone(), None));
        self.changed = true;
        Ok(true)
    }

    /// Takes the message `message_id` out, wherever it stands. `None`: it is not in the line.
    pub(super) fn withdraw(&mut self, message_id: &str) -> Result<Option<WaitingPrompt>> {
        let Some(at) = self.position(message_id) else {
            return Ok(None);
        };
        self.store.remove_waiting(message_id)?;
        Ok(self.take(at))
    }

    /// Makes the message `message_id` part of the turn `turn_id`. `None`: it is not in the line.
    pub(super) fn hand(
        &mut self,
        message_id: &str,
        turn_id: &str,
    ) -> Result<Option<WaitingPrompt>> {
        let Some(at) = self.position(message_id) else {
            return Ok(None);
        };
        // The row of a task that starts again has its id already.
        if self.prompts[at].1.as_deref() != Some(turn_id) {
            self.store.hand_waiting(message_id, turn_id)?;
        }
        Ok(self.take(at))
    }

    /// `task`, which is at the front, has its turn now.
    pub(super) fn begin(&mut self, task: &WaitingTask) -> Result<()> {
        for prompt in [&task.message].into_iter().chain(&task.joined) {
            self.hand(&prompt.message_id, &task.turn_id)?;
        }
        Ok(())
    }

    /// The turn `turn_id` ended: the messages handed to it are done with. The save of a turn has
    /// already removed their rows.
    pub(super) fn settle(&self, turn_id: &str) -> Result<()> {
        self.store.settle_waiting(turn_id)
    }

    fn position(&self, message_id: &str) -> Option<usize> {
        (self.prompts.iter()).position(|(prompt, _)| prompt.message_id == message_id)
    }

    fn take(&mut self, at: usize) -> Option<WaitingPrompt> {
        self.changed = true;
        self.prompts.remove(at).map(|(prompt, _)| prompt)
    }

    /// The task whose turn it is: the front message, with all that its last turn had when it is one
    /// that starts again.
    pub(super) fn front(&self) -> Option<WaitingTask> {
        let (message, turn_id) = self.prompts.front()?;
        let joined = (self.prompts.iter().skip(1))
            .filter(|(_, other)| turn_id.is_some() && other == turn_id)
            .map(|(prompt, _)| prompt.clone());
        Some(WaitingTask {
            turn_id: turn_id.clone().unwrap_or_else(new_id),
            message: message.clone(),
            joined: joined.collect(),
        })
    }

    pub(super) fn first(&self) -> Option<&WaitingPrompt> {
        self.prompts.front().map(|(prompt, _)| prompt)
    }

    pub(super) fn get(&self, message_id: &str) -> Option<&WaitingPrompt> {
        let (prompt, _) = self.prompts.get(self.position(message_id)?)?;
        Some(prompt)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.prompts.is_empty()
    }

    /// Every waiting message, the next one to run first, if that changed since the last call.
    pub(super) fn changed(&mut self) -> Option<Vec<WaitingPrompt>> {
        let all = || (self.prompts.iter()).map(|(prompt, _)| prompt.clone());
        std::mem::take(&mut self.changed).then(|| all().collect())
    }
}
