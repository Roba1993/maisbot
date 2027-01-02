//! Pages of the settings that are a list with the details of one entry beside it, like the files. In a narrow window
//! the list and the details take turns. Also the groups of lines that the details consist of.
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};

use crate::{
    app::{BAR, Maisbot},
    look::scaled,
};

const WIDTH: f32 = 280.;
/// Longer lines are hard to read.
pub const DETAILS: f32 = 680.;

/// An entry that is being changed.
pub trait Draft {
    /// Of the stored entry. Empty for a new one.
    fn id(&self) -> &str;
    /// Tells also new ones apart.
    fn key(&self) -> usize;
    fn is_changed(&self, cx: &App) -> bool;
    /// Nobody waits for an answer any more.
    fn rest(&mut self);
}

/// The open entry, and the others with changes that are not saved yet. So nobody loses them with a click on the list.
pub struct Drafts<E> {
    pub open: Option<E>,
    others: Vec<E>,
    /// Whether a narrow window shows the details instead of the list.
    pub details: bool,
    last: usize,
}

impl<E> Default for Drafts<E> {
    fn default() -> Self {
        Self { open: None, others: Vec::new(), details: false, last: 0 }
    }
}

impl<E: Draft> Drafts<E> {
    pub fn next_key(&mut self) -> usize {
        self.last += 1;
        self.last
    }

    /// Closes the open one and keeps it if something would be lost.
    pub fn put_away(&mut self, cx: &App) {
        if let Some(mut open) = self.open.take().filter(|open| open.is_changed(cx)) {
            open.rest();
            self.others.push(open);
        }
    }

    pub fn show(&mut self, entry: E, cx: &App) {
        self.put_away(cx);
        (self.open, self.details) = (Some(entry), true);
    }

    /// Opens what was put away, if it is there.
    pub fn take_up(&mut self, fits: impl Fn(&E) -> bool, cx: &App) -> bool {
        if !self.open.as_ref().is_some_and(&fits) {
            let Some(place) = self.others.iter().position(fits) else { return false };
            let entry = self.others.remove(place);
            self.put_away(cx);
            self.open = Some(entry);
        }
        self.details = true;
        true
    }

    pub fn find(&mut self, fits: impl Fn(&E) -> bool) -> Option<&mut E> {
        self.open.iter_mut().chain(&mut self.others).find(|entry| fits(entry))
    }

    pub fn by_key(&mut self, key: usize) -> Option<&mut E> {
        self.find(|entry| entry.key() == key)
    }

    /// Forgets one that was deleted or given up.
    pub fn drop(&mut self, key: usize) {
        if self.open.take_if(|open| open.key() == key).is_some() {
            self.details = false;
        }
        self.others.retain(|other| other.key() != key);
    }

    /// Those that are not stored yet, in the order in which they were begun.
    pub fn new_ones(&self) -> Vec<&E> {
        let mut all: Vec<_> = self.open.iter().chain(&self.others).filter(|entry| entry.id().is_empty()).collect();
        all.sort_by_key(|entry| entry.key());
        all
    }

    pub fn is_open(&self, key: usize) -> bool {
        self.open.as_ref().is_some_and(|open| open.key() == key)
    }

    /// Whether the stored entry has changes here.
    pub fn is_changed(&self, id: &str, cx: &App) -> bool {
        self.open.iter().chain(&self.others).any(|entry| entry.id() == id && entry.is_changed(cx))
    }
}

/// How an entry looks in the list.
pub struct Entry {
    pub icon: IconName,
    pub name: SharedString,
    pub about: SharedString,
    pub selected: bool,
    /// Has changes that are not saved.
    pub changed: bool,
    pub side: Option<AnyElement>,
}

/// The open entry.
pub struct Details {
    pub name: SharedString,
    pub about: Option<SharedString>,
    /// What belongs to the whole entry, such as its switch.
    pub side: Vec<AnyElement>,
    pub body: AnyElement,
}

/// A page with a list.
pub struct Page {
    pub name: SharedString,
    pub add: Option<AnyElement>,
    pub entries: Vec<Stateful<Div>>,
    pub hint: Option<SharedString>,
    pub details: Option<Details>,
    /// Goes back to the list in a narrow window. Nothing while it shows the list.
    pub back: Option<fn(&mut Maisbot)>,
}

impl Maisbot {
    /// A line of the list. The whole line can be clicked, only its switch does something else.
    pub fn render_entry(
        &self,
        id: impl Into<ElementId>,
        entry: Entry,
        click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let theme = cx.theme();
        let (active, hover, muted, warn) = (theme.sidebar_accent, theme.accent, theme.muted_foreground, theme.warning);
        let dot = entry.changed.then(|| div().flex_none().size(scaled(7.)).rounded_full().bg(warn));
        let name = h_flex().w_full().gap_1p5().child(div().min_w_0().truncate().child(entry.name.clone())).children(dot);
        let words = v_flex().w_full().min_w_0().items_start().child(name);
        let words = words.child(div().w_full().truncate().text_xs().text_color(muted).child(entry.about));
        let icon = Icon::new(entry.icon).small().text_color(muted);
        let label = h_flex().w_full().gap_2().child(div().flex_none().child(icon)).child(div().flex_1().min_w_0().child(words));
        // A button can also be reached with the keyboard.
        let button = Button::new("open").accessibility_label(entry.name).text().compact().w_full().h_full().child(label);
        let button = button.on_click(cx.listener(move |this, _, window, cx| {
            this.error = None;
            click(this, window, cx);
            cx.notify();
        }));
        h_flex()
            .id(id)
            .w_full()
            .h(scaled(46.))
            .flex_none()
            .px_2()
            .gap_2()
            .rounded(theme.radius)
            .when(entry.selected, |row| row.bg(active))
            .when(!entry.selected, |row| row.hover(|row| row.bg(hover)))
            .child(div().flex_1().min_w_0().h_full().child(button))
            .children(entry.side.map(|side| div().flex_none().child(side)))
    }

    pub fn render_page(&self, page: Page, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let border = cx.theme().border;
        let bar = || h_flex().w_full().h(scaled(BAR)).flex_none().gap_2().border_b_1().border_color(border);
        let list = || {
            let hint = page.hint.map(|hint| self.hint(hint, cx).text_xs().px_2().pt_3());
            let entries = v_flex().id("entries").flex_1().min_h_0().w_full().p_1p5().gap_0p5().overflow_y_scroll();
            let name = div().flex_1().min_w_0().truncate().child(page.name);
            v_flex()
                .size_full()
                .child(bar().pl_3().pr_1p5().child(name).children(page.add))
                .child(entries.children(page.entries).children(hint))
        };
        let back = page.back.filter(|_| narrow).map(|back| {
            let button = Button::new("entries-back").small().ghost().icon(IconName::ArrowLeft).tooltip(self.language.get("back"));
            button.on_click(cx.listener(move |this, _, _, cx| {
                this.error = None;
                back(this);
                cx.notify();
            }))
        });
        let shows_list = back.is_none();
        let details = page.details.map(|details| {
            let about = details.about.map(|about| self.hint(about, cx).min_w_0().truncate());
            let name = div().flex_none().max_w(relative(0.6)).truncate().child(details.name);
            let name = h_flex().flex_1().min_w_0().gap_2().child(name).children(about);
            let head = bar().when(narrow, |bar| bar.pl_1()).when(!narrow, |bar| bar.pl_4()).pr_4();
            let head = head.children(back).child(name).children(details.side);
            let body = v_flex().w_full().max_w(scaled(DETAILS)).gap_5().items_start().child(details.body);
            let body = div().id("details").flex_1().min_h_0().w_full().p_4().overflow_y_scroll().child(body);
            v_flex().size_full().min_w_0().child(head).child(body)
        });
        if narrow {
            return if shows_list { list().into_any_element() } else { div().size_full().children(details).into_any_element() };
        }
        let left = div().w(scaled(WIDTH)).h_full().flex_none().border_r_1().border_color(border).child(list());
        let right = div().flex_1().min_w_0().h_full().children(details);
        h_flex().size_full().items_start().child(left).child(right).into_any_element()
    }

    /// Lines that belong together, in a frame.
    pub fn group(&self, title: Option<SharedString>, rows: Vec<Div>, cx: &Context<Self>) -> Div {
        let border = cx.theme().border;
        let rows = rows.into_iter().enumerate().map(|(ix, row)| {
            let row = div().w_full().px_3().py_2p5().child(row);
            if ix > 0 { row.border_t_1().border_color(border) } else { row }
        });
        let frame = v_flex().w_full().border_1().border_color(border).rounded(cx.theme().radius_lg).children(rows);
        v_flex().w_full().gap_2().children(title.map(|title| div().child(title))).child(frame)
    }

    /// One line of a group: what it is on the left, and what can be done on the right.
    pub fn setting(
        &self,
        name: impl Into<SharedString>,
        hint: Option<SharedString>,
        control: Option<AnyElement>,
        cx: &Context<Self>,
    ) -> Div {
        let hint = hint.filter(|hint| !hint.is_empty()).map(|hint| self.hint(hint, cx));
        let words = v_flex().flex_1().min_w(scaled(180.)).gap_0p5().child(div().child(name.into())).children(hint);
        let control = control.map(|control| div().flex_none().max_w_full().child(control));
        h_flex().w_full().gap_x_4().gap_y_2().flex_wrap().child(words).children(control)
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::TestAppContext;

    use super::{App, Draft, Drafts};

    struct Note {
        id: &'static str,
        key: usize,
        changed: bool,
        busy: bool,
    }

    impl Draft for Note {
        fn id(&self) -> &str {
            self.id
        }

        fn key(&self) -> usize {
            self.key
        }

        fn is_changed(&self, _: &App) -> bool {
            self.changed
        }

        fn rest(&mut self) {
            self.busy = false;
        }
    }

    #[gpui_kit::test]
    fn changes_survive_a_look_at_another_entry(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mut drafts = Drafts::default();
            let mut note = |id, changed| Note { id, key: drafts.next_key(), changed, busy: true };
            let (a, b, new) = (note("a", true), note("b", false), note("", true));
            drafts.show(a, cx);
            drafts.show(b, cx);
            assert!(drafts.is_changed("a", cx) && !drafts.is_changed("b", cx));
            drafts.show(new, cx);
            // Nothing was changed in this one, so it is read again from what is stored.
            assert!(!drafts.take_up(|note| note.id == "b", cx));
            assert!(drafts.take_up(|note| note.id == "a", cx));
            assert!(drafts.open.as_ref().is_some_and(|open| !open.busy));
            assert_eq!(drafts.new_ones().len(), 1);
            drafts.drop(1);
            assert!(drafts.open.is_none() && !drafts.details && !drafts.is_changed("a", cx));
        });
    }
}
