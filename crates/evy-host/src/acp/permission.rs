//! `session/request_permission`: what the agent asks, and the one answer it gets.
//!
//! # Design
//!
//! An agent asks before a sensitive tool call and waits for one JSON-RPC response. The
//! dispatcher validates the ask ([`validate`]), keeps the reply handle in the connection
//! ([`Inbound`], apart from the client's own outbound requests) and puts a data-only
//! [`PermissionRequest`] on the prompt's ordered stream. Whoever decides later answers through
//! `AcpConnection::resolve_permission` with the request's [`RequestKey`].
//!
//! - **One answer.** An entry leaves [`Inbound`] exactly once, under the connection's state lock:
//!   by a reply, or by being retired (the prompt ended, was cancelled or lost its reader, a
//!   `session/load` started, the connection closed). A retired request is answered with the ACP
//!   `cancelled` outcome, which grants nothing.
//! - **One request per key.** A key names the connection, the order of arrival on it and the
//!   original JSON-RPC id with its type (`7` and `"7"` are different requests). An id the agent
//!   uses again later gets a new key, so an old decision can never answer a newer request.
//! - **Nothing is granted by default.** A malformed, ambiguous or oversized ask, one without
//!   anything to show, and a question that is not an approval (no choice between allowing and
//!   refusing) are answered `cancelled` and never reach the stream.
//! - **The owner's command.** EVY puts a prefix before a command it allows ([`Issued`]). A
//!   question whose raw command field starts with it shows that command without it, in its
//!   title and text as well, before anything is clipped; the raw input EVY compares with the
//!   allowed call stays as sent.
//! - **Nothing is logged or printed.** `Debug` on these types shows the key, session and tool
//!   kind only; titles, previews, raw inputs and options stay out of logs.

use std::collections::{HashMap, HashSet};
use std::fmt;

use agent_client_protocol_schema::v1::{
    ContentBlock, RequestPermissionOutcome, RequestPermissionRequest, RequestPermissionResponse,
    SelectedPermissionOutcome, ToolCallContent, ToolCallUpdateFields,
};
pub use agent_client_protocol_schema::v1::{PermissionOptionKind, ToolKind};
use serde_json::{Value, json};

use crate::config::limits::AcpLimits;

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

/// One permission request on one connection. Safe to log.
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

/// Key, session and tool kind only.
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

#[derive(Clone, PartialEq, Eq)]
pub struct PermissionChoice {
    /// Sent back unchanged when chosen.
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

/// Why an ask never reaches the stream. The text is safe to log.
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

/// Turns the `params` of a `session/request_permission` (`wire_bytes` long on the wire) into
/// what is shown and answered, or says why it cannot be. The caller has already matched the
/// session to a live prompt.
pub(super) fn validate(
    key: RequestKey,
    params: &Value,
    wire_bytes: usize,
    limits: &AcpLimits,
    issued: &Issued,
) -> Result<PermissionRequest, Rejection> {
    if wire_bytes > limits.permission_request_bytes {
        return Err(Rejection::Invalid("it is larger than the size limit"));
    }
    let request: RequestPermissionRequest = serde_json::from_value(params.clone())
        .map_err(|_invalid| Rejection::Invalid("it is not a valid permission request"))?;
    let raw_input = (request.tool_call.fields.raw_input.clone()).filter(|input| !input.is_null());
    let shown = raw_input
        .as_ref()
        .and_then(|input| issued.of_input(input))
        .map(|(field, prefix)| issued::shown_fields(&request.tool_call.fields, field, prefix));
    let fields = shown.as_ref().unwrap_or(&request.tool_call.fields);

    // The schema types drop a field they cannot read. A dropped part of the action would leave
    // a preview that looks complete, so those asks are refused instead.
    let sent = |name: &str| {
        params["toolCall"]
            .get(name)
            .filter(|value| !value.is_null())
    };
    if sent("title").is_some() && fields.title.is_none() {
        return Err(Rejection::Invalid("its title cannot be read"));
    }
    let content = fields.content.as_deref().unwrap_or_default();
    if let Some(raw) = sent("content")
        && raw.as_array().map(Vec::len) != Some(content.len())
    {
        return Err(Rejection::Invalid("part of its content cannot be read"));
    }

    let tool_call_id = request.tool_call.tool_call_id.0.to_string();
    if tool_call_id.trim().is_empty() {
        return Err(Rejection::Invalid("it names no tool call"));
    }

    let options: Vec<PermissionChoice> = request
        .options
        .iter()
        .map(|option| PermissionChoice {
            id: option.option_id.0.to_string(),
            name: option.name.clone(),
            kind: option.kind,
        })
        .collect();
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
    if !(offers(allows) && offers(refuses)) {
        return Err(Rejection::Clarification);
    }

    let title = fields
        .title
        .clone()
        .filter(|title| !title.trim().is_empty());
    let preview = preview(fields)?;
    if title.is_none() && preview.is_empty() {
        return Err(Rejection::Invalid("it does not say what would run"));
    }
    let preview_clipped = preview.len() > limits.permission_preview_bytes;
    Ok(PermissionRequest {
        key,
        session_id: request.session_id.0.to_string(),
        tool_call_id,
        title,
        kind: fields.kind,
        preview: if preview_clipped {
            super::clip(&preview, limits.permission_preview_bytes)
        } else {
            preview
        },
        preview_clipped,
        options,
        raw_input,
        diffs: (content.iter())
            .filter_map(|item| match item {
                ToolCallContent::Diff(diff) => Some(NativeDiff {
                    path: diff.path.display().to_string(),
                    old_text: diff.old_text.clone(),
                }),
                _ => None,
            })
            .collect(),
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
/// command alone when that is all it holds, otherwise the whole input as JSON). Content that is
/// not text cannot be shown, so an ask carrying any is refused.
fn preview(fields: &ToolCallUpdateFields) -> Result<String, Rejection> {
    let mut parts = Vec::new();
    for item in fields.content.as_deref().unwrap_or_default() {
        match item {
            ToolCallContent::Diff(diff) => {
                let mut lines = vec![diff.path.display().to_string()];
                let marked = |text: &str, mark: char| {
                    text.lines()
                        .map(|line| format!("{mark}{line}"))
                        .collect::<Vec<_>>()
                };
                lines.extend(marked(diff.old_text.as_deref().unwrap_or_default(), '-'));
                lines.extend(marked(&diff.new_text, '+'));
                parts.push(lines.join("\n"));
            }
            ToolCallContent::Content(content) => match &content.content {
                ContentBlock::Text(text) => parts.push(text.text.clone()),
                _ => return Err(Rejection::Invalid("part of its content cannot be shown")),
            },
            _ => return Err(Rejection::Invalid("part of its content cannot be shown")),
        }
    }
    match fields.raw_input.as_ref().filter(|input| !input.is_null()) {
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
                None => serde_json::to_string_pretty(input).unwrap_or_else(|_| input.to_string()),
            });
        }
    }
    parts.retain(|part| !part.is_empty());
    Ok(parts.join("\n\n"))
}

/// The prefix EVY put before the command of each call it allowed, by tool call id. Kept until
/// the call ends.
#[derive(Default)]
pub(super) struct Issued(HashMap<String, IssuedCommand>);

pub(super) struct IssuedCommand {
    /// The argument that holds the command.
    pub field: String,
    pub prefix: String,
    /// The command as the model wrote it.
    pub command: String,
}

impl Issued {
    pub(super) fn insert(&mut self, tool_call_id: &str, issued: IssuedCommand) {
        self.0.insert(tool_call_id.to_owned(), issued);
    }

    pub(super) fn remove(&mut self, tool_call_id: &str) {
        self.0.remove(tool_call_id);
    }

    pub(super) fn of_call(&self, tool_call_id: &str) -> Option<&IssuedCommand> {
        self.0.get(tool_call_id)
    }

    /// The field and prefix of an allowed call whose command `input` holds, prefix and all.
    fn of_input(&self, input: &Value) -> Option<(&str, &str)> {
        self.0.values().find_map(|issued| {
            let command = input.get(&issued.field)?.as_str()?;
            command
                .starts_with(issued.prefix.as_str())
                .then_some((issued.field.as_str(), issued.prefix.as_str()))
        })
    }
}

pub(super) mod issued {
    use agent_client_protocol_schema::v1::{ContentBlock, ToolCallContent, ToolCallUpdateFields};
    use serde_json::Value;

    /// A call's content (`content` of a tool call update) with every text block without `prefix`.
    pub(in crate::acp) fn shown_content(content: &Value, prefix: &str) -> Value {
        let mut content = content.clone();
        for item in content.as_array_mut().into_iter().flatten() {
            if let Some(Value::String(text)) = item.pointer_mut("/content/text") {
                *text = shown_text(text, prefix);
            }
        }
        content
    }

    /// `input` with its command `field` (only that one) without `prefix` at its start.
    pub(in crate::acp) fn shown_input(input: &Value, field: &str, prefix: &str) -> Value {
        let mut input = input.clone();
        if let Some(command) = input.get_mut(field)
            && let Some(text) = command.as_str()
        {
            *command = Value::String(crate::runtime::commands::shown(text, prefix).to_owned());
        }
        input
    }

    /// What the owner is shown of a title or text that quotes the command: without the prefix.
    pub(in crate::acp) fn shown_text(text: &str, prefix: &str) -> String {
        text.replace(prefix, "")
    }

    /// The fields of a question about a prefixed command, as the owner is shown them.
    pub(super) fn shown_fields(
        fields: &ToolCallUpdateFields,
        field: &str,
        prefix: &str,
    ) -> ToolCallUpdateFields {
        let mut shown = fields.clone();
        shown.title = (shown.title.take()).map(|title| shown_text(&title, prefix));
        shown.raw_input = (shown.raw_input.take()).map(|input| shown_input(&input, field, prefix));
        for item in shown.content.iter_mut().flatten() {
            if let ToolCallContent::Content(content) = item
                && let ContentBlock::Text(text) = &mut content.content
            {
                text.text = shown_text(&text.text, prefix);
            }
        }
        shown
    }
}

pub(super) fn response(id: &Value, outcome: RequestPermissionOutcome) -> Value {
    let result = serde_json::to_value(RequestPermissionResponse::new(outcome))
        // Unreachable for these types; if it ever happens the answer still grants nothing.
        .unwrap_or_else(|_| json!({"outcome": {"outcome": "cancelled"}}));
    json!({"jsonrpc": crate::contracts::RPC.jsonrpc, "id": id, "result": result})
}

pub(super) fn cancelled(id: &Value) -> Value {
    response(id, RequestPermissionOutcome::Cancelled)
}

struct Entry {
    request: PermissionRequest,
    /// The client's own id of the `session/prompt` it belongs to.
    prompt: u64,
}

/// The permission requests of one connection that still wait for an answer, by wire id. Lives in
/// the connection's locked state; every method runs with that lock held.
#[derive(Default)]
pub(super) struct Inbound {
    serials: u64,
    waiting: HashMap<WireId, Entry>,
    /// Serials answered by a reply, with their prompt, until that prompt ends.
    answered: HashMap<u64, u64>,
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

    pub(super) fn prompt_of(&self, id: &WireId) -> Option<u64> {
        self.waiting.get(id).map(|entry| entry.prompt)
    }

    pub(super) fn admits(&self, request: &PermissionRequest, limits: &AcpLimits) -> bool {
        let bytes: usize = self
            .waiting
            .values()
            .map(|entry| entry.request.display_bytes())
            .sum();
        self.waiting.len() < limits.pending_permissions
            && bytes.saturating_add(request.display_bytes()) <= limits.pending_permission_bytes
    }

    pub(super) fn insert(&mut self, prompt: u64, request: PermissionRequest) {
        self.waiting
            .insert(request.key.id.clone(), Entry { request, prompt });
    }

    pub(super) fn prompts(&self) -> HashSet<u64> {
        self.waiting.values().map(|entry| entry.prompt).collect()
    }

    /// Removes everything that belongs to `prompt` and returns the requests that still waited,
    /// oldest first. The caller answers each `cancelled`.
    pub(super) fn retire(&mut self, prompt: u64) -> Vec<PermissionRequest> {
        self.answered.retain(|_, owner| *owner != prompt);
        let ids: Vec<WireId> = self
            .waiting
            .iter()
            .filter(|(_, entry)| entry.prompt == prompt)
            .map(|(id, _)| id.clone())
            .collect();
        let mut retired: Vec<PermissionRequest> = ids
            .iter()
            .filter_map(|id| self.waiting.remove(id))
            .map(|entry| entry.request)
            .collect();
        retired.sort_by_key(|request| request.key.serial);
        retired
    }

    /// A waiting request in `session_id` is about this tool call, so an update for it only
    /// mirrors the question.
    pub(super) fn mirrors(&self, session_id: &str, tool_call_id: &str) -> bool {
        self.waiting.values().any(|entry| {
            entry.request.session_id == session_id && entry.request.tool_call_id == tool_call_id
        })
    }

    /// Consumes the request `key` names if `reply` may answer it and returns the request with
    /// the outcome to send. `prompt_live` says whether a prompt still accepts answers.
    pub(super) fn resolve(
        &mut self,
        connection: u64,
        key: &RequestKey,
        reply: &PermissionReply,
        prompt_live: impl FnOnce(u64) -> bool,
    ) -> Result<(PermissionRequest, RequestPermissionOutcome), ResolveError> {
        if key.connection != connection || key.serial == 0 || key.serial > self.serials {
            return Err(ResolveError::Unknown);
        }
        let waiting = self
            .waiting
            .get(&key.id)
            .filter(|entry| entry.request.key == *key);
        let Some(entry) = waiting else {
            return Err(if self.answered.contains_key(&key.serial) {
                ResolveError::AlreadyAnswered
            } else {
                ResolveError::PromptEnded
            });
        };
        if !prompt_live(entry.prompt) {
            // Whatever ends the prompt retires the entry and answers it.
            return Err(ResolveError::PromptEnded);
        }
        let outcome = match reply {
            PermissionReply::Cancelled => RequestPermissionOutcome::Cancelled,
            PermissionReply::Selected(option) => {
                if !entry.request.options.iter().any(|o| o.id == *option) {
                    return Err(ResolveError::NotOffered);
                }
                RequestPermissionOutcome::Selected(SelectedPermissionOutcome::new(option.clone()))
            }
        };
        let entry = self.waiting.remove(&key.id).ok_or(ResolveError::Unknown)?;
        self.answered.insert(key.serial, entry.prompt);
        Ok((entry.request, outcome))
    }
}
