//! Steering the agent's running turn by the `_session/steering` method. What it answers is
//! `evy_host::runtime::fake::FakeSteering`.

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use evy_contracts::RPC;
use evy_host::runtime::fake::{FAKE, FakeSteering, steer_hold_path, steered_path};
use serde_json::{Value, json};

use crate::wire::RpcResult;
use crate::{Agent, pause};

/// Whether a session has a turn running. Its lock is held while the turn's end is written, so the
/// client reads that after every message the turn took.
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
}

/// The text of the prompt in `message`.
pub(crate) fn prompt_text(message: &Value) -> String {
    let blocks = message["params"]["prompt"].as_array().into_iter().flatten();
    blocks.filter_map(|block| block["text"].as_str()).collect()
}

pub(crate) fn append_line(path: &Path, line: &str) {
    let mut options = std::fs::OpenOptions::new();
    let mut file = options.create(true).append(true).open(path).unwrap();
    std::io::Write::write_all(&mut file, format!("{line}\n").as_bytes()).unwrap();
}

impl Agent {
    fn running(&self, message: &Value) -> Result<Running, (i64, String)> {
        let id = message["params"]["sessionId"].as_str().unwrap_or_default();
        let sessions = self.sessions.lock().unwrap();
        let unknown = || (RPC.codes.resource_not_found, format!("no session {id}"));
        Ok(sessions.get(id).ok_or_else(unknown)?.running.clone())
    }

    /// Waits while a test holds the answers (`FakeAdapter::hold_steers`), and says in the file that
    /// holds them that a message is here.
    pub(crate) async fn hold_steer(&self) {
        let hold = steer_hold_path(&self.args.state_dir);
        if hold.exists() {
            append_line(&hold, "held");
        }
        while hold.exists() {
            pause(Duration::from_millis(FAKE.agent.minimum_slow_delay_ms)).await;
        }
    }

    pub(crate) fn steer(&self, steering: FakeSteering, message: &Value) -> RpcResult {
        if message["params"]["_meta"]["steering"]["idleBehavior"] != "promptRequired" {
            let why = "the client must not ask for a turn of its own".to_owned();
            return Err((RPC.codes.invalid_params, why));
        }
        let running = self.running(message)?;
        let running = running.0.lock().unwrap();
        let outcome = match steering {
            _ if !*running => "promptRequired",
            FakeSteering::Takes => {
                // One JSON string on a line of its own.
                let text = json!(prompt_text(message)).to_string();
                append_line(&steered_path(&self.args.state_dir), &text);
                "injected"
            }
            FakeSteering::Refuses => "failed",
            FakeSteering::Declines => "promptRequired",
            FakeSteering::Unrecognised => "startedNewTurn",
        };
        Ok(json!({"outcome": outcome}))
    }
}
