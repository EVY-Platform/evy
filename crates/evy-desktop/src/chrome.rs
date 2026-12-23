//! Double-clicking window chrome toggles native window zoom.

use gpui::{
    App, InteractiveElement, MouseButton, MouseDownEvent, MouseMoveEvent, Pixels, Point,
    StatefulInteractiveElement, Styled, Window, WindowControlArea, px,
};

use crate::actions::FitScreen;
use crate::settings::current;

pub(crate) trait WindowChrome:
    InteractiveElement + StatefulInteractiveElement + Styled + Sized
{
    /// Zoom the window on double-click. Interactive children can keep their own mouse handling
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
