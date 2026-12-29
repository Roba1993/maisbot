//! Takes typed text for a view that is no text field, also from screen keyboards and for composed characters.
use std::ops::Range;

use gpui_kit::*;

/// The key context of views that send all keys on, also those that otherwise move the focus.
pub const TYPING: &str = "Typing";

pub fn init(cx: &mut App) {
    cx.bind_keys(["tab", "shift-tab"].map(|key| KeyBinding::new(key, NoAction {}, Some(TYPING))));
}

pub enum Typed {
    Text(String),
    Pasted(String),
    /// Characters to delete before the cursor.
    Deleted(usize),
}

/// Stands for the text before the cursor, which only the VM knows. Without it, screen keyboards would
/// not report their delete key.
const BEFORE: &str = "        ";

pub struct Typing {
    pub focus: FocusHandle,
    /// Text that is still being composed.
    marked: String,
}

impl EventEmitter<Typed> for Typing {}

impl Typing {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self { focus: cx.focus_handle(), marked: String::new() }
    }

    /// Makes `bounds` the place of the text input. Call it while painting.
    pub fn listen(this: &Entity<Self>, bounds: Bounds<Pixels>, window: &mut Window, cx: &mut App) {
        let focus = this.read(cx).focus.clone();
        window.handle_input(&focus, ElementInputHandler::new(bounds, this.clone()), cx);
    }

    /// In a browser the paste arrives as its own event, because pages may not read the clipboard at any time.
    pub fn paste_key(event: &Keystroke) -> bool {
        let held = event.modifiers;
        event.key == "v" && (held.platform || held.control) && !cfg!(target_family = "wasm")
    }

    fn length(&self) -> usize {
        BEFORE.len() + self.marked.encode_utf16().count()
    }
}

impl EntityInputHandler for Typing {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        let end = range.end.min(self.length());
        let range = range.start.min(end)..end;
        *adjusted = Some(range.clone());
        let units: Vec<u16> =
            BEFORE.encode_utf16().chain(self.marked.encode_utf16()).skip(range.start).take(range.len()).collect();
        Some(String::from_utf16_lossy(&units))
    }

    fn selected_text_range(&mut self, _: bool, _: &mut Window, _: &mut Context<Self>) -> Option<UTF16Selection> {
        let end = self.length();
        Some(UTF16Selection { range: end..end, reversed: false })
    }

    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        (!self.marked.is_empty()).then(|| BEFORE.len()..self.length())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let text = std::mem::take(&mut self.marked);
        if !text.is_empty() {
            cx.emit(Typed::Text(text));
        }
    }

    fn paste(&mut self, item: ClipboardItem, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = item.text() {
            cx.emit(Typed::Pasted(text));
        }
    }

    fn replace_text_in_range(&mut self, range: Option<Range<usize>>, text: &str, _: &mut Window, cx: &mut Context<Self>) {
        self.marked.clear();
        let deleted = range.map_or(0, |range| range.end.min(BEFORE.len()).saturating_sub(range.start));
        if deleted > 0 {
            cx.emit(Typed::Deleted(deleted));
        }
        if !text.is_empty() {
            cx.emit(Typed::Text(text.into()));
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<Range<usize>>,
        text: &str,
        _: Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) {
        self.marked = text.into();
    }

    fn bounds_for_range(
        &mut self,
        _: Range<usize>,
        element: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(Bounds::new(element.origin, size(px(1.), px(20.))))
    }

    fn character_index_for_point(&mut self, _: Point<Pixels>, _: &mut Window, _: &mut Context<Self>) -> Option<usize> {
        None
    }
}
