//! What `config/fixtures/desktop/views.json` holds, and the two hosts it names.

use std::sync::LazyLock;

use evy_contracts::os::PerOs;
use evy_host::api::{ApprovalKind, AuditOutcome, OwnerDecision};
use gpui::{point, px};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Fixture {
    pub hosts: Hosts,
    pub shutdown: ShutdownTimes,
    pub debug_scroll: Offset,
    pub double_click: DoubleClicks,
    pub sign_in_page: String,
    /// Merged into the packaged `theme` section.
    pub theme_override: serde_json::Value,
    /// Bindings placed before the packaged ones, one set per OS.
    pub remapped_keys: PerOs<RemappedKeys>,
    pub approval: ApprovalFixture,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RemappedKeys {
    pub new_chat: String,
    pub toggle_debug_panel: String,
    /// What the failed-runtime notice prints for `toggle_debug_panel`.
    pub debug_hint: String,
    /// A `new_chat` binding spelled with `secondary-`, which GPUI cannot install as written.
    pub secondary_new_chat: String,
    /// The keys `secondary_new_chat` means on this OS.
    pub secondary_new_chat_pressed: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Hosts {
    pub me: String,
    pub peer: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ShutdownTimes {
    pub before_hard_cap_ms: u64,
    pub past_hard_cap_ms: u64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Offset {
    pub x: f32,
    pub y: f32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct At {
    pub x: f32,
    pub y: f32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BottomAt {
    pub x: f32,
    pub bottom_inset: f32,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DoubleClicks {
    pub sidebar_titlebar: At,
    pub chat_header_left: At,
    pub chat_header_right: At,
    pub sidebar_blank: BottomAt,
    pub chat_canvas_empty: At,
    pub chat_canvas_with_reply: At,
}

pub(crate) static FX: LazyLock<Fixture> = LazyLock::new(|| {
    serde_json::from_str(include_str!(
        "../../../../config/fixtures/desktop/views.json"
    ))
    .unwrap()
});

pub(crate) fn me() -> &'static str {
    &FX.hosts.me
}

pub(crate) fn peer() -> &'static str {
    &FX.hosts.peer
}

pub(crate) fn at(p: &At) -> gpui::Point<gpui::Pixels> {
    point(px(p.x), px(p.y))
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ApprovalFixture {
    pub timeout_ms: i64,
    pub conversation: String,
    pub other_conversation: String,
    pub prompt: String,
    pub question: String,
    pub explanation: String,
    pub category: String,
    pub remembers: String,
    pub effect: Vec<FactFixture>,
    pub details: String,
    pub choices: Vec<ChoiceFixture>,
    pub second_question: String,
    pub third_question: String,
    pub control: ControlFixture,
    pub long: LongFixture,
    /// Tab presses allowed to reach a question's button.
    pub focus_attempts: usize,
    pub grants: Vec<GrantFixture>,
    pub history: Vec<AuditFixture>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FactFixture {
    pub label: String,
    pub value: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ChoiceFixture {
    pub decision: OwnerDecision,
    pub label: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ControlFixture {
    pub question: String,
    pub question_shown: String,
    pub value: String,
    pub value_shown: String,
    pub details: String,
    pub details_shown: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LongFixture {
    pub line: String,
    pub lines: usize,
    pub message_repeats: usize,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GrantFixture {
    pub id: String,
    pub kind: ApprovalKind,
    pub category: String,
    pub account: Option<String>,
    pub scope: Option<String>,
    pub granted_at_ms: i64,
    pub expires_at_ms: i64,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct AuditFixture {
    pub ts_ms: i64,
    pub kind: Option<ApprovalKind>,
    pub category: String,
    pub outcome: AuditOutcome,
    pub summary: String,
    #[serde(default)]
    pub added_by_evy: bool,
}

pub(crate) fn ap() -> &'static ApprovalFixture {
    &FX.approval
}
