//! Double-clicking window chrome fits the window to its current display.

use gpui::{App, InteractiveElement, StatefulInteractiveElement, Window, WindowControlArea};
#[cfg(target_os = "macos")]
use gpui::{MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point, px};
use raw_window_handle::HasWindowHandle;

use crate::FitScreen;

pub trait WindowChrome: InteractiveElement + StatefulInteractiveElement + Sized {
    /// Fit the window on double-click. Interactive children can keep their own mouse handling
    /// with [`block_mouse_except_scroll`](InteractiveElement::block_mouse_except_scroll).
    fn fit_on_double_click(self) -> Self {
        self.on_click(|event, window, cx| {
            if event.click_count() == 2 && event.standard_click() {
                window.dispatch_action(Box::new(FitScreen), cx);
                cx.stop_propagation();
            }
        })
    }

    /// Draggable titlebar band, including its non-interactive labels.
    #[track_caller]
    fn titlebar_strip(self, window: &mut Window, cx: &mut App) -> Self {
        let strip = self
            .occlude()
            .window_control_area(WindowControlArea::Drag)
            .fit_on_double_click();
        #[cfg(target_os = "macos")]
        {
            let press = window.use_state(cx, |_, _| None::<Point<Pixels>>);
            strip
                .on_mouse_down_out(window.listener_for(&press, |press, _, _, _| *press = None))
                .on_mouse_down(
                    MouseButton::Left,
                    window.listener_for(&press, |press, event: &MouseDownEvent, window, _| {
                        *press = (event.click_count == 1 && !window.default_prevented())
                            .then_some(event.position);
                    }),
                )
                .on_mouse_up(
                    MouseButton::Left,
                    window.listener_for(&press, |press, _, _, _| *press = None),
                )
                .on_mouse_move(window.listener_for(
                    &press,
                    |press, event: &MouseMoveEvent, window, _| {
                        if event.pressed_button != Some(MouseButton::Left) {
                            *press = None;
                        } else if let Some(origin) = *press {
                            let delta = event.position - origin;
                            if delta.x.abs() >= px(4.) || delta.y.abs() >= px(4.) {
                                *press = None;
                                window.start_window_move();
                            }
                        }
                    },
                ))
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (window, cx);
            strip
        }
    }
}

impl<T> WindowChrome for T where T: InteractiveElement + StatefulInteractiveElement {}

#[derive(Default)]
pub(crate) struct ScreenFit {
    #[cfg(target_os = "macos")]
    previous_frame: Option<objc2_foundation::NSRect>,
}

impl ScreenFit {
    pub(crate) fn toggle(&mut self, window: &Window, cx: &App) {
        if window.is_fullscreen() {
            return;
        }
        let Ok(handle) = HasWindowHandle::window_handle(window) else {
            return;
        };
        #[cfg(target_os = "macos")]
        if let raw_window_handle::RawWindowHandle::AppKit(handle) = handle.as_raw() {
            use objc2_app_kit::NSView;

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
            return;
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (handle, cx);
        window.zoom_window();
    }
}
