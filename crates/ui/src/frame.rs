//! The frame of the window. On macOS the app draws up to the upper edge, so its own bar holds the buttons of the window and
//! has the colors of the app. Elsewhere the system draws the frame.
use gpui_kit::{prelude::*, *};

use crate::app::Maisbot;

const OWN: bool = cfg!(target_os = "macos");
/// Room for the three buttons of the window.
const BUTTONS: f32 = 84.;

pub fn options() -> WindowOptions {
    if !OWN {
        return WindowOptions::default();
    }
    WindowOptions {
        titlebar: Some(TitlebarOptions {
            title: Some("Maisbot".into()),
            appears_transparent: true,
            traffic_light_position: None,
        }),
        // Otherwise the system takes clicks on the tabs for itself.
        app_owns_titlebar_drag: true,
        ..Default::default()
    }
}

/// Puts the buttons of the window into the middle of the bar, which grows with the text.
#[cfg(target_os = "macos")]
pub fn place_buttons(size: Pixels, window: &Window) {
    use crate::{app::BAR, look::scaled};
    /// Height of one of them.
    const BUTTON: f32 = 14.;
    let height = scaled(BAR).to_pixels(size);
    window.set_traffic_light_position(point(px(12.), (height - px(BUTTON)) / 2.));
}

#[cfg(not(target_os = "macos"))]
pub fn place_buttons(_: Pixels, _: &Window) {}

/// How much the bar at the left edge leaves free for the buttons of the window.
pub fn room(window: &Window) -> Pixels {
    px(if OWN && !window.is_fullscreen() { BUTTONS } else { 0. })
}

impl Maisbot {
    /// Lets the user move the window at this bar.
    pub fn moves_window(&self, bar: Div, cx: &Context<Self>) -> Div {
        if !OWN {
            return bar;
        }
        bar.on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, event: &MouseDownEvent, window, _| {
                // A button in the bar takes its click for itself.
                this.grabbed = !window.default_prevented();
                if this.grabbed && event.click_count == 2 {
                    this.grabbed = false;
                    window.titlebar_double_click();
                }
            }),
        )
        .on_mouse_up(MouseButton::Left, cx.listener(|this, _, _, _| this.grabbed = false))
        .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, _| {
            if std::mem::take(&mut this.grabbed) && event.pressed_button == Some(MouseButton::Left) {
                window.start_window_move();
            }
        }))
    }
}
