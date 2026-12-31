//! Summaries of long chats: where they stand in the chat, how full the chat is, and how the user asks for one.
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    progress::ProgressCircle,
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{Call, Fill, TurnRequest};

use crate::{
    app::{Maisbot, Pending},
    chat::toggle,
    look::scaled,
    panels::short,
    text::Language,
};

/// The headings that the model is asked for, and the keys of what people read.
const HEADINGS: [(&str, &str); 7] = [
    ("## Goal", "summary_goal"),
    ("## Wishes", "summary_wishes"),
    ("## Done", "summary_done"),
    ("## Open", "summary_open"),
    ("## Facts", "summary_facts"),
    ("## Next", "summary_next"),
    ("Files changed so far:", "summary_files"),
];

/// Where an AI went on with a summary instead of all that was said.
#[derive(Clone)]
pub struct Summary {
    pub text: Entity<TextViewState>,
    /// Tokens before and after, 0 if it is about what others did.
    pub sizes: (u64, u64),
    pub open: bool,
}

/// The summary for people. Everything else in it stays as the AI wrote it.
pub fn readable(text: &str, language: Language) -> String {
    let line = |line: &str| match HEADINGS.iter().find(|(name, _)| line.trim_end() == *name) {
        Some((_, key)) => format!("**{}**\n", language.get(key)),
        None => line.to_owned(),
    };
    text.lines().map(line).collect::<Vec<_>>().join("\n")
}

fn percent(fill: Fill) -> u64 {
    (fill.used * 100).div_ceil(fill.size.max(1)).min(100)
}

impl Summary {
    pub fn render(&self, ix: usize, language: Language, maisbot: &WeakEntity<Maisbot>, cx: &App) -> Div {
        let theme = cx.theme();
        let rule = || div().flex_1().h_px().bg(theme.border);
        let (before, after) = self.sizes;
        let label = if before > 0 {
            format!("{} · {} → {} Tokens", language.get("summary"), short(before), short(after))
        } else {
            language.get("summary").to_string()
        };
        let maisbot = maisbot.clone();
        let icon = Icon::new(if self.open { IconName::ChevronDown } else { IconName::ChevronRight });
        let button = Button::new(("summary", ix)).small().ghost().icon(icon).label(label);
        let button = button.on_click(move |_, _, cx| toggle(&maisbot, ix, None, cx));
        v_flex().w_full().gap_2().child(h_flex().w_full().gap_2().child(rule()).child(button).child(rule())).when(
            self.open,
            |all| {
                let hint = div().text_sm().text_color(theme.muted_foreground).child(language.get("summary_hint"));
                let text = div().w_full().text_sm().child(TextView::new(&self.text).selectable(true));
                all.child(
                    v_flex().w_full().p_3().gap_2().rounded_md().border_1().border_color(theme.border).child(hint).child(text),
                )
            },
        )
    }
}

impl Maisbot {
    /// How full the chat of the chosen AI is. Claude Code and Codex care for that themselves.
    pub fn fill_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let ai = self.chosen_ai().filter(|ai| ai.is_own() && self.starting().is_none())?;
        let fill = self.chat.as_ref()?.fill(&ai.name)?;
        let theme = cx.theme();
        let (percent, color) = (percent(fill), if fill.used * 3 > fill.size * 2 { theme.warning } else { theme.primary });
        let button = Button::new("fill").small().ghost().tooltip(self.language.get("fill_hint"));
        let ring = ProgressCircle::new("fill-ring").value(percent as f32).color(color).size(scaled(14.));
        let button = button.accessibility_label(format!("{percent} %")).child(ring);
        let about = format!("{percent} % · {} / {} Tokens", short(fill.used), short(fill.size));
        let (now, hinted) = (self.language.get("summarize"), self.language.get("summarize_hinted"));
        let hint = self.message.read(cx).value().trim().to_owned();
        let maisbot = cx.entity().downgrade();
        Some(button.dropdown_menu_with_anchor(Anchor::BottomRight, move |menu, _, _| {
            let item = |label: SharedString, hint: String| {
                let maisbot = maisbot.clone();
                PopupMenuItem::new(label).on_click(move |_, window, cx| {
                    _ = maisbot.update(cx, |this, cx| this.summarize(hint.clone(), window, cx));
                })
            };
            let menu = menu.label(about.clone()).item(item(now.clone(), String::new()));
            if hint.is_empty() { menu } else { menu.item(item(hinted.clone(), hint.clone())) }
        }))
    }

    /// `hint` is what stands in the message field and should be in the summary.
    fn summarize(&mut self, hint: String, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(chat), Some(ai)) = (&self.chat, self.chosen_ai()) else { return };
        chat.scroll_to_end();
        let (session, chat, model) = (chat.session.clone(), Some(chat.id), self.chosen_model(ai));
        if !hint.is_empty() {
            self.message.update(cx, |state, cx| state.set_value("", window, cx));
        }
        let ai = self.chosen_ai().map(|ai| ai.id.clone()).unwrap_or_default();
        let request = TurnRequest { session, chat, ai, model, prompt: hint, summarize: true, ..Default::default() };
        self.error = None;
        self.call(Call::Send(request), Pending::Nothing);
        cx.notify();
    }

    /// The menu keeps its place in a row that wraps.
    pub fn fill_place(&self, cx: &mut Context<Self>) -> Option<Div> {
        let button = self.fill_button(cx)?;
        Some(div().flex_none().child(button))
    }
}

#[cfg(test)]
mod tests {
    use maisbot_api::Fill;

    use super::{percent, readable};
    use crate::text::Language;

    #[test]
    fn headings_are_read_in_the_own_language() {
        let german = Language::find("de");
        assert_eq!(readable("## Goal\nx\n## Other\n## Goals", german), "**Ziel**\n\nx\n## Other\n## Goals");
    }

    #[test]
    fn a_full_chat_is_full() {
        assert_eq!(percent(Fill { used: 40_000, size: 32_768 }), 100);
        assert_eq!(percent(Fill { used: 1, size: 32_768 }), 1);
    }
}
