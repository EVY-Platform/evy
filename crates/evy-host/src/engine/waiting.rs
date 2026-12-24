//! The line of messages I sent while EVY was working: host-wide, first in, first out.
//!
//! The line is the only writer of the saved messages, apart from the save of a turn. It writes each
//! change before it makes it, so a restart finds the line as it was:
//!
//! | The message | Its row |
//! | --- | --- |
//! | joins the line, or is kept by the agent for later | `waiting` |
//! | starts a turn, or is taken by the running one | `sent`, with that turn's id |
//! | is withdrawn or refused, or its turn ends in any way | removed |
//!
//! Only a host that dies leaves a `sent` row behind.

use std::collections::VecDeque;
use std::sync::Arc;

use anyhow::{Context as _, Result};

use crate::api::WaitingPrompt;
use crate::store::Store;

pub(super) struct WaitingLine {
    store: Arc<Store>,
    prompts: VecDeque<WaitingPrompt>,
    /// The most messages the line holds (`engine.max_waiting`).
    limit: usize,
}

impl WaitingLine {
    /// The line the last run left. What it handed to a turn that never ended is at the front.
    pub(super) fn open(store: Arc<Store>, limit: usize) -> Result<Self> {
        let prompts = store.restore_waiting();
        let prompts = prompts.context("restoring the waiting messages")?.into();
        Ok(WaitingLine {
            store,
            prompts,
            limit,
        })
    }

    /// Puts `prompt` at the end. `false`: the line is full.
    pub(super) fn add(&mut self, prompt: &WaitingPrompt) -> Result<bool> {
        if self.prompts.len() >= self.limit {
            return Ok(false);
        }
        self.store.add_waiting(prompt)?;
        self.prompts.push_back(prompt.clone());
        Ok(true)
    }

    /// Takes the message `message_id` out, wherever it stands. `None`: it is not in the line.
    pub(super) fn withdraw(&mut self, message_id: &str) -> Result<Option<WaitingPrompt>> {
        let Some(at) = self.position(message_id) else {
            return Ok(None);
        };
        self.store.remove_waiting(message_id)?;
        Ok(self.prompts.remove(at))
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
        self.store.hand_waiting(message_id, turn_id)?;
        Ok(self.prompts.remove(at))
    }

    /// The turn `turn_id` ended: the messages handed to it are done with.
    pub(super) fn settle(&self, turn_id: &str) -> Result<()> {
        self.store.settle_waiting(turn_id)
    }

    fn position(&self, message_id: &str) -> Option<usize> {
        (self.prompts.iter()).position(|prompt| prompt.message_id == message_id)
    }

    /// The message whose turn it is.
    pub(super) fn front(&self) -> Option<&WaitingPrompt> {
        self.prompts.front()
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
