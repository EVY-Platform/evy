//! The window itself: quitting, the debug panel, dividers, double-clicks, the theme and key
//! bindings.

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use evy_contracts::os::Os;
use evy_contracts::runtime_names::RuntimeKind;
use evy_desktop::app_view::ShutdownState;
use evy_desktop::settings::{AppAction, LayoutSettings, desktop};
use evy_host::api::{Command, Event, PromptRefusal, RuntimeState};
use evy_host::log::{LogLevel, LogLine};
use gpui::{TestAppContext, VisualTestContext, point, px};
use gpui_kit::base::TextSelection;
use gpui_kit::test::{ClickOptions, TestWindowExt as _};

use crate::fixture::{FX, at, me, peer};
use crate::harness::{
    add_conversation, add_turn, binding, click, element_bounds, has, open_app, open_app_with,
    open_app_with_fit_probe, open_conversation, ready_snapshot, settings_with,
};

fn packaged_bindings(action: AppAction) -> Vec<&'static str> {
    desktop()
        .keybindings
        .iter()
        .filter(|b| b.action == action)
        .map(|b| b.keys.as_str())
        .collect()
}

fn merge(doc: &mut serde_json::Value, patch: &serde_json::Value) {
    match (doc, patch) {
        (serde_json::Value::Object(doc), serde_json::Value::Object(patch)) => {
            for (key, value) in patch {
                merge(
                    doc.entry(key.clone()).or_insert(serde_json::Value::Null),
                    value,
                );
            }
        }
        (doc, patch) => *doc = patch.clone(),
    }
}

#[gpui::test]
fn quitting_sends_shutdown_and_the_window_stays_until_done_resolves(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    let quit = packaged_bindings(AppAction::Quit);
    cx.simulate_keystrokes(quit[0]);
    assert_eq!(fx.commands(), vec![Command::Shutdown]);
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Closing
    );
    let status = app.read_with(cx, |a, cx| a.chat().read(cx).status_line());
    assert_eq!(status.as_ref(), "Closing…");

    assert!(!cx.simulate_close());
    cx.simulate_keystrokes(quit[0]);
    assert!(fx.commands().is_empty());
    cx.run_until_parked();
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Closing
    );

    fx.done.take().unwrap().send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Finished
    );
    assert!(cx.simulate_close());
}

#[gpui::test]
fn closing_the_window_starts_shutdown_and_quits_after_the_hard_cap(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    assert!(!cx.simulate_close());
    assert_eq!(fx.commands(), vec![Command::Shutdown]);
    cx.executor()
        .advance_clock(Duration::from_millis(FX.shutdown.before_hard_cap_ms));
    cx.run_until_parked();
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Closing
    );
    cx.executor()
        .advance_clock(Duration::from_millis(FX.shutdown.past_hard_cap_ms));
    cx.run_until_parked();
    assert_eq!(
        app.read_with(cx, |a, _| a.shutdown_state()),
        ShutdownState::Finished
    );
    drop(fx.done.take());
}

/// A Dock quit goes straight to GPUI's shutdown, past the window.
#[gpui::test]
fn a_quit_past_the_window_waits_for_the_engine_to_stop(cx: &mut TestAppContext) {
    let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
    let stopped = Arc::new(AtomicBool::new(false));
    let (done, engine_stopped) = (fx.done.take().unwrap(), stopped.clone());
    let executor = cx.executor();
    let stopping = executor.timer(gpui::SHUTDOWN_TIMEOUT / 2);
    executor
        .spawn(async move {
            stopping.await;
            engine_stopped.store(true, Ordering::SeqCst);
            done.send(()).unwrap();
        })
        .detach();
    TestAppContext::update(cx, gpui::App::shutdown);
    assert_eq!(fx.commands(), vec![Command::Shutdown]);
    assert!(
        stopped.load(Ordering::SeqCst),
        "the app quit before the engine stopped"
    );
}

#[gpui::test]
fn cmd_d_toggles_the_debug_panel(cx: &mut TestAppContext) {
    let (app, cx, _fx) = open_app(cx, ready_snapshot());
    assert!(!app.read_with(cx, |a, _| a.debug_open()));
    let toggle = binding(desktop(), AppAction::ToggleDebugPanel);
    cx.simulate_keystrokes(toggle);
    assert!(app.read_with(cx, |a, _| a.debug_open()));
    cx.simulate_keystrokes(toggle);
    assert!(!app.read_with(cx, |a, _| a.debug_open()));
    click(cx, "toggle-debug");
    assert!(app.read_with(cx, |a, _| a.debug_open()));
}

#[gpui::test]
fn debug_panel_commands_and_log_cap(cx: &mut TestAppContext) {
    let (app, cx, mut fx) = open_app(cx, ready_snapshot());
    cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleDebugPanel));

    click(cx, "restart-runtime");
    assert_eq!(fx.commands(), vec![Command::RestartRuntime]);

    click(cx, "copy-host-id");
    assert_eq!(
        cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
        Some(me())
    );

    cx.update(|window, cx| {
        let delta = gpui::ScrollDelta::Pixels(point(px(FX.debug_scroll.x), px(FX.debug_scroll.y)));
        window.scroll("debug-sections", delta, cx);
    });
    click(cx, "add-peer-input");
    cx.simulate_input("nope");
    cx.simulate_keystrokes("enter");
    assert!(fx.commands().is_empty());
    assert!(
        app.read_with(cx, |a, cx| a.debug_panel().read(cx).peer_error())
            .is_some()
    );
    cx.simulate_keystrokes("secondary-a backspace");
    let id = "c3".repeat(32);
    cx.simulate_input(&id);
    click(cx, "add-peer");
    assert_eq!(fx.commands(), vec![Command::AddPeer(id)]);

    click(cx, &format!("remove-peer-{}", peer()));
    assert_eq!(fx.commands(), vec![Command::RemovePeer(peer().into())]);

    for i in 0..620 {
        fx.send(Event::Log(LogLine::new(
            LogLevel::Info,
            "engine",
            format!("line {i}"),
        )));
    }
    cx.run_until_parked();
    app.read_with(cx, |a, cx| {
        let lines = a.debug_panel().read(cx).log_lines();
        assert_eq!(lines.len(), 500);
        assert_eq!(lines.front().unwrap().message, "line 120");
        assert_eq!(lines.back().unwrap().message, "line 619");
    });
}

#[gpui::test]
fn the_debug_panel_says_when_no_engine_takes_its_command(cx: &mut TestAppContext) {
    for button in [
        "add-peer",
        "restart-runtime",
        &format!("remove-peer-{}", peer()),
    ] {
        let (_app, cx, mut fx) = open_app(cx, ready_snapshot());
        cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleDebugPanel));
        fx.commands = tokio::sync::mpsc::unbounded_channel().1;
        click(cx, "add-peer-input");
        cx.simulate_input(&"c3".repeat(32));
        assert!(!has(cx, "debug-engine-gone"));
        click(cx, button);
        assert!(has(cx, "debug-engine-gone"), "{button}");
    }
}

fn double_click_at(cx: &mut VisualTestContext, id: &str, offset: gpui::Point<gpui::Pixels>) {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.click_with_options(
            id,
            ClickOptions::new().with_count(2).with_offset(offset),
            cx,
        );
    });
}

fn element_width(cx: &mut VisualTestContext, id: &str) -> f32 {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.find(id).bounds().size.width.as_f32()
    })
}

fn drag_divider(cx: &mut VisualTestContext, id: &'static str, to_x: f32) {
    cx.update(|window, cx| {
        window.render_frame(cx);
        let from = window.find(id).bounds().center();
        window.drag(from, point(px(to_x), from.y), cx);
    });
}

#[gpui::test]
fn double_click_including_new_chat_title_requests_fit_but_controls_do_not(cx: &mut TestAppContext) {
    let fit = Rc::new(Cell::new(0));
    let (app, cx, fx) = open_app_with_fit_probe(cx, ready_snapshot(), Some(fit.clone()));
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    fx.send(Event::StoreChanged);
    cx.run_until_parked();

    cx.update(|window, cx| window.double_click("new-chat", cx));
    cx.update(|window, cx| window.double_click("sidebar-host", cx));
    cx.update(|window, cx| window.double_click("runtime-hermes", cx));
    cx.update(|window, cx| window.double_click("empty-title", cx));
    cx.update(|window, cx| window.double_click("composer", cx));
    assert_eq!(fit.get(), 0);

    double_click_at(
        cx,
        "sidebar-titlebar",
        at(&FX.double_click.sidebar_titlebar),
    );
    assert_eq!(fit.get(), 1);
    double_click_at(cx, "chat-header", at(&FX.double_click.chat_header_left));
    double_click_at(cx, "chat-header", at(&FX.double_click.chat_header_right));
    assert_eq!(fit.get(), 3);
    let height = cx.update(|window, cx| {
        window.render_frame(cx);
        window.find("sidebar").bounds().size.height
    });
    double_click_at(
        cx,
        "sidebar",
        point(
            px(FX.double_click.sidebar_blank.x),
            height - px(FX.double_click.sidebar_blank.bottom_inset),
        ),
    );
    assert_eq!(fit.get(), 4);

    cx.update(|window, _| assert!(!window.is_fullscreen()));
    cx.update(|window, cx| window.double_click("conversation-c1", cx));
    cx.run_until_parked();
    assert_eq!(fit.get(), 4);
    assert_eq!(
        app.read_with(cx, |a, cx| a
            .sidebar()
            .read(cx)
            .selected()
            .map(str::to_string)),
        Some("c1".into())
    );
}

fn layout() -> &'static LayoutSettings {
    &desktop().layout
}

#[gpui::test]
fn dragging_the_sidebar_divider_uses_the_spare_width(cx: &mut TestAppContext) {
    let (_app, cx, _fx) = open_app(cx, ready_snapshot());
    let start = element_width(cx, "sidebar");
    assert!((start - layout().sidebar.width).abs() < 1.);

    drag_divider(cx, "sidebar-divider", start + 140.);
    let wider = element_width(cx, "sidebar");
    assert!(
        wider > start + 100.,
        "dragging right widens the sidebar, got {start} -> {wider}"
    );

    drag_divider(cx, "sidebar-divider", 4_000.);
    let capped = element_width(cx, "sidebar");
    let viewport = cx.update(|window, _| window.viewport_size().width.as_f32());
    let max = viewport - layout().divider_width - layout().min_chat_width;
    assert!(
        (capped - max).abs() < 1.5,
        "sidebar stops where the chat stays usable ({capped} vs {max})"
    );

    drag_divider(cx, "sidebar-divider", -2_000.);
    let narrow = element_width(cx, "sidebar");
    assert!(
        (narrow - layout().sidebar.min_width).abs() < 1.5,
        "sidebar keeps a readable width, got {narrow}"
    );
}

#[gpui::test]
fn sidebar_width_comes_back_after_the_debug_panel_closes(cx: &mut TestAppContext) {
    let (_app, cx, _fx) = open_app(cx, ready_snapshot());
    drag_divider(cx, "sidebar-divider", 4_000.);
    let wide = element_width(cx, "sidebar");
    let toggle = binding(desktop(), AppAction::ToggleDebugPanel);
    cx.simulate_keystrokes(toggle);
    let narrowed = element_width(cx, "sidebar");
    assert!(
        narrowed < wide - 100.,
        "the debug panel borrows width, {wide} -> {narrowed}"
    );
    cx.simulate_keystrokes(toggle);
    let restored = element_width(cx, "sidebar");
    assert!(
        (restored - wide).abs() < 1.5,
        "the chosen width returns, {wide} vs {restored}"
    );
}

#[gpui::test]
fn dragging_the_debug_divider_resizes_the_panel_beside_an_unchanged_sidebar(
    cx: &mut TestAppContext,
) {
    let (_app, cx, _fx) = open_app(cx, ready_snapshot());
    cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleDebugPanel));
    let viewport = cx.update(|window, _| window.viewport_size().width.as_f32());
    let start = element_width(cx, "debug-panel");
    assert!((start - layout().debug_panel.width).abs() < 1.);

    drag_divider(cx, "debug-divider", viewport - start - 100.);
    let wider = element_width(cx, "debug-panel");
    assert!(
        (wider - start - 100.).abs() < 5.,
        "dragging left widens the panel, got {start} -> {wider}"
    );

    drag_divider(cx, "debug-divider", -2_000.);
    let capped = element_width(cx, "debug-panel");
    let max =
        viewport - layout().sidebar.width - 2. * layout().divider_width - layout().min_chat_width;
    assert!(
        (capped - max).abs() < 1.5,
        "the panel stops where the chat stays usable ({capped} vs {max})"
    );
    assert!((element_width(cx, "sidebar") - layout().sidebar.width).abs() < 1.);

    drag_divider(cx, "debug-divider", 4_000.);
    let narrow = element_width(cx, "debug-panel");
    assert!(
        (narrow - layout().debug_panel.min_width).abs() < 1.5,
        "the panel keeps a readable width, got {narrow}"
    );
}

#[gpui::test]
fn dragging_across_my_message_selects_its_text(cx: &mut TestAppContext) {
    let (_app, cx, fx) = open_app(cx, ready_snapshot());
    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t1",
        "When does the ferry leave?",
        "At 07:30.",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");

    let selected = cx.update(|window, cx| {
        window.render_frame(cx);
        let bubble = window.find("transcript-0").bounds();
        let y = bubble.center().y;
        window.drag(point(bubble.left(), y), point(bubble.right(), y), cx);
        window.render_frame(cx);
        TextSelection::selected_text(window, cx)
    });
    assert_eq!(selected, "When does the ferry leave?");
}

#[gpui::test]
fn double_click_on_blank_transcript_requests_fit(cx: &mut TestAppContext) {
    let fit = Rc::new(Cell::new(0));
    let (_app, cx, fx) = open_app_with_fit_probe(cx, ready_snapshot(), Some(fit.clone()));
    double_click_at(cx, "chat-canvas", at(&FX.double_click.chat_canvas_empty));
    assert_eq!(fit.get(), 1);

    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    add_turn(
        &fx.store,
        me(),
        "c1",
        "t1",
        "hi",
        "hello from the model",
        RuntimeKind::Pi,
        2_000,
    );
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");

    double_click_at(
        cx,
        "chat-canvas",
        at(&FX.double_click.chat_canvas_with_reply),
    );
    assert_eq!(fit.get(), 2);
    cx.update(|window, cx| window.double_click("transcript-1", cx));
    assert_eq!(
        fit.get(),
        2,
        "double-clicking the reply preserves the frame"
    );
}

/// The quads painted exactly over an element, in scaled pixels.
fn quads_over(cx: &mut VisualTestContext, id: &str) -> Vec<gpui::Quad> {
    let id = gpui::SharedString::from(id.to_string());
    cx.update(|window, cx| {
        window.render_frame(cx);
        let bounds = window.find(id).bounds().scale(window.scale_factor());
        let near = |a: gpui::ScaledPixels, b: gpui::ScaledPixels| (a.0 - b.0).abs() < 1.;
        window
            .painted_quads()
            .into_iter()
            .filter(|q| {
                near(q.bounds.origin.x, bounds.origin.x)
                    && near(q.bounds.origin.y, bounds.origin.y)
                    && near(q.bounds.size.width, bounds.size.width)
                    && near(q.bounds.size.height, bounds.size.height)
            })
            .collect()
    })
}

fn scale(cx: &mut VisualTestContext) -> f32 {
    cx.update(|window, _| window.scale_factor())
}

#[derive(Debug, PartialEq)]
struct Painted {
    medium_radii: [f32; 2],
    borders: [f32; 4],
    md_steps: [f32; 2],
    small_text: [f32; 2],
}

fn painted(cx: &mut VisualTestContext) -> Painted {
    let scale = scale(cx);
    let radius = |cx: &mut VisualTestContext, id: &str| {
        let quads = quads_over(cx, id);
        let q = quads
            .iter()
            .find(|q| q.corner_radii.top_left.0 > 0.)
            .unwrap_or_else(|| panic!("{id} paints no rounded quad: {quads:?}"));
        q.corner_radii.top_left.0 / scale
    };
    let border = |cx: &mut VisualTestContext, id: &str, edge: fn(&gpui::Quad) -> f32| {
        let quads = quads_over(cx, id);
        let width = quads.iter().map(edge).fold(0., f32::max);
        assert!(width > 0., "{id} paints no border: {quads:?}");
        width / scale
    };
    // The divider's visible line: the thin quad painted inside the drag target.
    let divider = element_bounds(cx, "sidebar-divider").scale(scale);
    let line = cx.update(|window, _| {
        window
            .painted_quads()
            .into_iter()
            .filter(|q| {
                q.bounds.origin.x.0 >= divider.origin.x.0
                    && q.bounds.origin.x.0 + q.bounds.size.width.0
                        <= divider.origin.x.0 + divider.size.width.0
                    && q.bounds.size.width.0 < divider.size.width.0
            })
            .map(|q| q.bounds.size.width.0)
            .fold(0., f32::max)
    }) / scale;
    let sidebar = element_bounds(cx, "sidebar");
    let new_chat = element_bounds(cx, "new-chat");
    let pad = element_bounds(cx, "composer-pad");
    let composer = element_bounds(cx, "composer");
    Painted {
        medium_radii: [radius(cx, "new-chat"), radius(cx, "toggle-debug")],
        borders: [
            border(cx, "new-chat", |q| q.border_widths.left.0),
            border(cx, "composer", |q| q.border_widths.top.0),
            // A one-sided border paints as a fill clipped to the border's strip.
            border(cx, "debug-titlebar", |q| {
                q.content_mask.bounds.size.height.0
            }),
            line,
        ],
        md_steps: [
            (new_chat.left() - sidebar.left()).as_f32(),
            (composer.top() - pad.top()).as_f32(),
        ],
        small_text: [
            element_bounds(cx, "sidebar-host").size.height.as_f32(),
            element_bounds(cx, "composer-hint").size.height.as_f32(),
        ],
    }
}

fn close(a: f32, b: f32) -> bool {
    (a - b).abs() < 0.5
}

#[gpui::test]
fn a_theme_override_restyles_every_view(
    packaged: &mut TestAppContext,
    custom: &mut TestAppContext,
) {
    let settings = settings_with(Os::current().unwrap(), |doc| {
        merge(&mut doc["theme"], &FX.theme_override);
    });
    let (_, packaged_cx, _fx) = open_app(packaged, ready_snapshot());
    packaged_cx.simulate_keystrokes(binding(desktop(), AppAction::ToggleDebugPanel));
    let before = painted(packaged_cx);
    let (_, custom_cx, _fx) = open_app_with(custom, ready_snapshot(), settings);
    custom_cx.simulate_keystrokes(binding(settings, AppAction::ToggleDebugPanel));
    let after = painted(custom_cx);

    for (painted, theme) in [(&before, &desktop().theme), (&after, &settings.theme)] {
        let rem = theme.text.normal.as_f32();
        let md = theme.spacing.md.0 * rem;
        assert!(
            painted
                .medium_radii
                .iter()
                .all(|r| close(*r, theme.radii.medium.as_f32())),
            "{painted:?}"
        );
        assert!(
            painted
                .borders
                .iter()
                .all(|b| close(*b, theme.border_width.as_f32())),
            "{painted:?}"
        );
        assert!(
            painted.md_steps.iter().all(|m| close(*m, md)),
            "{painted:?}"
        );
    }
    assert_ne!(desktop().theme.radii.medium, settings.theme.radii.medium);
    assert_ne!(desktop().theme.border_width, settings.theme.border_width);
    assert_ne!(desktop().theme.spacing.md, settings.theme.spacing.md);
    let ratio = settings.theme.text.small.as_f32() / desktop().theme.text.small.as_f32();
    for (b, a) in before.small_text.iter().zip(after.small_text) {
        assert!((a / b - ratio).abs() < 0.05, "{before:?} -> {after:?}");
    }
}

/// Remapped bindings drive both the shortcut and the hint the views print for it, including a
/// multi-key chord. Each OS is parsed on its own and runs as that OS's application: the chords
/// are that OS's bindings, and a `secondary-` binding installs as that OS's modifier.
#[gpui::test]
fn remapped_bindings_trigger_their_actions_and_relabel_the_hints(
    macos: &mut TestAppContext,
    linux: &mut TestAppContext,
) {
    remapped_bindings(macos, Os::Macos);
    remapped_bindings(linux, Os::Linux);
}

fn remapped_bindings(cx: &mut TestAppContext, os: Os) {
    let platform = cx.read(gpui::App::platform_info);
    cx.set_platform_info(gpui::PlatformInfo {
        os: match os {
            Os::Macos => gpui::OperatingSystem::Mac,
            Os::Linux => gpui::OperatingSystem::Linux,
        },
        ..platform
    });
    let keys = FX.remapped_keys.get(os);
    let settings = settings_with(os, |doc| {
        let bindings = doc["keybindings"][os.as_str()].as_array_mut().unwrap();
        bindings.insert(
            0,
            serde_json::json!({ "keys": &keys.secondary_new_chat, "action": "new_chat" }),
        );
        bindings.insert(
            0,
            serde_json::json!({ "keys": &keys.new_chat, "action": "new_chat" }),
        );
        bindings.insert(
            0,
            serde_json::json!({
                "keys": &keys.toggle_debug_panel,
                "action": "toggle_debug_panel"
            }),
        );
    });
    let mut failed = ready_snapshot();
    failed.runtime.state = RuntimeState::Failed {
        error: "exited".into(),
    };
    failed.refuses = Some(PromptRefusal::RuntimeFailed);
    let (app, cx, fx) = open_app_with(cx, failed, settings);

    let reason = app.read_with(cx, |a, cx| a.chat().read(cx).disabled_reason());
    let reason = reason.unwrap().to_string();
    assert!(reason.contains(&keys.debug_hint), "{os:?} {reason}");

    cx.simulate_keystrokes(&keys.toggle_debug_panel);
    assert!(app.read_with(cx, |a, _| a.debug_open()));

    add_conversation(&fx.store, me(), "c1", "Ferry plans", 1_000);
    fx.send(Event::StoreChanged);
    cx.run_until_parked();
    click(cx, "conversation-c1");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("c1"));
    cx.simulate_keystrokes(&keys.new_chat);
    assert_eq!(open_conversation(&app, cx), None);

    click(cx, "conversation-c1");
    assert_eq!(open_conversation(&app, cx).as_deref(), Some("c1"));
    cx.simulate_keystrokes(&keys.secondary_new_chat_pressed);
    assert_eq!(open_conversation(&app, cx), None, "{os:?}");
}
