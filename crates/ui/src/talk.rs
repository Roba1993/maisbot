//! How the user and an AI find their way together: going back, questions, plans, steps and how long the AI thinks.
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    text::TextViewState,
    v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{Call, Effort};

use crate::{
    app::{Maisbot, Pending},
    chat::{WIDTH, linked},
    look::scaled,
    text::Language,
};

/// What the user has set for the next messages.
#[derive(Default)]
pub struct Wishes {
    pub effort: Option<Effort>,
    /// The AI only makes a plan until the user agrees to one.
    pub plan: bool,
    /// Whether all steps are shown and not only the current one.
    steps_open: bool,
}

/// What can be done with an earlier message.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Back {
    /// Files and chat.
    All,
    Chat,
    Fork,
}

/// Which of these the session allows now.
#[derive(Clone, Copy)]
pub struct Ways {
    pub files: bool,
    pub back: bool,
    pub fork: bool,
    /// Without a mouse everything has to be visible at once.
    pub touch: bool,
}

const EFFORTS: [(Option<Effort>, &str); 4] = [
    (Some(Effort::Low), "effort_low"),
    (None, "effort_usual"),
    (Some(Effort::High), "effort_high"),
    (Some(Effort::Max), "effort_max"),
];

/// The button below a message of the user.
pub fn back_button(ix: usize, seq: i64, ways: Ways, language: Language, maisbot: WeakEntity<Maisbot>) -> Option<AnyElement> {
    let choices = [
        (Back::All, "back_all", ways.back && ways.files),
        (Back::Chat, if ways.files { "back_chat" } else { "back_here" }, ways.back),
        (Back::Fork, "fork_here", ways.fork),
    ];
    let choices: Vec<_> = choices.into_iter().filter(|(.., possible)| *possible).collect();
    if choices.is_empty() {
        return None;
    }
    let button = Button::new(("back", ix)).xsmall().ghost().icon(Icon::new(IconName::Undo2)).tooltip(language.get("go_back"));
    let button = button.dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
        choices.iter().fold(menu, |menu, (way, key, _)| {
            let (maisbot, way) = (maisbot.clone(), *way);
            menu.item(PopupMenuItem::new(language.get(key)).on_click(move |_, window, cx| {
                _ = maisbot.update(cx, |this, cx| this.go_back(seq, way, window, cx));
            }))
        })
    });
    Some(button.into_any_element())
}

/// A question or a plan with its buttons. `open` as long as nobody has answered.
pub fn question(
    ix: usize,
    text: &Entity<TextViewState>,
    options: &[SharedString],
    (plan, open): (bool, bool),
    language: Language,
    maisbot: &WeakEntity<Maisbot>,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    let title = plan.then(|| div().text_sm().text_color(theme.muted_foreground).child(language.get("plan")));
    let answers = options.iter().enumerate().map(|(n, option)| {
        let (maisbot, answer) = (maisbot.clone(), option.to_string());
        let button = Button::new(("option", ix * 100 + n)).small().label(option.clone());
        let button = if n == 0 { button.primary() } else { button };
        button.on_click(move |_, _, cx| _ = maisbot.update(cx, |this, cx| this.ask(answer.clone(), cx)))
    });
    let agree = plan.then(|| {
        let maisbot = maisbot.clone();
        Button::new(("agree", ix)).small().primary().label(language.get("plan_agree")).on_click(move |_, _, cx| {
            _ = maisbot.update(cx, |this, cx| {
                this.wishes.plan = false;
                this.ask(this.language.get("plan_agreed").into(), cx);
            });
        })
    });
    let write = {
        let maisbot = maisbot.clone();
        let label = if plan { "plan_change" } else { "answer_else" };
        let button = Button::new(("answer-else", ix)).small().ghost().label(language.get(label));
        button.on_click(move |_, window, cx| {
            _ = maisbot.update(cx, |this, cx| this.message.update(cx, |state, cx| state.focus(window, cx)));
        })
    };
    let buttons = h_flex().w_full().gap_2().flex_wrap().children(answers).children(agree).child(write);
    v_flex()
        .w_full()
        .p_3()
        .gap_2()
        .rounded_md()
        .border_1()
        .border_color(if open { theme.primary } else { theme.border })
        .children(title)
        .child(div().w_full().child(linked(text, maisbot)))
        .when(open, |card| card.child(buttons))
}

impl Maisbot {
    pub fn go_back(&mut self, seq: i64, way: Back, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = &self.chat else { return };
        let Some((text, pictures, documents)) = chat.message(seq) else { return };
        let (session, chat) = (chat.session.clone(), chat.id);
        self.error = None;
        if way == Back::Fork {
            return self.call(Call::Fork { session, chat, to: Some(seq) }, Pending::Forked { text });
        }
        // The message can be changed and sent again, but nothing that is just being written gets lost.
        if self.message.read(cx).value().trim().is_empty() {
            self.reattach(&pictures);
            self.pictures.papers.put_again(documents);
            self.message.update(cx, |state, cx| {
                state.set_value(text, window, cx);
                state.focus(window, cx);
            });
        }
        self.call(Call::GoBack { session, to: seq, files: way == Back::All }, Pending::Nothing);
        cx.notify();
    }

    /// Copies a chat and the files as they are into a new VM.
    pub fn fork_chat(&mut self, session: String, chat: i64) {
        self.call(Call::Fork { session, chat, to: None }, Pending::Forked { text: String::new() });
    }

    pub fn forked(&mut self, session: String, text: String, window: &mut Window, cx: &mut Context<Self>) {
        self.open(session, window, cx);
        if !text.is_empty() {
            self.message.update(cx, |state, cx| state.set_value(text, window, cx));
        }
        self.message.update(cx, |state, cx| state.focus(window, cx));
    }

    pub fn plan_button(&self, cx: &mut Context<Self>) -> Button {
        let on = self.wishes.plan;
        let button = Button::new("plan-first").small().ghost().selected(on).icon(Icon::new(IconName::ListTodo));
        let button = if on { button.label(self.language.get("plan_first")) } else { button };
        button.tooltip(self.language.get("plan_first_hint")).on_click(cx.listener(|this, _, _, cx| {
            this.wishes.plan = !this.wishes.plan;
            cx.notify();
        }))
    }

    pub fn effort_button(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let efforts = EFFORTS.map(|(effort, key)| (effort, self.language.get(key), effort == self.wishes.effort));
        let chosen = efforts.iter().find(|(effort, _, chosen)| *chosen && effort.is_some()).map(|(_, name, _)| name.clone());
        let button = Button::new("effort").small().ghost().icon(Icon::new(IconName::Brain)).tooltip(self.language.get("effort"));
        let button = if let Some(name) = chosen { button.label(name) } else { button };
        let (maisbot, title) = (cx.entity().downgrade(), self.language.get("effort"));
        button.dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
            efforts.iter().fold(menu.label(title.clone()), |menu, (effort, name, chosen)| {
                let (maisbot, effort) = (maisbot.clone(), *effort);
                menu.item(PopupMenuItem::new(name.clone()).checked(*chosen).on_click(move |_, _, cx| {
                    _ = maisbot.update(cx, |this, cx| {
                        this.wishes.effort = effort;
                        cx.notify();
                    });
                }))
            })
        })
    }

    /// What the AI does right now and what comes next. Gone when all is done.
    pub fn render_steps(&self, cx: &mut Context<Self>) -> Option<Div> {
        let (steps, current) = self.chat.as_ref()?.steps()?;
        let open = self.wishes.steps_open;
        let muted = cx.theme().muted_foreground;
        let icon = Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight });
        let name = steps.get(current - 1)?;
        let head = h_flex()
            .id("steps")
            .w_full()
            .gap_2()
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, cx| {
                this.wishes.steps_open = !this.wishes.steps_open;
                cx.notify();
            }))
            .child(icon.xsmall().text_color(muted))
            .child(div().flex_none().text_color(muted).child(format!("{} {current}/{}", self.language.get("step"), steps.len())))
            .child(div().flex_1().min_w_0().truncate().child(name.clone()));
        let all = open.then(|| {
            let line = |(n, step): (usize, &SharedString)| {
                let state = match (n + 1).cmp(&current) {
                    std::cmp::Ordering::Less => Icon::new(IconName::Check).text_color(cx.theme().success),
                    std::cmp::Ordering::Equal => Icon::new(IconName::ChevronRight).text_color(cx.theme().primary),
                    std::cmp::Ordering::Greater => Icon::new(IconName::Minus).text_color(muted),
                };
                let text = div().flex_1().min_w_0().child(step.clone()).when(n + 1 != current, |text| text.text_color(muted));
                h_flex().w_full().gap_2().items_start().child(div().pt(scaled(3.)).child(state.xsmall())).child(text)
            };
            let lines = v_flex().id("all-steps").w_full().max_h(scaled(220.)).overflow_y_scroll().pl_5().gap_1();
            lines.children(steps.iter().enumerate().map(line).collect::<Vec<_>>())
        });
        let steps = v_flex().w_full().max_w(scaled(WIDTH)).mx_auto().px_4().py_1().gap_1().text_sm();
        Some(steps.child(head).children(all))
    }
}
