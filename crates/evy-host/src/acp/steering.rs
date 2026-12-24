//! Steering the turn in hand by the extension method `_session/steering`, which answers what became
//! of the message. ACP v1 has no steering of its own. The stream of the steered prompt says that
//! answer ([`TurnEvent::Steered`]), before its `Done`.

use anyhow::ensure;
use evy_contracts::ACP;
use evy_contracts::runtime_names::Feature;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::error::RpcError;
use super::{AcpConnection, Dispatcher, Pending, Steer, Steered, TurnEvent, TurnOutcome};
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
        if let Some(end) = self.ended {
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
    /// Fails unless EVY uses `feature` of this connection's agent. The caller asks
    /// `RuntimeKind::supports` first, so a failure is a mistake in EVY.
    pub(super) fn require(&self, feature: Feature) -> anyhow::Result<()> {
        let name = feature.as_str();
        ensure!(
            self.features.contains(&feature),
            "EVY does not use {name} of this runtime"
        );
        Ok(())
    }

    /// Hands `text`, the owner's message, to the prompt in flight in `session_id`. Nothing is
    /// stopped or started for it.
    ///
    /// The stream of that prompt then has one [`TurnEvent::Steered`]. One message at a time: another
    /// meanwhile is [`Steered::Refused`]. `false`, sending nothing, when no prompt runs there, it is
    /// being cancelled, or the connection did not need [`Feature::Steering`], which is logged.
    pub fn steer(&self, session_id: &str, text: &str) -> bool {
        if let Err(e) = self.require(Feature::Steering) {
            self.log.error(Component::Acp, format!("{e:#}"));
            return false;
        }
        // Checked and sent under one lock, so the prompt cannot end in between.
        let mut state = self.shared.lock();
        let live = (state.live_prompt()).filter(|prompt| prompt.session_id == session_id);
        let Some(steered) = live.map(|prompt| prompt.tx.clone()) else {
            return false;
        };
        let steer = Pending::Steer(Steer {
            session_id: session_id.to_owned(),
            steered: steered.clone(),
            ended: None,
        });
        let (method, params) = (ACP.methods.session_steering, request(session_id, text));
        if (self.send_locked(&mut state, method, params, steer)).is_err() {
            log_refusal(&self.log, session_id, "steer_in_flight");
            channel::tell(&steered, TurnEvent::Steered(Steered::Refused));
        }
        true
    }
}

impl Dispatcher {
    /// The agent answered the request of `steer`.
    pub(super) fn steer_answered(&self, steer: Steer, answer: Result<Value, RpcError>) {
        let refusal = match answer {
            Err(e) => {
                let line = format!("{} failed: {e}", ACP.methods.session_steering);
                self.log.warn(Component::Acp, line);
                Some("request_failed")
            }
            Ok(result) => match Outcome::deserialize(&result["outcome"]) {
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

    /// The agent ended the prompt of the stream `tx`, which is told once the agent has answered for
    /// the message on its way to that prompt, if there is one.
    pub(super) fn prompt_ended(&self, tx: &mpsc::UnboundedSender<TurnEvent>, end: TurnOutcome) {
        if let Some((_, steer)) = &mut self.shared.lock().steer {
            steer.ended = Some(end);
            return;
        }
        channel::tell(tx, TurnEvent::Done(end));
    }
}
