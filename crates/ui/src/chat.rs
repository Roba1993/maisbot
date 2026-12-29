//! The conversation of one session, built from the hub's history.
use std::{collections::HashMap, rc::Rc, sync::Arc};

use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{Entry, Permission, Record};

use crate::{app::Maisbot, look::scaled, panels::short, pictures::small as small_picture, text::Language};

#[derive(Clone)]
enum Item {
    User {
        ai: SharedString,
        text: Entity<TextViewState>,
        /// Their ids.
        pictures: Vec<String>,
    },
    Text {
        /// Number of the entry.
        seq: i64,
        source: SharedString,
        text: Entity<TextViewState>,
    },
    /// What the agent did between two texts.
    Tools { steps: Rc<Vec<SharedString>>, open: bool },
    /// A tool that waits for the user, or what the user answered.
    Ask { id: String, tool: SharedString, detail: SharedString, answer: Answer },
    /// The key of a text and what follows it.
    Line { key: &'static str, detail: SharedString, bad: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Answer {
    Open,
    Allowed,
    Refused,
    /// The turn ended before.
    Never,
}

pub struct Chat {
    pub session: String,
    /// Number of the last entry that is shown.
    pub last: i64,
    items: Vec<Item>,
    list: ListState,
}

impl Chat {
    pub fn new(session: String) -> Self {
        Self { session, last: 0, items: Vec::new(), list: ListState::new(0, ListAlignment::Bottom, px(400.)) }
    }

    pub fn add(&mut self, record: Record, cx: &mut Context<Maisbot>) {
        if record.seq <= self.last {
            return;
        }
        self.last = record.seq;
        if record.entry.is_end() {
            self.answer(None, Answer::Never);
        }
        let mut markdown = |text: &str| cx.new(|cx| TextViewState::markdown(text, cx));
        let line = |key, detail: String, bad| Item::Line { key, detail: detail.into(), bad };
        let item = match record.entry {
            Entry::User { ai, text, pictures } => {
                // Older messages have the id of the AI instead of its name.
                let ai = match ai.as_str() {
                    "claude" => "Claude".into(),
                    "codex" => "Codex".into(),
                    _ => ai.into(),
                };
                Item::User { ai, text: markdown(&text), pictures }
            }
            Entry::Text { text } => Item::Text { seq: record.seq, text: markdown(&text), source: text.into() },
            Entry::Tool { name, detail, .. } => {
                let step = SharedString::from(format!("{name} {detail}"));
                if let Some(Item::Tools { steps, .. }) = self.items.last_mut() {
                    Rc::make_mut(steps).push(step);
                    let ix = self.items.len() - 1;
                    self.list.splice(ix..ix + 1, 1);
                    return;
                }
                Item::Tools { steps: Rc::new(vec![step]), open: false }
            }
            Entry::Output { .. } => return,
            Entry::Ask { id, tool, detail } => Item::Ask { id, tool: tool.into(), detail: detail.into(), answer: Answer::Open },
            Entry::Answered { id, allowed } => {
                return self.answer(Some(&id), if allowed { Answer::Allowed } else { Answer::Refused });
            }
            Entry::Waiting { reason } => line("waiting", reason, false),
            Entry::Saved { number, files } => line("files_saved", format!("{files}|{number}"), false),
            Entry::Note { text } => line("", text, false),
            Entry::Done { usage } => line("done", format!("{} → {} Tokens", short(usage.input), short(usage.output)), false),
            Entry::Failed { error } => line("failed", error, true),
            Entry::Stopped => line("stopped", String::new(), false),
            Entry::Interrupted => line("interrupted", String::new(), true),
        };
        let ix = self.items.len();
        self.items.push(item);
        self.list.splice(ix..ix, 1);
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

    pub fn scroll_to_end(&self) {
        self.list.scroll_to_end();
    }

    fn toggle(&mut self, ix: usize) {
        if let Some(Item::Tools { open, .. }) = self.items.get_mut(ix) {
            *open = !*open;
            self.list.splice(ix..ix + 1, 1);
        }
    }

    pub fn render(
        &self,
        language: Language,
        may_answer: bool,
        reading: Option<(i64, bool)>,
        pictures: HashMap<String, Arc<Image>>,
        cx: &mut Context<Maisbot>,
    ) -> impl IntoElement + use<> {
        let items = Rc::new(self.items.clone());
        let maisbot = cx.entity().downgrade();
        list(self.list.clone(), move |ix, _, cx| {
            let theme = cx.theme();
            let row = div().w_full().px_4().py_1();
            let small = || div().text_sm().text_color(theme.muted_foreground);
            match &items[ix] {
                Item::User { ai, text, pictures: ids } => row
                    .child(
                        v_flex()
                            .w_full()
                            .p_3()
                            .gap_1()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.muted)
                            .child(small().child(format!("→ {ai}")))
                            .child(TextView::new(text).selectable(true))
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
                    .into_any_element(),
                Item::Text { seq, source, text } => {
                    let (seq, source, maisbot) = (*seq, source.clone(), maisbot.clone());
                    let state = reading.filter(|(entry, _)| *entry == seq);
                    let (icon, hint) =
                        if state.is_some() { (IconName::Square, "read_stop") } else { (IconName::Volume2, "read_aloud") };
                    let read = Button::new(("read", ix)).xsmall().ghost().icon(Icon::new(icon)).tooltip(language.get(hint));
                    let read = read.selected(state.is_some_and(|(_, heard)| heard)).on_click(move |_, window, cx| {
                        _ = maisbot.update(cx, |this, cx| this.read_aloud(seq, source.clone(), window, cx));
                    });
                    row.child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .items_start()
                            .child(div().flex_1().min_w_0().child(TextView::new(text).selectable(true)))
                            .child(read),
                    )
                    .into_any_element()
                }
                Item::Tools { steps, open } => {
                    let maisbot = maisbot.clone();
                    let tools = if steps.len() == 1 { "tools_one" } else { "tools" };
                    let label = format!("{} {} {}", if *open { "▾" } else { "▸" }, steps.len(), language.get(tools));
                    row.child(h_flex().child(Button::new(("tools", ix)).small().ghost().label(label).on_click(
                        move |_, _, cx| {
                            _ = maisbot.update(cx, |this, cx| {
                                if let Some(chat) = &mut this.chat {
                                    chat.toggle(ix);
                                }
                                cx.notify();
                            });
                        },
                    )))
                    .when(*open, |row| {
                        row.children(
                            steps
                                .iter()
                                .map(|step| small().pl_4().font_family(cx.theme().mono_font_family.clone()).child(step.clone())),
                        )
                    })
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
                            .child(format!("{} {tool}", language.get("may_use")))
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
                                        .child(button("allow_session", Permission::Session))
                                        .child(button("refuse", Permission::No)),
                                )
                            }),
                    )
                    .into_any_element()
                }
                Item::Line { key, detail, bad } => {
                    let text = match (*key, detail.split_once('|')) {
                        ("files_saved", Some((files, number))) => {
                            format!("{}: {files}, {} {number}", language.get(key), language.get("state"))
                        }
                        ("", _) => detail.to_string(),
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
