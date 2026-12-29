//! Settings of the hub, of a project and of a session.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use robos_api::{Internet, Overview, Role, Usage, UsageRow};

use crate::{app::Robos, look::LOOKS, platform, text::Language};

const DAY: i64 = 24 * 60 * 60 * 1000;
/// Days that the usage is added up for.
pub const SPANS: [i64; 2] = [7, 30];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    Settings,
    Access,
    Connectors,
    Load,
    Project(String),
    Session(String),
}

pub struct Panel {
    pub kind: Kind,
    pub name: Entity<InputState>,
    pub internet: Internet,
    /// The hosts for `Internet::Only`, as typed.
    pub hosts: Entity<InputState>,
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

impl Panel {
    pub fn new(kind: Kind, name: &str, internet: Internet, window: &mut Window, cx: &mut Context<Robos>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).default_value(name.to_owned()));
        let hosts = if let Internet::Only(hosts) = &internet { hosts.join(" ") } else { String::new() };
        let hosts = cx.new(|cx| InputState::new(window, cx).placeholder("github.com *.npmjs.org").default_value(hosts));
        Self { kind, name, internet, hosts, confirm: false, busy: false, usage: Default::default() }
    }

    /// The empty page with its title.
    pub fn page(&self, language: Language, cx: &mut Context<Robos>) -> Stateful<Div> {
        let text = |key| language.get(key);
        let title = match self.kind {
            Kind::Settings => text("settings"),
            Kind::Access => text("access"),
            Kind::Connectors => text("connectors"),
            Kind::Load => text("load"),
            Kind::Project(_) => text("project"),
            Kind::Session(_) => text("session"),
        };
        let close = Button::new("panel-close").small().ghost().label(text("close"));
        let head = h_flex().w_full().gap_2().child(div().flex_1().text_lg().child(title)).child(close.on_click(cx.listener(
            |this, _, _, cx| {
                this.panel = None;
                cx.notify();
            },
        )));
        v_flex().id("panel").size_full().p_4().gap_4().items_start().overflow_y_scroll().child(head)
    }

    pub fn render(
        &self,
        overview: &Overview,
        language: Language,
        error: bool,
        look: &str,
        cx: &mut Context<Robos>,
    ) -> AnyElement {
        let text = |key| language.get(key);
        let page = self.page(language, cx);
        match &self.kind {
            Kind::Settings => self.render_settings(page, overview, language, look, cx).into_any_element(),
            Kind::Access | Kind::Connectors | Kind::Load => page.into_any_element(),
            Kind::Project(id) => {
                let Some(project) = overview.projects.iter().find(|project| project.id == *id) else {
                    return page.into_any_element();
                };
                let owner = project.role >= Role::Owner;
                let only = matches!(self.internet, Internet::Only(_));
                let internet = |id, to: Internet, key, cx: &mut Context<Robos>| {
                    let same = std::mem::discriminant(&self.internet) == std::mem::discriminant(&to);
                    let button = Button::new(id).small().selected(same).label(text(key)).disabled(!owner);
                    button.on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(panel) = &mut this.panel {
                            panel.internet = to.clone();
                        }
                        cx.notify();
                    }))
                };
                let muted = cx.theme().muted_foreground;
                page.child(div().w(px(320.)).max_w_full().child(Input::new(&self.name).aria_label(text("project_name"))))
                    .children(
                        project.folder.as_ref().map(|folder| {
                            div().text_sm().text_color(muted).child(format!("{}: {}", text("folder"), folder.path))
                        }),
                    )
                    .child(
                        v_flex()
                            .w_full()
                            .items_start()
                            .gap_1()
                            .child(text("internet"))
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(internet("internet-on", Internet::All, "internet_on", cx))
                                    .child(internet("internet-only", Internet::Only(Vec::new()), "internet_only", cx))
                                    .child(internet("internet-off", Internet::None, "internet_off", cx)),
                            )
                            .when(only, |list| {
                                let input = Input::new(&self.hosts).disabled(!owner).aria_label(text("internet_hosts"));
                                list.child(div().w(px(480.)).max_w_full().child(input))
                                    .child(div().w_full().text_sm().text_color(muted).child(text("internet_hosts_hint")))
                            })
                            .child(div().w_full().text_sm().text_color(muted).child(text("internet_hint"))),
                    )
                    .when(owner, |page| {
                        page.child(self.save(language, cx)).child(self.delete("delete_project_hint", language, error, cx))
                    })
                    .into_any_element()
            }
            Kind::Session(_) => page
                .child(div().w(px(320.)).max_w_full().child(Input::new(&self.name).aria_label(text("session_name"))))
                .child(self.save(language, cx))
                .child(self.delete("delete_session_hint", language, error, cx))
                .into_any_element(),
        }
    }

    fn save(&self, language: Language, cx: &mut Context<Robos>) -> Button {
        let button = Button::new("panel-save").small().primary().disabled(self.busy).label(language.get("save"));
        button.on_click(cx.listener(|this, _, _, cx| this.save_panel(cx)))
    }

    fn delete(&self, hint: &str, language: Language, error: bool, cx: &mut Context<Robos>) -> Div {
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
        look: &str,
        cx: &mut Context<Robos>,
    ) -> Stateful<Div> {
        let text = |key| language.get(key);
        let theme = cx.theme();
        let (muted, track, fill, warn) = (theme.muted_foreground, theme.muted, theme.primary, theme.danger);
        let hint = |text: SharedString| div().text_sm().text_color(muted).child(text);
        let section = |title: &'static str| v_flex().w_full().max_w(px(640.)).gap_2().child(div().child(text(title)));
        let devices = overview.devices.iter().map(|device| {
            let state = match device.max_vms {
                Some(count) => format!("{} · {} {count} VMs", text("online"), text("at_most")),
                None => text("offline").to_string(),
            };
            h_flex().gap_2().child(div().child(device.name.clone())).child(hint(state.into()))
        });
        let limits = overview.limits.iter().map(|limit| {
            let left = (limit.resets - platform::now()) / 60_000;
            let window = length(limit.minutes as i64);
            let resets =
                if left > 0 { format!("{} {}", text("resets_in"), length(left)) } else { text("resets_now").to_string() };
            let part = f32::from(limit.percent.min(100)) / 100.;
            let color = if limit.percent >= 90 { warn } else { fill };
            v_flex()
                .w_full()
                .gap_1()
                .child(
                    h_flex()
                        .gap_2()
                        .child(div().child(format!("{:?} · {window}", limit.agent)))
                        .child(hint(format!("{} % · {resets}", limit.percent).into())),
                )
                .child(
                    div()
                        .w_full()
                        .h(px(6.))
                        .rounded_full()
                        .bg(track)
                        .child(div().h_full().rounded_full().bg(color).w(relative(part))),
                )
        });
        let limits: Vec<_> = limits.collect();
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
                    line(format!("{name} · {:?}", row.agent), row.turns, row.usage)
                }))
                .child(line(text("total").to_string(), turns, sum))
        });
        let usage: Vec<_> = usage.collect();
        let spoken = language.code();
        let looks = LOOKS.iter().enumerate().map(|(ix, name)| {
            let on = look == *name || (ix == 0 && !LOOKS.contains(&look));
            let button = Button::new(("look", ix)).small().selected(on).label(text(name));
            button.on_click(cx.listener(move |this, _, window, cx| this.set_look(name, window, cx)))
        });
        let looks: Vec<_> = looks.collect();
        let languages = Language::codes().enumerate().map(|(ix, code)| {
            let button = Button::new(("speak", ix)).small().selected(code == spoken).label(Language::find(code).get("own_name"));
            button.on_click(cx.listener(move |this, _, window, cx| this.set_language(Language::find(code), window, cx)))
        });
        let languages: Vec<_> = languages.collect();
        page.child(
            section("appearance")
                .child(h_flex().gap_2().children(looks))
                .child(hint(text("language_name")))
                .child(h_flex().gap_2().children(languages)),
        )
        .child(
            section("devices")
                .children(devices)
                .when(overview.devices.is_empty(), |list| list.child(hint(text("no_device"))))
                .child(hint(format!("{} {}", overview.max_agents, text("agents_at_once")).into())),
        )
        .child(
            section("subscriptions")
                .children(limits)
                .when(overview.limits.is_empty(), |list| list.child(hint(text("no_limits")))),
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
