//! The conversation of one session, built from the hub's history.
use std::{collections::HashMap, rc::Rc, sync::Arc};

use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    spinner::Spinner,
    text::{TextView, TextViewState},
    tooltip::Tooltip,
    v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{Document, Entry, Fill, Memory, Permission, Record};

use crate::{
    app::Maisbot,
    documents,
    look::{CODE, scaled},
    memory::Change,
    panels::{length, short},
    pictures::small as small_picture,
    summary::{Summary, readable},
    talk::{self, Ways},
    text::Language,
};

/// Their calls are shown as what they mean.
const SHOWN: [&str; 5] = ["ask_user", "propose_plan", "steps", "remember", "forget"];

#[derive(Clone)]
enum Item {
    User {
        seq: i64,
        source: SharedString,
        text: Entity<TextViewState>,
        /// Their ids.
        pictures: Vec<String>,
        documents: Vec<Document>,
        /// What stands above it if nobody typed it.
        by: Option<&'static str>,
    },
    Text {
        /// Number of the entry.
        seq: i64,
        source: SharedString,
        text: Entity<TextViewState>,
    },
    /// Name of the AI that goes on, if it is another one than before.
    Name(SharedString),
    /// What the agent did between two texts.
    Tools {
        steps: Rc<Vec<Step>>,
        open: bool,
    },
    /// A tool that waits for the user, or what the user answered.
    Ask {
        id: String,
        tool: SharedString,
        detail: SharedString,
        answer: Answer,
    },
    /// What the AI wants to know, or a plan. `open` until the next message.
    Question {
        text: Entity<TextViewState>,
        options: Vec<SharedString>,
        plan: bool,
        open: bool,
    },
    Memory(Change),
    Summary(Summary),
    /// The end of a turn, with the answer that can be copied or heard.
    End {
        answer: Option<(i64, SharedString)>,
        about: SharedString,
        /// Everything about its tokens.
        tokens: SharedString,
        bad: bool,
        /// The new state of the files and how many are different.
        saved: Option<(i64, usize)>,
    },
    /// The key of a text and what follows it.
    Line {
        key: &'static str,
        detail: SharedString,
        bad: bool,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    Open,
    Allowed,
    Refused,
    /// The turn ended before.
    Never,
}

/// One use of a tool.
#[derive(Clone)]
struct Step {
    id: String,
    name: SharedString,
    detail: SharedString,
    /// The input whole, if the detail is not all of it.
    more: SharedString,
    output: SharedString,
    state: Progress,
    open: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Progress {
    Runs,
    Done,
    Failed,
}

/// The key of a readable name for the tools that all AIs have.
fn tool_name(name: &str) -> Option<&'static str> {
    Some(match name {
        "Bash" => "step_run",
        "Read" => "step_read",
        "Edit" => "step_edit",
        "Write" => "step_write",
        "WebSearch" | "web_search" | "search_web" => "step_search",
        "WebFetch" | "read_page" => "step_page",
        _ => return None,
    })
}

pub struct Chat {
    pub id: i64,
    pub session: String,
    /// Number of the last entry that is shown.
    pub last: i64,
    items: Vec<Item>,
    list: ListState,
    /// Number of the text that is still being written, and its place.
    draft: Option<(u64, usize)>,
    /// Whether the AI sums up the chat at the moment.
    pub sums_up: bool,
    /// Number of the entry that the user looks for.
    goal: Option<i64>,
    /// The AI that works or worked last, and the one whose name was shown last.
    ai: SharedString,
    named: SharedString,
    /// How full the chats of the AIs are, by their name.
    fills: HashMap<SharedString, Fill>,
    /// The steps of the AI and the number of the current one.
    steps: Option<(Vec<SharedString>, usize)>,
    /// A new state of the files for the next end: its number and how many files are different.
    saved: Option<(i64, usize)>,
    /// When the last turn began and ended.
    times: (i64, i64),
    /// The user went back with this entry, and the history is on its way again. What comes before that is old.
    again: Option<i64>,
}

/// Longer lines are hard to read.
pub const WIDTH: f32 = 820.;

pub fn toggle(maisbot: &WeakEntity<Maisbot>, ix: usize, step: Option<usize>, cx: &mut App) {
    _ = maisbot.update(cx, |this, cx| {
        if let Some(chat) = &mut this.chat {
            chat.toggle(ix, step);
        }
        cx.notify();
    });
}

/// What the tool got or answered. Changes to a file have their colors.
fn render_code(id: (&'static str, usize), text: &SharedString, change: bool, bad: bool, cx: &App) -> Stateful<Div> {
    let theme = cx.theme();
    let back = theme.muted;
    let code = div().id(id).w_full().max_h(scaled(320.)).overflow_y_scroll().p_2().rounded_md().bg(back);
    let code = code.text_size(scaled(CODE)).font_family(theme.mono_font_family.clone());
    if !change {
        return code.when(bad, |code| code.text_color(theme.danger)).child(text.clone());
    }
    code.children(text.split('\n').map(|line| {
        let color = match line.chars().next() {
            Some('+') => theme.success,
            Some('-') => theme.danger,
            _ => theme.muted_foreground,
        };
        div().text_color(color).child(SharedString::from(line.to_owned()))
    }))
}

/// A text of an AI, whose links to servers in the VM open there.
pub fn linked(text: &Entity<TextViewState>, maisbot: &WeakEntity<Maisbot>) -> TextView {
    let maisbot = maisbot.clone();
    TextView::new(text).selectable(true).on_link_click(move |url, _, window, cx| {
        _ = maisbot.update(cx, |this, cx| this.follow_link(url, window, cx));
    })
}

/// Added and removed lines in their colors.
pub fn changed_lines(added: usize, removed: usize, cx: &App) -> Div {
    let theme = cx.theme();
    let part = |sign: &str, number: usize, color| {
        (number > 0).then(|| div().text_color(color).child(SharedString::from(format!("{sign}{number}"))))
    };
    h_flex().flex_none().gap_1().children(part("+", added, theme.success)).children(part("−", removed, theme.danger))
}

/// How long something took.
fn span(milliseconds: i64) -> String {
    match milliseconds / 1000 {
        s @ ..60 => format!("{} s", s.max(1)),
        s @ 60..600 => format!("{} min {} s", s / 60, s % 60),
        s => length(s / 60),
    }
}

impl Step {
    fn changes(&self) -> bool {
        matches!(&*self.name, "Edit" | "Write")
    }

    /// Lines that it adds and removes. Nobody knows if the middle is missing.
    fn lines(&self) -> Option<(usize, usize)> {
        let signs = || self.more.lines().map(|line| line.chars().next());
        let whole = self.changes() && signs().all(|sign| matches!(sign, Some('+' | '-')));
        let number = |wanted| signs().filter(|sign| *sign == Some(wanted)).count();
        whole.then(|| (number('+'), number('-')))
    }
}

/// What the steps do that change nothing in the files, in a few words.
fn in_short(steps: &[Step], language: Language) -> String {
    const KINDS: [&str; 5] = ["n_read", "n_run", "n_search", "n_page", "n_other"];
    let kind = |step: &Step| match tool_name(&step.name) {
        Some("step_read") => 0,
        Some("step_run") => 1,
        Some("step_search") => 2,
        Some("step_page") => 3,
        _ => 4,
    };
    let mut numbers = [0; KINDS.len()];
    steps.iter().filter(|step| !step.changes()).for_each(|step| numbers[kind(step)] += 1);
    // "Other" only makes sense beside something.
    let alone = numbers[..4].iter().all(|number| *number == 0);
    let words = KINDS.iter().zip(numbers).filter(|(_, number)| *number > 0).map(|(key, number)| {
        if alone { format!("{number} {}", language.get("tools")).into() } else { language.count(key, number) }
    });
    words.collect::<Vec<SharedString>>().join(", ")
}

fn render_step(
    step: &Step,
    (ix, n): (usize, usize),
    maisbot: &WeakEntity<Maisbot>,
    language: Language,
    cx: &App,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let name = tool_name(&step.name).map_or_else(|| step.name.clone(), |key| language.get(key));
    let has_more = !step.more.is_empty() || !step.output.is_empty();
    let place = ix * 1000 + n;
    let detail = div().min_w_0().truncate().px_1p5().rounded(theme.radius).bg(theme.muted);
    let detail = detail.font_family(theme.mono_font_family.clone()).text_size(scaled(CODE - 1.)).child(step.detail.clone());
    let state = match step.state {
        Progress::Runs => Some(Spinner::new().xsmall().color(theme.muted_foreground).into_any_element()),
        Progress::Failed => Some(Icon::new(IconName::X).xsmall().text_color(theme.danger).into_any_element()),
        Progress::Done => None,
    };
    let more = has_more.then(|| {
        let icon = Icon::new(if step.open { IconName::ChevronDown } else { IconName::ChevronRight });
        icon.xsmall().text_color(theme.muted_foreground)
    });
    let maisbot = maisbot.clone();
    let line = h_flex()
        .id(("step", place))
        .max_w_full()
        .h(scaled(26.))
        .gap_2()
        .text_sm()
        .child(div().flex_none().text_color(theme.muted_foreground).child(name))
        .when(!step.detail.is_empty(), |line| line.child(detail))
        .children(step.lines().map(|(added, removed)| changed_lines(added, removed, cx).text_xs()))
        .children(state.map(|state| div().flex_none().child(state)))
        .children(more.map(|more| div().flex_none().child(more)))
        .when(has_more, |line| line.cursor_pointer().on_click(move |_, _, cx| toggle(&maisbot, ix, Some(n), cx)));
    v_flex().w_full().items_start().child(line).when(step.open && has_more, |all| {
        let input = (!step.more.is_empty()).then(|| render_code(("step-input", place), &step.more, step.changes(), false, cx));
        let bad = step.state == Progress::Failed;
        let output = (!step.output.is_empty()).then(|| render_code(("step-output", place), &step.output, false, bad, cx));
        all.child(v_flex().w_full().pt_1().pb_2().gap_1().children(input).children(output))
    })
}

impl Chat {
    pub fn new(session: String, id: i64) -> Self {
        let list = ListState::new(0, ListAlignment::Bottom, px(400.));
        Self {
            id,
            session,
            last: 0,
            items: Vec::new(),
            list,
            draft: None,
            sums_up: false,
            goal: None,
            ai: Default::default(),
            named: Default::default(),
            fills: HashMap::new(),
            steps: None,
            saved: None,
            times: (0, 0),
            again: None,
        }
    }

    /// An empty one for the same chat if the user went back before something that is shown.
    pub fn after(&self, record: &Record) -> Option<Self> {
        let Entry::Back { to } = record.entry else { return None };
        let shown = self.items.iter().any(|item| matches!(item, Item::User { seq, .. } if *seq == to));
        shown.then(|| Self { again: Some(record.seq), ..Self::new(self.session.clone(), self.id) })
    }

    /// Text, pictures and documents of a message.
    pub fn message(&self, wanted: i64) -> Option<(String, Vec<String>, Vec<Document>)> {
        self.items.iter().find_map(|item| match item {
            Item::User { seq, source, pictures, documents, .. } if *seq == wanted => {
                Some((source.to_string(), pictures.clone(), documents.clone()))
            }
            _ => None,
        })
    }

    pub fn fill(&self, ai: &str) -> Option<Fill> {
        self.fills.get(ai).copied()
    }

    pub fn steps(&self) -> Option<(&[SharedString], usize)> {
        self.steps.as_ref().map(|(steps, current)| (steps.as_slice(), *current))
    }

    /// The next message answers it.
    fn close_question(&mut self) {
        for (ix, item) in self.items.iter_mut().enumerate().rev().take(40) {
            if let Item::Question { open: open @ true, .. } = item {
                *open = false;
                self.list.splice(ix..ix + 1, 1);
            }
        }
    }

    fn push(&mut self, item: Item) {
        let ix = self.items.len();
        self.items.push(item);
        self.list.splice(ix..ix, 1);
    }

    fn redraw(&self, ix: usize) {
        self.list.splice(ix..ix + 1, 1);
    }

    /// Before the first thing that another AI than before writes or does.
    fn name_ai(&mut self) {
        if self.named != self.ai {
            self.named = self.ai.clone();
            self.push(Item::Name(self.ai.clone()));
        }
    }

    /// Goes on with the text that the AI is writing.
    pub fn write(&mut self, number: u64, more: &str, cx: &mut Context<Maisbot>) {
        if let Some((_, ix)) = self.draft.filter(|(known, _)| *known == number) {
            if let Some(Item::Text { text, .. }) = self.items.get(ix) {
                text.update(cx, |state, cx| state.push_str(more, cx));
                self.list.remeasure_items(ix..ix + 1);
            }
            return;
        }
        self.drop_draft();
        self.fold_steps();
        self.name_ai();
        self.draft = Some((number, self.items.len()));
        let text = cx.new(|cx| TextViewState::markdown(more, cx));
        self.push(Item::Text { seq: 0, source: Default::default(), text });
    }

    fn drop_draft(&mut self) {
        if let Some((_, ix)) = self.draft.take() {
            self.items.remove(ix);
            self.list.splice(ix..ix + 1, 0);
        }
    }

    pub fn has_talk(&self) -> bool {
        self.items.iter().any(|item| matches!(item, Item::User { .. }))
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.draft.is_none()
    }

    /// Whether something on the screen moves already while the AI works.
    pub fn is_lively(&self) -> bool {
        let runs = |step: &Step| step.state == Progress::Runs;
        let open = |item: &Item| match item {
            Item::Tools { steps, .. } => steps.iter().any(runs),
            Item::Ask { answer, .. } => *answer == Answer::Open,
            _ => false,
        };
        self.draft.is_some() || self.items.iter().rev().take(8).any(open)
    }

    /// Only the steps that the AI is taking now are open by themselves.
    fn fold_steps(&mut self) {
        let last = self.items.iter().rposition(|item| matches!(item, Item::Tools { .. }));
        if let Some(ix) = last
            && let Item::Tools { open: open @ true, .. } = &mut self.items[ix]
        {
            *open = false;
            self.redraw(ix);
        }
    }

    /// Changes the steps that `wanted` names.
    fn change_steps(&mut self, wanted: impl Fn(&Step) -> bool, change: impl Fn(&mut Step)) {
        for ix in (0..self.items.len()).rev() {
            if let Item::Tools { steps, .. } = &mut self.items[ix]
                && steps.iter().any(&wanted)
            {
                Rc::make_mut(steps).iter_mut().filter(|step| wanted(step)).for_each(&change);
                return self.redraw(ix);
            }
        }
    }

    pub fn add(&mut self, record: Record, language: Language, cx: &mut Context<Maisbot>) {
        if self.again.is_some_and(|back| record.seq > back) || record.seq <= self.last {
            return;
        }
        self.again = None;
        self.last = record.seq;
        if record.entry.is_end() {
            self.answer(None, Answer::Never);
            self.drop_draft();
            self.fold_steps();
            self.change_steps(|step| step.state == Progress::Runs, |step| step.state = Progress::Done);
        }
        if matches!(record.entry, Entry::Text { .. } | Entry::Tool { .. }) {
            self.name_ai();
        }
        if matches!(&record.entry, Entry::User { by, .. } if by.as_deref() != Some("summary")) {
            self.close_question();
            self.steps = None;
        }
        match &record.entry {
            Entry::User { .. } => self.times.0 = record.at.max(self.times.1),
            entry if entry.is_end() => self.times.1 = record.at,
            _ => {}
        }
        let took = span(record.at - self.times.0);
        let mut markdown = |text: &str| cx.new(|cx| TextViewState::markdown(text, cx));
        let line = |key, detail: String, bad| Item::Line { key, detail: detail.into(), bad };
        let item = match record.entry {
            Entry::User { ai, text, pictures, documents, by } => {
                // Older messages have the id of the AI instead of its name.
                let ai = match ai.as_str() {
                    "claude" => "Claude".into(),
                    "codex" => "Codex".into(),
                    _ => ai.into(),
                };
                self.ai = ai;
                // Two spaces keep the line breaks, which Markdown would otherwise join.
                if by.as_deref() == Some("summary") {
                    line("summary_asked", text, false)
                } else if by.as_deref() == Some("check") {
                    line("tasks_checked", String::new(), false)
                } else {
                    Item::User {
                        seq: record.seq,
                        source: text.clone().into(),
                        text: markdown(&text.replace('\n', "  \n")),
                        pictures,
                        documents,
                        by: by.map(|by| if by == "automation" { "automatic" } else { "from_plan" }),
                    }
                }
            }
            Entry::Text { text } => {
                if let Some((_, ix)) = self.draft.take()
                    && let Item::Text { seq, source, text: shown } = &mut self.items[ix]
                {
                    // The draft becomes the entry, so nothing jumps.
                    shown.update(cx, |state, cx| state.set_text(&text, cx));
                    (*seq, *source) = (record.seq, text.into());
                    return self.redraw(ix);
                }
                let text_view = markdown(&text);
                self.fold_steps();
                Item::Text { seq: record.seq, text: text_view, source: text.into() }
            }
            Entry::Tool { name, .. } if SHOWN.contains(&&*name) => return self.drop_draft(),
            Entry::Question { text, options, plan } => {
                let text = markdown(&text);
                self.name_ai();
                self.fold_steps();
                Item::Question { text, options: options.into_iter().map(Into::into).collect(), plan, open: true }
            }
            Entry::Steps { steps, current } => {
                let steps: Vec<_> = steps.into_iter().map(Into::into).collect();
                self.steps = (current <= steps.len()).then_some((steps, current));
                return;
            }
            Entry::Memory { id, user, text, old } => Item::Memory(Change { id, user, text, old }),
            Entry::Summary { text, before, after } => {
                let text = markdown(&readable(&text, language));
                if let Some(fill) = self.fills.get_mut(&self.ai).filter(|_| after > 0) {
                    fill.used = after;
                }
                self.fold_steps();
                Item::Summary(Summary { text, sizes: (before, after), open: false })
            }
            // The AIs begin new chats.
            Entry::Back { .. } => return self.fills.clear(),
            Entry::Tool { name, detail, id, more } => {
                self.drop_draft();
                // Older entries have no output.
                let state = if id.is_empty() { Progress::Done } else { Progress::Runs };
                let detail = detail.strip_prefix("/work/repo/").map_or(detail.clone(), Into::into);
                let (name, detail, more) = (name.into(), detail.into(), more.into());
                let step = Step { id, name, detail, more, output: Default::default(), state, open: false };
                if let Some(Item::Tools { steps, .. }) = self.items.last_mut() {
                    Rc::make_mut(steps).push(step);
                    return self.redraw(self.items.len() - 1);
                }
                Item::Tools { steps: Rc::new(vec![step]), open: true }
            }
            Entry::Output { id, text, failed } => {
                let state = if failed { Progress::Failed } else { Progress::Done };
                let text = SharedString::from(text);
                return self.change_steps(|step| step.id == id, |step| (step.output, step.state) = (text.clone(), state));
            }
            Entry::Ask { id, tool, detail } => Item::Ask { id, tool: tool.into(), detail: detail.into(), answer: Answer::Open },
            Entry::Answered { id, allowed } => {
                return self.answer(Some(&id), if allowed { Answer::Allowed } else { Answer::Refused });
            }
            Entry::Waiting { reason } => line("waiting", reason, false),
            Entry::Saved { number, files, .. } => {
                // It is stored right after the turn.
                if let Some(Item::End { saved, .. }) = self.items.last_mut() {
                    *saved = Some((number, files));
                    return self.redraw(self.items.len() - 1);
                }
                self.saved = Some((number, files));
                return;
            }
            Entry::Note { text } => line("", text, false),
            Entry::Done { usage, context } => {
                if let Some(fill) = context {
                    self.fills.insert(self.ai.clone(), fill);
                }
                // A copied one has no usage.
                let about = if usage.output > 0 { format!("{took} · {} Tokens", short(usage.output)) } else { String::new() };
                return self.end(about, format!("{} → {} Tokens", short(usage.input), short(usage.output)), false);
            }
            Entry::Failed { error } => return self.end(format!("{}: {error}", language.get("failed")), String::new(), true),
            Entry::Stopped => return self.end(language.get("stopped").into(), String::new(), false),
            Entry::Interrupted => return self.end(language.get("interrupted").into(), String::new(), true),
        };
        self.push(item);
    }

    /// Closes one question or all that are still open.
    fn answer(&mut self, wanted: Option<&str>, new: Answer) {
        for (ix, item) in self.items.iter_mut().enumerate() {
            if let Item::Ask { id, answer, .. } = item
                && *answer == Answer::Open
                && wanted.is_none_or(|wanted| wanted == id)
            {
                *answer = new;
                self.list.splice(ix..ix + 1, 1);
            }
        }
    }

    /// The list keeps the heights of its lines, which are wrong once the text has another size.
    pub fn remeasure(&self) {
        self.list.remeasure();
    }

    /// Shows this entry, as soon as it is here.
    pub fn reveal(&mut self, seq: i64) {
        self.goal = Some(seq);
        self.show_goal();
    }

    pub fn show_goal(&mut self) {
        let Some(goal) = self.goal.filter(|goal| *goal <= self.last) else { return };
        let wanted = |item: &Item| matches!(item, Item::User { seq, .. } | Item::Text { seq, .. } if *seq == goal);
        if let Some(ix) = self.items.iter().position(wanted) {
            self.list.scroll_to(ListOffset { item_ix: ix, offset_in_item: px(0.) });
        }
        self.goal = None;
    }

    pub fn scroll_to_end(&self) {
        self.list.scroll_to_end();
    }

    /// The line below an answer.
    fn end(&mut self, about: String, tokens: String, bad: bool) {
        let turn = self.items.iter().rev().take_while(|item| !matches!(item, Item::User { .. } | Item::End { .. }));
        let answer = turn.into_iter().find_map(|item| match item {
            Item::Text { seq, source, .. } if *seq > 0 => Some((*seq, source.clone())),
            _ => None,
        });
        let saved = self.saved.take();
        if answer.is_some() || !about.is_empty() || saved.is_some() {
            self.push(Item::End { answer, about: about.into(), tokens: tokens.into(), bad, saved });
        }
    }

    /// Opens or closes a group of steps, or one of them.
    fn toggle(&mut self, ix: usize, step: Option<usize>) {
        if let Some(Item::Summary(summary)) = self.items.get_mut(ix) {
            summary.open = !summary.open;
            return self.redraw(ix);
        }
        if let Some(Item::Tools { steps, open }) = self.items.get_mut(ix) {
            match step {
                Some(step) => {
                    if let Some(step) = Rc::make_mut(steps).get_mut(step) {
                        step.open = !step.open;
                    }
                }
                None => *open = !*open,
            }
            self.redraw(ix);
        }
    }

    pub fn render(
        &self,
        language: Language,
        ways: Ways,
        // The project, and all notes if the user may change something.
        notes: (String, Option<Vec<Memory>>),
        reading: Option<(i64, bool)>,
        pictures: HashMap<String, Arc<Image>>,
        cx: &mut Context<Maisbot>,
    ) -> impl IntoElement + use<> {
        let may_answer = notes.1.is_some();
        let (items, session) = (Rc::new(self.items.clone()), self.session.clone());
        let maisbot = cx.entity().downgrade();
        list(self.list.clone(), move |ix, _, cx| {
            let theme = cx.theme();
            let row = v_flex().w_full().max_w(scaled(WIDTH)).px_4().py_1();
            let small = || div().text_sm().text_color(theme.muted_foreground);
            let item = match &items[ix] {
                Item::Name(name) => row.pt_3().child(small().child(name.clone())).into_any_element(),
                Item::User { seq, text, source, pictures: ids, documents, by } => row
                    .group("message")
                    .py_3()
                    .items_end()
                    .children(by.map(|by| div().px_3().text_xs().text_color(theme.muted_foreground).child(language.get(by))))
                    .child(
                        h_flex()
                            .w_full()
                            .justify_end()
                            .items_end()
                            .gap_1()
                            .child(
                                // Only somebody with a mouse on the message needs it.
                                div()
                                    .flex_none()
                                    .when(!ways.touch, |back| back.invisible().group_hover("message", |back| back.visible()))
                                    .children(talk::back_button(ix, *seq, ways, language, maisbot.clone())),
                            )
                            .child(
                                v_flex()
                                    .max_w(relative(0.85))
                                    .min_w_0()
                                    .px_3()
                                    .py_1p5()
                                    .gap_2()
                                    .rounded(scaled(10.))
                                    .bg(theme.muted)
                                    .when(!source.is_empty(), |message| message.child(linked(text, &maisbot)))
                                    .when(!documents.is_empty(), |message| {
                                        message.child(documents::buttons(ix, &session, documents, language, &maisbot))
                                    })
                                    .when(!ids.is_empty(), |message| {
                                        let frames = ids.iter().enumerate().map(|(n, id)| {
                                            let picture = pictures.get(id).cloned();
                                            if picture.is_none() {
                                                let (maisbot, id) = (maisbot.clone(), id.clone());
                                                cx.defer(move |cx| _ = maisbot.update(cx, |this, _| this.load_picture(&id)));
                                            }
                                            small_picture(("picture", ix * 100 + n), picture, 160., maisbot.clone(), cx)
                                        });
                                        let frames: Vec<_> = frames.collect();
                                        message.child(h_flex().gap_2().flex_wrap().children(frames))
                                    }),
                            ),
                    )
                    .into_any_element(),
                Item::Text { text, .. } => row.child(div().w_full().child(linked(text, &maisbot))).into_any_element(),
                Item::End { answer, about, tokens, bad, saved } => {
                    let buttons = answer.clone().map(|(seq, source)| {
                        let (maisbot, copied) = (maisbot.clone(), source.clone());
                        let state = reading.filter(|(entry, _)| *entry == seq);
                        let (icon, hint) =
                            if state.is_some() { (IconName::Square, "read_stop") } else { (IconName::Volume2, "read_aloud") };
                        let read = Button::new(("read", ix)).xsmall().ghost().icon(Icon::new(icon)).tooltip(language.get(hint));
                        let read = read.selected(state.is_some_and(|(_, heard)| heard)).on_click(move |_, window, cx| {
                            _ = maisbot.update(cx, |this, cx| this.read_aloud(seq, source.clone(), window, cx));
                        });
                        let copy = Button::new(("copy", ix)).xsmall().ghost().icon(Icon::new(IconName::Copy));
                        let copy = copy.tooltip(language.get("copy_text")).on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()));
                        });
                        h_flex().flex_none().ml(scaled(-4.)).gap_0p5().child(copy).child(read)
                    });
                    let tokens = tokens.clone();
                    let about = small().text_xs().id(("end", ix)).min_w_0().child(about.clone());
                    let about =
                        about.when(*bad, |line| line.text_sm().text_color(theme.danger)).when(!tokens.is_empty(), |line| {
                            line.tooltip(move |window, cx| Tooltip::new(tokens.clone()).build(window, cx))
                        });
                    let changed = saved.filter(|(_, files)| *files > 0 && ways.files).map(|(number, files)| {
                        let maisbot = maisbot.clone();
                        let button = Button::new(("changed", ix)).xsmall().outline().icon(Icon::new(IconName::FileDiff));
                        let button = button.label(language.count("n_changed", files));
                        let button = button.tooltip(format!("{} {number}", language.get("state")));
                        let button = button.on_click(move |_, window, cx| {
                            _ = maisbot.update(cx, |this, cx| this.show_state(number, window, cx));
                        });
                        div().flex_none().child(button)
                    });
                    let line = h_flex().w_full().gap_2().flex_wrap().children(buttons).children(changed).child(about);
                    row.pb_2().child(line).into_any_element()
                }
                Item::Tools { steps, open } => {
                    let quiet = steps.iter().filter(|step| !step.changes()).count();
                    let head = (quiet > 1).then(|| {
                        let maisbot = maisbot.clone();
                        let icon = Icon::new(if *open { IconName::ChevronDown } else { IconName::ChevronRight });
                        let failed = steps.iter().filter(|step| step.state == Progress::Failed).count();
                        let failed = (failed > 0).then(|| format!(" · {failed} {}", language.get("steps_failed")));
                        let label = format!("{}{}", in_short(steps, language), failed.unwrap_or_default());
                        let head = small().id(("tools", ix)).h(scaled(26.)).flex().items_center().gap_1p5().cursor_pointer();
                        let head = head.hover(|head| head.text_color(theme.foreground)).child(label).child(icon.xsmall());
                        head.on_click(move |_, _, cx| toggle(&maisbot, ix, None, cx))
                    });
                    // What was changed stays in sight.
                    let shown = steps.iter().enumerate().filter(|(_, step)| *open || quiet < 2 || step.changes());
                    let shown = shown.map(|(n, step)| render_step(step, (ix, n), &maisbot, language, cx));
                    let shown: Vec<_> = shown.collect();
                    row.items_start().children(head).children(shown).into_any_element()
                }
                Item::Ask { id, tool, detail, answer } => {
                    let button = |name: &'static str, permission: Permission| {
                        let (maisbot, id) = (maisbot.clone(), id.clone());
                        Button::new((name, ix)).small().label(language.get(name)).on_click(move |_, _, cx| {
                            _ = maisbot.update(cx, |this, _| this.permit(id.clone(), permission));
                        })
                    };
                    let state = match answer {
                        Answer::Open => None,
                        Answer::Allowed => Some("was_allowed"),
                        Answer::Refused => Some("was_refused"),
                        Answer::Never => Some("was_not_answered"),
                    };
                    row.child(
                        v_flex()
                            .w_full()
                            .p_3()
                            .gap_2()
                            .rounded_md()
                            .border_1()
                            .border_color(if state.is_none() { theme.warning } else { theme.border })
                            .child(if tool == "remember" {
                                language.get("memory_ask")
                            } else {
                                format!("{} {tool}", language.get("may_use")).into()
                            })
                            .child(
                                div()
                                    .id(("ask-detail", ix))
                                    .max_h(scaled(if state.is_none() { 240. } else { 48. }))
                                    .overflow_y_scroll()
                                    .text_sm()
                                    .font_family(theme.mono_font_family.clone())
                                    .child(detail.clone()),
                            )
                            .children(state.map(|state| small().child(language.get(state))))
                            .when(state.is_none() && may_answer, |ask| {
                                ask.child(
                                    h_flex()
                                        .gap_2()
                                        .flex_wrap()
                                        .child(button("allow_once", Permission::Once).primary())
                                        // Every push or note brings something else.
                                        .when(tool != "publish" && tool != "remember", |row| {
                                            row.child(button("allow_session", Permission::Session))
                                        })
                                        .child(button("refuse", Permission::No)),
                                )
                            }),
                    )
                    .into_any_element()
                }
                Item::Question { text, options, plan, open } => {
                    let state = (*plan, *open && may_answer);
                    row.child(talk::question(ix, text, options, state, language, &maisbot, cx)).into_any_element()
                }
                Item::Memory(change) => {
                    let notes = (notes.0.as_str(), notes.1.as_deref());
                    row.child(change.render(ix, notes, language, &maisbot, cx)).into_any_element()
                }
                Item::Summary(summary) => row.child(summary.render(ix, language, &maisbot, cx)).into_any_element(),
                Item::Line { key, detail, bad } => {
                    let text = match *key {
                        // Some have a translation.
                        "" => language.get(detail).to_string(),
                        _ if detail.is_empty() => language.get(key).to_string(),
                        _ => format!("{}: {detail}", language.get(key)),
                    };
                    row.child(small().when(*bad, |line| line.text_color(theme.danger)).child(text)).into_any_element()
                }
            };
            // The list gives no room at the sides, so an automatic margin does nothing here.
            h_flex().w_full().justify_center().child(item).into_any_element()
        })
        .flex_1()
        .w_full()
    }
}

#[cfg(test)]
mod tests {
    // Not everything: GPUI has its own `test`.
    use super::{Language, Progress, Step, in_short, span};

    fn step(name: &str, more: &str) -> Step {
        let (name, more) = (name.to_owned().into(), more.to_owned().into());
        let (id, detail, output) = (String::new(), Default::default(), Default::default());
        Step { id, name, detail, more, output, state: Progress::Done, open: false }
    }

    #[test]
    fn steps_are_told_in_short() {
        let german = Language::find("de");
        let steps = [step("Read", ""), step("Read", ""), step("Edit", ""), step("Bash", ""), step("shop_find", "")];
        assert_eq!(in_short(&steps, german), "2 Dateien gelesen, 1 Befehl, 1 weiterer Schritt");
        assert_eq!(in_short(&steps[4..], german), "1 Schritte");
    }

    #[test]
    fn a_change_counts_its_lines_only_if_all_are_there() {
        assert_eq!(step("Edit", "-a\n+b\n+").lines(), Some((2, 1)));
        assert_eq!(step("Edit", "-a\n[...]\n+b").lines(), None);
        assert_eq!(step("Bash", "+a").lines(), None);
    }

    #[test]
    fn times_are_short() {
        assert_eq!([span(0), span(48_300), span(125_000), span(1_500_000)], ["1 s", "48 s", "2 min 5 s", "25 min"]);
    }
}
