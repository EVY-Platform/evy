//! The answers to a question the runtime asks through ACP: the narrowest option each decision may
//! pick, and sending it.

use crate::acp::{
    AcpConnection, PermissionOptionKind, PermissionReply, PermissionRequest, RequestKey,
};
use crate::config::Component;
use crate::log::LogSink;

/// The narrowest option that allows: allow once. A request offering only broader ones gets
/// none.
pub(super) fn allow_once(request: &PermissionRequest) -> Option<String> {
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
