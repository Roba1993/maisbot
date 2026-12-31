//! The files of a session: the tree in the colors of Git, the open files to edit, and what they are compared with.
use std::{
    cmp::Ordering,
    collections::{HashMap, HashSet},
    ops::Range,
    rc::Rc,
};

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{
        Editor, EditorState, GutterColumn, GutterDecoration, GutterDecorationCollection, InputEvent, InputHitArea,
        OverviewRulerDecoration, OverviewRulerDecorationCollection, OverviewRulerLane, Textarea, TextareaState,
    },
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{Call, ChangedFile, FileChange, Moment, MomentKind, Point as At, Reply, Written};

use crate::{
    access::ago,
    app::{BAR, Maisbot, Pending, is_narrow},
    compare::{Hunk, bytes, edit, hunks, marks},
    look::{CODE, scaled},
    text::Language,
    tree::{Row, Sign},
    views::View,
};

const WIDTH: f32 = 260.;
const INDENT: f32 = 14.;
/// Beyond this size colors would block the interface, because the browser computes them in the same thread.
const COLORS_UP_TO: usize = 300_000;

/// So many folders open by themselves for the changes in them.
const MANY: usize = 200;

actions!(maisbot, [SaveFile]);

pub fn bind(cx: &mut App) {
    cx.bind_keys(["cmd-s", "ctrl-s"].map(|key| KeyBinding::new(key, SaveFile, None)));
}

/// A line of the tree that is not hidden in a closed folder.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    path: String,
    depth: usize,
    /// Whether it is open, if it is a folder.
    folder: Option<bool>,
}

/// Which two points are compared, for all files at once. Only the newest files can be changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compared {
    pub from: At,
    pub to: At,
}

impl Default for Compared {
    fn default() -> Self {
        Self { from: At::Head, to: At::Now }
    }
}

impl Compared {
    /// What one answer has changed. After the last one the newest files count, so they can be changed at once.
    pub fn of_state(number: i64, last: i64) -> Self {
        let from = if number > 1 { At::State(number - 1) } else { At::Start };
        Self { from, to: if number < last { At::State(number) } else { At::Now } }
    }
}

/// One end of the comparison.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
    From,
    To,
}

struct Open {
    path: String,
    /// Whether the texts have come.
    known: bool,
    /// The text in the VM that the user started from. Without one there is no such file, or it is no text.
    text: Option<String>,
    /// The text that it is compared with.
    old: Option<String>,
    editor: Option<Pane>,
    hunks: Vec<Hunk>,
    changed: bool,
    /// What is on its way to the VM.
    saving: Option<String>,
    /// The file has changed there while the user was writing.
    newer: Option<Option<String>>,
    /// The user wants to close it although it is not saved.
    closing: bool,
    /// What the user wrote, while an earlier state is on the screen, and what it was made from.
    kept: Option<(String, Option<String>)>,
}

struct Pane {
    state: Entity<EditorState>,
    bars: GutterDecorationCollection,
    ruler: OverviewRulerDecorationCollection,
    _watch: Subscription,
}

/// What opens after a click beside a line: how it was, and a comment to the AI.
struct Card {
    lines: Range<usize>,
    hunk: Option<Hunk>,
    at: gpui_kit::Point<Pixels>,
    draft: Entity<TextareaState>,
    _sent: Subscription,
}

#[derive(Default)]
pub struct Files {
    /// What the hub has told, and the same with the files that are gone, in the order of the tree.
    there: Vec<String>,
    paths: Vec<String>,
    unfolded: HashSet<String>,
    lines: Rc<Vec<Line>>,
    changed: Vec<ChangedFile>,
    marks: Rc<HashMap<String, FileChange>>,
    pub compared: Compared,
    moments: Vec<Moment>,
    /// The end that the list of moments sets, while it is open.
    choosing: Option<End>,
    open: Vec<Open>,
    active: usize,
    /// In a narrow window the tree and the file take turns.
    tree: bool,
    card: Option<Card>,
    /// The changed files are to be seen at once when they come.
    reveal: bool,
}

/// Folders come before files, both by name.
fn order(a: &str, b: &str) -> Ordering {
    let (mut left, mut right) = (a.split('/').peekable(), b.split('/').peekable());
    loop {
        let (Some(one), Some(two)) = (left.next(), right.next()) else { return a.cmp(b) };
        if one != two || left.peek().is_some() != right.peek().is_some() {
            let folders = right.peek().is_some().cmp(&left.peek().is_some());
            return folders.then_with(|| one.to_lowercase().cmp(&two.to_lowercase())).then_with(|| one.cmp(two));
        }
    }
}

fn lines(paths: &[String], unfolded: &HashSet<String>) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut last = "";
    for path in paths {
        let mut shown = true;
        let ends = path.match_indices('/').map(|(end, _)| end);
        for (depth, end) in ends.enumerate() {
            let folder = &path[..end];
            let open = unfolded.contains(folder);
            // The files of a folder follow each other.
            let known = last.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'));
            if shown && !known {
                lines.push(Line { path: folder.into(), depth, folder: Some(open) });
            }
            shown &= open;
        }
        if shown {
            lines.push(Line { path: path.clone(), depth: path.matches('/').count(), folder: None });
        }
        last = path;
    }
    lines
}

/// The name by which the colors of a file are found.
fn kind(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or_default();
    name.rsplit_once('.').map_or(name, |(_, end)| end).to_lowercase()
}

/// Code of a comment as Markdown. The fence is longer than any in the code.
fn fenced(code: &str) -> String {
    let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}\n{}\n{fence}", code.trim_end_matches('\n'))
}

fn color(change: FileChange, cx: &App) -> Hsla {
    let theme = cx.theme();
    match change {
        FileChange::Added => theme.success,
        FileChange::Changed => theme.warning,
        FileChange::Removed => theme.danger,
    }
}

impl Open {
    fn new(path: String) -> Self {
        Self {
            path,
            known: false,
            text: None,
            old: None,
            editor: None,
            hunks: Vec::new(),
            changed: false,
            saving: None,
            newer: None,
            closing: false,
            kept: None,
        }
    }

    fn value(&self, cx: &App) -> Option<String> {
        self.editor.as_ref().map(|pane| pane.state.read(cx).value().to_string())
    }

    /// Only the old text is left of a file that is gone.
    fn is_gone(&self) -> bool {
        self.known && self.text.is_none() && self.old.is_some() && !self.changed
    }

    /// Finds the differences anew and draws the bars beside them.
    fn compare(&mut self, cx: &mut App) {
        let Some(value) = self.value(cx) else { return };
        let gone = self.text.is_none() && self.old.as_ref() == Some(&value);
        self.changed = !gone && self.text.as_ref() != Some(&value) && self.kept.is_none();
        self.hunks =
            if gone { vec![Hunk { old: 0..1, new: 0..usize::MAX }] } else { hunks(self.old.as_deref().unwrap_or(""), &value) };
        let gone = gone.then_some(FileChange::Removed);
        let marks: Vec<_> =
            self.hunks.iter().map(|hunk| (bytes(&value, &hunk.new), color(gone.unwrap_or_else(|| hunk.change()), cx))).collect();
        let Some(pane) = &self.editor else { return };
        pane.bars.set(marks.iter().map(|(range, color)| GutterDecoration::new(range.clone()).with_color(*color)).collect(), cx);
        let ruler = |(range, color): (Range<usize>, Hsla)| {
            OverviewRulerDecoration::new(range).with_lane(OverviewRulerLane::Left).with_color(color)
        };
        pane.ruler.set(marks.into_iter().map(ruler).collect(), cx);
        if gone.is_some() {
            self.hunks.clear();
        }
    }

    /// Puts a text on the screen. The cursor stays where it is.
    fn put(&mut self, text: Option<&str>, window: &mut Window, cx: &mut Context<Maisbot>) {
        let Some(text) = text else {
            self.editor = None;
            self.changed = false;
            return;
        };
        if let Some(pane) = &self.editor {
            pane.state.update(cx, |state, cx| {
                let value = state.value();
                if value != text {
                    let (range, new) = edit(&value, text);
                    state.replace_ranges([(range, new)], window, cx);
                }
            });
            return self.compare(cx);
        }
        let language = if text.len() > COLORS_UP_TO { "text".to_owned() } else { kind(&self.path) };
        let state = cx.new(|cx| {
            // Long lines would hide behind the edge of a phone.
            EditorState::new(window, cx).language(language).soft_wrap(true).default_value(text.to_owned())
        });
        let (bars, ruler) = state.update(cx, |state, cx| {
            let bars = state.create_gutter_decorations_collection(Vec::new(), cx);
            (bars, state.create_overview_ruler_decorations_collection(Vec::new(), cx))
        });
        let watch = cx.subscribe(&state, |this, state, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let files = this.files.open.iter_mut();
                if let Some(open) = files.into_iter().find(|open| open.editor.as_ref().is_some_and(|pane| pane.state == state)) {
                    open.compare(cx);
                }
                this.files.card = None;
                cx.notify();
            }
        });
        self.editor = Some(Pane { state, bars, ruler, _watch: watch });
        self.compare(cx);
    }

    /// The file as it is in the VM now, or was at the point that the user looks at.
    fn receive(&mut self, text: Option<String>, editable: bool, window: &mut Window, cx: &mut Context<Maisbot>) {
        if editable && self.changed {
            if self.saving.is_some() && self.saving == text {
                // The answer to it is still on its way.
                return;
            }
            if text == self.value(cx) {
                (self.text, self.newer) = (text, None);
                return self.compare(cx);
            }
            self.newer = (text != self.text).then_some(text);
            return;
        }
        (self.text, self.newer, self.known) = (text, None, true);
        let shown = self.text.clone().or_else(|| self.old.clone());
        self.put(shown.as_deref(), window, cx);
    }

    fn receive_old(&mut self, old: Option<String>, window: &mut Window, cx: &mut Context<Maisbot>) {
        self.old = old;
        if self.known && self.text.is_none() && !self.changed {
            let old = self.old.clone();
            return self.put(old.as_deref(), window, cx);
        }
        self.compare(cx);
    }
}

impl Files {
    pub fn set_paths(&mut self, paths: Vec<String>) {
        self.there = paths;
        self.sort();
    }

    fn set_changed(&mut self, changed: Vec<ChangedFile>) {
        self.marks = Rc::new(marks(&changed));
        self.changed = changed;
        self.sort();
    }

    /// Files that are gone stay in the tree, so that somebody can look at them and bring them back.
    fn sort(&mut self) {
        let gone = self.changed.iter().filter(|file| file.change == FileChange::Removed).map(|file| &file.path);
        self.paths = self.there.iter().chain(gone).cloned().collect();
        self.paths.sort_by(|a, b| order(a, b));
        self.paths.dedup();
        self.arrange();
    }

    fn arrange(&mut self) {
        self.lines = Rc::new(lines(&self.paths, &self.unfolded));
    }

    fn fold(&mut self, folder: &str) {
        if !self.unfolded.remove(folder) {
            self.unfolded.insert(folder.into());
        }
        self.arrange();
    }

    fn file(&self) -> Option<&Open> {
        self.open.get(self.active)
    }

    fn find(&mut self, path: &str) -> Option<&mut Open> {
        self.open.iter_mut().find(|open| open.path == path)
    }

    fn is_now(&self) -> bool {
        self.compared.to == At::Now
    }

    fn close(&mut self, path: &str) {
        let Some(place) = self.open.iter().position(|open| open.path == path) else { return };
        self.open.remove(place);
        if place < self.active || self.active == self.open.len() {
            self.active = self.active.saturating_sub(1);
        }
        self.card = None;
        self.tree |= self.open.is_empty();
    }

    /// After a loss of the connection nobody knows what came of it. The files come anew and tell.
    pub fn lose(&mut self) {
        self.open.iter_mut().for_each(|open| open.saving = None);
    }

    /// With the colors of another look.
    pub fn repaint(&mut self, cx: &mut App) {
        self.open.iter_mut().for_each(|open| open.compare(cx));
    }

    /// The short name of an open file, with its folder if another one has the same.
    fn name(&self, path: &str) -> SharedString {
        let short = |path: &str| path.rsplit('/').next().unwrap_or_default().to_owned();
        let name = short(path);
        let double = self.open.iter().any(|open| open.path != path && short(&open.path) == name);
        let start = if double {
            path[..path.len() - name.len()].trim_end_matches('/').rfind('/').map_or(0, |at| at + 1)
        } else {
            path.len() - name.len()
        };
        path[start..].to_owned().into()
    }

    /// One state may stand after one message and before the next.
    fn name_of(&self, end: End, language: Language) -> SharedString {
        let at = if end == End::From { &self.compared.from } else { &self.compared.to };
        let key = match at {
            At::Now => "now",
            At::Head => "last_commit",
            At::Start => "vm_begin",
            At::State(_) | At::Commit(_) => {
                let point = |moment: &&Moment| if end == End::From { moment.before == *at } else { moment.after == *at };
                let found = self.moments.iter().find(point);
                return match found.filter(|moment| !moment.name.is_empty()) {
                    Some(moment) => moment.name.clone().into(),
                    None => language.get("earlier_state"),
                };
            }
        };
        language.get(key)
    }
}

impl Maisbot {
    /// The files of a session, also of one that is not on the screen. Texts that are not saved stay there.
    fn files_of(&mut self, session: &str) -> Option<&mut Files> {
        if self.shows(session) { Some(&mut self.files) } else { self.other_files.get_mut(session) }
    }

    /// One request at a time; what changes meanwhile is loaded right after it.
    pub fn load_files(&mut self) {
        if let Some(again) = &mut self.loading {
            *again = true;
            return;
        }
        let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()) else { return };
        self.loading = Some(false);
        let Compared { from, to } = self.files.compared.clone();
        for path in self.files.open.iter().map(|open| open.path.clone()).collect::<Vec<_>>() {
            self.load_file(session.clone(), path);
        }
        self.call(Call::Files { session: session.clone(), at: to.clone() }, Pending::Files { session: session.clone() });
        if self.files.choosing.is_some() || self.files.moments.is_empty() {
            self.call(Call::Moments { session: session.clone() }, Pending::Moments { session: session.clone() });
        }
        self.call(Call::Changed { session: session.clone(), from, to }, Pending::Changed { session });
    }

    fn load_file(&mut self, session: String, path: String) {
        let Compared { from, to } = self.files.compared.clone();
        for (at, old) in [(from, true), (to, false)] {
            let pending = Pending::File { session: session.clone(), path: path.clone(), at: at.clone(), old };
            self.call(Call::File { session: session.clone(), path: path.clone(), at }, pending);
        }
    }

    pub fn files_answer(&mut self, pending: Pending, result: Result<Reply, String>, window: &mut Window, cx: &mut Context<Self>) {
        match (pending, result) {
            (Pending::Files { session }, Ok(Reply::Files(paths))) if self.shows(&session) => self.files.set_paths(paths),
            (Pending::Moments { session }, Ok(Reply::Moments(moments))) if self.shows(&session) => self.files.moments = moments,
            (Pending::Changed { session }, result) => {
                let again = self.loading.take() == Some(true);
                match result {
                    Ok(Reply::Changed(changed)) if self.shows(&session) => {
                        self.files.set_changed(changed);
                        // These may still be the ones of an earlier choice.
                        if !again && std::mem::take(&mut self.files.reveal) {
                            self.reveal(window, cx);
                        }
                    }
                    Err(error) if self.shows(&session) => self.error = Some(self.language.get(&error)),
                    _ => {}
                }
                // The user may have gone to another session meanwhile.
                if again || !self.shows(&session) {
                    self.load_files();
                }
            }
            (Pending::File { session, path, at, old }, Ok(Reply::File(text))) if self.shows(&session) => {
                let Compared { from, to } = self.files.compared.clone();
                let editable = self.files.is_now();
                let Some(open) = self.files.find(&path) else { return };
                if old && at == from {
                    open.receive_old(text, window, cx);
                } else if !old && at == to {
                    open.receive(text, editable, window, cx);
                }
            }
            (Pending::SaveFile { session, path }, result) => self.saved(&session, &path, result, cx),
            (_, Err(error)) => self.error = Some(self.language.get(&error)),
            _ => {}
        }
    }

    fn saved(&mut self, session: &str, path: &str, result: Result<Reply, String>, cx: &mut Context<Self>) {
        let mut problem = None;
        let Some(files) = self.files_of(session) else { return };
        let Some(open) = files.find(path) else { return };
        let sent = open.saving.take();
        match result {
            Ok(Reply::Written(Written::Saved)) => {
                (open.text, open.newer, open.known) = (sent, None, true);
                open.compare(cx);
                if open.closing && !open.changed {
                    files.close(path);
                }
            }
            Ok(Reply::Written(Written::Differs(text))) => (open.newer, open.closing) = (Some(text), false),
            Err(error) => {
                open.closing = false;
                problem = Some(error);
            }
            Ok(_) => {}
        }
        if let Some(error) = problem {
            self.error = Some(self.language.get(&error));
        }
    }

    pub fn open_file(&mut self, path: String, cx: &mut Context<Self>) {
        let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()) else { return };
        (self.files.card, self.files.tree, self.files.choosing) = (None, false, None);
        if let Some(place) = self.files.open.iter().position(|open| open.path == path) {
            self.files.active = place;
        } else {
            self.files.open.push(Open::new(path.clone()));
            self.files.active = self.files.open.len() - 1;
            self.load_file(session, path);
        }
        cx.notify();
    }

    /// Sends the open file to the VM. The hub refuses it if the AI has changed it meanwhile.
    pub fn save_file(&mut self, cx: &mut Context<Self>) {
        if self.tab() != View::Files || !self.may_edit() || !self.files.is_now() {
            return;
        }
        let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()) else { return };
        let active = self.files.active;
        let Some(open) = self.files.open.get_mut(active).filter(|open| open.saving.is_none() && open.newer.is_none()) else {
            return;
        };
        let Some(text) = open.value(cx).filter(|_| open.changed || open.is_gone()) else { return };
        if self.send.is_none() {
            return;
        }
        open.saving = Some(text.clone());
        let (path, known) = (open.path.clone(), open.text.clone());
        self.error = None;
        let call = Call::SaveFile { session: session.clone(), path: path.clone(), text, known };
        self.call(call, Pending::SaveFile { session, path });
        cx.notify();
    }

    /// Compares everything with another point.
    pub fn compare_with(&mut self, compared: Compared, window: &mut Window, cx: &mut Context<Self>) {
        let (was_now, is_now) = (self.files.is_now(), compared.to == At::Now);
        self.files.card = None;
        for open in &mut self.files.open {
            if was_now && !is_now && open.changed {
                open.kept = open.value(cx).map(|value| (value, open.text.clone()));
                open.changed = false;
            } else if !was_now
                && is_now
                && let Some((value, text)) = open.kept.take()
            {
                (open.text, open.known) = (text, true);
                open.put(Some(&value), window, cx);
            }
        }
        self.files.compared = compared;
        self.load_files();
        cx.notify();
    }

    /// Shows what an answer has changed.
    pub fn show_state(&mut self, number: i64, window: &mut Window, cx: &mut Context<Self>) {
        (self.plan, self.publish) = (None, None);
        self.show_tab(View::Files);
        self.files.choosing = None;
        self.compare_with(Compared::of_state(number, self.last_state()), window, cx);
        self.files.reveal = true;
        self.show_view(window, cx);
    }

    fn reveal(&mut self, window: &Window, cx: &mut Context<Self>) {
        for (path, _) in
            self.files.marks.iter().take(MANY).filter(|(path, _)| !self.files.changed.iter().any(|f| f.path == **path))
        {
            self.files.unfolded.insert(path.clone());
        }
        self.files.arrange();
        if is_narrow(window) {
            self.files.tree = true;
        } else if self.files.file().is_none_or(|open| !self.files.marks.contains_key(&open.path)) {
            let first = self.files.lines.iter().find(|line| line.folder.is_none() && self.files.marks.contains_key(&line.path));
            if let Some(path) = first.map(|line| line.path.clone()) {
                self.open_file(path, cx);
            }
        }
    }

    fn choose(&mut self, end: Option<End>, cx: &mut Context<Self>) {
        self.files.choosing = end;
        self.files.card = None;
        if let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()).filter(|_| end.is_some()) {
            self.call(Call::Moments { session: session.clone() }, Pending::Moments { session });
        }
        cx.notify();
    }

    /// Opens the card for the line beside which somebody has clicked. Everything else is up to the editor.
    fn click_beside(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(open) = self.files.file().filter(|open| !open.is_gone()) else { return false };
        let Some(pane) = open.editor.as_ref().filter(|_| event.button == MouseButton::Left) else { return false };
        let state = pane.state.read(cx);
        let Some(hit) = state.hit_test(event.position) else { return false };
        let (InputHitArea::Gutter { column, .. }, Some(row)) = (hit.area, hit.row) else { return false };
        if column == Some(GutterColumn::FoldIcons) {
            return false;
        }
        // A selection says which lines are meant.
        let (value, chosen) = (state.value(), state.selected_range());
        let line_of = |at: usize| value[..at].matches('\n').count();
        let (first, last) =
            (line_of(chosen.start), line_of(chosen.end.max(chosen.start + 1).min(value.len().max(1)).saturating_sub(1)));
        let lines = if !chosen.is_empty() && (first..=last).contains(&row) { first..last + 1 } else { row..row + 1 };
        let hunk =
            open.hunks.iter().find(|hunk| hunk.new.contains(&row)).or_else(|| open.hunks.iter().find(|hunk| hunk.is_at(row)));
        let hunk = hunk.cloned();
        if hunk.is_none() && !self.may_edit() {
            return false;
        }
        let at = state.row_bounds(row).map_or(event.position, |bounds| point(event.position.x, bounds.bottom()));
        let hint = self.language.get("comment_hint");
        let draft = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 6).submit_on_enter(true).placeholder(hint));
        let sent = cx.subscribe(&draft, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::PressEnter { shift: false, .. }) {
                this.comment(cx);
            }
        });
        if hunk.is_none() {
            // There is nothing else to do here than to write.
            draft.update(cx, |state, cx| state.focus(window, cx));
        }
        self.files.card = Some(Card { lines, hunk, at, draft, _sent: sent });
        self.files.choosing = None;
        cx.notify();
        true
    }

    /// Brings one place back to how it was. It is not saved yet, and ⌘Z takes it back.
    fn revert(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(hunk) = self.files.card.take().and_then(|card| card.hunk) else { return };
        let Some(open) = self.files.file() else { return };
        let (Some(pane), old) = (&open.editor, open.old.clone().unwrap_or_default()) else { return };
        pane.state.update(cx, |state, cx| {
            let range = bytes(&state.value(), &hunk.new);
            state.replace_ranges([(range, &old[bytes(&old, &hunk.old)])], window, cx);
        });
        cx.notify();
    }

    /// Sends the comment with its lines to the AI.
    fn comment(&mut self, cx: &mut Context<Self>) {
        let Some(card) = &self.files.card else { return };
        let body = card.draft.read(cx).value().trim().to_owned();
        let Some(open) = self.files.file().filter(|_| !body.is_empty()) else { return };
        let value = open.value(cx).unwrap_or_default();
        let (first, last) = (card.lines.start + 1, card.lines.end);
        let place = if first == last { format!("{}:{first}", open.path) } else { format!("{}:{first}-{last}", open.path) };
        let code = fenced(&value[bytes(&value, &card.lines)]);
        let text = format!("{} `{place}`: {body}\n\n{code}", self.language.get("comment_on"));
        self.files.card = None;
        self.ask(text, cx);
        cx.notify();
    }

    pub fn render_files(&self, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (border, back, muted) = (theme.border, theme.background, theme.muted_foreground);
        if self.plan.is_some() || self.publish.is_some() {
            let view = match (&self.plan, &self.publish) {
                (_, Some(publish)) => self.render_publish(publish, cx),
                (Some(plan), _) => plan.render(self.language, self.writing, cx),
                _ => div().into_any_element(),
            };
            return view;
        }
        let files = &self.files;
        let hint = |key: &str| {
            let text = div().text_color(muted).child(self.language.get(key));
            v_flex().size_full().items_center().justify_center().child(text).into_any_element()
        };
        let empty = files.lines.is_empty() && files.open.is_empty();
        let tree = files.tree || files.file().is_none();
        let choosing = files.choosing.map(|end| self.render_moments(end, narrow, cx));
        let bar = self.render_bar(narrow, tree, cx);
        let earlier = (!files.is_now()).then(|| {
            let now = Compared { to: At::Now, ..files.compared.clone() };
            let button = Button::new("to-now").xsmall().label(self.language.get("to_now"));
            let button = button.on_click(cx.listener(move |this, _, window, cx| this.compare_with(now.clone(), window, cx)));
            let text = format!("{}: {}", self.language.get("read_only"), files.name_of(End::To, self.language));
            self.note(text.into(), cx).child(button)
        });
        let (list, file) = if narrow {
            let list = (tree && !empty).then(|| self.render_tree(cx));
            (None, list.unwrap_or_else(|| if empty { hint("no_files") } else { self.render_file(true, cx) }))
        } else {
            let list = div().w(scaled(WIDTH)).h_full().flex_none().border_r_1().border_color(border).child(self.render_tree(cx));
            let file = if files.open.is_empty() {
                hint(if empty { "no_files" } else { "pick_file" })
            } else {
                self.render_file(false, cx)
            };
            ((!empty).then_some(list), file)
        };
        let body = h_flex().flex_1().min_h_0().w_full().items_start().children(list);
        let body = body.child(div().flex_1().min_w_0().h_full().child(file));
        let page = v_flex().relative().size_full().min_w_0().child(bar).children(earlier);
        match choosing {
            // On a phone it needs the whole width.
            Some(list) if narrow => page.child(div().flex_1().min_h_0().w_full().bg(back).child(list)).into_any_element(),
            choosing => page.child(body).children(choosing).into_any_element(),
        }
    }

    /// The open files, what they are compared with and the button to save.
    fn render_bar(&self, narrow: bool, tree: bool, cx: &mut Context<Self>) -> Div {
        let files = &self.files;
        let text = |key| self.language.get(key);
        let theme = cx.theme();
        let (border, warn, front) = (theme.border, theme.warning, theme.foreground);
        let bar = h_flex().w_full().h(scaled(BAR)).flex_none().border_b_1().border_color(border);
        let dot = move || div().size(scaled(7.)).flex_none().rounded_full().bg(warn);
        let bar = if narrow && !tree {
            let back = Button::new("files-back").small().ghost().icon(IconName::ArrowLeft).tooltip(text("files"));
            let back = back.on_click(cx.listener(|this, _, _, cx| {
                (this.files.tree, this.files.card, this.files.choosing) = (true, None, None);
                cx.notify();
            }));
            let name = files.file().map(|open| files.name(&open.path)).unwrap_or_default();
            let all: Vec<_> = files.open.iter().map(|open| (open.path.clone(), files.name(&open.path), open.changed)).collect();
            let (maisbot, active) = (cx.entity().downgrade(), files.active);
            let several = all.len() > 1;
            let button = Button::new("files-open").small().ghost().child(
                h_flex()
                    .min_w_0()
                    .gap_1()
                    .child(div().min_w_0().truncate().text_color(front).child(name))
                    .children(files.file().is_some_and(|open| open.changed).then(dot))
                    .children(several.then(|| Icon::new(IconName::ChevronDown).xsmall())),
            );
            let button = button.disabled(!several).dropdown_menu(move |menu, _, _| {
                all.iter().enumerate().fold(menu, |menu, (ix, (path, name, changed))| {
                    let (maisbot, path) = (maisbot.clone(), path.clone());
                    let name = if *changed { format!("{name} •") } else { name.to_string() };
                    menu.item(PopupMenuItem::new(name).checked(ix == active).on_click(move |_, _, cx| {
                        _ = maisbot.update(cx, |this, cx| this.open_file(path.clone(), cx));
                    }))
                })
            });
            bar.pl_1().gap_0p5().child(back).child(div().min_w_0().overflow_hidden().child(button))
        } else if narrow {
            bar
        } else {
            let tabs = files.open.iter().enumerate().map(|(ix, open)| {
                let (path, gone) = (open.path.clone(), open.path.clone());
                let close = Button::new(("close-file", ix)).xsmall().ghost().icon(IconName::X).tooltip(text("close_view"));
                let close = close.on_click(cx.listener(move |this, _, _, cx| this.close_file(&gone, cx)));
                let click = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| this.open_file(path.clone(), cx);
                let tab = self.render_tab(
                    format!("file-tab-{}", open.path),
                    files.name(&open.path),
                    ix == files.active,
                    Some(close),
                    click,
                    cx,
                );
                tab.when(open.changed || open.kept.is_some(), |tab| {
                    tab.pl_2().child(div().absolute().left(px(5.)).child(dot())).relative()
                })
            });
            let tabs: Vec<_> = tabs.collect();
            bar.child(h_flex().id("file-tabs").h_full().min_w_0().overflow_x_scroll().children(tabs))
        };
        let clock = Button::new("compare").small().ghost().icon(IconName::Clock).selected(files.choosing.is_some());
        let clock = clock.tooltip(text("compare_hint")).when(!narrow, |button| {
            button.child(div().max_w(scaled(220.)).truncate().child(files.name_of(End::From, self.language)))
        });
        let clock = clock.on_click(cx.listener(|this, _, _, cx| {
            let end = this.files.choosing.is_none().then_some(End::From);
            this.choose(end, cx);
        }));
        let save = files.file().filter(|_| !(narrow && tree) && self.may_edit() && files.is_now()).map(|open| {
            let ready = open.changed && open.saving.is_none() && open.newer.is_none();
            let save =
                Button::new("file-save").small().icon(IconName::Save).tooltip(format!("{} ({})", text("save"), save_keys()));
            let save = if open.changed { save.primary() } else { save.ghost() };
            save.disabled(!ready).loading(open.saving.is_some()).on_click(cx.listener(|this, _, _, cx| this.save_file(cx)))
        });
        let more = (!narrow || tree).then(|| self.folder_menu(cx)).flatten();
        bar.child(div().flex_1()).child(h_flex().flex_none().px_1p5().gap_1().child(clock).children(save).children(more))
    }

    fn close_file(&mut self, path: &str, cx: &mut Context<Self>) {
        let place = self.files.open.iter().position(|open| open.path == path);
        let Some(open) = place.and_then(|place| self.files.open.get_mut(place)) else { return };
        if open.changed || open.kept.is_some() {
            open.closing = true;
            self.files.active = place.unwrap_or_default();
        } else {
            self.files.close(path);
        }
        cx.notify();
    }

    /// A line above the file that says what is special about it.
    fn note(&self, text: SharedString, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        let line = h_flex().w_full().flex_none().flex_wrap().px_3().py_1().gap_2().text_sm();
        let line = line.bg(theme.muted).border_b_1().border_color(theme.border);
        line.child(div().flex_1().min_w(scaled(140.)).child(text))
    }

    fn render_file(&self, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let Some(open) = self.files.file() else { return div().into_any_element() };
        let text = |key| self.language.get(key);
        let button = |id: &'static str, key: &str| Button::new(id).xsmall().label(self.language.get(key));
        let editable = self.may_edit() && self.files.is_now();
        let note = if open.newer.is_some() && editable {
            let mine = button("keep-mine", "keep_mine").on_click(cx.listener(|this, _, _, cx| {
                let active = this.files.active;
                if let Some(open) = this.files.open.get_mut(active) {
                    open.text = open.newer.take().flatten();
                }
                this.save_file(cx);
            }));
            let theirs = button("take-theirs", "take_theirs").on_click(cx.listener(|this, _, window, cx| {
                let active = this.files.active;
                if let Some(open) = this.files.open.get_mut(active) {
                    let newer = open.newer.take().flatten();
                    open.changed = false;
                    open.receive(newer, true, window, cx);
                }
                cx.notify();
            }));
            Some(self.note(text("file_newer"), cx).child(theirs).child(mine))
        } else if open.closing {
            let save = button("close-save", "save").primary().loading(open.saving.is_some()).disabled(!editable);
            let save = save.on_click(cx.listener(|this, _, _, cx| this.save_file(cx)));
            let path = open.path.clone();
            let drop = button("close-drop", "discard").on_click(cx.listener(move |this, _, _, cx| {
                this.files.close(&path);
                cx.notify();
            }));
            let stay = button("close-stay", "cancel").ghost().on_click(cx.listener(|this, _, _, cx| {
                let active = this.files.active;
                if let Some(open) = this.files.open.get_mut(active) {
                    open.closing = false;
                }
                cx.notify();
            }));
            Some(self.note(text("file_unsaved"), cx).child(save).child(drop).child(stay))
        } else if open.is_gone() {
            let restore = button("file-restore", "restore_file").disabled(open.saving.is_some());
            let restore = restore.on_click(cx.listener(|this, _, _, cx| this.save_file(cx)));
            Some(self.note(text("file_gone"), cx).children(editable.then_some(restore)))
        } else {
            None
        };
        let body = match &open.editor {
            Some(pane) => {
                let editor = Editor::new(&pane.state).appearance(false).bordered(false).size_full();
                let editor = editor.readonly(!editable || open.is_gone()).aria_label(SharedString::from(open.path.clone()));
                div()
                    .id("file")
                    .size_full()
                    .text_size(scaled(CODE))
                    .capture_any_mouse_down(cx.listener(|this, event, window, cx| {
                        if this.click_beside(event, window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .on_scroll(cx.listener(|this, _, _, cx| {
                        if this.files.card.take().is_some() {
                            cx.notify();
                        }
                    }))
                    .child(editor)
                    .into_any_element()
            }
            None if open.known => div().p_3().text_color(cx.theme().muted_foreground).child(text("no_text")).into_any_element(),
            None => div().into_any_element(),
        };
        let card = self.files.card.as_ref().map(|card| self.render_line_card(card, open, editable, narrow, cx));
        let body = div().flex_1().min_h_0().w_full().child(body);
        v_flex().size_full().children(note).child(body).children(card).into_any_element()
    }

    fn render_line_card(&self, card: &Card, open: &Open, editable: bool, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let theme = cx.theme();
        let (border, back, muted) = (theme.border, theme.popover, theme.muted_foreground);
        let text = |key| self.language.get(key);
        let mono = theme.mono_font_family.clone();
        let before = card.hunk.as_ref().map(|hunk| {
            let old = open.old.as_deref().unwrap_or_default();
            let lines = old[bytes(old, &hunk.old)].trim_end_matches('\n').to_owned();
            let red = theme.danger;
            let was = if hunk.old.is_empty() {
                div().text_sm().text_color(muted).child(text("line_new")).into_any_element()
            } else {
                let lines =
                    lines.split('\n').map(|line| div().child(if line.is_empty() { " ".to_owned() } else { line.to_owned() }));
                let code = div().id("before").w_full().max_h(scaled(220.)).overflow_y_scroll().px_2().py_1();
                let code = code.rounded(theme.radius).bg(red.opacity(0.12)).font_family(mono).text_size(scaled(CODE));
                let head = div().text_xs().text_color(muted).child(text("before"));
                v_flex().w_full().gap_1().child(head).child(code.children(lines)).into_any_element()
            };
            let revert = editable.then(|| {
                let button = Button::new("revert").small().icon(IconName::Undo2).label(text("take_back"));
                button.on_click(cx.listener(|this, _, window, cx| this.revert(window, cx)))
            });
            v_flex().w_full().gap_2().items_start().child(was).children(revert)
        });
        let comment = self.may_edit().then(|| {
            let send = Button::new("comment-send").small().icon(IconName::ArrowUp).tooltip(text("send"));
            let send = send.primary().on_click(cx.listener(|this, _, _, cx| this.comment(cx)));
            let field = Textarea::new(&card.draft).aria_label(text("comment"));
            h_flex().w_full().gap_2().items_end().child(div().flex_1().min_w_0().child(field)).child(send)
        });
        let split = (before.is_some() && comment.is_some()).then(|| div().w_full().h(px(1.)).bg(border));
        let card_view = v_flex()
            .id("line-card")
            .occlude()
            .w(scaled(if narrow { 320. } else { 460. }))
            .p_2()
            .gap_2()
            .bg(back)
            .border_1()
            .border_color(border)
            .rounded(theme.radius_lg)
            .shadow_md()
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.files.card = None;
                cx.notify();
            }))
            .children(before)
            .children(split)
            .children(comment);
        deferred(anchored().position(card.at).snap_to_window_with_margin(px(8.)).child(card_view))
            .with_priority(1)
            .into_any_element()
    }

    /// Commits and messages, the newest first, to choose what the files are compared with.
    fn render_moments(&self, end: End, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let files = &self.files;
        let theme = cx.theme();
        let (border, back, muted) = (theme.border, theme.popover, theme.muted_foreground);
        let round = theme.radius_lg;
        let compared = files.compared.clone();
        let choice = |id: &'static str, key: &str, wanted: End, cx: &mut Context<Self>| {
            let label = format!("{} {}", self.language.get(key), files.name_of(wanted, self.language));
            let button = Button::new(id).small().ghost().selected(end == wanted).flex_1().min_w_0();
            let button = button.child(div().min_w_0().truncate().child(label));
            button.on_click(cx.listener(move |this, _, _, cx| this.choose(Some(wanted), cx)))
        };
        let from = choice("choose-from", "since", End::From, cx);
        let to = choice("choose-to", "until", End::To, cx);
        let head = h_flex().w_full().p_1p5().gap_1().flex_none().border_b_1().border_color(border).child(from).child(to);
        // What the other end leaves over: nothing ends before it begins.
        let start = files.moments.iter().find(|moment| moment.before == compared.from).map(|moment| moment.at);
        let row = |ix: usize, icon: IconName, name: SharedString, at: Option<i64>, point: At, cx: &mut Context<Self>| {
            let chosen = match end {
                End::From => compared.from == point,
                End::To => compared.to == point,
            };
            let side = at.map(|at| ago(at, self.language).into_any_element());
            let look = Row { selected: chosen, side, ..Row::new(Sign::Icon(icon), name, 4.) };
            let button = Button::new(("moment", ix));
            look.render(
                button.on_click(cx.listener(move |this, _, window, cx| {
                    let mut compared = this.files.compared.clone();
                    let end_at = |moment: &&Moment| moment.after == compared.to;
                    let ends = this.files.moments.iter().find(end_at).map(|moment| moment.at);
                    match end {
                        End::From => {
                            // Nothing ends before it begins.
                            if ends.zip(at).is_some_and(|(ends, at)| ends < at) {
                                compared.to = At::Now;
                            }
                            compared.from = point.clone();
                        }
                        End::To => compared.to = point.clone(),
                    }
                    this.files.choosing = None;
                    this.compare_with(compared, window, cx);
                })),
                cx,
            )
        };
        let mut rows = Vec::new();
        if end == End::To {
            rows.push(row(0, IconName::Check, self.language.get("now"), None, At::Now, cx));
        }
        let mut newest = end == End::From;
        for (ix, moment) in files.moments.iter().enumerate() {
            let point = if end == End::From { moment.before.clone() } else { moment.after.clone() };
            let (icon, name, point) = match moment.kind {
                MomentKind::Start => (IconName::Flag, self.language.get("vm_begin"), point),
                MomentKind::Message => (IconName::MessageSquare, moment.name.clone().into(), point),
                // It stays the last commit when there is another one.
                MomentKind::Commit if std::mem::take(&mut newest) => {
                    let name = format!("{}: {}", self.language.get("last_commit"), moment.name);
                    (IconName::GitCommitHorizontal, name.into(), At::Head)
                }
                MomentKind::Commit => (IconName::GitCommitHorizontal, moment.name.clone().into(), point),
            };
            if end == End::To && (moment.kind == MomentKind::Start || start.is_some_and(|start| moment.at < start)) {
                continue;
            }
            rows.push(row(ix + 1, icon, name, Some(moment.at), point, cx));
        }
        let hint = div().px_3().pt_2().pb_1().text_xs().text_color(muted).child(self.language.get(if end == End::From {
            "moments_hint"
        } else {
            "until_hint"
        }));
        let list = v_flex().id("moments").flex_1().min_h_0().w_full().pb_1p5().overflow_y_scroll().child(hint).children(rows);
        let page = v_flex().bg(back).child(head).child(list);
        if narrow {
            return page.size_full().into_any_element();
        }
        let page = page.id("moments-page").occlude().absolute().top(scaled(BAR)).right_2().w(scaled(440.)).max_h(relative(0.7));
        let page = page.border_1().border_color(border).rounded(round).shadow_md();
        // A click anywhere else closes it. The bar above keeps its own clicks.
        let around = div().id("moments-around").occlude().absolute().top(scaled(BAR)).left_0().right_0().bottom_0();
        let around = around.on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                this.files.choosing = None;
                cx.notify();
            }),
        );
        div().absolute().inset_0().child(around).child(page).into_any_element()
    }

    fn render_tree(&self, cx: &mut Context<Self>) -> AnyElement {
        let files = &self.files;
        let (lines, marks, maisbot) = (files.lines.clone(), files.marks.clone(), cx.entity().downgrade());
        let open = files.file().map(|open| open.path.clone());
        uniform_list("files", lines.len(), move |range, _, cx| {
            let row = |ix: usize| {
                let (line, maisbot) = (lines[ix].clone(), maisbot.clone());
                let icon = match line.folder {
                    Some(true) => IconName::FolderOpen,
                    Some(false) => IconName::Folder,
                    None => IconName::File,
                };
                let name = line.path.rsplit('/').next().unwrap_or_default().to_owned();
                let selected = line.folder.is_none() && open.as_ref() == Some(&line.path);
                let mark = marks.get(&line.path).copied();
                let tint = mark.map(|change| color(change, cx));
                let letter = mark.filter(|_| line.folder.is_none()).map(|change| match change {
                    FileChange::Added => "A",
                    FileChange::Changed => "M",
                    FileChange::Removed => "D",
                });
                let side = letter.zip(tint).map(|(letter, tint)| div().text_color(tint).child(letter).into_any_element());
                let look = Row::new(Sign::Icon(icon), name, 8. + INDENT * line.depth as f32);
                let look = Row { selected, tint, side, ..look };
                let button = Button::new(("file", ix)).on_click(move |_, _, cx| {
                    _ = maisbot.update(cx, |this, cx| {
                        match line.folder {
                            Some(_) => this.files.fold(&line.path),
                            None => this.open_file(line.path.clone(), cx),
                        }
                        cx.notify();
                    });
                });
                look.render(button, cx)
            };
            range.map(row).collect()
        })
        .size_full()
        .into_any_element()
    }
}

fn save_keys() -> &'static str {
    if cfg!(target_os = "macos") { "⌘S" } else { "Ctrl+S" }
}

#[cfg(test)]
mod tests {
    // Not everything: GPUI has its own `test`.
    use super::{At, ChangedFile, Compared, FileChange, Files, fenced, kind};

    #[test]
    fn files_become_a_tree() {
        let mut files = Files::default();
        files.set_paths(["b.txt", "src/ui/app.rs", "A.md", "src-old/x", "src/main.rs", "src/ui/Bar.rs"].map(Into::into).into());
        let shown = |files: &Files| {
            let line = |line: &super::Line| format!("{}{}", " ".repeat(line.depth), line.path);
            files.lines.iter().map(line).collect::<Vec<_>>()
        };
        assert_eq!(shown(&files), ["src", "src-old", "A.md", "b.txt"]);
        files.fold("src/ui");
        assert_eq!(shown(&files).len(), 4);
        files.fold("src");
        let all = ["src", " src/ui", "  src/ui/app.rs", "  src/ui/Bar.rs", " src/main.rs", "src-old", "A.md", "b.txt"];
        assert_eq!(shown(&files), all);
        files.fold("src");
        assert_eq!(shown(&files).len(), 4);
    }

    #[test]
    fn files_that_are_gone_stay_in_the_tree_until_they_are_back() {
        let mut files = Files::default();
        files.set_paths(vec!["a".into()]);
        files.set_changed(vec![ChangedFile { path: "b".into(), change: FileChange::Removed }]);
        assert_eq!(files.paths, ["a", "b"]);
        // The list comes before the changes.
        files.set_paths(vec!["a".into(), "b".into()]);
        files.set_changed(Vec::new());
        assert_eq!(files.paths, ["a", "b"]);
    }

    #[test]
    fn the_last_answer_can_be_changed() {
        assert_eq!(Compared::of_state(1, 3), Compared { from: At::Start, to: At::State(1) });
        assert_eq!(Compared::of_state(3, 3), Compared { from: At::State(2), to: At::Now });
    }

    #[test]
    fn code_cannot_leave_its_fence() {
        assert_eq!(fenced("a\n"), "```\na\n```");
        assert_eq!(fenced("```\nx"), "````\n```\nx\n````");
        assert_eq!([kind("a/b.RS"), kind("x/Dockerfile"), kind(".gitignore")], ["rs", "dockerfile", "gitignore"]);
    }
}
