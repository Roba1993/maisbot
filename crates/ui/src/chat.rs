//! The conversation of one session, built from the hub's history.
use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use robos_api::{Agent, Entry, Record};

use crate::{app::Robos, panels::short, text::Language};

#[derive(Clone)]
enum Item {
    User {
        agent: Agent,
        text: Entity<TextViewState>,
    },
    Text(Entity<TextViewState>),
    /// What the agent did between two texts.
    Tools {
        steps: Rc<Vec<SharedString>>,
        open: bool,
    },
    /// The key of a text and what follows it.
    Line {
        key: &'static str,
        detail: SharedString,
        bad: bool,
    },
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

    pub fn add(&mut self, record: Record, cx: &mut Context<Robos>) {
        if record.seq <= self.last {
            return;
        }
        self.last = record.seq;
        let mut markdown = |text: &str| cx.new(|cx| TextViewState::markdown(text, cx));
        let line = |key, detail: String, bad| Item::Line { key, detail: detail.into(), bad };
        let item = match record.entry {
            Entry::User { agent, text } => Item::User { agent, text: markdown(&text) },
            Entry::Text { text } => Item::Text(markdown(&text)),
            Entry::Tool { name, detail } => {
                let step = SharedString::from(format!("{name} {detail}"));
                if let Some(Item::Tools { steps, .. }) = self.items.last_mut() {
                    Rc::make_mut(steps).push(step);
                    let ix = self.items.len() - 1;
                    self.list.splice(ix..ix + 1, 1);
                    return;
                }
                Item::Tools { steps: Rc::new(vec![step]), open: false }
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

    pub fn scroll_to_end(&self) {
        self.list.scroll_to_end();
    }

    fn toggle(&mut self, ix: usize) {
        if let Some(Item::Tools { open, .. }) = self.items.get_mut(ix) {
            *open = !*open;
            self.list.splice(ix..ix + 1, 1);
        }
    }

    pub fn render(&self, language: Language, cx: &mut Context<Robos>) -> impl IntoElement + use<> {
        let items = Rc::new(self.items.clone());
        let robos = cx.entity().downgrade();
        list(self.list.clone(), move |ix, _, cx| {
            let theme = cx.theme();
            let row = div().w_full().px_4().py_1();
            let small = || div().text_sm().text_color(theme.muted_foreground);
            match &items[ix] {
                Item::User { agent, text } => row
                    .child(
                        v_flex()
                            .w_full()
                            .p_3()
                            .gap_1()
                            .rounded_md()
                            .border_1()
                            .border_color(theme.border)
                            .bg(theme.muted)
                            .child(small().child(format!("→ {agent:?}")))
                            .child(TextView::new(text).selectable(true)),
                    )
                    .into_any_element(),
                Item::Text(text) => row.child(TextView::new(text).selectable(true)).into_any_element(),
                Item::Tools { steps, open } => {
                    let robos = robos.clone();
                    let tools = if steps.len() == 1 { "tools_one" } else { "tools" };
                    let label = format!("{} {} {}", if *open { "▾" } else { "▸" }, steps.len(), language.get(tools));
                    row.child(h_flex().child(Button::new(("tools", ix)).small().ghost().label(label).on_click(
                        move |_, _, cx| {
                            _ = robos.update(cx, |this, cx| {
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
