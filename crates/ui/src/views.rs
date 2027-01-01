//! The line of tabs above every page. A VM always has chat and files. Its other views only come when there is
//! something to see in them or when the user adds them.
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{Call, InVm, Reply};

use crate::{
    app::{Maisbot, Pending},
    panels::{Kind, PARTS, Panel, Part, TABS},
    servers::{in_machine, server},
    start::Start,
    text::Language,
};

/// How often it asks what there is to see in the VM.
const PAUSE: Duration = Duration::from_secs(3);

/// Only one is shown at a time, on every screen size. The order is the one of the tabs.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum View {
    #[default]
    Chat,
    Files,
    /// A browser tab, drawn by this device. The first comes by itself with a web server; there can be any number.
    Web(u32),
    Screen,
    Console,
    Services,
    Machine,
}

const ALWAYS: [View; 2] = [View::Chat, View::Files];

impl View {
    fn name(self, planner: bool, language: Language) -> SharedString {
        let key = match self {
            Self::Chat if planner => "planner",
            Self::Chat => "chat",
            Self::Files => "files",
            Self::Web(_) => "browser",
            Self::Screen => "screen",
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
    /// Where the browser tabs are, by their numbers.
    pub addresses: BTreeMap<u32, String>,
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
    let all = [(!vm.ports.is_empty(), View::Web(0)), (vm.screen, View::Screen), (vm.services, View::Services)];
    all.into_iter().filter_map(|(runs, view)| runs.then_some(view)).collect()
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

    /// What the user may add.
    fn more(&self, vm: &InVm) -> Vec<View> {
        let shown = self.shown(vm);
        let all = [View::Web(self.free_web(vm)), View::Screen, View::Console, View::Services, View::Machine];
        all.into_iter().filter(|view| !shown.contains(view)).collect()
    }

    /// The number for one more browser tab.
    fn free_web(&self, vm: &InVm) -> u32 {
        let shown = self.shown(vm);
        (0..).find(|number| !shown.contains(&View::Web(*number))).expect("numbers do not end")
    }

    fn add(&mut self, view: View) {
        self.closed.remove(&view);
        self.added.insert(view);
        self.open = view;
    }

    fn close(&mut self, view: View, vm: &InVm) {
        let shown = self.shown(vm);
        self.added.remove(&view);
        if let View::Web(number) = view {
            self.addresses.remove(&number);
        }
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
        if !self.shows_files() {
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

    pub fn add_view(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        self.change_tabs(|tabs, _| tabs.add(view), window, cx);
    }

    /// The number for one more browser tab. Nothing without a VM.
    pub fn free_web(&self) -> Option<u32> {
        let chat = self.chat.as_ref().filter(|_| self.shows_files())?;
        let vm = self.in_vm();
        Some(self.tabs.get(&chat.session).map_or_else(|| Tabs::default().free_web(&vm), |tabs| tabs.free_web(&vm)))
    }

    /// Browser tabs are called after their servers.
    fn view_name(&self, view: View) -> SharedString {
        let address = match view {
            View::Web(number) => self.chat.as_ref().and_then(|chat| self.tabs.get(&chat.session)?.addresses.get(&number)),
            _ => None,
        };
        address
            .and_then(|address| server(address))
            .map_or_else(|| view.name(self.is_planner(), self.language), |name| name.to_owned().into())
    }

    fn change_tabs(&mut self, change: impl FnOnce(&mut Tabs, &InVm), window: &mut Window, cx: &mut Context<Self>) {
        let vm = self.in_vm();
        // The settings of the VM or of a chat lie over the others.
        (self.panel, self.error) = (None, None);
        if let Some(chat) = &self.chat {
            change(self.tabs.entry(chat.session.clone()).or_default(), &vm);
        }
        self.show_view(window, cx);
        cx.notify();
    }

    /// One tab, which looks the same on every page.
    pub fn render_tab(
        &self,
        id: impl Into<SharedString>,
        name: SharedString,
        active: bool,
        close: Option<Button>,
        click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> Div {
        let theme = cx.theme();
        let (border, back, hover) = (theme.border, theme.tab_active, theme.accent);
        let name = div().text_color(if active { theme.tab_active_foreground } else { theme.tab_foreground }).child(name);
        // It fills the tab, so that it can be hit easily.
        let tab = Button::new(id.into()).small().compact().text().selected(active).h_full().px_3().child(name);
        h_flex()
            .flex_none()
            .h_full()
            .border_r_1()
            .border_color(border)
            .when(active, |tab| tab.bg(back))
            .when(!active, |tab| tab.hover(|tab| tab.bg(hover)))
            .child(tab.on_click(cx.listener(move |this, _, window, cx| click(this, window, cx))))
            .children(close.map(|close| div().flex_none().ml(px(-6.)).pr_1p5().child(close)))
    }

    /// The tabs of whatever is on the screen.
    pub fn render_tabs(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        // A page without others beside it.
        let single =
            |key, cx: &mut Context<Self>| vec![self.render_tab(format!("tab-{key}"), text(key), true, None, |_, _, _| (), cx)];
        let tabs = if let Some(panel) = &self.panel {
            match &panel.kind {
                Kind::Load => single("load", cx),
                Kind::Find => single("find", cx),
                Kind::Automations => single("automations", cx),
                Kind::Project(id) => self.render_parts(id, panel.part, cx),
                Kind::Session(_) | Kind::Chat(..) => self.render_session_tabs(Some(panel), cx),
                open => {
                    let tabs = TABS.into_iter().map(|(kind, key)| {
                        let active = kind == *open;
                        let click = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                            this.open_panel(kind.clone(), window, cx);
                        };
                        self.render_tab(format!("tab-{key}"), text(key), active, None, click, cx)
                    });
                    tabs.collect()
                }
            }
        } else if self.picker.is_some() {
            single("new_project", cx)
        } else {
            match self.starting() {
                Some(Start::Session(project)) if self.has_machine(&project) => single("new_vm", cx),
                Some(_) => single("new_chat", cx),
                None => self.render_session_tabs(None, cx),
            }
        };
        // It gives way so that somebody can scroll to the last ones.
        h_flex().id("tabs").h_full().min_w_0().overflow_x_scroll().children(tabs)
    }

    fn render_parts(&self, project: &str, open: Part, cx: &mut Context<Self>) -> Vec<Div> {
        let machine = self.has_machine(project);
        let tabs = PARTS.into_iter().map(|(part, key)| {
            // Without VMs the project has only chats.
            let key = if part == Part::Sessions && !machine { "chats" } else { key };
            let click = move |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| this.show_part(part, cx);
            self.render_tab(format!("part-{key}"), self.language.get(key), part == open, None, click, cx)
        });
        tabs.collect()
    }

    /// The views of the open session. `settings` are its own or those of its chat.
    fn render_session_tabs(&self, settings: Option<&Panel>, cx: &mut Context<Self>) -> Vec<Div> {
        let (open, shown) = (self.tab(), self.shown_tabs());
        let tabs = shown.iter().map(|view| {
            let (view, active) = (*view, *view == open && settings.is_none());
            let name = self.view_name(view);
            let closes = !ALWAYS.contains(&view);
            let close = closes.then(|| {
                let close = Button::new(SharedString::from(format!("close-{view:?}"))).xsmall().ghost().icon(IconName::X);
                close.tooltip(self.language.get("close_view")).on_click(cx.listener(move |this, _, window, cx| {
                    if view == View::Console {
                        this.console.clear();
                        this.tell(Call::CloseConsole);
                    }
                    if let View::Web(number) = view {
                        this.web.tabs.remove(&number);
                    }
                    this.change_tabs(|tabs, vm| tabs.close(view, vm), window, cx);
                }))
            });
            let click = move |this: &mut Self, window: &mut Window, cx: &mut Context<Self>| {
                this.change_tabs(|tabs, _| tabs.open = view, window, cx);
            };
            self.render_tab(format!("tab-{view:?}"), name, active, close, click, cx)
        });
        let mut tabs: Vec<_> = tabs.collect();
        if let Some(panel) = settings {
            let key = match panel.kind {
                Kind::Session(_) if panel.machine => "vm_settings",
                _ => "chat_settings",
            };
            let close = Button::new("close-settings").xsmall().ghost().icon(IconName::X).tooltip(self.language.get("close_view"));
            let close = close.on_click(cx.listener(|this, _, window, cx| this.change_tabs(|_, _| (), window, cx)));
            tabs.push(self.render_tab("tab-settings", self.language.get(key), true, Some(close), |_, _, _| (), cx));
        }
        tabs.extend(self.render_more(cx).map(|more| div().flex_none().px_1p5().child(more)));
        tabs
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
        let menu = button.dropdown_menu(move |menu, _, _| {
            more.iter().fold(menu, |menu, (view, name)| {
                let (maisbot, view) = (maisbot.clone(), *view);
                menu.item(PopupMenuItem::new(name.clone()).on_click(move |_, window, cx| {
                    _ = maisbot.update(cx, |this, cx| match view {
                        View::Web(_) => this.add_web(None, window, cx),
                        _ => this.add_view(view, window, cx),
                    });
                }))
            })
        });
        Some(menu.on_open_change(Self::covers(cx)))
    }

    /// For menus that can lie over the page of a server.
    pub fn covers(cx: &Context<Self>) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
        let maisbot = cx.entity().downgrade();
        move |open, _, cx| {
            _ = maisbot.update(cx, |this, cx| {
                this.web.covered = *open;
                cx.notify();
            });
        }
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
        let active =
            works || self.screen.open || matches!(self.tab(), View::Web(_)) || self.console.open || self.shows_services();
        if active || self.seen.moved || self.seen.session != session {
            // One more time after the end of the work.
            self.seen.moved = works;
            self.call(Call::InVm { session: session.clone() }, Pending::InVm { session });
        }
    }

    pub fn vm_answer(&mut self, session: String, result: Result<Reply, String>, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat.as_ref().is_none_or(|chat| chat.session != session) {
            return;
        }
        // An error is no news: the VM is perhaps just stopping.
        let vm = if let Ok(Reply::InVm(vm)) = result { vm } else { InVm::default() };
        if let Some(tabs) = self.tabs.get_mut(&session) {
            tabs.look(&vm);
        }
        (self.seen.session, self.seen.vm) = (session, vm);
        self.look_at_web(window, cx);
    }

    /// Links to a server in the VM only work through the hub. All others open outside.
    pub fn follow_link(&mut self, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some((port, path)) = in_machine(url).filter(|_| self.shows_files()) else { return cx.open_url(url) };
        let first = self.web.tabs.is_empty().then_some(0);
        let Some(number) = self.web.with_port(port).or(first).or_else(|| self.free_web()) else { return };
        // Opened first, so that the tab does not begin with another server.
        self.open_web(number, port, &path, window, cx);
        self.add_view(View::Web(number), window, cx);
    }
}

#[cfg(test)]
mod tests {
    use maisbot_api::InVm;

    use super::{Tabs, View};

    #[test]
    fn tabs_come_when_something_runs() {
        let mut tabs = Tabs::default();
        let (quiet, busy) = (InVm::default(), InVm { ports: vec![80], screen: true, ..Default::default() });
        assert_eq!(tabs.shown(&quiet), [View::Chat, View::Files]);
        assert_eq!(tabs.shown(&busy), [View::Chat, View::Files, View::Web(0), View::Screen]);
        // Closed, it only comes back with a new start.
        tabs.open = View::Screen;
        tabs.close(View::Screen, &busy);
        tabs.look(&busy);
        assert_eq!((tabs.open, tabs.shown(&busy).contains(&View::Screen)), (View::Web(0), false));
        tabs.look(&quiet);
        assert!(tabs.shown(&busy).contains(&View::Screen));
        // Nobody loses the view in front of them.
        assert_eq!(tabs.shown(&quiet).last(), Some(&View::Web(0)));
    }

    #[test]
    fn the_user_adds_and_closes_tabs() {
        let mut tabs = Tabs::default();
        let vm = InVm { ports: vec![80], ..Default::default() };
        assert_eq!(tabs.more(&vm), [View::Web(1), View::Screen, View::Console, View::Services, View::Machine]);
        tabs.add(View::Screen);
        tabs.add(View::Console);
        assert_eq!(tabs.shown(&vm)[2..], [View::Web(0), View::Screen, View::Console]);
        tabs.close(View::Console, &vm);
        tabs.close(View::Screen, &vm);
        assert_eq!((tabs.open, tabs.shown(&vm).len()), (View::Web(0), 3));
    }

    #[test]
    fn there_are_any_number_of_browser_tabs() {
        let mut tabs = Tabs::default();
        let vm = InVm { ports: vec![80], ..Default::default() };
        tabs.add(View::Web(1));
        tabs.add(View::Web(2));
        tabs.addresses.insert(1, "example.com".into());
        assert_eq!(tabs.shown(&vm)[2..], [View::Web(0), View::Web(1), View::Web(2)]);
        tabs.close(View::Web(1), &vm);
        assert_eq!((tabs.free_web(&vm), tabs.addresses.len(), tabs.open), (1, 0, View::Web(2)));
    }
}
