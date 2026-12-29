//! The browser of the session's VM: pictures of the page in, clicks and keys out.
use std::sync::Arc;

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{BrowserInput, special_key};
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
    /// Whether the hub sends pictures.
    pub open: bool,
    pub closed: Option<SharedString>,
    address: Entity<InputState>,
    /// The ports of the VM with a web server, once they are known.
    pub ports: Option<Vec<u16>>,
    /// Whether the small window of the preview is open.
    pub asks: bool,
    typing: Entity<Typing>,
    picture: Option<(Arc<RenderImage>, Size<f32>)>,
    /// Where the page was drawn, and the size that the browser was told.
    bounds: Bounds<Pixels>,
    told: (u32, u32),
    moved: Point<i32>,
}

/// Decodes to the byte order that GPUI draws.
fn decode(jpeg: &[u8]) -> Option<(RenderImage, Size<f32>)> {
    let options = DecoderOptions::default().jpeg_set_out_colorspace(ColorSpace::BGRA).set_max_width(8192).set_max_height(8192);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
    let pixels = decoder.decode().ok()?;
    let (width, height) = decoder.dimensions()?;
    let buffer = image::RgbaImage::from_raw(width as u32, height as u32, pixels)?;
    Some((RenderImage::new(vec![image::Frame::new(buffer)]), size(width as f32, height as f32)))
}

/// Nothing for keys that type text; that arrives through `Typing`.
pub fn key_input(event: &Keystroke) -> Option<BrowserInput> {
    let held = event.modifiers;
    let modifiers =
        u32::from(held.alt) | u32::from(held.control) << 1 | u32::from(held.platform) << 2 | u32::from(held.shift) << 3;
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
        let typing = cx.new(Typing::new);
        cx.subscribe(&typing, |this, _, typed: &Typed, _| match typed {
            Typed::Text(text) if text == "\n" => this.press("enter"),
            Typed::Text(text) | Typed::Pasted(text) => this.browse(BrowserInput::Text { text: text.clone() }),
            Typed::Deleted(count) => (0..*count).for_each(|_| this.press("backspace")),
        })
        .detach();
        Self {
            open: false,
            closed: None,
            ports: None,
            asks: false,
            address,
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
        (self.ports, self.asks) = (None, false);
    }

    pub fn show(&mut self, jpeg: &[u8], window: &mut Window) {
        let Some((picture, size)) = decode(jpeg) else { return };
        // Every picture has its own texture, which would otherwise stay in memory.
        if let Some((old, _)) = self.picture.replace((Arc::new(picture), size)) {
            window.drop_image(old).ok();
        }
    }

    pub fn set_address(&mut self, url: String, window: &mut Window, cx: &mut Context<Maisbot>) {
        self.address.update(cx, |state, cx| state.set_value(url, window, cx));
    }

    /// The point of the page under a point of the window.
    fn place(&self, at: Point<Pixels>) -> Point<i32> {
        let at = at - self.bounds.origin;
        point(f32::from(at.x) as i32, f32::from(at.y) as i32)
    }

    pub fn render(&self, language: Language, cx: &mut Context<Maisbot>) -> AnyElement {
        let button = |id: &'static str, label: &'static str, input: BrowserInput, cx: &mut Context<Maisbot>| {
            Button::new(id).small().ghost().label(label).on_click(cx.listener(move |this, _, _, _| this.browse(input.clone())))
        };
        let bar = h_flex()
            .w_full()
            .p_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(button("browser-back", "‹", BrowserInput::Back, cx))
            .child(button("browser-forward", "›", BrowserInput::Forward, cx))
            .child(button("browser-reload", "↻", BrowserInput::Reload, cx))
            .child(div().flex_1().min_w_0().child(Input::new(&self.address).small().aria_label(language.get("address"))))
            .child(self.preview_button(language, cx));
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
                    let shown = Bounds::new(bounds.origin, gpui_kit::size(px(size.width), px(size.height)));
                    window.paint_image(bounds, shown, Corners::default(), picture, 0, false).ok();
                }
            },
        );
        let press = |down: bool| {
            move |this: &mut Maisbot, at: Point<Pixels>, clicks: usize| {
                let Point { x, y } = this.browser.place(at);
                this.browse(BrowserInput::Button { x, y, down, clicks: clicks as u32 });
            }
        };
        let (down, up) = (press(true), press(false));
        let hint = match (&self.closed, &self.picture) {
            (Some(reason), _) => Some(reason.clone()),
            (None, None) => Some(language.get("connecting")),
            _ => None,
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
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.browser.focus(window, cx);
                    down(this, event.position, event.click_count);
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseUpEvent, _, _| up(this, event.position, event.click_count)),
            )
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
                    key_input(&event.keystroke)
                };
                if let Some(input) = input {
                    this.browse(input);
                    cx.stop_propagation();
                }
            }))
            .children(hint.map(|hint| div().absolute().top_4().left_4().text_color(cx.theme().muted_foreground).child(hint)));
        let asks = self.asks.then(|| self.render_ask(language, cx));
        v_flex().relative().size_full().min_w_0().child(bar).child(view).children(asks).into_any_element()
    }

    /// Filled while a web server runs in the VM.
    fn preview_button(&self, language: Language, cx: &mut Context<Maisbot>) -> Button {
        let on = self.ports.as_ref().is_some_and(|ports| !ports.is_empty());
        let hint = language.get(if on { "preview_on" } else { "preview_off" });
        let button = Button::new("preview").small().label(language.get("open_outside")).tooltip(hint);
        let button = if on { button.primary() } else { button };
        button.on_click(cx.listener(|this, _, _, cx| this.preview(cx)))
    }

    /// The small window for several servers or none.
    fn render_ask(&self, language: Language, cx: &mut Context<Maisbot>) -> Div {
        let ports = self.ports.iter().flatten().map(|port| {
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
        if !self.open || self.told == (width, height) {
            return None;
        }
        self.told = (width, height);
        Some(BrowserInput::Size { width, height })
    }
}
