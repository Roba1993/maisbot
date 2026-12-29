//! A shell in the session's VM.
use std::num::NonZero;

use gpui_kit::component::ActiveTheme as _;
use gpui_kit::{prelude::*, *};
use maisbot_api::ConsoleInput;

use crate::{
    app::Maisbot,
    look::{CODE, Palette, palette, scaled},
    text::Language,
    typing::{TYPING, Typed, Typing},
};

const LINE_HEIGHT: f32 = 18.;
const HISTORY: usize = 5000;

type Line = (SharedString, Vec<TextRun>);

pub struct Console {
    pub open: bool,
    pub closed: Option<SharedString>,
    screen: vt100::Parser,
    typing: Entity<Typing>,
    /// Parts of a line that the wheel moved so far.
    scrolled: f32,
}

fn color(color: vt100::Color, default: u32, palette: &Palette) -> u32 {
    match color {
        vt100::Color::Default => default,
        vt100::Color::Rgb(r, g, b) => u32::from_be_bytes([0, r, g, b]),
        vt100::Color::Idx(ix @ 0..16) => palette.colors[ix as usize],
        vt100::Color::Idx(ix @ 16..232) => {
            let level = |n: u32| if n == 0 { 0 } else { 55 + 40 * n };
            let ix = u32::from(ix) - 16;
            level(ix / 36) << 16 | level(ix / 6 % 6) << 8 | level(ix % 6)
        }
        vt100::Color::Idx(ix) => (8 + 10 * (u32::from(ix) - 232)) * 0x010101,
    }
}

/// What a terminal sends for a key.
fn bytes(event: &Keystroke, application: bool) -> Option<String> {
    let held = event.modifiers;
    if held.platform {
        return None;
    }
    let arrow = |end: char| format!("\x1b{}{end}", if application { 'O' } else { '[' });
    let text = match event.key.as_str() {
        "enter" => "\r".into(),
        "tab" if held.shift => "\x1b[Z".into(),
        "tab" => "\t".into(),
        "escape" => "\x1b".into(),
        "backspace" => "\x7f".into(),
        "delete" => "\x1b[3~".into(),
        "up" => arrow('A'),
        "down" => arrow('B'),
        "right" => arrow('C'),
        "left" => arrow('D'),
        "home" => arrow('H'),
        "end" => arrow('F'),
        "pageup" => "\x1b[5~".into(),
        "pagedown" => "\x1b[6~".into(),
        key if held.control => {
            let key = if key == "space" { "@" } else { key };
            let &[byte] = key.to_ascii_uppercase().as_bytes() else { return None };
            // Ctrl keeps the lower five bits of a letter.
            (b'@'..=b'_').contains(&byte).then(|| char::from(byte & 0x1f).to_string())?
        }
        // Text arrives through `Typing`.
        _ => return None,
    };
    Some(text)
}

fn filled(size: u16) -> NonZero<u16> {
    NonZero::new(size).unwrap_or(NonZero::<u16>::MIN)
}

fn screen(rows: u16, columns: u16) -> vt100::Parser {
    vt100::Parser::new(filled(rows), filled(columns), HISTORY)
}

/// Rows and columns.
fn sizes(screen: &vt100::Screen) -> (u16, u16) {
    let (rows, columns) = screen.size();
    (rows.get(), columns.get())
}

impl Console {
    pub fn new(cx: &mut Context<Maisbot>) -> Self {
        let typing = cx.new(Typing::new);
        cx.subscribe(&typing, |this, _, typed: &Typed, _| {
            let text = match typed {
                Typed::Text(text) => text.replace('\n', "\r"),
                Typed::Pasted(text) => this.console.pasted(text),
                Typed::Deleted(count) => "\x7f".repeat(*count),
            };
            this.type_in_console(text);
        })
        .detach();
        Self { open: false, closed: None, screen: screen(24, 80), typing, scrolled: 0. }
    }

    pub fn clear(&mut self) {
        let (rows, columns) = sizes(self.screen.screen());
        self.screen = screen(rows, columns);
        self.open = false;
        self.closed = None;
    }

    pub fn size(&self) -> (u16, u16) {
        let (rows, columns) = sizes(self.screen.screen());
        (columns, rows)
    }

    pub fn print(&mut self, data: &[u8]) {
        self.screen.process(data);
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        self.typing.read(cx).focus.clone().focus(window, cx);
    }

    /// Marked as pasted, so the shell does not run it at once.
    fn pasted(&self, text: &str) -> String {
        let text = text.replace('\x1b', "").replace("\r\n", "\r").replace('\n', "\r");
        if self.screen.screen().bracketed_paste() { format!("\x1b[200~{text}\x1b[201~") } else { text }
    }

    pub fn scroll_down(&mut self) {
        self.screen.screen_mut().set_scrollback(0);
    }

    fn cell(window: &Window, cx: &App) -> (Font, Size<Pixels>) {
        let font = font(cx.theme().mono_font_family.clone());
        let id = window.text_system().resolve_font(&font);
        let width =
            window.text_system().advance(id, scaled(CODE).to_pixels(window.rem_size()), 'm').map_or(px(8.), |size| size.width);
        (font, size(width, scaled(LINE_HEIGHT).to_pixels(window.rem_size())))
    }

    /// The new size if it differs from the last one.
    pub fn resized(&mut self, columns: u16, rows: u16) -> Option<ConsoleInput> {
        let (columns, rows) = (columns.clamp(10, 500), rows.clamp(2, 300));
        if self.size() == (columns, rows) {
            return None;
        }
        self.screen.screen_mut().set_size(filled(rows), filled(columns));
        Some(ConsoleInput::Size { columns, rows })
    }

    /// Lines as text with runs of the same look, and the place of the cursor.
    fn lines(&self, font: &Font, palette: &Palette) -> (Vec<Line>, Option<(u16, u16)>) {
        let screen = self.screen.screen();
        let (rows, columns) = sizes(screen);
        let lines = (0..rows).map(|row| {
            let (mut text, mut runs) = (String::new(), Vec::<TextRun>::new());
            for column in 0..columns {
                let Some(cell) = screen.cell(row, column).filter(|cell| !cell.is_wide_continuation()) else { continue };
                let shown = if cell.has_contents() { cell.contents() } else { " " };
                let (mut front, mut back) =
                    (color(cell.fgcolor(), palette.front, palette), color(cell.bgcolor(), palette.back, palette));
                if cell.inverse() {
                    (front, back) = (back, front);
                }
                let mut run = TextRun {
                    len: shown.len(),
                    font: font.clone(),
                    color: rgb(front).into(),
                    background_color: (back != palette.back).then(|| rgb(back).into()),
                    underline: cell.underline().then(UnderlineStyle::default),
                    strikethrough: None,
                };
                if cell.bold() {
                    run.font.weight = FontWeight::BOLD;
                }
                text.push_str(shown);
                match runs.last_mut() {
                    Some(last)
                        if {
                            run.len = last.len;
                            *last == run
                        } =>
                    {
                        last.len += shown.len()
                    }
                    _ => {
                        run.len = shown.len();
                        runs.push(run);
                    }
                }
            }
            (text.into(), runs)
        });
        let cursor = (!screen.hide_cursor() && screen.scrollback() == 0).then(|| screen.cursor_position());
        (lines.collect(), cursor)
    }

    pub fn render(&self, language: Language, window: &Window, cx: &mut Context<Maisbot>) -> AnyElement {
        let palette = palette(cx.theme().is_dark());
        let (font, cell) = Self::cell(window, cx);
        let (lines, cursor) = self.lines(&font, palette);
        let (maisbot, focused) = (cx.entity().downgrade(), self.typing.read(cx).focus.is_focused(window));
        let typing = self.typing.clone();
        let screen = canvas(
            move |bounds, window, _| {
                let columns = (bounds.size.width / cell.width) as u16;
                let rows = (bounds.size.height / cell.height) as u16;
                window.on_next_frame(move |_, cx| _ = maisbot.update(cx, |this, cx| this.console_size(columns, rows, cx)));
            },
            move |bounds, (), window, cx| {
                Typing::listen(&typing, bounds, window, cx);
                for (row, (text, runs)) in lines.into_iter().enumerate() {
                    let at = bounds.origin + point(px(0.), cell.height * row as f32);
                    let line =
                        window.text_system().shape_line(text, scaled(CODE).to_pixels(window.rem_size()), &runs, Some(cell.width));
                    line.paint_background(at, cell.height, TextAlign::Left, None, window, cx).ok();
                    line.paint(at, cell.height, TextAlign::Left, None, window, cx).ok();
                }
                if let Some((row, column)) = cursor {
                    let at = bounds.origin + point(cell.width * f32::from(column), cell.height * f32::from(row));
                    let opacity = if focused { 0.6 } else { 0.25 };
                    window.paint_quad(fill(Bounds::new(at, cell), Hsla::from(rgb(palette.front)).opacity(opacity)));
                }
            },
        );
        let hint = match &self.closed {
            Some(reason) if reason.is_empty() => Some(language.get("console_ended")),
            closed => closed.clone(),
        };
        div()
            .id("console")
            .key_context(TYPING)
            .size_full()
            .relative()
            .p_2()
            .bg(rgb(palette.back))
            .overflow_hidden()
            .track_focus(&self.typing.read(cx).focus)
            .child(screen.size_full())
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.console.focus(window, cx);
                    this.reopen_console();
                    cx.notify();
                }),
            )
            .on_scroll(cx.listener(move |this, event: &ScrollEvent, _, cx| {
                let console = &mut this.console;
                console.scrolled += event.delta.pixel_delta(cell.height).y / cell.height;
                let lines = console.scrolled.trunc();
                console.scrolled -= lines;
                let at = console.screen.screen().scrollback() as f32 + lines;
                console.screen.screen_mut().set_scrollback(at.max(0.) as usize);
                cx.notify();
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let text = if Typing::paste_key(&event.keystroke) {
                    cx.read_from_clipboard().and_then(|item| item.text()).map(|text| this.console.pasted(&text))
                } else {
                    bytes(&event.keystroke, this.console.screen.screen().application_cursor())
                };
                if let Some(text) = text {
                    this.type_in_console(text);
                    cx.stop_propagation();
                }
            }))
            .children(hint.map(|hint| div().absolute().bottom_2().left_2().text_color(rgb(palette.colors[3])).child(hint)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    // Not everything: GPUI has its own `test`.
    use gpui_kit::{Keystroke, Modifiers};

    use super::{bytes, color};
    use crate::look::DARK;

    #[test]
    fn keys_become_terminal_input() {
        let key = |key: &str, modifiers, typed: Option<&str>| {
            bytes(&Keystroke { modifiers, key: key.into(), key_char: typed.map(Into::into) }, false)
        };
        let control = Modifiers { control: true, ..Default::default() };
        assert_eq!(key("c", control, None).as_deref(), Some("\x03"));
        assert_eq!(key("up", Modifiers::default(), None).as_deref(), Some("\x1b[A"));
        assert_eq!(key("s", Modifiers::default(), Some("ß")), None);
        assert_eq!(key("v", Modifiers { platform: true, ..Default::default() }, None), None);
    }

    #[test]
    fn numbered_colors_are_known() {
        assert_eq!(color(vt100::Color::Idx(196), 0, &DARK), 0xff0000);
        assert_eq!(color(vt100::Color::Idx(255), 0, &DARK), 0xeeeeee);
        assert_eq!(color(vt100::Color::Default, 7, &DARK), 7);
    }
}
