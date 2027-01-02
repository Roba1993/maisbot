//! Settings of the hub, of a project and of a session.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    switch::Switch,
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Network, Overview, Role, Size, Usage, UsageRow};

use crate::{
    app::Maisbot,
    entries::DETAILS,
    look::{LOOKS, SIZES, scaled},
    network::{Find, NetworkForm},
    platform,
    size::SizeForm,
    switches::Whose,
    text::Language,
};

const DAY: i64 = 24 * 60 * 60 * 1000;
/// Days that the usage is added up for.
pub const SPANS: [i64; 2] = [7, 30];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Settings,
    Ais,
    Access,
    /// The devices that provide the VMs.
    Runners,
    Connectors,
    Memory,
    /// The hub itself: its addresses and the usage.
    Server,
    Load,
    Find,
    Automations,
    Project(String),
    Session(String),
    /// With its session.
    Chat(String, i64),
}

/// The parts of the page of a project.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    #[default]
    Sessions,
    Tasks,
    Skills,
    Tools,
    Memory,
    Settings,
}

pub const PARTS: [(Part, &str); 6] = [
    (Part::Sessions, "vms"),
    (Part::Tasks, "task_list"),
    (Part::Skills, "skills"),
    (Part::Tools, "connectors"),
    (Part::Memory, "memory"),
    (Part::Settings, "settings"),
];

/// The parts of the settings, with their names.
pub const TABS: [(Kind, &str); 7] = [
    (Kind::Settings, "general"),
    (Kind::Ais, "ais"),
    (Kind::Connectors, "connectors"),
    (Kind::Memory, "memory"),
    (Kind::Runners, "runners"),
    (Kind::Access, "access"),
    (Kind::Server, "server"),
];

pub struct Panel {
    pub kind: Kind,
    /// Only used for a project.
    pub part: Part,
    pub name: Entity<InputState>,
    pub network: NetworkForm,
    pub size: SizeForm,
    /// Whether a VM differs from its project in this.
    pub own_network: bool,
    pub machine: bool,
    /// Where a session is to move.
    pub device: Option<String>,
    /// Deleting needs a second click.
    pub confirm: bool,
    /// So does archiving, because the VM goes.
    pub confirm_archive: bool,
    /// And a restart while an AI works.
    pub confirm_restart: bool,
    pub busy: bool,
    /// Whether the user has just saved. The page stays open then.
    pub saved: bool,
    pub usage: [Option<Vec<UsageRow>>; SPANS.len()],
}

/// `1234567` as `1.2 M`.
pub fn short(number: u64) -> String {
    match number {
        0..1_000 => number.to_string(),
        1_000..1_000_000 => format!("{:.1} k", number as f64 / 1e3),
        _ => format!("{:.1} M", number as f64 / 1e6),
    }
}

pub fn since(days: i64) -> i64 {
    platform::now() - days * DAY
}

/// Length of a time in at most two units.
pub fn length(minutes: i64) -> String {
    match minutes.max(0) {
        m @ 0..60 => format!("{m} min"),
        m @ 60..1440 => format!("{} h", m / 60),
        m => format!("{} d", m / 1440),
    }
}

impl Maisbot {
    /// Whether the VM of a session runs, and the way to change that.
    pub fn render_vm_state(&self, panel: &Panel, cx: &mut Context<Self>) -> Option<Div> {
        let Kind::Session(id) = &panel.kind else { return None };
        let info = self.overview().sessions.iter().find(|info| info.id == *id)?;
        let button = self.power_button("panel-power", info, false, cx)?;
        let state = self.language.get(if info.runs { "vm_runs" } else { "vm_stopped" });
        Some(h_flex().gap_2().child(self.hint(state, cx)).child(button))
    }

    pub fn render_vm_tools(&self, panel: &Panel, cx: &mut Context<Self>) -> Option<Div> {
        let Kind::Session(id) = &panel.kind else { return None };
        Some(self.render_tools(Whose::Session(id.clone()), cx)?.pt_4())
    }

    /// Which device holds the VM of a session, and the way to another one.
    pub fn render_move(&self, panel: &Panel, cx: &mut Context<Self>) -> Option<Div> {
        let Kind::Session(id) = &panel.kind else { return None };
        let info = self.overview().sessions.iter().find(|info| info.id == *id)?;
        // With only one device there is nothing to choose, unless the VM is on one that is gone.
        let elsewhere = info.device_id.as_ref().is_some_and(|id| !self.overview().devices.iter().any(|device| device.id == *id));
        if !self.has_machine(&info.project) || !(self.several_devices() || elsewhere) {
            return None;
        }
        let text = |key| self.language.get(key);
        let chosen = panel.device.clone().or_else(|| info.device_id.clone());
        let changed = panel.device.is_some() && panel.device != info.device_id;
        let choose = |this: &mut Self, id| {
            if let Some(panel) = this.panel.as_mut().filter(|panel| !panel.busy) {
                panel.device = id;
            }
        };
        let menu = self.device_menu("panel-device", chosen, false, choose, cx);
        let button = changed.then(|| {
            let label = if panel.busy { "moving" } else { "move_session" };
            let button = Button::new("panel-move").small().primary().disabled(panel.busy).label(text(label));
            button.on_click(cx.listener(|this, _, _, cx| this.move_panel(cx)))
        });
        let row = h_flex().gap_2().flex_wrap().child(menu).children(button);
        let hint = self.hint(text("move_hint"), cx).max_w(scaled(640.));
        Some(v_flex().w_full().pt_4().gap_1().items_start().child(text("device")).child(row).child(hint))
    }
}

impl Panel {
    pub fn new(kind: Kind, name: &str, overview: &Overview, window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        let session = match &kind {
            Kind::Session(id) => overview.sessions.iter().find(|info| info.id == *id),
            _ => None,
        };
        let project = match &kind {
            Kind::Project(id) => Some(id),
            _ => session.map(|info| &info.project),
        };
        let project = project.and_then(|id| overview.projects.iter().find(|project| project.id == *id));
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name.to_owned()));
        let (network, size) = project.map(|project| (project.network.clone(), project.size)).unwrap_or_default();
        let own = (session.and_then(|info| info.network.clone()), session.and_then(|info| info.size));
        let own_network = own.0.is_some();
        let network = NetworkForm::new(own.0.unwrap_or(network), window, cx);
        let place = session.and_then(|info| info.device_id.as_ref());
        let devices = overview.devices.iter().filter(|device| place.is_none_or(|id| *id == device.id));
        let size = match session {
            Some(_) => SizeForm::new(own.1.unwrap_or_default(), size, devices, cx),
            None => SizeForm::new(size, Size::default(), devices, cx),
        };
        let machine = project.is_none_or(|project| project.machine);
        Self {
            kind,
            part: Part::Settings,
            name,
            network,
            size,
            own_network,
            machine,
            device: None,
            confirm: false,
            confirm_archive: false,
            confirm_restart: false,
            busy: false,
            saved: false,
            usage: Default::default(),
        }
    }

    /// The empty page. What it is stands in its tab.
    pub fn page() -> Stateful<Div> {
        v_flex().id("panel").size_full().p_4().gap_4().items_start().overflow_y_scroll()
    }

    pub fn render(
        &self,
        overview: &Overview,
        language: Language,
        error: bool,
        // The state of a session's VM, its tools and its device.
        extra: [Option<Div>; 3],
        cx: &mut Context<Maisbot>,
    ) -> AnyElement {
        let text = |key| language.get(key);
        let page = Self::page();
        match &self.kind {
            Kind::Settings
            | Kind::Ais
            | Kind::Access
            | Kind::Runners
            | Kind::Connectors
            | Kind::Memory
            | Kind::Server
            | Kind::Load
            | Kind::Find
            | Kind::Automations => page.into_any_element(),
            Kind::Project(id) => {
                let Some(project) = overview.projects.iter().find(|project| project.id == *id) else {
                    return page.into_any_element();
                };
                let owner = project.role >= Role::Owner;
                // A project from a folder is nothing without its files.
                let machine = project.folder.is_none().then(|| {
                    let buttons = [("machine-on", "on", true), ("machine-off", "files_chat", false)].map(|(id, key, to)| {
                        let button = Button::new(id).small().selected(self.machine == to).label(text(key)).disabled(!owner);
                        button.on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(panel) = &mut this.panel {
                                panel.machine = to;
                            }
                            cx.notify();
                        }))
                    });
                    let hint = div().w_full().text_sm().text_color(cx.theme().muted_foreground).child(text("machine_hint"));
                    let title = v_flex().w_full().items_start().gap_1().child(text("machine"));
                    title.child(h_flex().gap_2().children(buttons)).child(hint)
                });
                let muted = cx.theme().muted_foreground;
                let hint = |key| div().w_full().max_w(scaled(640.)).text_sm().text_color(muted).child(text(key));
                let size = self.machine.then(|| {
                    let title = v_flex().w_full().items_start().gap_1().child(text("vm_sizes"));
                    title.child(self.size.render(owner, language, cx)).child(hint("vm_sizes_hint"))
                });
                let network = self.machine.then(|| self.render_network(owner, language, cx));
                let usual = self.machine.then(|| hint("vm_usual_hint"));
                page.child(div().w(scaled(320.)).max_w_full().child(Input::new(&self.name).aria_label(text("project_name"))))
                    .children(
                        project.folder.as_ref().map(|folder| {
                            div().text_sm().text_color(muted).child(format!("{}: {}", text("folder"), folder.path))
                        }),
                    )
                    .children(machine)
                    .children(size)
                    .children(network)
                    .children(usual)
                    .when(owner, |page| {
                        let same = self.name.read(cx).value().trim() == project.name
                            && self.network.read(cx).as_ref() == Some(&project.network)
                            && (self.machine, self.size.read(cx)) == (project.machine, project.size);
                        page.child(self.save_line(same, language, cx))
                    })
                    .when(owner, |page| page.child(self.delete("delete_project_hint", language, error, cx)))
                    .into_any_element()
            }
            Kind::Session(id) => {
                let info = overview.sessions.iter().find(|info| info.id == *id);
                let machine = info
                    .is_some_and(|info| overview.projects.iter().any(|project| project.id == info.project && project.machine));
                let (archived, unpublished) = info.map_or((false, false), |info| (info.archived, machine && info.unpublished));
                let (muted, danger) = (cx.theme().muted_foreground, cx.theme().danger);
                let archive = {
                    let label = if archived {
                        "from_archive"
                    } else if self.busy && self.confirm_archive && !error {
                        "archiving"
                    } else if self.confirm_archive {
                        "archive_really"
                    } else {
                        "to_archive"
                    };
                    let hint = if machine { "archive_hint" } else { "archive_chat_hint" };
                    let id = id.clone();
                    let button = Button::new("panel-archive").small().disabled(self.busy && !error).label(text(label));
                    let button = button.on_click(cx.listener(move |this, _, _, cx| {
                        let Some(panel) = &mut this.panel else { return };
                        cx.notify();
                        // Without a VM nothing is lost.
                        if machine && !archived && !std::mem::replace(&mut panel.confirm_archive, true) {
                            return;
                        }
                        panel.busy = !archived;
                        this.archive(id.clone(), !archived, cx);
                    }));
                    let hint = (!archived).then(|| div().text_sm().text_color(muted).child(text(hint)));
                    v_flex().pt_4().gap_1().items_start().max_w(scaled(640.)).child(button).children(hint)
                };
                let warning = unpublished.then(|| div().text_sm().text_color(danger).child(text("unpublished_hint")));
                let project = info.and_then(|info| overview.projects.iter().find(|project| project.id == info.project));
                let owner = project.is_some_and(|project| project.role >= Role::Owner);
                let same = info.is_some_and(|info| {
                    self.name.read(cx).value().trim() == info.title
                        && (!machine
                            || (self.own_network(cx), self.own_size(cx))
                                == (Some(info.network.clone()), info.size.filter(|size| *size != Size::default())))
                });
                let vm = machine.then(|| {
                    let hint = |key| div().w_full().max_w(scaled(640.)).text_sm().text_color(muted).child(text(key));
                    let part = |key| v_flex().w_full().items_start().gap_2().child(text(key));
                    let size = part("vm_size").child(self.size.render(owner, language, cx)).child(hint("vm_size_hint"));
                    let network = part("vm_network")
                        .child(self.own_buttons("net", self.own_network, owner, |panel| &mut panel.own_network, language, cx))
                        .when(self.own_network, |part| part.child(self.render_network(owner, language, cx)));
                    v_flex().w_full().gap_4().child(size).child(network).child(hint("vm_change_hint"))
                });
                let restart = info.filter(|info| machine && owner && info.runs).map(|_| {
                    let label = if self.confirm_restart { "restart_really" } else { "save_restart" };
                    let button = Button::new("panel-save-restart").small().disabled(self.busy).label(text(label));
                    button.on_click(cx.listener(|this, _, _, cx| this.save_and_restart(cx)))
                });
                let [state, tools, device] = extra;
                page.children(state)
                    .child(div().w(scaled(320.)).max_w_full().child(Input::new(&self.name).aria_label(text(if machine {
                        "vm_name"
                    } else {
                        "chat_name"
                    }))))
                    .children(vm)
                    .child(self.save_line(same, language, cx).flex_wrap().children(restart))
                    .children(tools)
                    .children(device.filter(|_| !archived))
                    .child(archive)
                    .child(
                        self.delete(if machine { "delete_vm_hint" } else { "delete_chat_hint" }, language, error, cx)
                            .children(warning),
                    )
                    .into_any_element()
            }
            Kind::Chat(session, chat) => {
                let (session, chat) = (session.clone(), *chat);
                let muted = cx.theme().muted_foreground;
                let planner = overview.sessions.iter().any(|info| info.id == session && info.planner);
                let fork = (!planner).then(|| {
                    let button = Button::new("panel-fork").small().disabled(self.busy).label(text("fork_chat"));
                    let button = button.on_click(cx.listener(move |this, _, _, _| this.fork_chat(session.clone(), chat)));
                    let hint = div().text_sm().text_color(muted).child(text("fork_hint"));
                    v_flex().pt_4().gap_1().items_start().child(button).child(hint)
                });
                page.child(div().w(scaled(320.)).max_w_full().child(Input::new(&self.name).aria_label(text("chat_name"))))
                    .child(self.save(language, cx))
                    .children(fork)
                    .child(self.delete("delete_chat_hint", language, error, cx))
                    .into_any_element()
            }
        }
    }

    fn render_network(&self, owner: bool, language: Language, cx: &mut Context<Maisbot>) -> Div {
        let find: Find = |this| this.panel.as_mut().map(|panel| &mut panel.network);
        self.network.render(owner, find, language, cx)
    }

    /// Whether a VM is like its project or has something of its own.
    fn own_buttons(
        &self,
        id: &'static str,
        own: bool,
        owner: bool,
        find: fn(&mut Panel) -> &mut bool,
        language: Language,
        cx: &mut Context<Maisbot>,
    ) -> Div {
        let buttons = [("like_project", false), ("own_choice", true)].map(|(key, to)| {
            let button = Button::new(SharedString::from(format!("{id}-{key}"))).small().selected(own == to);
            button.label(language.get(key)).disabled(!owner).on_click(cx.listener(move |this, _, _, cx| {
                if let Some(panel) = &mut this.panel {
                    *find(panel) = to;
                }
                cx.notify();
            }))
        });
        h_flex().gap_2().children(buttons)
    }

    /// What the VM has of its own, if anything. Nothing at all if the list of hosts is wrong.
    pub fn own_network(&self, cx: &App) -> Option<Option<Network>> {
        if self.own_network { self.network.read(cx).map(Some) } else { Some(None) }
    }

    pub fn own_size(&self, cx: &App) -> Option<Size> {
        Some(self.size.read(cx)).filter(|size| *size != Size::default())
    }

    /// `same` if there is nothing new to save.
    fn save_line(&self, same: bool, language: Language, cx: &mut Context<Maisbot>) -> Div {
        let saved = div().text_sm().text_color(cx.theme().muted_foreground).child(language.get("saved"));
        h_flex().gap_2().child(self.save(language, cx)).children((self.saved && same).then_some(saved))
    }

    fn save(&self, language: Language, cx: &mut Context<Maisbot>) -> Button {
        let button = Button::new("panel-save").small().primary().disabled(self.busy).label(language.get("save"));
        button.on_click(cx.listener(|this, _, _, cx| _ = this.save_panel(cx)))
    }

    fn delete(&self, hint: &str, language: Language, error: bool, cx: &mut Context<Maisbot>) -> Div {
        let busy = self.busy && !error;
        let label = if busy {
            "deleting"
        } else if self.confirm {
            "delete_really"
        } else {
            "delete"
        };
        let button = Button::new("panel-delete").small().danger().disabled(busy).label(language.get(label));
        v_flex()
            .pt_4()
            .gap_1()
            .items_start()
            .child(button.on_click(cx.listener(|this, _, _, cx| this.delete_panel(cx))))
            .child(div().text_sm().text_color(cx.theme().muted_foreground).child(language.get(hint)))
    }
}

impl Maisbot {
    /// What belongs to this app or browser alone.
    pub fn render_general(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let settings = &self.settings;
        let buttons = |all: Vec<Button>| Some(h_flex().gap_1().flex_wrap().children(all).into_any_element());
        let looks = LOOKS.iter().enumerate().map(|(ix, name)| {
            let on = settings.look == *name || (ix == 0 && !LOOKS.contains(&settings.look.as_str()));
            let button = Button::new(("look", ix)).small().selected(on).label(text(name));
            button.on_click(cx.listener(move |this, _, window, cx| this.set_look(name, window, cx)))
        });
        let looks = buttons(looks.collect());
        let sizes = SIZES.iter().map(|&size| {
            let button = Button::new(("size", usize::from(size))).small().selected(size == settings.size());
            let button = button.label(format!("{size} %"));
            button.on_click(cx.listener(move |this, _, window, cx| this.set_size(size, window, cx)))
        });
        let sizes = buttons(sizes.collect());
        let languages = Language::codes().enumerate().map(|(ix, code)| {
            let on = code == self.language.code();
            let button = Button::new(("speak", ix)).small().selected(on).label(Language::find(code).get("own_name"));
            button.on_click(cx.listener(move |this, _, window, cx| this.set_language(Language::find(code), window, cx)))
        });
        let languages = buttons(languages.collect());
        let news = Switch::new("news").checked(!settings.quiet);
        let news = news.on_click(cx.listener(|this, on: &bool, window, cx| this.set_quiet(!on, window, cx))).into_any_element();
        let look = vec![
            self.setting(text("colors"), None, looks, cx),
            self.setting(text("text_size"), None, sizes, cx),
            self.setting(text("language_name"), None, languages, cx),
        ];
        let news = vec![self.setting(text("news_switch"), Some(text("news_hint")), Some(news), cx)];
        Panel::page()
            .gap_5()
            .child(self.group(Some(text("appearance")), look, cx).max_w(scaled(DETAILS)))
            .child(self.group(Some(text("news")), news, cx).max_w(scaled(DETAILS)))
    }

    /// What is the same for everybody who uses this hub.
    pub fn render_hub(&self, panel: &Panel, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let overview = self.overview();
        let agents = format!("{} {}", overview.max_agents, text("agents_at_once"));
        let muted = cx.theme().muted_foreground;
        let usage = SPANS.iter().zip(&panel.usage).map(|(days, rows)| {
            let title = format!("{} {days} {}", text("last_days"), text("days"));
            let rows = rows.as_deref().unwrap_or_default();
            let sum = rows.iter().fold(Usage::default(), |sum, row| Usage {
                input: sum.input + row.usage.input,
                output: sum.output + row.usage.output,
            });
            let turns: u64 = rows.iter().map(|row| row.turns).sum();
            let line = |name: String, turns: u64, usage: Usage| {
                let count = format!("{turns} {}", text(if turns == 1 { "tasks_one" } else { "tasks" }));
                h_flex()
                    .w_full()
                    .gap_2()
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(div().flex_none().text_sm().text_color(muted).child(count))
                    .child(div().flex_none().text_sm().child(format!("{} → {}", short(usage.input), short(usage.output))))
            };
            v_flex().w_full().gap_1().child(line(title, turns, sum)).children(rows.iter().map(|row| {
                let project = overview.projects.iter().find(|project| project.id == row.project);
                let name = project.map_or("?", |project| &project.name);
                let ai = if row.ai.is_empty() { text("deleted_ai") } else { row.ai.clone().into() };
                line(format!("{name} · {ai}"), row.turns, row.usage).pl_3().text_sm().text_color(muted)
            }))
        });
        let usage = self.group(Some(text("usage")), usage.collect(), cx).child(self.hint(text("usage_hint"), cx));
        Panel::page()
            .gap_5()
            .child(self.render_addresses(cx).max_w(scaled(DETAILS)))
            .child(self.hint(agents.into(), cx))
            .child(usage.max_w(scaled(DETAILS)))
    }
}

#[cfg(test)]
mod tests {
    // Not everything: GPUI has its own `test`.
    use super::{length, short};

    #[test]
    fn numbers_and_times_are_short() {
        assert_eq!((short(999), short(1_500), short(2_340_000)), ("999".into(), "1.5 k".into(), "2.3 M".into()));
        assert_eq!(
            (length(-3), length(59), length(300), length(10_080)),
            ("0 min".into(), "59 min".into(), "5 h".into(), "7 d".into())
        );
    }
}
