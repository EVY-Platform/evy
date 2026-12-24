//! The line of messages I sent while EVY was working: host-wide, first in, first out.

use std::collections::VecDeque;

use crate::api::WaitingPrompt;

pub(super) struct WaitingLine {
    prompts: VecDeque<WaitingPrompt>,
    /// The most messages the line holds (`engine.max_waiting`).
    limit: usize,
}

impl WaitingLine {
    pub(super) fn new(limit: usize) -> Self {
        WaitingLine {
            prompts: VecDeque::new(),
            limit,
        }
    }

    /// Puts `prompt` at the end. A full line gives it back.
    pub(super) fn add(&mut self, prompt: WaitingPrompt) -> Result<(), WaitingPrompt> {
        if self.prompts.len() >= self.limit {
            return Err(prompt);
        }
        self.prompts.push_back(prompt);
        Ok(())
    }

    /// Takes the message `message_id` out, wherever it stands. `None`: it is not in the line.
    pub(super) fn withdraw(&mut self, message_id: &str) -> Option<WaitingPrompt> {
        let at = (self.prompts.iter()).position(|prompt| prompt.message_id == message_id)?;
        self.prompts.remove(at)
    }

    /// Takes the message whose turn it is out of the line.
    pub(super) fn take_front(&mut self) -> Option<WaitingPrompt> {
        self.prompts.pop_front()
    }

    pub(super) fn get(&self, message_id: &str) -> Option<&WaitingPrompt> {
        (self.prompts.iter()).find(|prompt| prompt.message_id == message_id)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.prompts.is_empty()
    }

    /// Every waiting message, the next one to run first.
    pub(super) fn views(&self) -> Vec<WaitingPrompt> {
        self.prompts.iter().cloned().collect()
    }
}
