//! The questions the agent asks the client (`session/request_permission`) and the prompt keywords
//! that ask them.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use agent_client_protocol_schema::v1::{
    PermissionOption, PermissionOptionKind, RequestPermissionRequest, SessionUpdate, ToolCall,
    ToolCallContent, ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields, ToolKind,
};
use evy_contracts::{ACP, RPC, fill};
use evy_host::runtime::fake::{FAKE, question_paths};
use serde_json::{Value, json};
use tokio::sync::oneshot;

use crate::pause;
use crate::wire::{notify_update, send, to_value, tool_status};

pub(crate) struct Questions {
    /// Our requests to the client, by id as JSON text.
    waiting: Mutex<HashMap<String, oneshot::Sender<Value>>>,
    /// Responses received per request id (as JSON text), also after the first one.
    responses: Mutex<HashMap<String, u64>>,
    next_request: AtomicU64,
}

struct Ask {
    id: Value,
    answer: oneshot::Receiver<Value>,
}

/// Allow once under `allow` and reject once under `reject`, named as the runtime names them.
fn once_options(allow: &str, reject: &str) -> Vec<PermissionOption> {
    let p = &FAKE.permission;
    vec![
        PermissionOption::new(
            allow.to_owned(),
            p.allow.name.as_str(),
            PermissionOptionKind::AllowOnce,
        ),
        PermissionOption::new(
            reject.to_owned(),
            p.reject.name.as_str(),
            PermissionOptionKind::RejectOnce,
        ),
    ]
}

impl Questions {
    pub(crate) fn new() -> Self {
        Questions {
            waiting: Mutex::new(HashMap::new()),
            responses: Mutex::new(HashMap::new()),
            next_request: AtomicU64::new(FAKE.agent.first_request),
        }
    }

    /// A response to one of our requests; counted even if nobody waits for it.
    pub(crate) fn answered(&self, id: &Value, message: Value) {
        let key = id.to_string();
        *self
            .responses
            .lock()
            .unwrap()
            .entry(key.clone())
            .or_default() += 1;
        if let Some(tx) = self.waiting.lock().unwrap().remove(&key) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the scenario that asked may have ended"
            )]
            let _ = tx.send(message);
        }
    }

    /// Runs the permission scenario `keyword` selects and returns the reply text, or `None` if
    /// the keyword is not one of them.
    pub(crate) async fn scenario(&self, keyword: &str, session_id: &str) -> Option<String> {
        let (k, p, replies) = (&FAKE.keywords, &FAKE.permission, &FAKE.replies);
        let approval = |tool_call: &str, allow: &str, reject: &str| {
            RequestPermissionRequest::new(
                session_id.to_owned(),
                ToolCallUpdate::new(
                    tool_call.to_owned(),
                    ToolCallUpdateFields::new()
                        .title(p.title.as_str())
                        .kind(ToolKind::Execute)
                        .raw_input(json!({"command": p.command})),
                ),
                once_options(allow, reject),
            )
        };
        let status = |name: &str| -> ToolCallStatus {
            serde_json::from_value(json!(name)).expect("fixture names a tool call status")
        };
        // As Hermes does once a question has its answer.
        let close_card = |tool_call: &str| {
            tool_status(session_id, tool_call, status(&p.card.finished));
        };
        let usual = |tool_call: &str| approval(tool_call, &p.allow.id, &p.reject.id);
        let reply = if keyword == k.permission || keyword == k.permission_string_id {
            let id = self.permission_id(keyword == k.permission_string_id);
            let reply = self.settle(self.ask(id, &usual(&p.tool_call))).await;
            close_card(&p.tool_call);
            reply
        } else if keyword == k.permission_two {
            let first = self.ask(self.permission_id(false), &usual(&p.tool_call));
            let second = self.ask(self.permission_id(false), &usual(&p.second_tool_call));
            let first = self.settle(first).await;
            let second = self.settle(second).await;
            format!("{first}{}{second}", replies.permission_separator)
        } else if keyword == k.permission_withdraw {
            // Not awaited: the prompt finishes while the request is still open.
            self.ask(self.permission_id(false), &usual(&p.tool_call));
            replies.permission_withdrawn.clone()
        } else if keyword == k.permission_empty_option {
            let request = approval(&p.tool_call, "", &p.reject.id);
            self.settle(self.ask(self.permission_id(false), &request))
                .await
        } else if keyword == k.permission_duplicate_option {
            let request = approval(&p.tool_call, &p.allow.id, &p.allow.id);
            self.settle(self.ask(self.permission_id(false), &request))
                .await
        } else if keyword == k.permission_clarify {
            let choices = p
                .clarify
                .choices
                .iter()
                .map(|choice| {
                    PermissionOption::new(
                        choice.id.as_str(),
                        choice.name.as_str(),
                        PermissionOptionKind::AllowOnce,
                    )
                })
                .collect();
            let request = RequestPermissionRequest::new(
                session_id.to_owned(),
                ToolCallUpdate::new(
                    p.clarify.tool_call.as_str(),
                    ToolCallUpdateFields::new().title(p.clarify.title.as_str()),
                ),
                choices,
            );
            let reply = self
                .settle(self.ask(self.permission_id(false), &request))
                .await;
            close_card(&p.clarify.tool_call);
            reply
        } else if keyword == k.permission_card {
            let ask = self.ask(self.permission_id(false), &usual(&p.tool_call));
            notify_update(
                session_id,
                SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
                    p.tool_call.as_str(),
                    ToolCallUpdateFields::new().title(p.title.as_str()),
                )),
            );
            notify_update(
                session_id,
                SessionUpdate::ToolCall(ToolCall::new(p.tool_call.as_str(), p.title.as_str())),
            );
            tool_status(session_id, &p.tool_call, status(&p.card.started));
            notify_update(
                session_id,
                SessionUpdate::ToolCall(
                    ToolCall::new(p.card.tool_call.as_str(), p.card.title.as_str())
                        .status(status(&p.card.started)),
                ),
            );
            let reply = self.settle(ask).await;
            close_card(&p.tool_call);
            close_card(&p.card.tool_call);
            reply
        } else {
            return None;
        };
        Some(reply)
    }

    /// Asks what the test put there ([`FakeAdapter::put_question`]), if anything, and keeps the result.
    ///
    /// [`FakeAdapter::put_question`]: evy_host::runtime::fake::FakeAdapter::put_question
    pub(crate) async fn on_demand(&self, state_dir: &Path, session_id: &str) {
        let [question, answer] = question_paths(state_dir);
        let Ok(text) = std::fs::read(&question) else {
            return;
        };
        std::fs::remove_file(question).expect("the question is there");
        let mut request: Value = serde_json::from_slice(&text).expect("the test wrote JSON");
        request["params"]["sessionId"] = session_id.into();
        let asked = self.send_request(
            self.permission_id(false),
            request["method"].as_str().expect("a method"),
            &request["params"],
        );
        if let Ok(response) = asked.answer.await {
            // Written whole before it is there.
            let written = answer.with_extension("tmp");
            std::fs::write(&written, response["result"].to_string()).expect("the state folder");
            std::fs::rename(written, answer).expect("the state folder");
        }
    }

    /// Asks the question Hermes asks about a command it finds dangerous, showing `shown`.
    pub(crate) async fn command_question(
        &self,
        session_id: &str,
        tool_call_id: &str,
        shown: &str,
    ) -> String {
        let p = &FAKE.permission;
        let text = format!("{}\n$ {shown}", p.description);
        let request = RequestPermissionRequest::new(
            session_id.to_owned(),
            ToolCallUpdate::new(
                tool_call_id.to_owned(),
                ToolCallUpdateFields::new()
                    .title(format!("{}: {shown}", p.description))
                    .kind(ToolKind::Execute)
                    .content(vec![ToolCallContent::from(text)])
                    .raw_input(json!({
                        "command": shown,
                        &p.description_field: p.description,
                    })),
            ),
            once_options(&p.allow.id, &p.reject.id),
        );
        self.settle(self.ask(self.permission_id(false), &request))
            .await
    }

    fn permission_id(&self, string_id: bool) -> Value {
        let n = self.next_request.fetch_add(1, Ordering::SeqCst);
        let permission = &FAKE.permission;
        if string_id {
            json!(fill(&permission.string_id, &[("n", &n.to_string())]))
        } else {
            json!(permission.numeric_offset + n)
        }
    }

    fn ask(&self, id: Value, request: &RequestPermissionRequest) -> Ask {
        self.send_request(id, ACP.methods.request_permission, &to_value(request))
    }

    fn send_request(&self, id: Value, method: &str, params: &Value) -> Ask {
        let (tx, answer) = oneshot::channel();
        self.waiting.lock().unwrap().insert(id.to_string(), tx);
        send(&json!({
            "jsonrpc": RPC.jsonrpc,
            "id": id,
            "method": method,
            "params": params,
        }));
        Ask { id, answer }
    }

    /// Waits for the answer, keeps counting responses for a moment, reports on stderr and
    /// returns the reply text: the exact outcome and how many responses arrived.
    async fn settle(&self, ask: Ask) -> String {
        let replies = &FAKE.replies;
        let outcome = match ask.answer.await {
            Ok(response) => {
                let outcome = &response["result"]["outcome"];
                match (outcome["outcome"].as_str(), outcome["optionId"].as_str()) {
                    (Some(_), Some(option)) => replies.permission_selected(option),
                    (Some(name), None) => name.to_owned(),
                    (None, _) => format!("unexpected answer {response}"),
                }
            }
            Err(_) => replies.permission_unanswered.clone(),
        };
        pause(Duration::from_millis(FAKE.permission.count_window_ms)).await;
        let key = ask.id.to_string();
        let responses = self
            .responses
            .lock()
            .unwrap()
            .get(&key)
            .copied()
            .unwrap_or_default();
        eprintln!("{}", replies.permission_report(&key, &outcome, responses));
        replies.permission(&outcome, responses)
    }
}
