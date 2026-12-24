//! Messages I send while a turn runs: each waits in line, and one about the task in hand steers it.
//!
//! [`Core::take_prompt`] puts a message in line and has the local model read it
//! ([`super::intent::steer`]). [`Core::steer_next`] gives the running agent the ones that are about
//! its task, one at a time, and [`Core::on_steered`] does what the agent's answer says. Whatever
//! does not steer runs as a turn of its own ([`Core::start_waiting`]).
//!
//! Only a message that arrives from me during the turn is ever read. One that a restart put back in
//! line ([`super::waiting::WaitingLine::open`]) is not, and so never steers.

use anyhow::Result;
use evy_contracts::record::{SteeringMessage, said};

use super::intent::Failure;
use super::intent::steer::{SteerAbout, SteerQuestion, SteerReading};
use super::steer_state::{HeldPrompt, Unannounced};
use super::turn_state::{AbortOnDrop, Origin, TurnPhase};
use super::{Core, Exit, TaskMsg};
use crate::acp::{Steered, TurnEvent, TurnOutcome};
use crate::api::{Event, PromptRefusal, WaitingPrompt};
use crate::config::Component;
use crate::store::Store;

impl Core {
    /// A message I sent: it starts a turn, or waits in line while one runs.
    pub(super) fn take_prompt(&mut self, prompt: WaitingPrompt) {
        if self.turn.is_none() || self.admission_error().is_some() {
            return self.admit_mine(prompt);
        }
        let message_id = prompt.message_id.clone();
        let question = self.steer_question(&prompt);
        let refusal = match self.waiting.add(&prompt) {
            Ok(true) => None,
            Ok(false) => Some((PromptRefusal::LineFull, "the line is full".to_owned())),
            Err(e) => Some((PromptRefusal::NotSaved, format!("{e:#}"))),
        };
        if let Some(refusal) = refusal {
            let origin = Origin::Owner { message_id };
            return self.refuse_prompt(prompt.conversation_id, prompt.text, &origin, refusal);
        }
        if let Some(question) = question {
            self.read_steer(message_id, question);
        }
    }

    fn admit_mine(&mut self, prompt: WaitingPrompt) {
        let origin = Origin::Owner {
            message_id: prompt.message_id,
        };
        self.admit_prompt(prompt.conversation_id, prompt.text, origin);
    }

    pub(super) fn withdraw_waiting(&mut self, message_id: &str) {
        let withdrawn = self.waiting.withdraw(message_id);
        let Some(withdrawn) = self.line_saved(withdrawn) else {
            return;
        };
        let line = if let Some(prompt) = withdrawn {
            let line = format!("message withdrawn in {}", prompt.conversation_id);
            let held = (self.held.as_mut()).filter(|held| held.message_id == message_id);
            if let Some(held) = held {
                held.withdrawn = Some(prompt);
            } else if let Some(turn) = self.turn.as_mut() {
                turn.steering.withdraw(prompt);
            }
            line
        } else {
            "message not withdrawn: it is not waiting".to_owned()
        };
        self.log.info(Component::Engine, line);
    }

    /// What a change of the line returned. One that could not be written stops the host: the next
    /// start would lose a message or run one twice.
    pub(super) fn line_saved<T>(&mut self, changed: Result<T>) -> Option<T> {
        match changed {
            Ok(value) => Some(value),
            Err(e) => {
                self.log.error(Component::Engine, format!("{e:#}"));
                self.stop = Some(Exit::Abort("the waiting messages could not be saved"));
                None
            }
        }
    }

    /// Starts the next message once nothing runs and EVY takes prompts: the one the agent holds,
    /// else the front of the line. Called after every input, so the line moves on after a turn, a
    /// switch or a restart alike, and never while one of them is half done. A message that cannot
    /// start is refused, and the next one gets its turn.
    pub(super) fn start_waiting(&mut self) {
        if self.turn.is_some() || self.stop.is_some() {
            return;
        }
        // A connection that ended took what its agent held with it, and the message still waits.
        if let Some(held) = self.held.take()
            && self.admission_error().is_none()
            && (self.conn()).is_some_and(|conn| conn.id() == held.conn_id)
        {
            self.start_held(held);
        }
        while self.turn.is_none()
            && self.admission_error().is_none()
            && self.stop.is_none()
            && let Some(prompt) = self.waiting.front().cloned()
        {
            let message_id = prompt.message_id.clone();
            self.admit_mine(prompt);
            self.leave_line(&message_id);
        }
    }

    /// The message `message_id` starts the active turn, or was refused when there is none.
    fn leave_line(&mut self, message_id: &str) {
        let left = match &self.turn {
            Some(turn) => self.waiting.hand(message_id, &turn.turn_id),
            None => self.waiting.withdraw(message_id),
        };
        self.line_saved(left);
    }

    /// What to ask about `prompt`. `None` when it cannot be about the running task: that task is in
    /// another chat, carries no instruction of mine, or is being stopped.
    fn steer_question(&self, prompt: &WaitingPrompt) -> Option<SteerQuestion> {
        let turn = self.turn.as_ref()?;
        let mine = turn.conversation_id == prompt.conversation_id && turn.scheduled.is_none();
        (mine && !turn.cancelling).then(|| SteerQuestion {
            task: turn.user_text.clone(),
            message: prompt.text.clone(),
        })
    }

    /// Reads the message off the loop. The reading is cancelled when the turn is retired.
    fn read_steer(&mut self, message_id: String, question: SteerQuestion) {
        let Some(generation) = self.turn.as_ref().map(|turn| turn.generation) else {
            return;
        };
        let conn_id = self.conn().map(|conn| conn.id());
        let timeout = self.config.settings.engine().steer.timeout;
        let reader = self.steer_reader.clone();
        let read = message_id.clone();
        let answer = move |result| TaskMsg::SteerRead {
            generation,
            conn_id,
            message_id: read,
            result,
        };
        let failed = answer.clone();
        let task = self.spawn_task(
            async move {
                let reading = tokio::time::timeout(timeout, reader.read(question)).await;
                answer(reading.unwrap_or_else(|_| Err(Failure::Timeout).into()))
            },
            move |_| failed(Err(Failure::Unreachable).into()),
        );
        if let Some(turn) = self.turn.as_mut() {
            turn.steering.read(message_id, AbortOnDrop(task));
        }
    }

    /// An answer for a turn that ended changes nothing: the message is in line and runs next.
    pub(super) fn on_steer_read(
        &mut self,
        generation: u64,
        conn_id: Option<u64>,
        message_id: &str,
        reading: SteerReading,
    ) {
        let current = self.conn().map(|conn| conn.id());
        let turn =
            (self.turn.as_mut()).filter(|turn| turn.generation == generation && current == conn_id);
        let Some(turn) = turn else {
            return;
        };
        if let Some(reason) = reading.failure {
            let line = format!("could not tell what a waiting message is about ({reason})");
            self.log.info(Component::Engine, line);
        }
        let steers = reading.about == SteerAbout::Now && !turn.cancelling;
        turn.steering.answered(message_id, steers);
    }

    /// Gives the running agent the next message about its task. Called after every input, so a
    /// message waits for the prompt to be sent, for the one before it, and for me to answer every
    /// permission question: it is never itself such an answer.
    pub(super) fn steer_next(&mut self) {
        let Some(conn) = self.conn().cloned() else {
            return;
        };
        let adapter = self.adapter(self.kind);
        let held = self.held.is_some();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.cancelling || held || turn.approvals.asking() {
            return;
        }
        let Some(session_id) = turn.streaming_session().map(str::to_owned) else {
            return;
        };
        let Some(message_id) = turn.steering.send_next() else {
            return;
        };
        let generation = turn.generation;
        let Some(text) = (self.waiting.get(&message_id)).map(|prompt| prompt.text.clone()) else {
            turn.steering.landed();
            return;
        };
        let conn_id = conn.id();
        let answer = move |steered| TaskMsg::Steered {
            generation,
            conn_id,
            message_id,
            steered,
        };
        let failed = answer.clone();
        self.spawn_task(
            async move { answer(adapter.steer(&conn, &session_id, &text).await) },
            move |_| failed(Steered::Refused),
        );
    }

    /// The agent answered for the message in flight. A turn waits for this answer before it ends
    /// ([`Self::on_stream_event`]), so it is still there unless its connection is gone; then the
    /// message is in line for the next one.
    pub(super) fn on_steered(
        &mut self,
        generation: u64,
        conn_id: u64,
        message_id: &str,
        steered: Steered,
    ) {
        let current = self.conn().map(|conn| conn.id());
        let turn = (self.turn.as_mut())
            .filter(|turn| turn.generation == generation && current == Some(conn_id));
        let Some(turn) = turn else {
            return;
        };
        let withdrawn = turn.steering.landed();
        match steered {
            // One I took back too late is part of the turn all the same.
            Steered::Taken => {
                let handed = self.waiting.hand(message_id, &turn.turn_id);
                let handed = self.line_saved(handed).flatten();
                if let Some(prompt) = withdrawn.or(handed) {
                    self.join_turn(prompt);
                }
            }
            Steered::Held(stream) => {
                let Some(session_id) = turn.streaming_session().map(str::to_owned) else {
                    return;
                };
                self.held = Some(HeldPrompt {
                    session_id,
                    conn_id,
                    sent_to: turn.turn_id.clone(),
                    stream,
                    withdrawn,
                    message_id: message_id.to_owned(),
                });
            }
            Steered::NotRunning | Steered::Refused => {}
        }
    }

    /// The running turn has the message: it leaves the line, and what I ask for is read again.
    fn join_turn(&mut self, prompt: WaitingPrompt) {
        let at_ms = self.clock.now_ms();
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        turn.steering.taken.push(SteeringMessage {
            text: prompt.text,
            at_ms,
        });
        let turn_id = turn.turn_id.clone();
        let asked = (!turn.cancelling).then(|| said(&turn.user_text, &turn.steering.taken));
        let line = format!("turn {turn_id} took a message sent while it ran");
        self.log.info(Component::Engine, line);
        self.emit(Event::PromptSteered {
            message_id: prompt.message_id,
            turn_id,
        });
        if let Some(asked) = asked {
            self.reread_intent(asked);
        }
    }

    /// Starts the turn of the message the agent already runs. I am told of it once the agent shows
    /// something of it ([`Self::announce_held`]).
    fn start_held(&mut self, held: HeldPrompt) {
        let withdrawn = held.withdrawn.is_some();
        let prompt = (held.withdrawn).or_else(|| self.waiting.get(&held.message_id).cloned());
        let Some(prompt) = prompt else {
            return;
        };
        let chat = prompt.conversation_id;
        let base = match self.held_base(&chat) {
            Ok(base) => base,
            Err(e) => {
                self.log
                    .error(Component::Engine, format!("reading {chat}: {e:#}"));
                if let Some(conn) = self.conn() {
                    conn.cancel(&held.session_id);
                }
                self.leave_line(&held.message_id);
                let origin = Origin::Owner {
                    message_id: held.message_id,
                };
                let why = format!("EVY couldn't read this chat: {e:#}");
                let refusal = (PromptRefusal::ChatUnreadable, why);
                return self.refuse_prompt(chat, prompt.text, &origin, refusal);
            }
        };
        let (base, clean) = base;
        let generation = self.next_op();
        let mut turn = self.new_turn(chat, prompt.text.clone(), base, generation);
        turn.unsaved = (!clean).then(|| held.sent_to.clone());
        self.snap.runtime.session_id = Some(held.session_id.clone());
        turn.phase = TurnPhase::Streaming {
            session_id: held.session_id,
            stream: held.stream,
        };
        turn.unannounced = Some(Unannounced {
            message_id: held.message_id.clone(),
            sent_to: held.sent_to,
            withdrawn,
        });
        self.turn = Some(turn);
        self.leave_line(&held.message_id);
        self.tool_server
            .publish(|stamp| stamp.turn = Some(generation));
        self.defer_intent(prompt.text);
        if withdrawn {
            self.cancel_turn();
        }
    }

    /// The saved turns of `chat`, and whether its native session holds exactly those. The session
    /// is dirty from here on, as before every prompt.
    fn held_base(&self, chat: &str) -> Result<(Vec<String>, bool)> {
        let base = self.store.turn_ids(chat)?;
        let row = self.store.runtime_session(chat, self.kind)?;
        self.store.mark_runtime_session_dirty(chat, self.kind)?;
        let hash = Store::history_hash(&base);
        let clean = row.is_some_and(|row| !row.dirty && row.seen_hash == hash);
        Ok((base, clean))
    }

    /// Tells me of the turn of a message the agent held, at the first sign that it runs.
    pub(super) fn announce_held(&mut self) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        if turn.unannounced.take().is_some() {
            let event = turn.started_event();
            self.emit(event);
        }
    }

    /// The next event of the turn's stream. The end of a turn waits for the answer about a message
    /// in flight, so that the turn is saved with every message it took.
    pub(super) fn on_stream_event(&mut self, event: Option<TurnEvent>) -> Option<Exit> {
        let turn = self.turn.as_mut()?;
        let event = match event {
            Some(TurnEvent::Done(outcome)) => {
                let taken = matches!(outcome, TurnOutcome::EndTurn);
                let stopped = matches!(outcome, TurnOutcome::Cancelled);
                // Nothing came of the message the agent held: there is no turn to tell me of.
                let empty = (turn.unannounced).take_if(|held| taken || (stopped && held.withdrawn));
                if let Some(held) = empty {
                    self.retire_turn();
                    if taken {
                        self.emit(Event::PromptSteered {
                            message_id: held.message_id,
                            turn_id: held.sent_to,
                        });
                    }
                    return None;
                }
                Some(TurnEvent::Done(turn.steering.end(outcome)?))
            }
            event => event,
        };
        if !matches!(event, Some(TurnEvent::Usage { .. })) {
            self.announce_held();
        }
        self.on_turn_event(event)
    }
}
