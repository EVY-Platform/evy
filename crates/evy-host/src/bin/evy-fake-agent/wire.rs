//! What the agent writes to the client: JSON-RPC messages, one per line on stdout.

use std::io::Write as _;

use agent_client_protocol_schema::v1::{
    ContentBlock, ContentChunk, SessionNotification, SessionUpdate, TextContent, ToolCall,
    ToolCallStatus, ToolCallUpdate, ToolCallUpdateFields,
};
use evy_host::contracts::{ACP, RPC};
use serde::Serialize;
use serde_json::{Value, json};

pub type RpcResult = Result<Value, (i64, String)>;

/// Writes one JSON-RPC message as a line (flushed, so it survives an immediate exit).
pub fn send(message: &Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{message}");
    let _ = out.flush();
}

pub fn respond(id: &Value, result: RpcResult) {
    match result {
        Ok(result) => send(&json!({"jsonrpc": RPC.jsonrpc, "id": id, "result": result})),
        Err((code, message)) => send(&json!({
            "jsonrpc": RPC.jsonrpc, "id": id, "error": {"code": code, "message": message},
        })),
    }
}

pub fn notify_update(session_id: &str, update: SessionUpdate) {
    let params = SessionNotification::new(session_id.to_owned(), update);
    send(
        &json!({"jsonrpc": RPC.jsonrpc, "method": ACP.methods.session_update, "params": to_value(&params)}),
    );
}

pub fn tool_started(session_id: &str, call: ToolCall) {
    let call = call.status(ToolCallStatus::InProgress);
    notify_update(session_id, SessionUpdate::ToolCall(call));
}

pub fn tool_status(session_id: &str, id: &str, status: ToolCallStatus) {
    notify_update(
        session_id,
        SessionUpdate::ToolCallUpdate(ToolCallUpdate::new(
            id.to_owned(),
            ToolCallUpdateFields::new().status(status),
        )),
    );
}

pub fn text_chunk(text: &str) -> ContentChunk {
    ContentChunk::new(ContentBlock::Text(TextContent::new(text)))
}

pub fn to_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("schema types serialize")
}
