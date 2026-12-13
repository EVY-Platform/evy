//! Double-clicking window chrome fits the window to its current display.

use gpui::{
    App, InteractiveElement, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point,
    StatefulInteractiveElement, Styled, Window, WindowControlArea, px,
};
use objc2_app_kit::NSView;
use objc2_foundation::NSRect;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::FitScreen;
use crate::settings::current;

pub(crate) trait WindowChrome:
    InteractiveElement + StatefulInteractiveElement + Styled + Sized
{
    /// Fit the window on double-click. Interactive children can keep their own mouse handling
    /// with [`block_mouse_except_scroll`](InteractiveElement::block_mouse_except_scroll).
    fn fit_on_double_click(self) -> Self {
        self.on_click(move |event, window, cx| {
            let clicks = current(cx).window.chrome.fit_click_count;
            if event.click_count() == clicks && event.standard_click() {
                window.dispatch_action(Box::new(FitScreen), cx);
                cx.stop_propagation();
            }
        })
    }

    /// Draggable titlebar band, including its non-interactive labels.
    #[track_caller]
    fn titlebar_strip(self, window: &mut Window, cx: &mut App) -> Self {
        let settings = current(cx);
        let chrome = settings.window.chrome;
        let press = window.use_state(cx, |_, _| None::<Point<Pixels>>);
        self.h(px(settings.layout.header_height))
            .flex_none()
            .occlude()
            .window_control_area(WindowControlArea::Drag)
            .fit_on_double_click()
            .on_mouse_down_out(window.listener_for(&press, |press, _, _, _| *press = None))
            .on_mouse_down(
                MouseButton::Left,
                window.listener_for(&press, move |press, event: &MouseDownEvent, window, _| {
                    *press = (event.click_count == chrome.drag_click_count
                        && !window.default_prevented())
                    .then_some(event.position);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                window.listener_for(&press, |press, _, _, _| *press = None),
            )
            .on_mouse_move(window.listener_for(
                &press,
                move |press, event: &MouseMoveEvent, window, _| {
                    if event.pressed_button != Some(MouseButton::Left) {
                        *press = None;
                    } else if let Some(origin) = *press {
                        let delta = event.position - origin;
                        let threshold = chrome.drag_threshold;
                        if delta.x.abs() >= threshold || delta.y.abs() >= threshold {
                            *press = None;
                            window.start_window_move();
                        }
                    }
                },
            ))
    }
}

impl<T> WindowChrome for T where T: InteractiveElement + StatefulInteractiveElement + Styled {}

#[derive(Default)]
pub(crate) struct ScreenFit {
    previous_frame: Option<NSRect>,
}

impl ScreenFit {
    pub(crate) fn toggle(&mut self, window: &Window, cx: &App) {
        if window.is_fullscreen() {
            return;
        }
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
            return;
        };
        // SAFETY: GPUI's AppKit handle borrows its live NSView on the UI thread.
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        let Some(native) = view.window() else { return };
        let Some(screen) = native.screen() else {
            return;
        };
        let current = native.frame();
        let fitted = screen.visibleFrame();
        let next = if current == fitted {
            let Some(previous) = self.previous_frame.take() else {
                return;
            };
            previous
        } else {
            self.previous_frame = Some(current);
            fitted
        };
        // AppKit sends resize callbacks synchronously. Run after the GPUI action returns.
        cx.foreground_executor()
            .spawn(async move { native.setFrame_display(next, true) })
            .detach();
    }
}
