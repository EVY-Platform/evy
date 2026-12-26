//! How a turn begins: my next task or a scheduled one gets its chat and a session. Also what holds
//! the work back, for the app, and the messages EVY does not take.

use anyhow::Context as _;
use evy_contracts::parts::Blocked;
use evy_contracts::record::TurnBody;

use super::Core;
use super::switch_state::Held;
use super::turn::Turn;
use super::turn_state::ScheduledTurn;
use super::waiting_state::WaitingTask;
use crate::api::{Event, PromptRefusal, StoreName, WaitingPrompt};
use crate::config::Component;
use crate::fresh::new_id;
use crate::store::{RuntimeSession, Store};

/// A chat as the store has it, read for a turn in it.
pub(super) struct Chat {
    history: Vec<TurnBody>,
    /// Its native session on the current runtime.
    session: Option<RuntimeSession>,
}

impl Core {
    /// Starts the turn of `task` in its `chat`. The caller checked that none runs and that nothing
    /// blocks, and the rows of the task have its id.
    pub(super) fn admit_prompt(&mut self, task: WaitingTask, chat: Chat) {
        let WaitingTask {
            turn_id,
            message,
            joined,
        } = task;
        let mut turn = self.open_turn(turn_id, message.conversation_id, message.text, chat);
        turn.message_id = Some(message.message_id);
        let started = turn.started_event();
        let mut told = Vec::new();
        for prompt in joined {
            let message = turn.steering_message(prompt.text);
            turn.steering.taken.push(message.clone());
            told.push(Event::PromptSteered {
                message_id: prompt.message_id,
                turn_id: turn.turn_id.clone(),
                message,
            });
        }
        let asked = turn.said();
        self.turn = Some(turn);
        self.defer_intent(asked);
        self.emit(started);
        for event in told {
            self.emit(event);
        }
    }

    /// Prepares the turn of the scheduled `run`. It carries no instruction of mine, so nothing is
    /// extracted for it.
    pub(super) fn admit_scheduled(
        &mut self,
        conversation_id: String,
        text: String,
        run: ScheduledTurn,
    ) {
        let Some(chat) = self.read_chat(&conversation_id) else {
            return;
        };
        let mut turn = self.open_turn(new_id(), conversation_id, text, chat);
        turn.scheduled = Some(run);
        self.turn = Some(turn);
    }

    /// Reads the chat `conversation_id` for a turn. EVY stops when it cannot.
    pub(super) fn read_chat(&self, conversation_id: &str) -> Option<Chat> {
        let read = (self.store.turns(conversation_id)).and_then(|history| {
            let session = self.store.runtime_session(conversation_id, self.kind)?;
            Ok(Chat { history, session })
        });
        match read.context("reading a chat") {
            Ok(chat) => Some(chat),
            Err(e) => {
                self.store_failed(StoreName::Chat, &e);
                None
            }
        }
    }

    /// A turn for `text` in `chat`, whose session is being opened.
    fn open_turn(
        &mut self,
        turn_id: String,
        conversation_id: String,
        text: String,
        chat: Chat,
    ) -> Turn {
        let base: Vec<String> = chat.history.iter().map(|t| t.id.clone()).collect();
        let base_hash = Store::history_hash(&base);
        let job = self.session_job(
            &conversation_id,
            chat.history,
            chat.session.as_ref(),
            base_hash,
        );
        let op = self.open_session(job);
        self.new_turn(turn_id, conversation_id, text, base, op)
    }

    pub(super) fn held_by(&self) -> Option<Held<'_>> {
        let switch = self.switch.as_ref().map(Held::Switch);
        switch.or_else(|| self.tools.holding().map(Held::Update))
    }

    /// Puts what holds the work back in the snapshot.
    pub(super) fn show_blocked(&mut self) {
        let blocked = self.blocked();
        self.snap.refuses = blocked.as_ref().map(refusal);
        self.snap.blocked = blocked;
    }

    /// EVY does not take `prompt`, which it has not saved: it goes back to the app whole. `why` is
    /// for the log.
    pub(super) fn refuse_prompt(&self, prompt: WaitingPrompt, reason: PromptRefusal, why: &str) {
        let line = format!("prompt refused: {why}");
        self.log.info(Component::Engine, line);
        self.emit(Event::PromptRefused {
            message_id: prompt.message_id,
            conversation_id: prompt.conversation_id,
            text: prompt.text,
            reason,
        });
    }
}

fn refusal(blocked: &Blocked) -> PromptRefusal {
    match blocked {
        Blocked::Closing => PromptRefusal::Closing,
        &Blocked::SwitchingBack { to } => PromptRefusal::SwitchingBack { to },
        &Blocked::Switching { to } => PromptRefusal::Switching { to },
        Blocked::Updating { .. } => PromptRefusal::Updating,
        Blocked::Failed { .. } => PromptRefusal::RuntimeFailed,
        Blocked::GettingReady { .. } => PromptRefusal::NotReady,
    }
}
