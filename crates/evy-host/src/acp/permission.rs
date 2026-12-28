//! `session/request_permission`: what the agent asks, and the one answer it gets. A question that comes
//! as a form ([`super::elicitation`]) becomes the same.
//!
//! An agent asks before a sensitive tool call and waits for one JSON-RPC response. The dispatcher
//! validates the ask ([`validate`]), keeps the reply handle in the connection ([`Inbound`], apart
//! from the client's own outbound requests) and puts a data-only [`PermissionRequest`] on the
//! prompt's ordered stream. Whoever decides later answers through
//! `AcpConnection::resolve_permission` with the request's [`RequestKey`].
//!
//! Nothing private is logged or printed: `Debug` on these types shows keys, sessions, tool and
//! option kinds and a diff's path. Titles, previews, raw inputs and what an option says stay out of
//! logs.

use std::collections::{HashMap, HashSet};
use std::fmt;

pub use agent_client_protocol_schema::v1::{PermissionOptionKind, ToolKind};
use agent_client_protocol_schema::v1::{
    RequestPermissionOutcome, RequestPermissionResponse, SelectedPermissionOutcome,
};
use evy_contracts::{ACP, RPC};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::elicitation::{self, Form};
use crate::config::limits::AcpLimits;

/// The tool call ids one prompt used, to tell an agent's card for its question from a tool.
///
/// A `tool_call_update` for an id that only a question named mirrors that question and is dropped.
/// The start of a real call and every update after it arrive, whether or not the question still
/// waits.
#[derive(Default)]
pub(super) struct Cards {
    /// Named by a permission request, however that was answered.
    pub(super) asked: HashSet<String>,
    /// Announced by a `tool_call`: a real call, even when a question names it too.
    pub(super) started: HashSet<String>,
}

impl Cards {
    /// Hermes closes the card of a question after its answer, under an id no tool call has.
    pub(super) fn only_asked(&self, id: &str) -> bool {
        self.asked.contains(id) && !self.started.contains(id)
    }
}

/// A JSON-RPC id with its type: `7` and `"7"` name different requests.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum WireId {
    Number(serde_json::Number),
    Text(String),
}

impl WireId {
    /// `None` for anything JSON-RPC does not allow as an id, and for text longer than `max_bytes`
    /// (ids appear in logs).
    pub(super) fn from_value(id: &Value, max_bytes: usize) -> Option<WireId> {
        match id {
            Value::Number(n) => Some(WireId::Number(n.clone())),
            Value::String(s) if s.len() <= max_bytes => Some(WireId::Text(s.clone())),
            _ => None,
        }
    }

    pub(super) fn to_value(&self) -> Value {
        match self {
            WireId::Number(n) => Value::Number(n.clone()),
            WireId::Text(s) => Value::String(s.clone()),
        }
    }
}

/// The id as JSON text, so a string id keeps its quotes and escapes.
impl fmt::Display for WireId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.to_value())
    }
}

/// One permission request on one connection: the order of its arrival and its JSON-RPC id. An id
/// the agent uses again gets a new key, so an old decision can never answer a newer request. Safe
/// to log.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RequestKey {
    connection: u64,
    /// Order of arrival on the connection; never reused.
    serial: u64,
    id: WireId,
}

impl RequestKey {
    pub fn connection_id(&self) -> u64 {
        self.connection
    }

    pub fn wire_id(&self) -> &WireId {
        &self.id
    }
}

impl fmt::Display for RequestKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{} (id {})", self.connection, self.serial, self.id)
    }
}

/// What Hermes calls the tool call of a question it asks.
const FORM_CALL: &str = "clarify";

/// How an agent asks, which says how it takes the answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asks {
    /// `session/request_permission`: one of the options.
    Permission,
    /// `elicitation/create`: one of the options as text, or, when it offers none, any text. `several`
    /// says it wants a list.
    Answer { several: bool },
}

impl Asks {
    pub(super) fn method(self) -> &'static str {
        match self {
            Asks::Permission => ACP.methods.request_permission,
            Asks::Answer { .. } => ACP.methods.elicitation_create,
        }
    }

    /// The tool call that `params` name. Hermes closes the card of a form under the id it would have named.
    pub(super) fn tool_call(self, params: &Value) -> Option<&str> {
        match self {
            Asks::Permission => params["toolCall"]["toolCallId"].as_str(),
            Asks::Answer { .. } => Some(FORM_CALL),
        }
    }

    pub(super) fn cancelled(self, id: &Value) -> Value {
        match self {
            Asks::Permission => {
                let outcome = RequestPermissionOutcome::Cancelled;
                response(id, RequestPermissionResponse::new(outcome))
            }
            Asks::Answer { .. } => response(id, elicitation::cancelled()),
        }
    }
}

/// What an agent asks before a tool call. Data only: the reply handle stays in the connection.
#[derive(Clone, PartialEq, Eq)]
pub struct PermissionRequest {
    pub key: RequestKey,
    pub session_id: String,
    /// The tool call the answer applies to. A label from the agent, never proof of scope.
    pub tool_call_id: String,
    pub title: Option<String>,
    pub kind: Option<ToolKind>,
    /// What would run, as inert text: the command, the changes to files, the tool's raw input.
    /// Control characters are kept; whoever displays it escapes them.
    pub preview: String,
    pub preview_clipped: bool,
    /// The choices, in the agent's order. Never empty; ids are unique.
    pub options: Vec<PermissionChoice>,
    /// The tool's raw input as the agent sent it, kept apart from the preview: what EVY
    /// compares with a call it allowed. Bounded by the request's size limit.
    pub raw_input: Option<Value>,
    /// Each file change the request shows.
    pub diffs: Vec<NativeDiff>,
    pub(super) asks: Asks,
}

/// One file change a permission request shows.
#[derive(Clone, PartialEq, Eq)]
pub struct NativeDiff {
    pub path: String,
    /// The text it replaces; `None` for a new file.
    pub old_text: Option<String>,
}

/// The replaced text is file content: it stays out of logs.
impl fmt::Debug for NativeDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NativeDiff")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl PermissionRequest {
    pub(super) fn method(&self) -> &'static str {
        self.asks.method()
    }

    /// The answer that grants nothing.
    pub(super) fn cancelled(&self) -> Value {
        self.asks.cancelled(&self.key.id.to_value())
    }

    /// Whether [`PermissionReply::Text`] can answer it: it offers nothing to allow it with.
    pub(crate) fn takes_text(&self) -> bool {
        matches!(self.asks, Asks::Answer { .. }) && !self.options.iter().any(|o| allows(o.kind))
    }

    /// Refuse once where offered, else answer `cancelled` (which grants nothing either).
    pub(crate) fn refusal(&self) -> PermissionReply {
        (self.options.iter())
            .find(|option| option.kind == PermissionOptionKind::RejectOnce)
            .map_or(PermissionReply::Cancelled, |option| {
                PermissionReply::Selected(option.id.clone())
            })
    }

    /// The answer `reply` gives, or `None` when the request does not take it.
    fn answer(&self, reply: &PermissionReply) -> Option<Value> {
        let chosen = |id: &String| self.options.iter().find(|option| option.id == *id);
        let id = self.key.id.to_value();
        Some(match (reply, self.asks) {
            (PermissionReply::Cancelled, _) => self.cancelled(),
            (PermissionReply::Selected(option), Asks::Permission) => {
                let option = SelectedPermissionOutcome::new(chosen(option)?.id.clone());
                let outcome = RequestPermissionOutcome::Selected(option);
                response(&id, RequestPermissionResponse::new(outcome))
            }
            (PermissionReply::Selected(option), Asks::Answer { several }) => {
                let option = chosen(option)?;
                if elicitation::is_skip(&option.id) {
                    response(&id, elicitation::declined())
                } else {
                    response(&id, elicitation::answered(&option.name, several))
                }
            }
            (PermissionReply::Text(text), Asks::Answer { several }) if self.takes_text() => {
                response(&id, elicitation::answered(text, several))
            }
            (PermissionReply::Text(_), _) => return None,
        })
    }

    pub(super) fn display_bytes(&self) -> usize {
        self.title.as_ref().map_or(0, String::len)
            + self.preview.len()
            + self
                .options
                .iter()
                .map(|o| o.id.len() + o.name.len())
                .sum::<usize>()
    }

    pub fn kind_label(&self) -> String {
        self.kind
            .and_then(|kind| serde_json::to_value(kind).ok())
            .and_then(|kind| kind.as_str().map(str::to_owned))
            .unwrap_or_else(|| "unspecified".to_owned())
    }
}

/// Never the title, the preview or the input: they carry the call's own text.
impl fmt::Debug for PermissionRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PermissionRequest")
            .field("key", &self.key)
            .field("session_id", &self.session_id)
            .field("kind", &self.kind)
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq, Deserialize)]
pub struct PermissionChoice {
    /// Sent back unchanged when chosen.
    #[serde(rename = "optionId")]
    pub id: String,
    pub name: String,
    pub kind: PermissionOptionKind,
}

impl fmt::Debug for PermissionChoice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PermissionChoice")
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum PermissionReply {
    /// The id of one of the request's options, allowing or refusing.
    Selected(String),
    /// Words of EVY's own, for a request that [takes them](PermissionRequest::takes_text).
    Text(String),
    Cancelled,
}

impl fmt::Debug for PermissionReply {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

impl PermissionReply {
    pub(super) fn label(&self) -> &'static str {
        match self {
            PermissionReply::Selected(_) => "selected",
            PermissionReply::Text(_) => "with text",
            PermissionReply::Cancelled => "cancelled",
        }
    }
}

/// Why a reply was not sent. Except after [`ResolveError::NotOffered`], the request can no
/// longer be answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResolveError {
    Unknown,
    AlreadyAnswered,
    /// The request does not offer this option. It keeps waiting.
    NotOffered,
    /// Its prompt finished, was cancelled or lost its connection first, so it was answered
    /// `cancelled`.
    PromptEnded,
}

impl ResolveError {
    /// The request stopped waiting before the reply came, as happens when its prompt ends.
    pub(crate) fn is_over(self) -> bool {
        matches!(self, Self::AlreadyAnswered | Self::PromptEnded)
    }
}

impl fmt::Display for ResolveError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ResolveError::Unknown => "no such permission request on this connection",
            ResolveError::AlreadyAnswered => "the permission request was already answered",
            ResolveError::NotOffered => "the permission request does not offer this option",
            ResolveError::PromptEnded => "the prompt that asked is no longer running",
        })
    }
}

impl std::error::Error for ResolveError {}

/// Why an ask is answered `cancelled` and never reaches the stream: it is malformed, ambiguous or
/// oversized, shows nothing, or is a question that is no approval (no choice between allowing and
/// refusing). The text is safe to log.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Rejection {
    Clarification,
    Invalid(&'static str),
}

impl fmt::Display for Rejection {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Rejection::Clarification => "it is a question, not an approval",
            Rejection::Invalid(why) => why,
        })
    }
}

/// The `params` of a `session/request_permission`, as far as EVY uses them. The schema types
/// replace an optional field they cannot read with nothing: an unreadable `oldText` would show
/// an edit as a new file. Here anything that cannot be read or shown is an error, so the ask is
/// refused.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Ask {
    session_id: String,
    tool_call: ShownCall,
    options: Vec<PermissionChoice>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ShownCall {
    tool_call_id: String,
    title: Option<String>,
    kind: Option<ToolKind>,
    content: Option<Vec<ShownContent>>,
    raw_input: Option<Value>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ShownContent {
    Content {
        content: ShownBlock,
    },
    #[serde(rename_all = "camelCase")]
    Diff {
        path: String,
        old_text: Option<String>,
        new_text: String,
    },
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ShownBlock {
    Text { text: String },
}

impl Ask {
    fn of_permission(params: &Value) -> Result<Ask, Rejection> {
        // Serde would also read a list as the call's fields in order.
        if !params["toolCall"].is_object() {
            return Err(Rejection::Invalid("its tool call is not an object"));
        }
        Ask::deserialize(params).map_err(|_invalid| {
            Rejection::Invalid("part of what it asks is missing or cannot be read or shown")
        })
    }

    /// What Hermes asks for `form` of a client that takes none.
    fn of_form(form: &Form) -> Ask {
        let choice = |id: String, name: &str, kind: PermissionOptionKind| PermissionChoice {
            id,
            name: name.to_owned(),
            kind,
        };
        let options = (form.choices.iter().flatten().enumerate())
            .map(|(at, name)| {
                choice(
                    format!("choice-{at}"),
                    name,
                    PermissionOptionKind::AllowOnce,
                )
            })
            .chain([choice(
                elicitation::SKIP.to_owned(),
                "Skip",
                PermissionOptionKind::RejectOnce,
            )]);
        let text = form.question.to_owned();
        Ask {
            session_id: form.session.to_owned(),
            tool_call: ShownCall {
                tool_call_id: FORM_CALL.to_owned(),
                title: Some(text.clone()),
                kind: Some(ToolKind::Other),
                content: Some(vec![ShownContent::Content {
                    content: ShownBlock::Text { text },
                }]),
                raw_input: Some(json!({"question": form.question, "choices": form.choices})),
            },
            options: options.collect(),
        }
    }
}

/// Turns the `params` of a question that an agent `asks` (`wire_bytes` long on the wire) into what is
/// shown and answered, or says why it cannot be. The caller has already matched the session to a live
/// prompt.
pub(super) fn validate(
    key: RequestKey,
    params: &Value,
    asks: Asks,
    wire_bytes: usize,
    limits: &AcpLimits,
) -> Result<PermissionRequest, Rejection> {
    if wire_bytes > limits.permission_request_bytes {
        return Err(Rejection::Invalid("it is larger than the size limit"));
    }
    let ask = match asks {
        Asks::Permission => Ask::of_permission(params)?,
        Asks::Answer { .. } => Ask::of_form(&Form::of(params).map_err(Rejection::Invalid)?),
    };
    let Ask {
        session_id,
        tool_call: shown,
        options,
    } = ask;

    if shown.tool_call_id.trim().is_empty() {
        return Err(Rejection::Invalid("it names no tool call"));
    }
    if options.is_empty() {
        return Err(Rejection::Invalid("it offers no options"));
    }
    if options
        .iter()
        .any(|o| o.id.trim().is_empty() || o.name.trim().is_empty())
    {
        return Err(Rejection::Invalid("an option has no id or no name"));
    }
    let mut ids = HashSet::new();
    if !options.iter().all(|o| ids.insert(o.id.as_str())) {
        return Err(Rejection::Invalid("two options share an id"));
    }
    let offers = |wanted: fn(PermissionOptionKind) -> bool| options.iter().any(|o| wanted(o.kind));
    let free = matches!(asks, Asks::Answer { .. });
    if !((offers(allows) || free) && offers(refuses)) {
        return Err(Rejection::Clarification);
    }

    let preview = preview(&shown);
    let title = shown.title.filter(|title| !title.trim().is_empty());
    if title.is_none() && preview.is_empty() {
        return Err(Rejection::Invalid("it does not say what would run"));
    }
    let preview_clipped = preview.len() > limits.permission_preview_bytes;
    Ok(PermissionRequest {
        key,
        session_id,
        tool_call_id: shown.tool_call_id,
        title,
        kind: shown.kind,
        preview: if preview_clipped {
            crate::text::clip(&preview, limits.permission_preview_bytes)
        } else {
            preview
        },
        preview_clipped,
        options,
        raw_input: shown.raw_input,
        diffs: (shown.content.into_iter().flatten())
            .filter_map(|item| match item {
                ShownContent::Diff { path, old_text, .. } => Some(NativeDiff { path, old_text }),
                ShownContent::Content { .. } => None,
            })
            .collect(),
        asks,
    })
}

fn allows(kind: PermissionOptionKind) -> bool {
    matches!(
        kind,
        PermissionOptionKind::AllowOnce | PermissionOptionKind::AllowAlways
    )
}

fn refuses(kind: PermissionOptionKind) -> bool {
    matches!(
        kind,
        PermissionOptionKind::RejectOnce | PermissionOptionKind::RejectAlways
    )
}

/// The action as text, parts separated by a blank line: each changed file (its path, removed
/// lines marked `-`, added lines marked `+`), each text block, then the tool's raw input (the
/// command alone when that is all it holds, otherwise the whole input as JSON).
fn preview(call: &ShownCall) -> String {
    let mut parts = Vec::new();
    for item in call.content.iter().flatten() {
        match item {
            ShownContent::Diff {
                path,
                old_text,
                new_text,
            } => {
                let mut lines = vec![path.clone()];
                let marked = |text: &str, mark: char| {
                    text.lines()
                        .map(|line| format!("{mark}{line}"))
                        .collect::<Vec<_>>()
                };
                lines.extend(marked(old_text.as_deref().unwrap_or_default(), '-'));
                lines.extend(marked(new_text, '+'));
                parts.push(lines.join("\n"));
            }
            ShownContent::Content {
                content: ShownBlock::Text { text },
            } => parts.push(text.clone()),
        }
    }
    match call.raw_input.as_ref() {
        None => {}
        Some(Value::String(text)) => parts.push(text.clone()),
        Some(input) => {
            let only_command = input
                .as_object()
                .filter(|fields| fields.len() == 1)
                .and_then(|fields| fields.get("command"))
                .and_then(Value::as_str);
            parts.push(match only_command {
                Some(command) => command.to_owned(),
                None => format!("{input:#}"),
            });
        }
    }
    parts.retain(|part| !part.is_empty());
    parts.join("\n\n")
}

fn response(id: &Value, result: impl Serialize) -> Value {
    json!({"jsonrpc": RPC.jsonrpc, "id": id, "result": result})
}

/// The permission requests of one connection that still wait for an answer, by wire id. Lives in
/// the connection's locked state; every method runs with that lock held.
///
/// An entry leaves exactly once: by a reply, or by being retired (the prompt ended, was cancelled
/// or lost its reader, or the connection closed). A retired request is answered with the ACP
/// `cancelled` outcome, which grants nothing.
#[derive(Default)]
pub(super) struct Inbound {
    serials: u64,
    waiting: HashMap<WireId, PermissionRequest>,
    /// Serials answered by a reply, until the prompt ends.
    answered: HashSet<u64>,
}

impl Inbound {
    pub(super) fn next_key(&mut self, connection: u64, id: WireId) -> RequestKey {
        self.serials += 1;
        RequestKey {
            connection,
            serial: self.serials,
            id,
        }
    }

    pub(super) fn is_waiting(&self, id: &WireId) -> bool {
        self.waiting.contains_key(id)
    }

    pub(super) fn any_waiting(&self) -> bool {
        !self.waiting.is_empty()
    }

    pub(super) fn admits(&self, request: &PermissionRequest, limits: &AcpLimits) -> bool {
        let bytes: usize = self
            .waiting
            .values()
            .map(PermissionRequest::display_bytes)
            .sum();
        self.waiting.len() < limits.pending_permissions
            && bytes.saturating_add(request.display_bytes()) <= limits.pending_permission_bytes
    }

    pub(super) fn insert(&mut self, request: PermissionRequest) {
        self.waiting.insert(request.key.id.clone(), request);
    }

    /// Forgets everything of the prompt and returns the requests that still waited, oldest
    /// first. The caller answers each `cancelled`.
    pub(super) fn retire(&mut self) -> Vec<PermissionRequest> {
        self.answered.clear();
        let mut retired: Vec<_> = self.waiting.drain().map(|(_, request)| request).collect();
        retired.sort_by_key(|request| request.key.serial);
        retired
    }

    /// Consumes the request `key` names if `reply` may answer it and returns the request with
    /// the answer to send. `prompt_live` says whether the prompt still accepts answers.
    pub(super) fn resolve(
        &mut self,
        connection: u64,
        key: &RequestKey,
        reply: &PermissionReply,
        prompt_live: bool,
    ) -> Result<(PermissionRequest, Value), ResolveError> {
        if key.connection != connection || key.serial == 0 || key.serial > self.serials {
            return Err(ResolveError::Unknown);
        }
        let waiting = self.waiting.get(&key.id).filter(|r| r.key == *key);
        let Some(request) = waiting else {
            return Err(if self.answered.contains(&key.serial) {
                ResolveError::AlreadyAnswered
            } else {
                ResolveError::PromptEnded
            });
        };
        if !prompt_live {
            // Whatever ends the prompt retires the request and answers it.
            return Err(ResolveError::PromptEnded);
        }
        let answer = request.answer(reply).ok_or(ResolveError::NotOffered)?;
        let request = self.waiting.remove(&key.id).ok_or(ResolveError::Unknown)?;
        self.answered.insert(key.serial);
        Ok((request, answer))
    }
}
