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
use maisbot_api::{Overview, ProjectInfo, Role, Usage, UsageRow};

use crate::{
    app::Maisbot,
    look::{LOOKS, SIZES, scaled},
    network::{Find, NetworkForm},
    platform::{self, Settings},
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
    Connectors,
    Memory,
    Load,
    Find,
    Project(String),
    Session(String),
}

/// The parts of the settings, with their names.
pub const TABS: [(Kind, &str); 5] = [
    (Kind::Settings, "general"),
    (Kind::Ais, "ais"),
    (Kind::Connectors, "connectors"),
    (Kind::Memory, "memory"),
    (Kind::Access, "access"),
];

pub struct Panel {
    pub kind: Kind,
    pub name: Entity<InputState>,
    /// These two are only used for a project.
    pub network: NetworkForm,
    pub machine: bool,
    pub large: bool,
    /// Where a session is to move.
    pub device: Option<String>,
    /// Deleting needs a second click.
    pub confirm: bool,
    pub busy: bool,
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
    /// Which device holds the VM of a session, and the way to another one.
    pub fn render_move(&self, panel: &Panel, cx: &mut Context<Self>) -> Option<Div> {
        let Kind::Session(id) = &panel.kind else { return None };
        let info = self.overview().sessions.iter().find(|info| info.id == *id)?;
        if !self.has_machine(&info.project) {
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
    pub fn new(kind: Kind, name: &str, project: Option<&ProjectInfo>, window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name.to_owned()));
        let network = project.map(|project| project.network.clone()).unwrap_or_default();
        let network = NetworkForm::new(network, window, cx);
        let machine = project.is_none_or(|project| project.machine);
        let large = project.is_some_and(|project| project.large);
        Self { kind, name, network, machine, large, device: None, confirm: false, busy: false, usage: Default::default() }
    }

    /// The empty page with its title.
    pub fn page(&self, language: Language, cx: &mut Context<Maisbot>) -> Stateful<Div> {
        let text = |key| language.get(key);
        let title = match self.kind {
            Kind::Settings | Kind::Ais | Kind::Access | Kind::Connectors | Kind::Memory => text("settings"),
            Kind::Load => text("load"),
            Kind::Find => text("find"),
            Kind::Project(_) => text("project"),
            Kind::Session(_) => text("session"),
        };
        let tabs = TABS.iter().any(|(kind, _)| *kind == self.kind).then(|| {
            let tabs = TABS.into_iter().map(|(kind, name)| {
                let button = Button::new(name).small().ghost().selected(kind == self.kind).label(text(name));
                button.on_click(cx.listener(move |this, _, window, cx| this.open_panel(kind.clone(), window, cx)))
            });
            h_flex().gap_1().flex_wrap().children(tabs.collect::<Vec<_>>())
        });
        let close = Button::new("panel-close").small().ghost().icon(gpui_kit::assets::IconName::X).tooltip(text("close"));
        let head = h_flex().w_full().gap_2().child(div().flex_1().text_lg().child(title)).child(close.on_click(cx.listener(
            |this, _, _, cx| {
                this.panel = None;
                cx.notify();
            },
        )));
        v_flex().id("panel").size_full().p_4().gap_4().items_start().overflow_y_scroll().child(head).children(tabs)
    }

    pub fn render(
        &self,
        overview: &Overview,
        language: Language,
        error: bool,
        settings: &Settings,
        // The device of a session or the tools of a project.
        extra: Option<Div>,
        cx: &mut Context<Maisbot>,
    ) -> AnyElement {
        let text = |key| language.get(key);
        let page = self.page(language, cx);
        match &self.kind {
            Kind::Settings => self.render_settings(page, overview, language, settings, cx).into_any_element(),
            Kind::Ais | Kind::Access | Kind::Connectors | Kind::Memory | Kind::Load | Kind::Find => page.into_any_element(),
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
                let size = self.machine.then(|| {
                    let buttons = [("vm-normal", "vm_normal", false), ("vm-large", "vm_large", true)].map(|(id, key, to)| {
                        let button = Button::new(id).small().selected(self.large == to).label(text(key)).disabled(!owner);
                        button.on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(panel) = &mut this.panel {
                                panel.large = to;
                            }
                            cx.notify();
                        }))
                    });
                    let hint = div().w_full().text_sm().text_color(cx.theme().muted_foreground).child(text("vm_size_hint"));
                    let title = v_flex().w_full().items_start().gap_1().child(text("vm_size"));
                    title.child(h_flex().gap_2().children(buttons)).child(hint)
                });
                let network = self.machine.then(|| {
                    let find: Find = |this| this.panel.as_mut().map(|panel| &mut panel.network);
                    self.network.render(owner, find, language, cx)
                });
                let muted = cx.theme().muted_foreground;
                page.child(div().w(scaled(320.)).max_w_full().child(Input::new(&self.name).aria_label(text("project_name"))))
                    .children(
                        project.folder.as_ref().map(|folder| {
                            div().text_sm().text_color(muted).child(format!("{}: {}", text("folder"), folder.path))
                        }),
                    )
                    .children(machine)
                    .children(size)
                    .children(network)
                    .children(extra)
                    .when(owner, |page| {
                        page.child(self.save(language, cx)).child(self.delete("delete_project_hint", language, error, cx))
                    })
                    .into_any_element()
            }
            Kind::Session(_) => page
                .child(div().w(scaled(320.)).max_w_full().child(Input::new(&self.name).aria_label(text("session_name"))))
                .child(self.save(language, cx))
                .children(extra)
                .child(
                    v_flex()
                        .pt_4()
                        .gap_1()
                        .items_start()
                        .child(Button::new("panel-fork").small().disabled(self.busy).label(text("fork_session")).on_click(
                            cx.listener(|this, _, _, _| {
                                if let Some(Kind::Session(session)) = this.panel.as_ref().map(|panel| panel.kind.clone()) {
                                    this.fork_session(session);
                                }
                            }),
                        ))
                        .child(div().pb_4().text_sm().text_color(cx.theme().muted_foreground).child(text("fork_hint")))
                        .child(Button::new("panel-archive").small().disabled(self.busy).label(text("to_archive")).on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some(Kind::Session(session)) = this.panel.as_ref().map(|panel| panel.kind.clone()) {
                                    this.archive(session, true, cx);
                                }
                            }),
                        ))
                        .child(div().text_sm().text_color(cx.theme().muted_foreground).child(text("archive_hint"))),
                )
                .child(self.delete("delete_session_hint", language, error, cx))
                .into_any_element(),
        }
    }

    fn save(&self, language: Language, cx: &mut Context<Maisbot>) -> Button {
        let button = Button::new("panel-save").small().primary().disabled(self.busy).label(language.get("save"));
        button.on_click(cx.listener(|this, _, _, cx| this.save_panel(cx)))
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

    fn render_settings(
        &self,
        page: Stateful<Div>,
        overview: &Overview,
        language: Language,
        settings: &Settings,
        cx: &mut Context<Maisbot>,
    ) -> Stateful<Div> {
        let text = |key| language.get(key);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let hint = |text: SharedString| div().text_sm().text_color(muted).child(text);
        let section = |title: &'static str| v_flex().w_full().max_w(scaled(640.)).gap_2().child(div().child(text(title)));
        let devices = overview.devices.iter().map(|device| {
            let state = match device.max_vms {
                Some(count) => format!("{} · {} {count} VMs", text("online"), text("at_most")),
                None => text("offline").to_string(),
            };
            h_flex().gap_2().child(div().child(device.name.clone())).child(hint(state.into()))
        });
        let usage = SPANS.iter().zip(&self.usage).map(|(days, rows)| {
            let title = hint(format!("{} {days} {}", text("last_days"), text("days")).into());
            let Some(rows) = rows else { return v_flex().child(title) };
            let sum = rows.iter().fold(Usage::default(), |sum, row| Usage {
                input: sum.input + row.usage.input,
                output: sum.output + row.usage.output,
            });
            let turns: u64 = rows.iter().map(|row| row.turns).sum();
            let line = |name: String, turns: u64, usage: Usage| {
                h_flex()
                    .w_full()
                    .gap_2()
                    .text_sm()
                    .child(div().flex_1().min_w_0().truncate().child(name))
                    .child(
                        div()
                            .flex_none()
                            .text_color(muted)
                            .child(format!("{turns} {}", text(if turns == 1 { "tasks_one" } else { "tasks" }))),
                    )
                    .child(div().flex_none().child(format!("{} → {}", short(usage.input), short(usage.output))))
            };
            v_flex()
                .w_full()
                .gap_1()
                .child(title)
                .children(rows.iter().map(|row| {
                    let project = overview.projects.iter().find(|project| project.id == row.project);
                    let name = project.map_or("?", |project| &project.name);
                    let ai = if row.ai.is_empty() { text("deleted_ai") } else { row.ai.clone().into() };
                    line(format!("{name} · {ai}"), row.turns, row.usage)
                }))
                .child(line(text("total").to_string(), turns, sum))
        });
        let usage: Vec<_> = usage.collect();
        let spoken = language.code();
        let looks = LOOKS.iter().enumerate().map(|(ix, name)| {
            let on = settings.look == *name || (ix == 0 && !LOOKS.contains(&settings.look.as_str()));
            let button = Button::new(("look", ix)).small().selected(on).label(text(name));
            button.on_click(cx.listener(move |this, _, window, cx| this.set_look(name, window, cx)))
        });
        let looks: Vec<_> = looks.collect();
        let sizes = SIZES.iter().map(|&size| {
            let button = Button::new(("size", usize::from(size))).small().selected(size == settings.size());
            let button = button.label(format!("{size} %"));
            button.on_click(cx.listener(move |this, _, window, cx| this.set_size(size, window, cx)))
        });
        let sizes: Vec<_> = sizes.collect();
        let languages = Language::codes().enumerate().map(|(ix, code)| {
            let button = Button::new(("speak", ix)).small().selected(code == spoken).label(Language::find(code).get("own_name"));
            button.on_click(cx.listener(move |this, _, window, cx| this.set_language(Language::find(code), window, cx)))
        });
        let languages: Vec<_> = languages.collect();
        page.child(
            section("appearance")
                .child(h_flex().gap_2().children(looks))
                .child(hint(text("text_size")))
                .child(h_flex().flex_wrap().gap_2().children(sizes))
                .child(hint(text("language_name")))
                .child(h_flex().gap_2().children(languages)),
        )
        .child(
            section("news")
                .child(
                    Switch::new("news")
                        .checked(!settings.quiet)
                        .label(text("news_switch"))
                        .on_click(cx.listener(|this, on: &bool, _, cx| this.set_quiet(!on, cx))),
                )
                .child(hint(text("news_hint"))),
        )
        .child(
            section("devices")
                .children(devices)
                .when(overview.devices.is_empty(), |list| list.child(hint(text("no_device"))))
                .child(hint(format!("{} {}", overview.max_agents, text("agents_at_once")).into())),
        )
        .child(section("usage").child(hint(text("usage_hint"))).children(usage))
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
