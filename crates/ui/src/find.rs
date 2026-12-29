//! Searches what was said in all sessions, and tells the user what has happened elsewhere.
use std::{collections::HashMap, time::Duration};

use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _,
    button::Button,
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Call, Hit, Overview, SessionInfo};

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
    /// Only in the open session.
    here: bool,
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
        Self { text, here: false, asked: String::new(), hits: None, _typing: typing, _pause: Task::ready(()) }
    }
}

/// What a session has to tell since the last look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum News {
    Asks,
    Done,
    Failed,
}

fn news(old: &SessionInfo, new: &SessionInfo) -> Option<News> {
    let busy = |info: &SessionInfo| info.working || info.waiting > 0;
    if new.asks && !old.asks {
        return Some(News::Asks);
    }
    // Not whether it was at work, because a short answer may begin and end between two messages of the hub.
    let ended = |info: &SessionInfo| info.turns - info.waiting - i64::from(info.working);
    (ended(new) > ended(old) && !busy(new)).then_some(if new.failed { News::Failed } else { News::Done })
}

pub fn bind(cx: &mut App) {
    cx.bind_keys(["cmd-k", "ctrl-k"].map(|key| KeyBinding::new(key, OpenSearch, None)));
}

impl Maisbot {
    pub fn open_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find.here = false;
        self.open_panel(Kind::Find, window, cx);
        self.find.text.update(cx, |state, cx| state.focus(window, cx));
        // What stands there may be old.
        self.search(cx);
    }

    fn search(&mut self, cx: &mut Context<Self>) {
        let text = self.find.text.read(cx).value().trim().to_owned();
        let session = self.current().filter(|_| self.find.here).map(|info| info.id.clone());
        self.find.asked = text.clone();
        if text.is_empty() {
            self.find.hits = None;
        } else {
            self.call(Call::Search { text: text.clone(), session }, Pending::Search { text });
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
        let here = self.current().map(|info| {
            let label = format!("{}: {}", text("only_here"), self.title_of(info));
            let button = Button::new("find-here").small().selected(self.find.here).label(label);
            button.on_click(cx.listener(|this, _, _, cx| {
                this.find.here = !this.find.here;
                this.search(cx);
            }))
        });
        let (border, hover, muted) = (cx.theme().border, cx.theme().accent, cx.theme().muted_foreground);
        let hits = self.find.hits.iter().flatten().enumerate().filter_map(|(ix, hit)| {
            let info = self.overview().sessions.iter().find(|info| info.id == hit.session)?;
            let project = self.projects().iter().find(|project| project.id == info.project && !project.chats);
            let place = match project {
                Some(project) if !info.planner => format!("{} › {}", project.name, info.title),
                _ => self.title_of(info),
            };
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
            let (session, seq) = (hit.session.clone(), hit.seq);
            let row = v_flex().id(("hit", ix)).w_full().p_3().gap_1().border_1().border_color(border).rounded_md();
            Some(row.cursor_pointer().hover(|row| row.bg(hover)).child(head).children(line).on_click(cx.listener(
                move |this, _, window, cx| {
                    this.open(session.clone(), window, cx);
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
                .children(here)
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

    /// Compares what the hub tells with what was known, and marks sessions with something new.
    pub fn look_for_news(&mut self, overview: &Overview, window: &Window) {
        let seen = self.chat.as_ref().filter(|_| window.is_window_active() && self.panel.is_none());
        let seen = seen.map(|chat| chat.session.clone());
        let old: HashMap<_, _> = self.overview().sessions.iter().map(|info| (&info.id, info)).collect();
        let mut fresh = Vec::new();
        for info in overview.sessions.iter().filter(|info| Some(&info.id) != seen.as_ref()) {
            let Some(news) = old.get(&info.id).and_then(|old| news(old, info)) else { continue };
            // The planner speaks for its tasks when they are done.
            let task = overview.tasks.iter().any(|task| task.session.as_ref() == Some(&info.id));
            if news != News::Done || !task {
                fresh.push((info.clone(), news));
            }
        }
        for (info, news) in fresh {
            if !self.settings.quiet {
                let key = match news {
                    News::Asks => "news_asks",
                    News::Done => "news_done",
                    News::Failed => "news_failed",
                };
                platform::notify(self.title_of(&info), self.language.get(key).to_string());
            }
            self.unseen.insert(info.id);
        }
    }

    pub fn set_quiet(&mut self, quiet: bool, cx: &mut Context<Self>) {
        self.settings.quiet = quiet;
        platform::save(&self.settings);
        if !quiet && platform::WEB {
            // Browsers only ask after a click.
            cx.spawn(async move |_, _| platform::page("allow_news", Vec::new()).await.ok()).detach();
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::{News, SessionInfo, news};

    fn info(change: impl Fn(&mut SessionInfo)) -> SessionInfo {
        let json = r#"{"id":"a","project":"p","title":"t","device":null,"device_id":null,"waiting":0,"working":false,
            "asks":false,"turns":1,"failed":false,"saved":null,"applied":false}"#;
        let mut info = serde_json::from_str(json).unwrap();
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
