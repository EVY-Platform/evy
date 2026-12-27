//! The questions a runtime asks through ACP. One about a call EVY allowed takes that call's answer: a
//! runtime's own, and one of Google's servers ([`super::google`]). Any other is mine to answer.

use serde_json::Value;

use super::google::Google;
use super::view::native_view;
use super::{Asks, Question};
use crate::acp::{
    AcpConnection, NativeDiff, PermissionOptionKind, PermissionReply, PermissionRequest, RequestKey,
};
use crate::config::Component;
use crate::engine::Core;
use crate::engine::facts;
use crate::engine::facts::contract::TOOL_FACTS;
use crate::engine::launched::{CallState, Detail};
use crate::engine::texts::TEXT;
use crate::log::LogSink;

/// The narrowest option that allows: allow once. A request offering only broader ones gets
/// none.
fn allow_once(request: &PermissionRequest) -> Option<String> {
    (request.options.iter())
        .find(|o| o.kind == PermissionOptionKind::AllowOnce)
        .map(|o| o.id.clone())
}

/// Answers the native request `key`, if it still waits.
pub(super) fn answer_native(
    conn: Option<&AcpConnection>,
    log: &LogSink,
    key: &RequestKey,
    reply: PermissionReply,
) {
    if let Some(Err(e)) = conn.map(|conn| conn.resolve_permission(key, reply))
        && !e.is_over()
    {
        log.error(Component::Engine, format!("answering {key}: {e}"));
    }
}

/// Refuse once where offered, else answer `cancelled` (which grants nothing either).
pub(super) fn refusal(request: &PermissionRequest) -> PermissionReply {
    (request.options.iter())
        .find(|o| o.kind == PermissionOptionKind::RejectOnce)
        .map_or(PermissionReply::Cancelled, |o| {
            PermissionReply::Selected(o.id.clone())
        })
}

/// Whether a runtime question about an edit of `tool` with `arguments` and `diff` names `call`:
/// the checked tool, arguments and path, replacing the text EVY read.
fn edit_asked_about(call: &Detail, tool: &str, arguments: &Value, diff: &NativeDiff) -> bool {
    let Some(target) = &call.target else {
        return false;
    };
    let baseline = match (&target.version, &diff.old_text) {
        (Some(facts::Version::Sha256(sha)), Some(old)) => {
            crate::digest::sha256_hex(old.as_bytes()) == *sha
        }
        (Some(facts::Version::Missing), None) => true,
        _ => false,
    };
    call.tool == tool && call.arguments == *arguments && diff.path == target.path && baseline
}

impl Core {
    pub(in crate::engine) fn on_native_request(&mut self, request: PermissionRequest) {
        let max = self.config.settings.engine().approvals.limits.max_pending;
        let conn = self.conn().cloned();
        let key = request.key.clone();
        let log = self.log.clone();
        let answer = |reply| answer_native(conn.as_deref(), &log, &key, reply);
        let Some(turn) = self.turn.as_ref() else {
            return answer(PermissionReply::Cancelled);
        };
        let live = turn.streaming_session() == Some(request.session_id.as_str())
            && !turn.cancelling
            && self.closing.is_none();
        if !live {
            return answer(PermissionReply::Cancelled);
        }
        let asked_by_google = match self.google_question(&request) {
            Some(Google::Answer(reply)) => return answer(reply),
            Some(Google::Unknown) => true,
            None => false,
        };
        let allow = allow_once(&request).filter(|_| !asked_by_google);
        if let Some(option) = &allow
            && self.question_uses_an_allow(&request)
        {
            return answer(PermissionReply::Selected(option.clone()));
        }
        // No question EVY shows takes my own words.
        if request.takes_text() && !asked_by_google {
            return answer(PermissionReply::Cancelled);
        }
        let Some(turn) = self.turn.as_ref() else {
            return;
        };
        if turn.approvals.questions.len() >= max {
            answer(PermissionReply::Cancelled);
            self.overflow();
            return;
        }
        let deadline = self.clock.now() + self.approval_timeout();
        let asked = self.asked(turn, self.clock.ms_at(deadline));
        let text = if asked_by_google {
            &TEXT.native.google
        } else {
            &TEXT.native.explanation
        };
        let view = native_view(asked, turn.runtime, &request, allow.is_some(), text);
        if let Some(turn) = &mut self.turn {
            turn.approvals.questions.push(Question {
                view,
                deadline,
                asks: Asks::Native {
                    allow,
                    refusal: refusal(&request),
                    key: request.key,
                },
            });
        }
    }

    /// Whether this runtime question is about a call EVY allowed exactly in this session and
    /// turn, still running, that no question used yet: its allow then answers it, once. Every call
    /// still running counts, questioned or not, so the question binds only when it can name no
    /// other: a command must be the only command running and read exactly as the model wrote it; an
    /// edit must be the only running call with the checked tool, arguments and path that replaces
    /// the text EVY read. Anything else is the owner's question.
    fn question_uses_an_allow(&mut self, request: &PermissionRequest) -> bool {
        let words = &TOOL_FACTS.native_questions;
        let Some(raw) = request.raw_input.as_ref() else {
            return false;
        };
        let command = raw.get(&words.command).and_then(Value::as_str);
        let edit = (raw.get(&words.tool).and_then(Value::as_str)).zip(raw.get(&words.arguments));
        let running = self
            .turn_calls()
            .map(|(_, state, line, detail)| (state, line, detail))
            .filter(|(state, ..)| **state != CallState::Ended);
        let mut candidates: Vec<(&mut CallState, Option<&str>, &Detail)> =
            match (command, edit, request.diffs.as_slice()) {
                (Some(command), _, _) => {
                    let commands: Vec<_> = running.filter(|(_, line, _)| line.is_some()).collect();
                    if !matches!(commands.as_slice(), [(_, Some(only), _)] if *only == command) {
                        return false;
                    }
                    commands
                }
                (None, Some((tool, arguments)), [diff]) => running
                    .filter(|(.., call)| edit_asked_about(call, tool, arguments, diff))
                    .collect(),
                _ => return false,
            };
        let [(state, ..)] = candidates.as_mut_slice() else {
            return false;
        };
        if **state != CallState::Running {
            return false;
        }
        **state = CallState::Questioned;
        true
    }

    pub(in crate::engine) fn on_native_withdrawn(&mut self, key: &RequestKey) {
        let Some(turn) = self.turn.as_mut() else {
            return;
        };
        let approvals = &mut turn.approvals;
        if let Some(index) = approvals
            .questions
            .iter()
            .position(|q| matches!(&q.asks, Asks::Native { key: k, .. } if k == key))
        {
            approvals.questions.remove(index);
            approvals.interrupted = true;
        }
    }
}
