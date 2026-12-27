//! Shared limits: `config/limits.json`, grouped by the component that enforces them. Units are in
//! the field names (bytes, characters, records, lines).

use std::sync::LazyLock;

use anyhow::{Result, bail};
use serde::Deserialize;

const LIMITS_JSON: &str = include_str!("../../../../config/limits.json");

pub(crate) static PACKAGED: LazyLock<Limits> =
    LazyLock::new(|| evy_contracts::embedded("config/limits.json", LIMITS_JSON));

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Limits {
    pub engine: EngineLimits,
    pub scheduler: SchedulerLimits,
    pub host_rank: HostRankLimits,
    pub acp: AcpLimits,
    pub store: StoreLimits,
    pub sync: SyncLimits,
    pub tools: ToolLimits,
    pub approvals: ApprovalLimits,
    pub permissions: PermissionLimits,
    pub intent: IntentLimits,
    pub page_subject: PageSubjectLimits,
    pub steer: SteerLimits,
    pub install: InstallLimits,
    pub fixes: FixLimits,
    /// Longest session id either runtime adapter accepts for a new import (it becomes a file
    /// name and, for Hermes, a variable value).
    pub session_id_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EngineLimits {
    pub max_tool_activities: usize,
    /// The most messages that wait in line while a turn runs.
    pub max_waiting: usize,
    /// Largest message of mine that EVY takes, and most that a task and the messages that join it say
    /// together. Counts the text alone; the request that carries it to the model is
    /// [`IntentLimits::max_request_bytes`].
    pub max_message_bytes: usize,
    /// Characters of a conversation title derived from its first prompt.
    pub title_chars: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SchedulerLimits {
    /// The most missed occurrences one question lists. The answer covers any beyond it too.
    pub missed_listed: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostRankLimits {
    /// Available memory that makes a host preferred. It keeps that
    /// preference until memory falls below half this level.
    pub enough_memory_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcpLimits {
    pub list_pages: usize,
    /// Larger tool inputs and outputs are replaced by a note in the history.
    pub tool_payload_bytes: usize,
    /// Wire text longer than this is shortened in messages and logs.
    pub clip_bytes: usize,
    /// Permission requests one connection may have waiting for a reply at once. One more cancels
    /// the prompt and answers all of them without granting. More than [`ApprovalLimits::max_pending`]:
    /// a runtime may ask about several calls together, and EVY itself answers for those it allowed.
    pub pending_permissions: usize,
    /// A larger `session/request_permission` message is refused without granting.
    pub permission_request_bytes: usize,
    /// The preview of one permission request is shortened to this (and marked as shortened).
    pub permission_preview_bytes: usize,
    /// Title, preview and option text of all waiting permission requests together.
    pub pending_permission_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StoreLimits {
    /// Commits a slow subscriber may lag before it must re-read.
    pub subscribe_capacity: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncLimits {
    /// Records sent per catch-up page.
    pub page: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolLimits {
    pub max_request_bytes: usize,
    /// Calls waiting for the engine before new ones are refused.
    pub pending_requests: usize,
    /// Largest body accepted on the private permission route. It carries a native tool's whole
    /// arguments (a file's new content), so it is larger than an MCP request.
    pub max_permission_bytes: usize,
    /// Permission calls waiting for the engine before new ones are refused.
    pub pending_permissions: usize,
    /// Sessions whose hook may have attached on one launch at once.
    pub max_attached_sessions: usize,
    /// Allowed calls of one launch whose report EVY waits for at once. Past it, the oldest is
    /// forgotten: its report is not recorded, and the call ends unknown.
    pub max_unreported_calls: usize,
    /// Largest file whose version the host reads to decide on a change to it.
    pub max_observed_bytes: usize,
    /// Largest tool result a report may carry for EVY to read the open pages from.
    pub max_result_bytes: usize,
    /// The same for an answer of Google's, from which EVY reads what its ids stand for. The report
    /// escapes it, and has to fit in [`Self::max_permission_bytes`].
    pub max_listing_bytes: usize,
    /// The most emails and events, and the most people, that EVY keeps of those answers. The oldest
    /// makes room.
    pub max_listed: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApprovalLimits {
    /// Approval questions that may wait for the owner at once. One more cancels the turn.
    pub max_pending: usize,
    /// Bytes of preview text kept across every waiting question together.
    pub preview_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionLimits {
    /// Audit events kept in the permission store. Older ones are dropped as new ones arrive;
    /// operation records are kept, so a dropped event never makes an operation run again.
    pub audit_rows: usize,
    /// The most audit events one history request returns.
    pub history_rows: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IntentLimits {
    /// Largest request sent to the local model for intent extraction: the prompt, the schema and
    /// the owner's text with its escapes. The text itself is never shortened to fit.
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageSubjectLimits {
    /// The page's address and its title are each cut to this many bytes before they are sent.
    pub max_field_bytes: usize,
    /// Largest request sent (prompt, address and title).
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SteerLimits {
    /// Largest request sent (prompt and both messages). Neither message is ever shortened.
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallLimits {
    /// Lines of a failed install command's output kept for its error message.
    pub output_tail_lines: usize,
    /// The end of each output of an install command that EVY keeps, and the longest line it reads.
    pub output_max_bytes: usize,
    /// The largest app EVY downloads for the owner (a browser's disk image).
    pub max_app_bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FixLimits {
    /// How often a part may break within `fixes.repeat_window_ms` of a fix that made it work. At this
    /// many EVY leaves it to me.
    pub repeats: usize,
}

impl Limits {
    /// The level available memory must fall below before a preferred host loses its preference:
    /// half the enough level, rounded down.
    pub fn low_memory_bytes(&self) -> u64 {
        self.host_rank.enough_memory_bytes / 2
    }

    pub(crate) fn validate(&self) -> Result<()> {
        let counts = [
            (
                "engine tool activity limit",
                self.engine.max_tool_activities,
            ),
            ("waiting message limit", self.engine.max_waiting),
            ("message size limit", self.engine.max_message_bytes),
            ("conversation title length", self.engine.title_chars),
            ("missed run listing limit", self.scheduler.missed_listed),
            ("ACP list page limit", self.acp.list_pages),
            ("ACP tool payload limit", self.acp.tool_payload_bytes),
            ("ACP clip length", self.acp.clip_bytes),
            (
                "pending permission request limit",
                self.acp.pending_permissions,
            ),
            (
                "permission request size limit",
                self.acp.permission_request_bytes,
            ),
            (
                "permission preview length",
                self.acp.permission_preview_bytes,
            ),
            (
                "pending permission size budget",
                self.acp.pending_permission_bytes,
            ),
            ("store subscriber capacity", self.store.subscribe_capacity),
            ("sync page size", self.sync.page),
            ("tool server request limit", self.tools.max_request_bytes),
            ("tool server queue", self.tools.pending_requests),
            ("permission request limit", self.tools.max_permission_bytes),
            ("permission queue", self.tools.pending_permissions),
            ("attached session limit", self.tools.max_attached_sessions),
            ("unreported call limit", self.tools.max_unreported_calls),
            ("observed file limit", self.tools.max_observed_bytes),
            ("reported result limit", self.tools.max_result_bytes),
            ("reported listing limit", self.tools.max_listing_bytes),
            ("listed item limit", self.tools.max_listed),
            ("pending approval limit", self.approvals.max_pending),
            ("approval preview budget", self.approvals.preview_bytes),
            ("permission audit retention", self.permissions.audit_rows),
            ("permission history page", self.permissions.history_rows),
            ("intent request limit", self.intent.max_request_bytes),
            ("intent response limit", self.intent.max_response_bytes),
            (
                "page subject field limit",
                self.page_subject.max_field_bytes,
            ),
            (
                "page subject request limit",
                self.page_subject.max_request_bytes,
            ),
            (
                "page subject response limit",
                self.page_subject.max_response_bytes,
            ),
            ("steer request limit", self.steer.max_request_bytes),
            ("steer response limit", self.steer.max_response_bytes),
            ("install output tail", self.install.output_tail_lines),
            ("install output size", self.install.output_max_bytes),
            ("limit of repeated breaks", self.fixes.repeats),
            ("session id length", self.session_id_bytes),
        ];
        for (what, value) in counts {
            if value == 0 {
                bail!("the {what} must be positive");
            }
        }
        if self.install.max_app_bytes == 0 {
            bail!("the largest app download must be positive");
        }
        let low = self.low_memory_bytes();
        if low == 0 || low >= self.host_rank.enough_memory_bytes {
            bail!(
                "the host rank's enough memory level leaves no lower level to fall back to (half of it must be positive)"
            );
        }
        Ok(())
    }
}
