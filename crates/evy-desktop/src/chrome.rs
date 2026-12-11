//! Blank surfaces, including empty titlebar padding, toggle native fullscreen.
//! The titlebar strip still drags with the platform window control.

use gpui::{ClickEvent, InteractiveElement, StatefulInteractiveElement, WindowControlArea};

pub trait WindowChrome: InteractiveElement + StatefulInteractiveElement + Sized {
    /// Double-click toggles native fullscreen. Text, inputs and controls in front must
    /// [`block_mouse_except_scroll`](InteractiveElement::block_mouse_except_scroll) so their
    /// own double-click never reaches this element.
    fn blank_fullscreen(self) -> Self {
        self.on_click(|event, window, cx| {
            if is_primary_double_click(event) {
                window.toggle_fullscreen();
                cx.stop_propagation();
            }
        })
    }

    /// Draggable titlebar band. A double-click on its empty padding toggles fullscreen
    /// and does not also run the system zoom or minimize action.
    fn titlebar_strip(self) -> Self {
        self.occlude()
            .window_control_area(WindowControlArea::Drag)
            .blank_fullscreen()
    }
}

impl<T> WindowChrome for T where T: InteractiveElement + StatefulInteractiveElement {}

fn is_primary_double_click(event: &ClickEvent) -> bool {
    event.click_count() == 2 && event.standard_click()
}
