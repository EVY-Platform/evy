//! What the agent writes to the client: JSON-RPC messages, one per line on stdout.

use std::io::Write as _;

use agent_client_protocol_schema::v1::{
    ContentBlock, ContentChunk, SessionNotification, SessionUpdate, TextContent, ToolCall,
    ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
};
use evy_contracts::{ACP, RPC};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

pub(crate) type RpcResult = Result<Value, (i64, String)>;

/// The value of a flag that takes the name of a `T`.
pub(crate) fn parse_name<T: DeserializeOwned>(name: &str) -> Result<T, String> {
    serde_json::from_value(name.into()).map_err(|e| e.to_string())
}

/// Writes one JSON-RPC message as a line.
pub(crate) fn send(message: &Value) {
    write_line(&message.to_string());
}

/// Writes `line` to the host, flushed, so it survives an immediate exit.
#[expect(
    clippy::let_underscore_must_use,
    reason = "a host that closed the pipe reads nothing more; the agent runs on until its stdin ends"
)]
pub(crate) fn write_line(line: &str) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{line}").and_then(|()| out.flush());
}

pub(crate) fn respond(id: &Value, result: RpcResult) {
    match result {
        Ok(result) => send(&json!({"jsonrpc": RPC.jsonrpc, "id": id, "result": result})),
        Err((code, message)) => send(&json!({
            "jsonrpc": RPC.jsonrpc, "id": id, "error": {"code": code, "message": message},
        })),
    }
}

pub(crate) fn notify_update(session_id: &str, update: SessionUpdate) {
    let params = SessionNotification::new(session_id.to_owned(), update);
    send(
        &json!({"jsonrpc": RPC.jsonrpc, "method": ACP.methods.session_update, "params": to_value(&params)}),
    );
}

pub(crate) fn tool_started(session_id: &str, call: ToolCall) {
    let call = call.status(ToolCallStatus::InProgress);
    notify_update(session_id, SessionUpdate::ToolCall(call));
}

pub(crate) fn tool_status(session_id: &str, id: &str, status: ToolCallStatus) {
    notify_update(
        session_id,
        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            id.to_owned(),
            ToolCallUpdateFields::new().status(status),
        )),
    );
}

pub(crate) fn text_chunk(text: &str) -> ContentChunk {
    ContentChunk::new(ContentBlock::Text(TextContent::new(text)))
}

pub(crate) fn to_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("schema types serialize")
}
