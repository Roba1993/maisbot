//! The browsers and the screen of the session's VM: pictures in, clicks and keys out.
use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{BrowserInput, Live, special_key};
use zune_jpeg::{
    JpegDecoder,
    zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
};

use crate::{
    app::Maisbot,
    look::scaled,
    text::Language,
    typing::{TYPING, Typed, Typing},
};

pub struct Browser {
    /// What is shown, or was shown last.
    pub live: Live,
    /// Whether the hub sends pictures.
    pub open: bool,
    pub closed: Option<SharedString>,
    address: Entity<InputState>,
    /// The command for the screen.
    command: Entity<InputState>,
    /// Whether the screen has no program.
    idle: bool,
    /// Whether the small window of the preview is open.
    pub asks: bool,
    typing: Entity<Typing>,
    picture: Option<(Arc<RenderImage>, Size<f32>)>,
    /// Where the page was drawn, and the size that the browser was told.
    bounds: Bounds<Pixels>,
    told: (u32, u32),
    moved: Point<i32>,
}

/// The largest place in the middle of the view that keeps the shape of the picture, and how much smaller it is there.
fn fit(view: Bounds<Pixels>, picture: Size<f32>) -> (Bounds<Pixels>, f32) {
    let (width, height) = (f32::from(view.size.width), f32::from(view.size.height));
    let scale = (width / picture.width).min(height / picture.height).clamp(0.01, 1.);
    let shown = size(px(picture.width * scale), px(picture.height * scale));
    let left = (view.size.width - shown.width) / 2.;
    (Bounds::new(view.origin + point(left, px(0.)), shown), scale)
}

/// Decodes to the byte order that GPUI draws.
fn decode(jpeg: &[u8]) -> Option<(RenderImage, Size<f32>)> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA).set_max_width(8192).set_max_height(8192);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
    decoder.decode_headers().ok()?;
    // What has only shades of gray comes without colors, which the decoder does not add.
    let gray = decoder.input_colorspace() == Some(ColorSpace::Luma);
    if gray {
        decoder.set_options(options.jpeg_set_out_colorspace(ColorSpace::Luma));
    }
    let mut pixels = decoder.decode().ok()?;
    if gray {
        pixels = pixels.into_iter().flat_map(|light| [light, light, light, 255]).collect();
    }
    let (width, height) = decoder.dimensions()?;
    let buffer = image::RgbaImage::from_raw(width as u32, height as u32, pixels)?;
    Some((RenderImage::new(vec![image::Frame::new(buffer)]), size(width as f32, height as f32)))
}

/// Nothing for keys that type text; that arrives through `Typing`. Programs on the screen also get keys such as Ctrl+S.
pub fn key_input(event: &Keystroke, live: Live) -> Option<BrowserInput> {
    let held = event.modifiers;
    let modifiers =
        u32::from(held.alt) | u32::from(held.control) << 1 | u32::from(held.platform) << 2 | u32::from(held.shift) << 3;
    let is_plain = event.key.len() == 1 && event.key.chars().all(|c| c.is_ascii_alphanumeric());
    if live == Live::Screen && (held.control || held.platform) && is_plain {
        return Some(BrowserInput::Key { key: event.key.clone(), code: 0, modifiers });
    }
    let (key, code) = special_key(&event.key)?;
    Some(BrowserInput::Key { key: key.into(), code, modifiers })
}

impl Browser {
    pub fn new(window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("localhost:3000"));
        cx.subscribe_in(&address, window, |this, input, event: &InputEvent, window, cx| {
            match event {
                InputEvent::PressEnter { .. } => {
                    let url = input.read(cx).value().to_string();
                    this.browse(BrowserInput::Open { url });
                    this.browser.focus(window, cx);
                }
                // Like in other browsers. The click that gave the focus first puts the cursor somewhere.
                InputEvent::Focus => {
                    let input = input.clone();
                    window.on_next_frame(move |_, cx| {
                        input.update(cx, |state, cx| {
                            let end = state.value().len();
                            state.set_selections(vec![(0..end, false)], cx);
                        });
                    });
                }
                _ => {}
            }
        })
        .detach();
        let command = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe_in(&command, window, |this, _, event: &InputEvent, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.run_on_screen(window, cx);
            }
        })
        .detach();
        let typing = cx.new(Typing::new);
        cx.subscribe(&typing, |this, _, typed: &Typed, _| match typed {
            Typed::Text(text) if text == "\n" => this.press("enter"),
            Typed::Text(text) | Typed::Pasted(text) => this.browse(BrowserInput::Text { text: text.clone() }),
            Typed::Deleted(count) => (0..*count).for_each(|_| this.press("backspace")),
        })
        .detach();
        Self {
            live: Live::default(),
            open: false,
            closed: None,
            asks: false,
            address,
            command,
            idle: false,
            typing,
            picture: None,
            bounds: Bounds::default(),
            told: (0, 0),
            moved: Point::default(),
        }
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.typing.read(cx).focus.clone().focus(window, cx);
    }

    pub fn size(&self) -> (u32, u32) {
        let size = self.bounds.size;
        if size.width < px(50.) { (1280, 800) } else { (f32::from(size.width) as u32, f32::from(size.height) as u32) }
    }

    pub fn clear(&mut self, window: &mut Window) {
        if let Some((old, _)) = self.picture.take() {
            window.drop_image(old).ok();
        }
        self.open = false;
        self.closed = None;
        self.told = (0, 0);
        (self.asks, self.idle) = (false, false);
    }

    pub fn show(&mut self, jpeg: &[u8], language: Language, window: &mut Window) {
        let Some((picture, size)) = decode(jpeg) else {
            self.closed = Some(language.get("picture_broken"));
            return;
        };
        self.closed = None;
        // Every picture has its own texture, which would otherwise stay in memory.
        if let Some((old, _)) = self.picture.replace((Arc::new(picture), size)) {
            window.drop_image(old).ok();
        }
    }

    /// The page that is open, or the command that runs on the screen.
    pub fn set_address(&mut self, url: String, window: &mut Window, cx: &mut Context<Maisbot>) {
        if self.live != Live::Screen {
            return self.address.update(cx, |state, cx| state.set_value(url, window, cx));
        }
        self.idle = url.is_empty();
        if self.idle {
            // What was typed there or ran before stays, to start it again.
            if let Some((old, _)) = self.picture.take() {
                window.drop_image(old).ok();
            }
        } else {
            self.command.update(cx, |state, cx| state.set_value(url, window, cx));
        }
    }

    /// Where the picture is drawn. The screen has a size of its own, and a page the one of whoever looked at it last, perhaps
    /// in another window. So it is made to fit.
    fn shown(&self) -> (Bounds<Pixels>, f32) {
        self.picture.as_ref().map_or((self.bounds, 1.), |(_, picture)| fit(self.bounds, *picture))
    }

    /// The point of the page under a point of the window.
    fn place(&self, at: Point<Pixels>) -> Point<i32> {
        let (shown, scale) = self.shown();
        let at = at - shown.origin;
        point((f32::from(at.x) / scale) as i32, (f32::from(at.y) / scale) as i32)
    }

    pub fn render(&self, ports: &[u16], language: Language, cx: &mut Context<Maisbot>) -> AnyElement {
        let button = |id: &'static str, label: &'static str, input: BrowserInput, cx: &mut Context<Maisbot>| {
            Button::new(id).small().ghost().label(label).on_click(cx.listener(move |this, _, _, _| this.browse(input.clone())))
        };
        let bar = h_flex().w_full().p_2().gap_1().border_b_1().border_color(cx.theme().border);
        let is_screen = self.live == Live::Screen;
        let bar = if is_screen && self.idle {
            let label = language.get("run_on_screen");
            let start = Button::new("screen-start").small().label(language.get("start"));
            bar.child(div().flex_1().min_w_0().child(Input::new(&self.command).small().aria_label(label)))
                .child(start.on_click(cx.listener(|this, _, window, cx| this.run_on_screen(window, cx))))
        } else if is_screen {
            let end = Button::new("screen-stop").small().label(language.get("end_program")).disabled(self.picture.is_none());
            bar.justify_end().child(end.on_click(cx.listener(|this, _, _, _| this.browse(BrowserInput::Stop))))
        } else {
            bar.child(button("browser-back", "‹", BrowserInput::Back, cx))
                .child(button("browser-forward", "›", BrowserInput::Forward, cx))
                .child(button("browser-reload", "↻", BrowserInput::Reload, cx))
                .child(div().flex_1().min_w_0().child(Input::new(&self.address).small().aria_label(language.get("address"))))
                .child(self.preview_button(ports, language, cx))
        };
        let maisbot = cx.entity().downgrade();
        let picture = self.picture.clone();
        let typing = self.typing.clone();
        let page = canvas(
            move |bounds, window, _| {
                window.on_next_frame(move |_, cx| _ = maisbot.update(cx, |this, _| this.browser_bounds(bounds)));
            },
            move |bounds, (), window, cx| {
                Typing::listen(&typing, bounds, window, cx);
                if let Some((picture, size)) = picture {
                    window.paint_image(bounds, fit(bounds, size).0, Corners::default(), picture, 0, false).ok();
                }
            },
        );
        let press = |down: bool, right: bool| {
            move |this: &mut Maisbot, at: Point<Pixels>, clicks: usize| {
                let Point { x, y } = this.browser.place(at);
                this.browse(BrowserInput::Button { x, y, down, clicks: clicks as u32, right });
            }
        };
        let hint = match (&self.closed, &self.picture) {
            (Some(reason), _) => Some(reason.clone()),
            _ if self.idle => Some(language.get("screen_empty")),
            (None, None) => Some(language.get("connecting")),
            _ => None,
        };
        let listen = |view: Stateful<Div>, button: MouseButton| {
            let (down, up) = (press(true, button == MouseButton::Right), press(false, button == MouseButton::Right));
            view.on_mouse_down(
                button,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.browser.focus(window, cx);
                    down(this, event.position, event.click_count);
                }),
            )
            .on_mouse_up(button, cx.listener(move |this, event: &MouseUpEvent, _, _| up(this, event.position, event.click_count)))
        };
        let view = div()
            .id("browser-page")
            .key_context(TYPING)
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .overflow_hidden()
            .track_focus(&self.typing.read(cx).focus)
            .child(page.size_full())
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, _| {
                let at = this.browser.place(event.position);
                if at != this.browser.moved {
                    this.browser.moved = at;
                    this.browse(BrowserInput::Move { x: at.x, y: at.y, pressed: event.dragging() });
                }
            }))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, _| {
                let Point { x, y } = this.browser.place(event.position);
                let delta = event.delta.pixel_delta(px(20.));
                let (dx, dy) = (-f32::from(delta.x) as i32, -f32::from(delta.y) as i32);
                if (dx, dy) != (0, 0) {
                    this.browse(BrowserInput::Wheel { x, y, dx, dy });
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let input = if Typing::paste_key(&event.keystroke) {
                    cx.read_from_clipboard().and_then(|item| item.text()).map(|text| BrowserInput::Text { text })
                } else {
                    key_input(&event.keystroke, this.browser.live)
                };
                if let Some(input) = input {
                    this.browse(input);
                    cx.stop_propagation();
                }
            }))
            .children(hint.map(|hint| div().absolute().top_4().left_4().text_color(cx.theme().muted_foreground).child(hint)));
        let view = listen(listen(view, MouseButton::Left), MouseButton::Right);
        let asks = self.asks.then(|| self.render_ask(ports, language, cx));
        v_flex().relative().size_full().min_w_0().child(bar).child(view).children(asks).into_any_element()
    }

    /// Filled while a web server runs in the VM.
    fn preview_button(&self, ports: &[u16], language: Language, cx: &mut Context<Maisbot>) -> Button {
        let on = !ports.is_empty();
        let hint = language.get(if on { "preview_on" } else { "preview_off" });
        let button = Button::new("preview").small().label(language.get("open_outside")).tooltip(hint);
        let button = if on { button.primary() } else { button };
        button.on_click(cx.listener(|this, _, _, cx| this.preview(cx)))
    }

    /// The small window for several servers or none.
    fn render_ask(&self, ports: &[u16], language: Language, cx: &mut Context<Maisbot>) -> Div {
        let ports = ports.iter().map(|port| {
            let port = *port;
            let button = Button::new(("port", port as usize)).small().label(format!("Port {port}"));
            button.on_click(cx.listener(move |this, _, _, cx| this.open_preview(port, cx)))
        });
        let ports: Vec<_> = ports.collect();
        let title = language.get(if ports.is_empty() { "ports_none" } else { "ports_several" });
        let close = cx.listener(|this: &mut Maisbot, _: &MouseDownEvent, _, cx| {
            this.browser.asks = false;
            cx.notify();
        });
        v_flex()
            .absolute()
            .top(scaled(44.))
            .right_2()
            .w(scaled(320.))
            .p_3()
            .gap_2()
            .items_start()
            .bg(cx.theme().popover)
            .border_1()
            .border_color(cx.theme().border)
            .rounded(cx.theme().radius)
            .shadow_lg()
            .occlude()
            .on_mouse_down_out(close)
            .child(div().w_full().text_sm().child(title))
            .child(h_flex().flex_wrap().gap_1().children(ports))
    }

    /// The new size if the browser does not have it yet.
    pub fn resized(&mut self, bounds: Bounds<Pixels>) -> Option<BrowserInput> {
        self.bounds = bounds;
        let (width, height) = self.size();
        if !self.open || self.told == (width, height) || self.live == Live::Screen {
            return None;
        }
        self.told = (width, height);
        Some(BrowserInput::Size { width, height })
    }
}

impl Maisbot {
    /// Starts the program whose command stands in the field.
    fn run_on_screen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let command = self.browser.command.read(cx).value().trim().to_owned();
        if !command.is_empty() {
            self.browse(BrowserInput::Open { url: command });
            self.browser.focus(window, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Bounds, point, px, size};

    /// 8 x 8 points of one light gray, as ImageMagick writes them.
    const GRAY: &str = "\
        /9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAYEBQYFBAYGBQYHBwYIChAKCgkJChQODwwQFxQYGBcUFhYaHSUfGhsjHBYWICwgIyYnKSopGR8tMC\
        0oMCUoKSj/wAALCAAIAAgBAREA/8QAFAABAAAAAAAAAAAAAAAAAAAAB//EABQQAQAAAAAAAAAAAAAAAAAAAAD/2gAIAQEAAD8AfH//2Q==";

    #[test]
    fn pictures_without_colors_can_be_shown() {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let (picture, shape) = super::decode(&STANDARD.decode(GRAY).unwrap()).unwrap();
        assert_eq!(shape, size(8., 8.));
        let points = picture.as_bytes(0).unwrap();
        assert_eq!((points.len(), points[0] == points[2], points[3]), (8 * 8 * 4, true, 255));
        assert!(super::decode(b"no picture").is_none());
    }

    #[test]
    fn the_screen_fits_into_the_view() {
        let view = |width, height| Bounds::new(point(px(10.), px(20.)), size(px(width), px(height)));
        let (shown, scale) = super::fit(view(800., 500.), size(1000., 1000.));
        assert_eq!((shown.origin, shown.size, scale), (point(px(160.), px(20.)), size(px(500.), px(500.)), 0.5));
        // It never gets larger than it is.
        assert_eq!(super::fit(view(3000., 2000.), size(1000., 1000.)).1, 1.);
    }
}
