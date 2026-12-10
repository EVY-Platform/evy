//! `#[gpui::test]` view tests (owner: Task 5). Views get injected channel ends and a real temp
//! `Store`; no engine.

use gpui::TestAppContext;

/// Smoke test for the test harness itself (gpui + gpui-kit `test-support`). Task 5 may delete it.
#[gpui::test]
fn gpui_kit_initializes(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        evy_desktop::theme::apply(cx);
    });
}
