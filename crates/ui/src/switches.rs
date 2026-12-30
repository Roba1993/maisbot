//! Switches the web and the tools of the user on and off: as usual, for a project or for a session.
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Call, MEMORY, ProjectInfo, Role, Scope, Tool, WEB};

use crate::{
    app::{Maisbot, Pending},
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

    /// Lets the user choose what the AI may use. Only who owns the project can do that.
    pub fn tools_button(&self, whose: Whose, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let sessions = &self.overview().sessions;
        let (project, chosen) = match &whose {
            Whose::Next(Start::Chat) => (self.projects().iter().find(|project| project.chats), Some(&self.start_tools)),
            Whose::Next(Start::Session(id)) => (Some(self.project(id)?), Some(&self.start_tools)),
            Whose::Session(id) => {
                let session = sessions.iter().find(|session| session.id == *id)?;
                (Some(self.project(&session.project)?), Some(&session.tools))
            }
            Whose::Project(id) => (Some(self.project(id)?), None),
        };
        if project.is_some_and(|project| project.role < Role::Owner) {
            return None;
        }
        // The first chat of a user makes the project for chats, which has nothing of its own yet.
        let state = |tool: &Tool| match project {
            Some(project) => (tool.fits(project), tool.is_on(project, chosen)),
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
        let tools: Vec<(String, SharedString, bool, bool)> = tools.collect();
        let manage = self.language.get("tools_manage");
        let maisbot = cx.entity().downgrade();
        let button = Button::new("tools").small().ghost().label(self.language.get("connectors")).dropdown_caret(true);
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

    /// The usual state of a tool, for the settings.
    pub fn usual_switch(&self, tool: &str, cx: &mut Context<Self>) -> Option<Switch> {
        let tool = self.overview().tools.iter().find(|known| known.id == tool)?;
        let id = tool.id.clone();
        let switch = Switch::new(SharedString::from(format!("switch-{id}"))).checked(tool.on).disabled(self.send.is_none());
        Some(switch.on_click(cx.listener(move |this, on: &bool, _, _| {
            let call = Call::Switch { scope: Scope::Usual, tool: id.clone(), on: Some(*on) };
            this.call(call, Pending::Nothing);
        })))
    }

    fn project(&self, id: &str) -> Option<&ProjectInfo> {
        self.projects().iter().find(|project| project.id == id)
    }
}
