//! The list behind the status line: each part EVY needs now, and how it is doing.

use evy_contracts::parts::PartHealth;
use gpui::{
    Context, InteractiveElement as _, IntoElement, ParentElement as _, SharedString,
    StatefulInteractiveElement as _, Styled as _, div,
};
use gpui_kit::TestSupportExt as _;
use gpui_kit::component::v_flex;

use super::state::PartsList;
use super::{ChatView, EngineLink};

impl ChatView {
    pub(super) fn toggle_parts(&mut self, cx: &mut Context<Self>) {
        self.parts_list = match self.parts_list {
            PartsList::Closed => PartsList::Open,
            PartsList::Open => PartsList::Closed,
        };
        cx.notify();
    }

    /// `None` while it is closed, and once nothing tells how the parts are.
    pub(super) fn render_parts(&self) -> Option<impl IntoElement> {
        if self.parts_list == PartsList::Closed || self.engine != EngineLink::Open {
            return None;
        }
        let t = &self.settings.theme;
        let parts = &self.snapshot.parts;
        let lines = parts.iter().map(|part| {
            let line = part.line(parts);
            let color = match part.health {
                PartHealth::Ready => t.palette.secondary_foreground,
                PartHealth::Checking => t.palette.yellow,
                PartHealth::Failed { .. } => t.palette.red,
            };
            div()
                .id(SharedString::from(format!("part-{}", part.id.as_str())))
                .test_support()
                .aria_label(line.clone())
                .text_color(color)
                .child(line)
        });
        Some(
            v_flex()
                .id("parts")
                .test_support()
                .block_mouse_except_scroll()
                .flex_none()
                .mx(t.spacing.xxxl)
                .my(t.spacing.md)
                .p(t.spacing.lg)
                .gap(t.spacing.xs)
                .rounded(t.radii.medium)
                .bg(t.palette.panel)
                .border(t.border_width)
                .border_color(t.palette.border_strong)
                .text_size(t.text.small)
                .children(lines),
        )
    }
}
