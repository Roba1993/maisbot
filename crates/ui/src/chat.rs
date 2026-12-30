//! The conversation of one session, built from the hub's history.
use std::{collections::HashMap, rc::Rc, sync::Arc};

use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    spinner::Spinner,
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{Document, Entry, Fill, Memory, Permission, Record};

use crate::{
    app::Maisbot,
    documents,
    look::{CODE, scaled},
    memory::Change,
    panels::short,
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
        "WebSearch" | "web_search" => "step_search",
        "WebFetch" => "step_page",
        _ => return None,
    })
}

pub struct Chat {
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
    /// The user went back with this entry, and the history is on its way again. What comes before that is old.
    again: Option<i64>,
}

/// Longer lines are hard to read.
const WIDTH: f32 = 820.;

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

fn render_step(
    step: &Step,
    (ix, n): (usize, usize),
    maisbot: &WeakEntity<Maisbot>,
    language: Language,
    cx: &App,
) -> impl IntoElement + use<> {
    let theme = cx.theme();
    let state = match step.state {
        Progress::Runs => Spinner::new().xsmall().color(theme.muted_foreground).into_any_element(),
        Progress::Done => Icon::new(IconName::Check).xsmall().text_color(theme.success).into_any_element(),
        Progress::Failed => Icon::new(IconName::X).xsmall().text_color(theme.danger).into_any_element(),
    };
    let name = tool_name(&step.name).map_or_else(|| step.name.clone(), |key| language.get(key));
    let has_more = !step.more.is_empty() || !step.output.is_empty();
    let place = ix * 1000 + n;
    let line = h_flex()
        .id(("step", place))
        .w_full()
        .gap_2()
        .px_2()
        .py_1()
        .rounded_md()
        .text_sm()
        .child(div().flex_none().child(state))
        .child(div().flex_none().child(name))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_color(theme.muted_foreground)
                .font_family(theme.mono_font_family.clone())
                .text_size(scaled(CODE))
                .child(step.detail.clone()),
        );
    let maisbot = maisbot.clone();
    let line = line.when(has_more, |line| {
        let icon = Icon::new(if step.open { IconName::ChevronDown } else { IconName::ChevronRight });
        line.cursor_pointer()
            .hover(|line| line.bg(theme.muted))
            .child(div().flex_none().child(icon.xsmall().text_color(theme.muted_foreground)))
            .on_click(move |_, _, cx| toggle(&maisbot, ix, Some(n), cx))
    });
    let change = matches!(&*step.name, "Edit" | "Write");
    v_flex().w_full().child(line).when(step.open && has_more, |all| {
        let input = (!step.more.is_empty()).then(|| render_code(("step-input", place), &step.more, change, false, cx));
        let bad = step.state == Progress::Failed;
        let output = (!step.output.is_empty()).then(|| render_code(("step-output", place), &step.output, false, bad, cx));
        all.child(v_flex().w_full().pl_6().pb_2().gap_1().children(input).children(output))
    })
}

impl Chat {
    pub fn new(session: String) -> Self {
        let list = ListState::new(0, ListAlignment::Bottom, px(400.));
        Self {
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
            again: None,
        }
    }

    /// An empty one for the same session if the user went back before something that is shown.
    pub fn after(&self, record: &Record) -> Option<Self> {
        let Entry::Back { to } = record.entry else { return None };
        let shown = self.items.iter().any(|item| matches!(item, Item::User { seq, .. } if *seq == to));
        shown.then(|| Self { again: Some(record.seq), ..Self::new(self.session.clone()) })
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
            Entry::Saved { number, files } => line("files_saved", format!("{files}|{number}"), false),
            Entry::Note { text } => line("", text, false),
            // A copied one.
            Entry::Done { usage, .. } if usage.output == 0 => return,
            Entry::Done { usage, context } => {
                if let Some(fill) = context {
                    self.fills.insert(self.ai.clone(), fill);
                }
                line("done", format!("{} → {} Tokens", short(usage.input), short(usage.output)), false)
            }
            Entry::Failed { error } => line("failed", error, true),
            Entry::Stopped => line("stopped", String::new(), false),
            Entry::Interrupted => line("interrupted", String::new(), true),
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
            let row = v_flex().w_full().max_w(scaled(WIDTH)).mx_auto().px_4().py_1();
            let small = || div().text_sm().text_color(theme.muted_foreground);
            match &items[ix] {
                Item::Name(name) => row.pt_3().child(small().child(name.clone())).into_any_element(),
                Item::User { seq, text, source, pictures: ids, documents, by } => row
                    .py_3()
                    .items_end()
                    .children(by.map(|by| div().px_4().text_xs().text_color(theme.muted_foreground).child(language.get(by))))
                    .child(
                        v_flex()
                            .max_w(relative(0.85))
                            .px_4()
                            .py_2()
                            .gap_2()
                            .rounded_xl()
                            .bg(theme.secondary)
                            .when(!source.is_empty(), |message| message.child(TextView::new(text).selectable(true)))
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
                    )
                    .children(talk::back_button(ix, *seq, ways, language, maisbot.clone()))
                    .into_any_element(),
                Item::Text { seq, source, text } => {
                    let (seq, source, maisbot) = (*seq, source.clone(), maisbot.clone());
                    let source_to_copy = source.clone();
                    let state = reading.filter(|(entry, _)| *entry == seq);
                    let (icon, hint) =
                        if state.is_some() { (IconName::Square, "read_stop") } else { (IconName::Volume2, "read_aloud") };
                    let read = Button::new(("read", ix)).xsmall().ghost().icon(Icon::new(icon)).tooltip(language.get(hint));
                    let read = read.selected(state.is_some_and(|(_, heard)| heard)).on_click(move |_, window, cx| {
                        _ = maisbot.update(cx, |this, cx| this.read_aloud(seq, source.clone(), window, cx));
                    });
                    let copied = source_to_copy;
                    let copy = Button::new(("copy", ix)).xsmall().ghost().icon(Icon::new(IconName::Copy));
                    let copy = copy.tooltip(language.get("copy_text")).on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copied.to_string()));
                    });
                    // A draft has neither.
                    let buttons = (seq > 0).then(|| h_flex().gap_1().child(copy).child(read));
                    row.child(div().w_full().child(TextView::new(text).selectable(true))).children(buttons).into_any_element()
                }
                Item::Tools { steps, open } => {
                    let several = steps.len() > 1;
                    let head = several.then(|| {
                        let maisbot = maisbot.clone();
                        let icon = Icon::new(if *open { IconName::ChevronDown } else { IconName::ChevronRight });
                        let failed = steps.iter().filter(|step| step.state == Progress::Failed).count();
                        let failed = (failed > 0).then(|| format!(" · {failed} {}", language.get("steps_failed")));
                        let label = format!("{} {}{}", steps.len(), language.get("tools"), failed.unwrap_or_default());
                        let button = Button::new(("tools", ix)).small().ghost().icon(icon).label(label);
                        h_flex().child(button.on_click(move |_, _, cx| toggle(&maisbot, ix, None, cx)))
                    });
                    let shown = if *open || !several { &steps[..] } else { &[] };
                    let shown = shown.iter().enumerate().map(|(n, step)| render_step(step, (ix, n), &maisbot, language, cx));
                    let shown: Vec<_> = shown.collect();
                    row.children(head)
                        .child(v_flex().w_full().when(several, |steps| steps.pl_3()).children(shown))
                        .into_any_element()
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
                    let text = match (*key, detail.split_once('|')) {
                        ("files_saved", Some((files, number))) => {
                            format!("{}: {files}, {} {number}", language.get(key), language.get("state"))
                        }
                        // Some have a translation.
                        ("", _) => language.get(detail).to_string(),
                        _ if detail.is_empty() => language.get(key).to_string(),
                        _ => format!("{}: {detail}", language.get(key)),
                    };
                    row.child(small().when(*bad, |line| line.text_color(theme.danger)).child(text)).into_any_element()
                }
            }
        })
        .flex_1()
        .w_full()
    }
}
