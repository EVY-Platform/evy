//! The two ways a client steers the agent's running turn: the `_session/steering` method, and a
//! second `session/prompt` that starts with a command. What becomes of the message is
//! `evy_host::runtime::fake::FakeSteering`.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use agent_client_protocol_schema::v1::{PromptResponse, SessionUpdate, StopReason};
use evy_contracts::{ACP, HERMES_SESSION, RPC, fill};
use evy_host::runtime::fake::{FAKE, FakeSteering, kept_hold_path, kept_path, steered_path};
use serde_json::{Value, json};

use crate::wire::{RpcResult, notify_update, respond, text_chunk, to_value};
use crate::{Agent, pause};

pub(crate) fn parse(name: &str) -> Result<FakeSteering, String> {
    serde_json::from_value(name.into()).map_err(|e| e.to_string())
}

/// Whether a session has a turn running. Its lock is held while an answer that depends on it is
/// written, so the client reads the answers in the order the agent decided them.
#[derive(Clone, Default)]
pub(crate) struct Running(Arc<Mutex<bool>>);

impl Running {
    pub(crate) fn begin(&self) {
        *self.0.lock().unwrap() = true;
    }

    /// Ends the turn with `answer`.
    pub(crate) fn end(&self, answer: impl FnOnce()) {
        let mut running = self.0.lock().unwrap();
        answer();
        *running = false;
    }

    /// Runs `answer` with whether a turn runs, which stays so until it returns.
    fn with<T>(&self, answer: impl FnOnce(bool) -> T) -> T {
        answer(*self.0.lock().unwrap())
    }
}

/// The text of the prompt in `message`.
pub(crate) fn prompt_text(message: &Value) -> String {
    let blocks = message["params"]["prompt"].as_array().into_iter().flatten();
    blocks.filter_map(|block| block["text"].as_str()).collect()
}

/// The message a prompt with Hermes' steering command holds.
fn commanded(message: &Value) -> Option<String> {
    let command = fill(&HERMES_SESSION.steer.command, &[("text", "")]);
    let text = prompt_text(message);
    Some(text.strip_prefix(&command)?.trim().to_owned())
}

pub(crate) fn is_command(message: &Value) -> bool {
    commanded(message).is_some()
}

pub(crate) fn append_line(path: &Path, line: &str) {
    let mut options = std::fs::OpenOptions::new();
    let mut file = options.create(true).append(true).open(path).unwrap();
    std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes()).unwrap();
}

/// Appends `text` as one JSON string on a line of its own.
fn record(path: &Path, text: &str) {
    append_line(path, &json!(text).to_string());
}

/// Answers the prompt `id` with one piece of text and a normal end.
fn say(id: &Value, session: &str, line: &str) {
    notify_update(session, SessionUpdate::AgentMessageChunk(text_chunk(line)));
    respond(id, Ok(to_value(&PromptResponse::new(StopReason::EndTurn))));
}

impl Agent {
    pub(crate) fn steering(&self) -> FakeSteering {
        self.args.steering.unwrap_or(FakeSteering::Unadvertised)
    }

    fn running(&self, message: &Value) -> Result<Running, (i64, String)> {
        let id = message["params"]["sessionId"].as_str().unwrap_or_default();
        let sessions = self.sessions.lock().unwrap();
        let unknown = || (RPC.codes.resource_not_found, format!("no session {id}"));
        Ok(sessions.get(id).ok_or_else(unknown)?.running.clone())
    }

    fn record_steered(&self, text: &str) {
        record(&steered_path(&self.args.state_dir), text);
    }

    pub(crate) fn steer_by_method(&self, message: &Value) -> RpcResult {
        let outcome = |outcome: &str| Ok(json!({"outcome": outcome}));
        let params = &message["params"];
        if params["_meta"]["steering"]["idleBehavior"] != "promptRequired" {
            let why = "the client must not ask for a turn of its own".to_owned();
            return Err((RPC.codes.invalid_params, why));
        }
        let running = self.running(message)?;
        match self.steering() {
            FakeSteering::Takes | FakeSteering::TakesLate => running.with(|running| {
                if !running {
                    return outcome("promptRequired");
                }
                self.record_steered(&prompt_text(message));
                outcome("injected")
            }),
            FakeSteering::Refuses => outcome("failed"),
            FakeSteering::Queues => outcome("promptRequired"),
            FakeSteering::Unrecognised => outcome("startedNewTurn"),
            FakeSteering::Unadvertised => {
                let why = format!("Method not found: {}", ACP.methods.session_steering);
                Err((RPC.codes.method_not_found, why))
            }
        }
    }

    pub(crate) fn steer_by_command(self: Arc<Self>, id: Value, mut message: Value) {
        let running = match self.running(&message) {
            Ok(running) => running,
            Err(e) => return respond(&id, Err(e)),
        };
        let text = commanded(&message).unwrap_or_default();
        let session = message["params"]["sessionId"].as_str().unwrap_or_default();
        let session = session.to_owned();
        let notice = format!("{}{text}\n", HERMES_SESSION.steer.taken);
        let texts = &FAKE.steering;
        match self.steering() {
            FakeSteering::Refuses => {
                return respond(&id, Err((RPC.codes.internal_error, texts.refused.clone())));
            }
            FakeSteering::Unrecognised => return say(&id, &session, &texts.unrecognised),
            FakeSteering::Takes | FakeSteering::Unadvertised => {
                let taken = running.with(|running| {
                    if running {
                        self.record_steered(&text);
                        say(&id, &session, &notice);
                    }
                    running
                });
                if taken {
                    return;
                }
            }
            FakeSteering::Queues | FakeSteering::TakesLate => {
                record(&kept_path(&self.args.state_dir), &text);
            }
        }
        message["params"]["prompt"][0]["text"] = text.into();
        tokio::spawn(async move {
            let hold = kept_hold_path(&self.args.state_dir);
            while running.with(|running| running) || hold.exists() {
                pause(Duration::from_millis(FAKE.agent.minimum_slow_delay_ms)).await;
            }
            if self.steering() == FakeSteering::TakesLate {
                return say(&id, &session, &notice);
            }
            self.start_prompt(&id, &message);
        });
    }
}
