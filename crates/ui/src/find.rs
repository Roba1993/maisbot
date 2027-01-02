//! Searches what was said in all sessions, and tells the user what has happened elsewhere.
use std::{collections::HashMap, time::Duration};

use gpui_kit::component::{
    ActiveTheme as _, h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Call, ChatInfo, Hit, Overview, SessionInfo};

use crate::{
    access::ago,
    app::{Maisbot, Pending},
    look::scaled,
    panels::Kind,
    platform,
};

actions!(maisbot, [OpenSearch]);

/// So that not every letter asks the hub.
const PAUSE: Duration = Duration::from_millis(200);

pub struct FindView {
    text: Entity<InputState>,
    /// What was asked last, and what came.
    asked: String,
    hits: Option<Vec<Hit>>,
    _typing: Subscription,
    _pause: Task<()>,
}

impl FindView {
    pub fn new(window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        let text = cx.new(|cx| InputState::new(window, cx));
        let typing = cx.subscribe(&text, |this, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.find._pause = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(PAUSE).await;
                    this.update(cx, |this, cx| this.search(cx)).ok();
                });
            }
        });
        Self { text, asked: String::new(), hits: None, _typing: typing, _pause: Task::ready(()) }
    }
}

/// What a chat has to tell since the last look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum News {
    Asks,
    Done,
    Failed,
}

fn news(old: &ChatInfo, new: &ChatInfo) -> Option<News> {
    let busy = |info: &ChatInfo| info.working || info.waiting > 0;
    if new.asks && !old.asks {
        return Some(News::Asks);
    }
    // Not whether it was at work, because a short answer may begin and end between two messages of the hub.
    let ended = |info: &ChatInfo| info.turns - info.waiting - i64::from(info.working);
    (ended(new) > ended(old) && !busy(new)).then_some(if new.failed { News::Failed } else { News::Done })
}

pub fn bind(cx: &mut App) {
    cx.bind_keys(["cmd-k", "ctrl-k"].map(|key| KeyBinding::new(key, OpenSearch, None)));
}

impl Maisbot {
    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_panel(Kind::Find, window, cx);
        self.find.text.update(cx, |state, cx| state.focus(window, cx));
        // What stands there may be old.
        self.search(cx);
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let text = self.find.text.read(cx).value().trim().to_owned();
        self.find.asked = text.clone();
        if text.is_empty() {
            self.find.hits = None;
        } else {
            self.call(Call::Search { text: text.clone(), session: None }, Pending::Search { text });
        }
        cx.notify();
    }

    pub fn found(&mut self, text: &str, hits: Vec<Hit>) {
        // The answer to earlier letters may come late.
        if self.find.asked == text {
            self.find.hits = Some(hits);
        }
    }

    pub fn render_find(&self, page: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let (border, hover, muted) = (cx.theme().border, cx.theme().accent, cx.theme().muted_foreground);
        let hits = self.find.hits.iter().flatten().enumerate().filter_map(|(ix, hit)| {
            let info = self.overview().sessions.iter().find(|info| info.id == hit.session)?;
            let project = self.projects().iter().find(|project| project.id == info.project && !project.chats);
            let chat = self.overview().chats.iter().find(|chat| Some(chat.id) == hit.chat);
            let chat = chat.filter(|chat| project.is_some() && !chat.title.is_empty() && chat.title != info.title);
            let place = match project {
                Some(project) if !info.planner => format!("{} › {}", project.name, info.title),
                _ => self.title_of(info),
            };
            let place = chat.map_or_else(|| place.clone(), |chat| format!("{place} › {}", chat.title));
            let archived = if info.archived { format!(" · {}", text("archive")) } else { String::new() };
            let head = h_flex()
                .w_full()
                .gap_2()
                .text_sm()
                .child(div().flex_1().min_w_0().truncate().font_weight(FontWeight::BOLD).child(place))
                .child(div().text_color(muted).child(format!("{}{archived}", ago(hit.at, self.language))));
            let line = (hit.seq > 0).then(|| {
                let who = if hit.mine { format!("{}: ", text("you")) } else { String::new() };
                div().text_sm().text_color(muted).line_clamp(3).child(format!("{who}{}", hit.text))
            });
            let (session, chat, seq) = (hit.session.clone(), hit.chat, hit.seq);
            let row = v_flex().id(("hit", ix)).w_full().p_3().gap_1().border_1().border_color(border).rounded_md();
            Some(row.cursor_pointer().hover(|row| row.bg(hover)).child(head).children(line).on_click(cx.listener(
                move |this, _, window, cx| {
                    match chat {
                        Some(chat) => this.open_chat(session.clone(), chat, window, cx),
                        None => this.open(session.clone(), window, cx),
                    }
                    this.show_chat(cx);
                    if let Some(chat) = this.chat.as_mut().filter(|_| seq > 0) {
                        chat.reveal(seq);
                    }
                },
            )))
        });
        let hits: Vec<_> = hits.collect();
        let nothing = self.find.hits.as_ref().is_some_and(Vec::is_empty).then(|| self.hint(text("nothing_found"), cx));
        let hint = self.find.hits.is_none().then(|| self.hint(text("find_hint"), cx));
        page.child(
            v_flex()
                .w_full()
                .max_w(scaled(900.))
                .gap_2()
                .items_start()
                .child(Input::new(&self.find.text).aria_label(text("find")))
                .children(hint)
                .children(nothing)
                .children(hits),
        )
    }

    /// The planner has the name of its project.
    pub fn title_of(&self, info: &SessionInfo) -> String {
        let project = self.projects().iter().find(|project| info.planner && project.id == info.project);
        project.map_or_else(|| info.title.clone(), |project| project.name.clone())
    }

    /// Compares what the hub tells with what was known, and marks chats with something new.
    pub fn look_for_news(&mut self, overview: &Overview, window: &Window, cx: &mut Context<Self>) {
        let seen = self.chat.as_ref().filter(|_| window.is_window_active() && self.panel.is_none());
        let seen = seen.map(|chat| chat.id);
        let old: HashMap<_, _> = self.overview().chats.iter().map(|info| (&info.id, info)).collect();
        let mut fresh = Vec::new();
        for info in overview.chats.iter().filter(|info| Some(info.id) != seen) {
            let Some(news) = old.get(&info.id).and_then(|old| news(old, info)) else { continue };
            // The planner speaks for its tasks when they are done.
            let task = overview.tasks.iter().any(|task| task.chat == Some(info.id));
            if news != News::Done || !task {
                let session = overview.sessions.iter().find(|session| session.id == info.session);
                fresh.extend(session.map(|session| (info.id, self.title_of(session), news)));
            }
        }
        for (chat, title, news) in fresh {
            if !self.settings.quiet {
                let key = match news {
                    News::Asks => "news_asks",
                    News::Done => "news_done",
                    News::Failed => "news_failed",
                };
                self.notify(Some(chat), title, key, window, cx);
            }
            self.unseen.insert(chat);
        }
    }

    /// Shows a message of the system. A click on it opens the chat.
    fn notify(&mut self, chat: Option<i64>, title: String, key: &str, window: &Window, cx: &mut Context<Self>) {
        let body = self.language.get(key);
        if platform::WEB {
            let values = vec![Some(title), Some(body.to_string())];
            let task = cx.spawn_in(window, async move |this, cx| {
                let clicked = platform::page("news", values).await.is_ok_and(|clicked| clicked == true);
                if let Some(chat) = chat.filter(|_| clicked) {
                    this.update_in(cx, |this, window, cx| this.open_news(chat, window, cx)).ok();
                }
            });
            return task.detach();
        }
        // macOS shows a message with a known tag only in its list, so every one gets its own.
        let tag = SharedString::from(format!("{}.{}", chat.unwrap_or_default(), platform::now()));
        if let Some(old) = self.shown.insert(chat.unwrap_or_default(), tag.clone()) {
            cx.dismiss_system_notification(&old).detach();
        }
        cx.spawn(async move |this, cx| {
            // What is sent while macOS still asks the user gets lost.
            let allowed = platform::allow_news().await;
            this.update(cx, |this, cx| {
                if allowed {
                    cx.show_system_notification(SystemNotification { tag, title: title.into(), body, actions: Vec::new() });
                } else if chat.is_none() {
                    this.error = Some(this.language.get("news_blocked"));
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Opens the chat of a message on which the user clicked.
    pub fn open_news(&mut self, chat: i64, window: &mut Window, cx: &mut Context<Self>) {
        let session = self.overview().chats.iter().find(|info| info.id == chat).map(|info| info.session.clone());
        if let Some(session) = session {
            self.open_chat(session, chat, window, cx);
            self.show_chat(cx);
        }
    }

    pub fn set_quiet(&mut self, quiet: bool, window: &Window, cx: &mut Context<Self>) {
        self.settings.quiet = quiet;
        platform::save(&self.settings);
        if !quiet && platform::WEB {
            // Browsers only ask after a click.
            cx.spawn(async move |_, _| platform::page("allow_news", Vec::new()).await.ok()).detach();
        } else if !quiet {
            // Shows that they arrive, and macOS asks for permission.
            self.notify(None, "Maisbot".into(), "news_hello", window, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{ChatInfo, News, news};

    fn info(change: impl Fn(&mut ChatInfo)) -> ChatInfo {
        let mut info = ChatInfo { turns: 1, ..Default::default() };
        change(&mut info);
        info
    }

    #[test]
    fn only_the_end_and_questions_are_news() {
        let (idle, done) = (info(|_| {}), info(|info| info.turns = 2));
        let works = info(|info| (info.turns, info.working) = (2, true));
        assert_eq!(news(&works, &done), Some(News::Done));
        assert_eq!(news(&works, &info(|info| (info.turns, info.failed) = (2, true))), Some(News::Failed));
        let asks = info(|info| (info.turns, info.working, info.asks) = (2, true, true));
        assert_eq!(news(&works, &asks), Some(News::Asks));
        assert!(news(&idle, &works).is_none() && news(&asks, &works).is_none() && news(&idle, &idle).is_none());
        assert_eq!(news(&idle, &done), Some(News::Done));
        // The next message already waits.
        assert_eq!(news(&works, &info(|info| (info.turns, info.waiting) = (3, 1))), None);
    }
}
