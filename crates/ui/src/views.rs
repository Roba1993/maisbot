//! The views of a session as tabs. Chat, changes and files are always there. The others only come when there is
//! something to see in them or when the user adds them.
use std::{collections::BTreeSet, time::Duration};

use gpui_kit::component::{
    Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    tab::{Tab, TabBar},
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{BROWSERS, Call, InVm, Live, Reply};

use crate::{
    app::{Maisbot, Pending},
    look::scaled,
    text::Language,
};

/// How often it asks what there is to see in the VM.
const PAUSE: Duration = Duration::from_secs(3);

/// Only one is shown at a time, on every screen size. The order is the one of the tabs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum View {
    #[default]
    Chat,
    /// Tasks and sessions of the project, beside its planner.
    Tasks,
    Automations,
    Sessions,
    Skills,
    Memory,
    Changes,
    Files,
    Live(Live),
    Console,
    Services,
    Machine,
}

/// The page of a project: its planner with what belongs to it.
const PROJECT: [View; 6] = [View::Chat, View::Tasks, View::Automations, View::Sessions, View::Skills, View::Memory];
const ALWAYS: [View; 3] = [View::Chat, View::Changes, View::Files];

impl View {
    fn name(self, planner: bool, language: Language) -> SharedString {
        let key = match self {
            Self::Chat if planner => "planner",
            Self::Chat => "chat",
            Self::Tasks => "task_list",
            Self::Automations => "automations",
            Self::Sessions => "sessions",
            Self::Skills => "skills",
            Self::Memory => "memory",
            Self::Changes => "changes",
            Self::Files => "files",
            Self::Live(Live::Browser(1)) => "browser",
            Self::Live(Live::Browser(number)) => return format!("{} {number}", language.get("browser")).into(),
            Self::Live(Live::Screen) => "screen",
            Self::Console => "console",
            Self::Services => "services",
            Self::Machine => "performance",
        };
        language.get(key)
    }
}

/// The tabs of one session.
#[derive(Default)]
pub struct Tabs {
    pub open: View,
    /// By the user, who then also takes them away again.
    added: BTreeSet<View>,
    /// What the user closed although it goes on. It comes back when it starts anew.
    closed: BTreeSet<View>,
}

/// What there is to see in the VM of the open session.
#[derive(Default)]
pub struct Seen {
    session: String,
    pub vm: InVm,
    /// Whether the AI has worked since the last question.
    moved: bool,
}

/// The views in which something goes on.
fn running(vm: &InVm) -> BTreeSet<View> {
    let mut views: BTreeSet<View> = vm.browsers.iter().map(|number| View::Live(Live::Browser(*number))).collect();
    views.extend(vm.screen.then_some(View::Live(Live::Screen)));
    views.extend(vm.services.then_some(View::Services));
    views
}

impl Tabs {
    fn shown(&self, vm: &InVm) -> Vec<View> {
        let mut views = BTreeSet::from(ALWAYS);
        views.extend(running(vm).difference(&self.closed));
        views.extend(&self.added);
        // What somebody looks at stays, also when it has just ended.
        views.insert(self.open);
        views.into_iter().collect()
    }

    /// What the user may add: of the browsers only the next one.
    fn more(&self, vm: &InVm) -> Vec<View> {
        let shown = self.shown(vm);
        let missing = |view: &View| !shown.contains(view);
        let browser = (1..=BROWSERS).map(|number| View::Live(Live::Browser(number))).find(missing);
        let others = [View::Live(Live::Screen), View::Console, View::Services, View::Machine];
        browser.into_iter().chain(others.into_iter().filter(missing)).collect()
    }

    fn add(&mut self, view: View) {
        self.closed.remove(&view);
        self.added.insert(view);
        self.open = view;
    }

    fn close(&mut self, view: View, vm: &InVm) {
        let shown = self.shown(vm);
        self.added.remove(&view);
        if running(vm).contains(&view) {
            self.closed.insert(view);
        }
        if self.open == view {
            let place = shown.iter().position(|known| *known == view).unwrap_or(1);
            self.open = shown[place.saturating_sub(1)];
        }
    }

    /// What has ended may come back by itself.
    fn look(&mut self, vm: &InVm) {
        let running = running(vm);
        self.closed.retain(|view| running.contains(view));
    }
}

impl Maisbot {
    fn is_planner(&self) -> bool {
        self.current().is_some_and(|info| info.planner)
    }

    /// Whether the open session has more than its chat.
    pub fn shows_files(&self) -> bool {
        self.current().is_none_or(|info| self.has_machine(&info.project) && !info.planner)
    }

    /// Nothing about another session.
    fn in_vm(&self) -> InVm {
        let known = self.chat.as_ref().is_some_and(|chat| chat.session == self.seen.session);
        if known { self.seen.vm.clone() } else { InVm::default() }
    }

    fn shown_tabs(&self) -> Vec<View> {
        if self.is_planner() {
            PROJECT.into()
        } else if !self.shows_files() {
            vec![View::Chat]
        } else {
            let tabs = self.chat.as_ref().and_then(|chat| self.tabs.get(&chat.session));
            tabs.map_or_else(|| Tabs::default().shown(&self.in_vm()), |tabs| tabs.shown(&self.in_vm()))
        }
    }

    pub fn tab(&self) -> View {
        let open = self.chat.as_ref().and_then(|chat| self.tabs.get(&chat.session)).map(|tabs| tabs.open).unwrap_or_default();
        if self.shown_tabs().contains(&open) { open } else { View::Chat }
    }

    pub fn show_tab(&mut self, view: View) {
        if let Some(chat) = &self.chat {
            self.tabs.entry(chat.session.clone()).or_default().open = view;
        }
    }

    fn change_tabs(&mut self, change: impl FnOnce(&mut Tabs, &InVm), window: &mut Window, cx: &mut Context<Self>) {
        let vm = self.in_vm();
        if let Some(chat) = &self.chat {
            change(self.tabs.entry(chat.session.clone()).or_default(), &vm);
        }
        self.show_view(window, cx);
        cx.notify();
    }

    pub fn render_tabs(&self, cx: &mut Context<Self>) -> Div {
        let (open, shown, planner) = (self.tab(), self.shown_tabs(), self.is_planner());
        let tabs = shown.iter().map(|view| {
            let view = *view;
            let tab = Tab::new().label(view.name(planner, self.language));
            if PROJECT.contains(&view) || ALWAYS.contains(&view) {
                return tab;
            }
            let close = Button::new(SharedString::from(format!("close-{view:?}"))).xsmall().ghost().icon(IconName::X);
            let close = close.tooltip(self.language.get("close_view")).on_click(cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                if view == View::Console {
                    this.console.clear();
                    this.tell(Call::CloseConsole);
                }
                this.change_tabs(|tabs, vm| tabs.close(view, vm), window, cx);
            }));
            tab.suffix(div().ml(scaled(-6.)).pr_1().child(close))
        });
        let bar = TabBar::new("tabs")
            // Otherwise it grows with its tabs, and nobody can scroll to the last ones.
            .flex_1()
            .min_w_0()
            .selected_index(shown.iter().position(|view| *view == open).unwrap_or_default())
            .children(tabs.collect::<Vec<_>>())
            .last_empty_space(div().h_full().flex().items_center().px_1().children(self.render_more(cx)))
            // The place after the tabs is only drawn together with a suffix.
            .suffix(div())
            .on_click(cx.listener(move |this, ix: &usize, window, cx| {
                if let Some(view) = shown.get(*ix).copied() {
                    this.change_tabs(|tabs, _| tabs.open = view, window, cx);
                }
            }));
        h_flex().h(scaled(crate::app::TAB_HEIGHT)).flex_1().min_w_0().overflow_hidden().child(bar)
    }

    /// The plus behind the tabs.
    fn render_more(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        if self.is_planner() || !self.shows_files() || !self.may_edit() {
            return None;
        }
        let vm = self.in_vm();
        let none = Tabs::default();
        let tabs = self.chat.as_ref().and_then(|chat| self.tabs.get(&chat.session)).unwrap_or(&none);
        let more: Vec<_> = tabs.more(&vm).into_iter().map(|view| (view, view.name(false, self.language))).collect();
        if more.is_empty() {
            return None;
        }
        let maisbot = cx.entity().downgrade();
        let button = Button::new("add-view").xsmall().ghost().icon(IconName::Plus).tooltip(self.language.get("add_view"));
        Some(button.dropdown_menu(move |menu, _, _| {
            more.iter().fold(menu, |menu, (view, name)| {
                let (maisbot, view) = (maisbot.clone(), *view);
                menu.item(PopupMenuItem::new(name.clone()).on_click(move |_, window, cx| {
                    _ = maisbot.update(cx, |this, cx| this.change_tabs(|tabs, _| tabs.add(view), window, cx));
                }))
            })
        }))
    }

    pub fn watch_vm(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            while this.update(cx, |this, _| this.ask_vm()).is_ok() {
                cx.background_executor().timer(PAUSE).await;
            }
        })
    }

    /// Asks while something can change: the AI works, or the user is in the VM. One question at a time.
    pub fn ask_vm(&mut self) {
        let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()) else { return };
        if self.send.is_none() || !self.shows_files() || !self.may_edit() || self.waits(|p| matches!(p, Pending::InVm { .. })) {
            return;
        }
        let works = self.current().is_some_and(|info| info.working);
        let active = works || self.browser.open || self.console.open || self.shows_services();
        if active || self.seen.moved || self.seen.session != session {
            // One more time after the end of the work.
            self.seen.moved = works;
            self.call(Call::InVm { session: session.clone() }, Pending::InVm { session });
        }
    }

    pub fn vm_answer(&mut self, session: String, result: Result<Reply, String>) {
        if self.chat.as_ref().is_none_or(|chat| chat.session != session) {
            return;
        }
        // An error is no news: the VM is perhaps just stopping.
        let vm = if let Ok(Reply::InVm(vm)) = result { vm } else { InVm::default() };
        if let Some(tabs) = self.tabs.get_mut(&session) {
            tabs.look(&vm);
        }
        // Then the button for the preview does without a question.
        self.browser.asks &= vm.ports.len() != 1;
        (self.seen.session, self.seen.vm) = (session, vm);
    }
}

#[cfg(test)]
mod tests {
    use maisbot_api::{InVm, Live};

    use super::{Tabs, View};

    const BROWSER: View = View::Live(Live::Browser(1));
    const SECOND: View = View::Live(Live::Browser(2));
    const SCREEN: View = View::Live(Live::Screen);

    #[test]
    fn tabs_come_when_something_runs() {
        let mut tabs = Tabs::default();
        let (quiet, busy) = (InVm::default(), InVm { browsers: vec![1], screen: true, ..Default::default() });
        assert_eq!(tabs.shown(&quiet), [View::Chat, View::Changes, View::Files]);
        assert_eq!(tabs.shown(&busy), [View::Chat, View::Changes, View::Files, BROWSER, SCREEN]);
        // Closed, it only comes back with a new start.
        tabs.open = SCREEN;
        tabs.close(SCREEN, &busy);
        tabs.look(&busy);
        assert_eq!((tabs.open, tabs.shown(&busy).contains(&SCREEN)), (BROWSER, false));
        tabs.look(&quiet);
        assert!(tabs.shown(&busy).contains(&SCREEN));
        // Nobody loses the view in front of them.
        assert_eq!(tabs.shown(&quiet).last(), Some(&BROWSER));
    }

    #[test]
    fn the_user_adds_and_closes_tabs() {
        let mut tabs = Tabs::default();
        let vm = InVm { browsers: vec![1], ..Default::default() };
        assert_eq!(tabs.more(&vm), [SECOND, SCREEN, View::Console, View::Services, View::Machine]);
        tabs.add(SECOND);
        tabs.add(View::Console);
        assert_eq!(tabs.shown(&vm)[3..], [BROWSER, SECOND, View::Console]);
        tabs.close(View::Console, &vm);
        tabs.close(SECOND, &vm);
        assert_eq!((tabs.open, tabs.shown(&vm).len()), (BROWSER, 4));
    }
}
