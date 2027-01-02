//! Switches the web and the tools of the user on and off: as usual, for a project or for a session.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Call, MEMORY, ProjectInfo, Role, Scope, Tool, WEB};

use crate::{
    app::{Maisbot, Pending},
    look::scaled,
    panels::Kind,
    start::Start,
};

/// Whose tools a button shows.
#[derive(Clone)]
pub enum Whose {
    /// The next session, before there is one.
    Next(Start),
    Session(String),
    Project(String),
}

impl Maisbot {
    pub fn tool_name(&self, tool: &Tool) -> SharedString {
        match tool.id.as_str() {
            WEB => self.language.get("web"),
            MEMORY => self.language.get("memory"),
            _ => tool.name.clone().into(),
        }
    }

    fn switch_tool(&mut self, whose: &Whose, tool: String, on: bool) {
        let scope = match whose {
            Whose::Next(_) => {
                self.start_tools.insert(tool, on);
                return;
            }
            Whose::Session(id) => Scope::Session(id.clone()),
            Whose::Project(id) => Scope::Project(id.clone()),
        };
        self.call(Call::Switch { scope, tool, on: Some(on) }, Pending::Nothing);
    }

    /// Id and name of the tools that fit, whether they are on and whether that can change. Nothing about what is not there.
    fn tools_of(&self, whose: &Whose) -> Option<Vec<(String, SharedString, bool, bool)>> {
        let sessions = &self.overview().sessions;
        let (project, chosen) = match whose {
            Whose::Next(Start::Chat) => (self.projects().iter().find(|project| project.chats), Some(&self.start_tools)),
            Whose::Next(Start::Session(id)) => (Some(self.project(id)?), Some(&self.start_tools)),
            Whose::Session(id) => {
                let session = sessions.iter().find(|session| session.id == *id)?;
                (Some(self.project(&session.project)?), Some(&session.tools))
            }
            Whose::Project(id) => (Some(self.project(id)?), None),
        };
        let network = match whose {
            Whose::Session(id) => sessions.iter().find(|info| info.id == *id).and_then(|info| info.network.as_ref()),
            _ => None,
        };
        // The first chat of a user makes the project for chats, which has nothing of its own yet.
        let state = |tool: &Tool| match project {
            Some(project) => (tool.fits(project, network), tool.is_on(project, network, chosen)),
            None => (tool.project.is_none(), chosen.and_then(|tools| tools.get(&tool.id)).copied().unwrap_or(tool.on)),
        };
        let tools = self.overview().tools.iter().filter_map(|tool| {
            let (fits, on) = state(tool);
            let name = self.tool_name(tool);
            match fits {
                true => Some((tool.id.clone(), name, on, true)),
                // It would otherwise look forgotten.
                false if tool.id == WEB => {
                    Some((tool.id.clone(), format!("{name} ({})", self.language.get("web_blocked")).into(), false, false))
                }
                false => None,
            }
        });
        Some(tools.collect())
    }

    /// Lets the user choose what the AI may use. Only who owns the project can do that.
    pub fn tools_button(&self, whose: Whose, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let project = match &whose {
            Whose::Next(Start::Chat) => None,
            Whose::Next(Start::Session(id)) | Whose::Project(id) => Some(id),
            Whose::Session(id) => self.overview().sessions.iter().find(|info| info.id == *id).map(|info| &info.project),
        };
        if project.is_some_and(|id| !self.owns(id)) {
            return None;
        }
        let tools = self.tools_of(&whose)?;
        let on: Vec<_> = tools.iter().filter(|(_, _, on, _)| *on).map(|(_, name, ..)| name.to_string()).collect();
        let label = format!("{} ({})", self.language.get("connectors"), on.len());
        let hint = if on.is_empty() { self.language.get("tools_none") } else { on.join(", ").into() };
        let manage = self.language.get("tools_manage");
        let maisbot = cx.entity().downgrade();
        let button = Button::new("tools").small().ghost().label(label).tooltip(hint).dropdown_caret(true);
        Some(button.dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
            let menu = tools.iter().fold(menu.scrollable(true).max_h(px(420.)), |menu, (id, name, on, free)| {
                let (maisbot, whose, id, on) = (maisbot.clone(), whose.clone(), id.clone(), *on);
                menu.item(PopupMenuItem::new(name.clone()).checked(on).disabled(!free).on_click(move |_, _, cx| {
                    _ = maisbot.update(cx, |this, cx| {
                        this.switch_tool(&whose, id.clone(), !on);
                        cx.notify();
                    });
                }))
            });
            let maisbot = maisbot.clone();
            menu.separator().item(PopupMenuItem::new(manage.clone()).on_click(move |_, window, cx| {
                _ = maisbot.update(cx, |this, cx| this.open_panel(Kind::Connectors, window, cx));
            }))
        }))
    }

    /// The tools of a project or a session, each with its switch.
    pub fn render_tools(&self, whose: Whose, cx: &mut Context<Self>) -> Option<Div> {
        let (project, hint) = match &whose {
            Whose::Project(id) => (id, "tools_project_hint"),
            Whose::Session(id) => (&self.overview().sessions.iter().find(|info| info.id == *id)?.project, "tools_vm_hint"),
            Whose::Next(_) => return None,
        };
        let owner = self.owns(project);
        let border = cx.theme().border;
        let rows = self.tools_of(&whose)?.into_iter().map(|(id, name, on, free)| {
            let switch = Switch::new(SharedString::from(format!("project-tool-{id}"))).checked(on);
            let whose = whose.clone();
            let switch =
                switch.disabled(!free || !owner || self.send.is_none()).on_click(cx.listener(move |this, on: &bool, _, cx| {
                    this.switch_tool(&whose, id.clone(), *on);
                    cx.notify();
                }));
            let row = h_flex().w_full().px_3().py_2().gap_2().border_b_1().border_color(border);
            row.child(div().flex_1().min_w_0().truncate().child(name)).child(switch)
        });
        let rows: Vec<_> = rows.collect();
        let manage = Button::new("tools-manage").small().ghost().label(self.language.get("tools_manage"));
        let manage = manage.on_click(cx.listener(|this, _, window, cx| this.open_panel(Kind::Connectors, window, cx)));
        let head = h_flex().w_full().child(div().flex_1().child(self.language.get("connectors"))).child(manage);
        let hint = self.hint(self.language.get(hint), cx);
        let list = v_flex().w_full().border_1().border_b_0().border_color(border).rounded_md().children(rows);
        Some(v_flex().w_full().max_w(scaled(640.)).gap_2().child(head).child(list).child(hint))
    }

    fn owns(&self, project: &str) -> bool {
        self.project(project).is_some_and(|project| project.role >= Role::Owner)
    }

    /// The usual state of a tool, for the settings. It can be there twice, in the list and beside the details.
    pub fn usual_switch(&self, place: &str, tool: &str, cx: &mut Context<Self>) -> Option<Switch> {
        let tool = self.overview().tools.iter().find(|known| known.id == tool)?;
        let id = tool.id.clone();
        let switch =
            Switch::new(SharedString::from(format!("switch-{place}-{id}"))).checked(tool.on).disabled(self.send.is_none());
        Some(switch.on_click(cx.listener(move |this, on: &bool, _, _| {
            let call = Call::Switch { scope: Scope::Usual, tool: id.clone(), on: Some(*on) };
            this.call(call, Pending::Nothing);
        })))
    }

    fn project(&self, id: &str) -> Option<&ProjectInfo> {
        self.projects().iter().find(|project| project.id == id)
    }
}
