//! The agent's side of EVY's hook route, as a runtime's hook makes it, and the prompt keywords
//! that use it.

use agent_client_protocol_schema::v1::{SessionUpdate, ToolCall, ToolCallContent, ToolCallStatus};
use evy_host::contracts::PREFLIGHT;
use evy_host::runtime::endpoints::HookEndpoint;
use evy_host::runtime::fake::{FAKE, FakeHookCall, hook_post};
use evy_host::runtime_names::RuntimeKind;
use serde_json::{Value, json};

use crate::wire::{notify_update, text_chunk, tool_started, tool_status};
use crate::{Agent, Turn, pause};

/// The runtime the agent stands in for, and where its hook reaches EVY.
#[derive(Debug, clap::Args)]
pub(crate) struct Hook {
    /// The runtime whose hook the agent stands in for. The agent then attaches every session it
    /// creates or loads before answering, as the runtimes' hooks do.
    #[arg(long)]
    runtime: Option<RuntimeKind>,
    #[arg(long, env = PREFLIGHT.environment.url.as_str())]
    hook_url: Option<String>,
    #[arg(long, env = PREFLIGHT.environment.token.as_str(), hide_env_values = true)]
    hook_token: Option<String>,
}

impl Hook {
    /// One call to the hook route, as a runtime's hook makes it: the status and the answer.
    /// `None` without a runtime or a route.
    async fn post(&self, verb: &str, mut body: Value) -> Option<(u16, Value)> {
        self.runtime?;
        let url = self.hook_url.as_ref().filter(|url| !url.is_empty())?;
        let token = self.hook_token.as_ref()?;
        body[&PREFLIGHT.envelope.verb] = verb.into();
        (hook_post(&HookEndpoint::new(url, token), &body).await)
            .inspect_err(|e| eprintln!("evy-fake-agent: the hook route did not answer: {e}"))
            .ok()
    }

    /// Checks `call` under `tool_call_id`: the hook's answer (`Null` when there is none).
    async fn check(&self, session_id: &str, tool_call_id: &str, call: &FakeHookCall) -> Value {
        let [_, check, _] = PREFLIGHT.verbs();
        let asked = json!({
            "session_id": session_id,
            "tool_call_id": tool_call_id,
            "tool": call.tool,
            "arguments": call.arguments,
        });
        (self.post(check, asked).await).map_or(Value::Null, |(_, answer)| answer)
    }

    /// Reports the allowed `operation` completed, with `result` when the allow asked for one.
    async fn report(&self, operation: &str, result: Option<&str>) {
        let [_, _, report] = PREFLIGHT.verbs();
        let [completed, _] = PREFLIGHT.outcomes();
        let mut reported = json!({"operation": operation, "outcome": completed});
        if let Some(result) = result {
            reported["result"] = result.into();
        }
        let _ = self.post(report, reported).await;
    }

    pub(crate) async fn attach(&self, session_id: &str) {
        let [attach, ..] = PREFLIGHT.verbs();
        self.post(attach, json!({"session_id": session_id})).await;
    }
}

/// The prompt keywords that use the hook.
impl Agent {
    /// Checks the runtime's call; an allowed one starts, completes and is reported.
    pub(crate) async fn checked_call(&self, turn: &Turn) -> String {
        let (hook, session_id) = (&self.args.hook, turn.session_id.as_str());
        let call = &FAKE.hook.calls[&hook.runtime.expect("checked-call needs --runtime")];
        let answer = hook.check(session_id, &call.tool_call_id, call).await;
        let decision = answer["decision"].as_str().unwrap_or_default().to_owned();
        let Some(operation) = answer["operation"].as_str() else {
            return FAKE.replies.checked(&decision);
        };
        let started = ToolCall::new(call.tool_call_id.as_str(), call.tool.as_str());
        tool_started(session_id, started.raw_input(call.arguments.clone()));
        tool_status(session_id, &call.tool_call_id, ToolCallStatus::Completed);
        let wanted = answer["result"].as_u64().is_some_and(|wanted| wanted > 0);
        let result = wanted.then_some(FAKE.replies.hook_result.as_str());
        hook.report(operation, result).await;
        FAKE.replies.checked(&decision)
    }

    /// Checks the runtime's command; once allowed, asks a question as Hermes does for a command
    /// it finds dangerous, showing `permission.command` instead, then reports the call.
    pub(crate) async fn checked_question_other(&self, turn: &Turn) -> String {
        let (hook, session_id) = (&self.args.hook, turn.session_id.as_str());
        let runtime = (hook.runtime).expect("checked-question-other needs --runtime");
        let call = &FAKE.hook.commands[&runtime];
        let answer = hook.check(session_id, &call.tool_call_id, call).await;
        let Some(operation) = answer["operation"].as_str() else {
            let decision = answer["decision"].as_str().unwrap_or_default();
            return FAKE.replies.checked(decision);
        };
        let shown = &FAKE.permission.command;
        let reply = (self.questions)
            .command_question(session_id, &call.tool_call_id, shown)
            .await;
        hook.report(operation, None).await;
        reply
    }

    /// Runs the hook steps the prompt names (`hook.steps`) for the runtime's call of `hook.calls`.
    /// Returns the answers to the questions it asked, in order.
    pub(crate) async fn hook_steps(&self, turn: &Turn) -> Vec<String> {
        let (hook, session_id) = (&self.args.hook, turn.session_id.as_str());
        let steps = &FAKE.hook.steps;
        let runtime = hook.runtime.expect("hook-steps needs --runtime");
        let call = &FAKE.hook.calls[&runtime];
        let command = &FAKE.hook.commands[&runtime];
        let mut allowed = std::collections::VecDeque::new();
        let mut answers = Vec::new();
        // Each checked command gets its own id; the last one's is the one asked about or ended.
        let mut commands = 0;
        let line = command.arguments["command"].as_str().unwrap_or_default();
        for word in turn.rest() {
            let command_id = format!("{}-{commands}", command.tool_call_id);
            if word == steps.check_command {
                commands += 1;
                let id = format!("{}-{commands}", command.tool_call_id);
                let answer = hook.check(session_id, &id, command).await;
                if let Some(operation) = answer["operation"].as_str() {
                    allowed.push_back(operation.to_owned());
                    // Titled and described as Hermes does: a title of its own rendering of the
                    // command run, on one line, and the command run as text.
                    let rendered = line.split_whitespace().collect::<Vec<_>>().join(" ");
                    tool_started(
                        session_id,
                        ToolCall::new(id, format!("{}: {rendered}", command.tool))
                            .content(vec![ToolCallContent::from(format!("$ {line}"))])
                            .raw_input(json!({
                                "command": line,
                            })),
                    );
                }
                continue;
            }
            if word == steps.ask_command {
                answers.push(
                    self.questions
                        .command_question(session_id, &command_id, line)
                        .await,
                );
                continue;
            }
            if word == steps.end_command {
                tool_status(session_id, &command_id, ToolCallStatus::Completed);
                continue;
            }
            let id = if word == steps.check_empty || word == steps.start_empty {
                ""
            } else {
                call.tool_call_id.as_str()
            };
            if word == steps.check || word == steps.check_empty {
                let answer = hook.check(session_id, id, call).await;
                if let Some(operation) = answer["operation"].as_str() {
                    allowed.push_back(operation.to_owned());
                }
            } else if word == steps.start || word == steps.start_empty {
                tool_started(session_id, ToolCall::new(id, call.tool.as_str()));
            } else if word == steps.fail {
                tool_status(session_id, id, ToolCallStatus::Failed);
            } else if word == steps.report {
                let operation = allowed
                    .pop_front()
                    .expect("report follows an allowed check");
                hook.report(&operation, None).await;
            } else if word == steps.wait_cancel {
                notify_update(
                    session_id,
                    SessionUpdate::AgentThoughtChunk(text_chunk(&FAKE.replies.thought)),
                );
                while !turn.cancelled() {
                    pause(self.delay()).await;
                }
            } else {
                panic!("unknown hook step {word}");
            }
        }
        answers
    }

    /// A tool call no check allowed: it completes (`open: false`), or starts with an empty id
    /// and never ends (`open: true`).
    pub(crate) fn unchecked_call(session_id: &str, open: bool) {
        let unchecked = &FAKE.hook.unchecked;
        let id = if open {
            ""
        } else {
            unchecked.tool_call_id.as_str()
        };
        tool_started(session_id, ToolCall::new(id, unchecked.title.as_str()));
        if !open {
            tool_status(session_id, id, ToolCallStatus::Completed);
        }
    }
}
