//! Steering the turn in hand, in the two forms agents have. ACP v1 has none of its own.
//!
//! One is the extension method `_session/steering`, which answers what became of the message. The
//! other is a second `session/prompt` in the session of the one in flight, whose answer is only a
//! line of text. Either way the stream of the steered prompt says what became of the message
//! ([`TurnEvent::Steered`]), before its `Done`.

use anyhow::Result;
use evy_contracts::ACP;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::error::RpcError;
use super::{
    AcpConnection, Call, Dispatcher, Form, Operation, Pending, Prompt, PromptStream, SentPrompt,
    State, Steer, Steered, TurnEvent, TurnOutcome, permission, prompt_params,
};
use crate::channel;
use crate::config::Component;
use crate::log::LogSink;

/// The params of `_session/steering`. `promptRequired` asks the agent not to start a turn with the
/// message when none runs.
fn request(session_id: &str, text: &str) -> Value {
    json!({
        "sessionId": session_id,
        "prompt": [{"type": "text", "text": text}],
        "_meta": {"steering": {"idleBehavior": "promptRequired"}},
    })
}

/// What `_session/steering` answers.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
enum Outcome {
    Injected,
    PromptRequired,
    Failed,
    #[serde(other)]
    Unknown,
}

impl Steer {
    fn settle(self, became: Steered) {
        channel::tell(&self.steered, TurnEvent::Steered(became));
        if let Form::Method { ended: Some(end) } = self.form {
            channel::tell(&self.steered, TurnEvent::Done(end));
        }
    }

    /// The connection closed before the agent answered.
    pub(super) fn lost(self, log: &LogSink) {
        log_refusal(log, &self.session_id, "connection_closed");
        self.settle(Steered::Refused);
    }
}

/// Logs why by `reason` alone: the message is the owner's.
fn log_refusal(log: &LogSink, session_id: &str, reason: &str) {
    let line = format!("steering in {session_id} refused: {reason}");
    log.warn(Component::Acp, line);
}

impl AcpConnection {
    /// Steers the prompt in flight in `session_id` with the `_session/steering` extension method,
    /// if the agent advertised it. As [`Self::steer_by_command`] otherwise, but never
    /// [`Steered::Held`]: the agent is asked to keep nothing when no turn runs.
    pub fn steer_by_method(&self, session_id: &str, text: &str) -> bool {
        let params = (self.steering)
            .then(|| request(session_id, text))
            .ok_or("not_advertised");
        let form = Form::Method { ended: None };
        self.steer(session_id, ACP.methods.session_steering, params, form)
    }

    /// Steers the prompt in flight in `session_id` with a second `session/prompt` holding
    /// `command`, for an agent that answers it with a message starting with `notice` once the turn
    /// has it. The notice never reaches a stream.
    ///
    /// The stream of the steered prompt then has one [`TurnEvent::Steered`]. One message at a time:
    /// another meanwhile is [`Steered::Refused`]. `false`, sending nothing, when no prompt runs
    /// there or it is being cancelled: the agent would run the message as a prompt of its own.
    pub fn steer_by_command(&self, session_id: &str, command: &str, notice: &str) -> bool {
        let params = prompt_params(session_id, command).map_err(|_invalid| "not_encoded");
        let notice = notice.to_owned();
        let form = Form::Command { notice };
        self.steer(session_id, ACP.methods.session_prompt, params, form)
    }

    fn steer(
        &self,
        session_id: &str,
        method: &str,
        params: Result<Value, &'static str>,
        form: Form,
    ) -> bool {
        // Checked and sent under one lock, so the prompt cannot end in between.
        let mut state = self.shared.lock();
        let live = (state.live_prompt()).filter(|prompt| prompt.session_id == session_id);
        let Some(steered) = live.map(|prompt| prompt.tx.clone()) else {
            return false;
        };
        let steer = Steer {
            session_id: session_id.to_owned(),
            steered: steered.clone(),
            form,
        };
        let sent = params.and_then(|params| {
            (self.send_locked(&mut state, method, params, Pending::Steer(steer)))
                .map_err(|_busy| "steer_in_flight")
        });
        if let Err(reason) = sent {
            log_refusal(&self.log, session_id, reason);
            channel::tell(&steered, TurnEvent::Steered(Steered::Refused));
        }
        true
    }
}

impl State {
    /// Whether `text`, a message chunk in `session_id`, is the notice that a steering message was
    /// taken, by the prompt in flight or by the one before it. The stream concerned is told, and
    /// the request of the message then only waits for its empty response.
    pub(super) fn takes_notice(&mut self, session_id: &str, text: &str) -> bool {
        let steer = (self.steer).take_if(|(_, steer)| {
            steer.session_id == session_id
                && matches!(&steer.form, Form::Command { notice } if text.starts_with(notice))
        });
        let held = |(_, operation): &mut (u64, Operation)| {
            matches!(operation, Operation::Prompt(Prompt { session_id: own, notice: Some(notice), .. })
                if own == session_id && text.starts_with(notice.as_str()))
        };
        let id = if let Some((id, steer)) = steer {
            steer.settle(Steered::Taken);
            id
        } else if let Some((id, Operation::Prompt(prompt))) = self.operation.take_if(held) {
            let end = TurnEvent::Done(TurnOutcome::TakenBefore);
            channel::tell(&prompt.tx, end);
            id
        } else {
            return false;
        };
        self.calls
            .insert(id, Call::unread(ACP.methods.session_prompt));
        true
    }
}

impl Dispatcher {
    /// The agent answered the request of `steer` itself.
    pub(super) fn steer_answered(&self, steer: Steer, answer: Result<Value, RpcError>) {
        let refusal = match (&steer.form, answer) {
            // Its notice did not come, nor did the steered prompt end: some other answer.
            (Form::Command { .. }, _) => Some("not_confirmed"),
            (Form::Method { .. }, Err(e)) => {
                let line = format!("{} failed: {e}", ACP.methods.session_steering);
                self.log.warn(Component::Acp, line);
                Some("request_failed")
            }
            (Form::Method { .. }, Ok(result)) => match Outcome::deserialize(&result["outcome"]) {
                Ok(Outcome::Injected) => None,
                Ok(Outcome::PromptRequired) => Some("prompt_required"),
                Ok(Outcome::Failed) => Some("failed"),
                Ok(Outcome::Unknown) | Err(_) => Some("unknown_outcome"),
            },
        };
        if let Some(reason) = refusal {
            log_refusal(&self.log, &steer.session_id, reason);
        }
        steer.settle(refusal.map_or(Steered::Taken, |_| Steered::Refused));
    }

    /// The agent ended the prompt of the stream `tx`. If a steering message still waits for its
    /// notice, the agent runs it next: its request becomes the prompt in flight.
    pub(super) fn prompt_ended(&self, tx: &mpsc::UnboundedSender<TurnEvent>, end: TurnOutcome) {
        let held = {
            let mut state = self.shared.lock();
            match state.steer.take() {
                None => None,
                Some((id, steer)) => match steer.form {
                    Form::Method { .. } => {
                        let form = Form::Method { ended: Some(end) };
                        state.steer = Some((id, Steer { form, ..steer }));
                        return;
                    }
                    Form::Command { notice } => {
                        let (tx, rx) = mpsc::unbounded_channel();
                        let prompt = Prompt {
                            session_id: steer.session_id,
                            tx,
                            cancelled: false,
                            cards: permission::Cards::default(),
                            notice: Some(notice),
                        };
                        state.operation = Some((id, Operation::Prompt(prompt)));
                        let sent = SentPrompt {
                            id,
                            shared: self.shared.clone(),
                            out: self.out.clone(),
                            log: self.log.clone(),
                        };
                        Some(PromptStream {
                            rx,
                            sent: Some(sent),
                        })
                    }
                },
            }
        };
        // Without the lock: a stream nobody takes is dropped here, and that locks it.
        if let Some(stream) = held {
            channel::tell(tx, TurnEvent::Steered(Steered::Held(stream)));
        }
        channel::tell(tx, TurnEvent::Done(end));
    }
}
