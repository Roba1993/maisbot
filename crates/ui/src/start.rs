//! The page for a new chat or a new session. The first message goes along with it.
use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::Button,
    h_flex,
    input::Input,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Call, NewSession, title_of};

use crate::{
    app::{Maisbot, Pending},
    look::scaled,
    panels::Kind,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Start {
    /// Belongs to no project and needs no device.
    Chat,
    /// In this project.
    Session(String),
}

impl Maisbot {
    /// What the page on the screen starts, if it is one for that.
    pub fn starting(&self) -> Option<Start> {
        if self.panel.is_some() || self.picker.is_some() {
            return None;
        }
        self.start.clone().or_else(|| self.chat.is_none().then_some(Start::Chat))
    }

    pub fn prepare(&mut self, start: Start, window: &mut Window, cx: &mut Context<Self>) {
        self.speech.keep();
        let name = matches!(start, Start::Session(_));
        if let Start::Session(project) = &start {
            self.unfolded.insert(project.clone());
        }
        (self.start, self.device) = (Some(start), None);
        self.start_tools.clear();
        (self.menu, self.picker, self.panel, self.error) = (false, None, None, None);
        self.name.update(cx, |state, cx| {
            state.set_value("", window, cx);
            if name {
                state.focus(window, cx);
            }
        });
        if !name {
            self.message.update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    /// Creates the session. The message stays in its field until the hub has answered.
    pub fn start_session(&mut self, cx: &mut Context<Self>) {
        let Some(start) = self.starting().filter(|_| !self.creating && self.send.is_some()) else { return };
        let message = self.message.read(cx).value().trim().to_owned();
        let with_files = !self.pictures.is_empty();
        if !self.pictures.is_ready() || (with_files || !message.is_empty()) && self.chosen_ai().is_none() {
            return;
        }
        let (project, name, device) = match start {
            Start::Chat => (None, String::new(), None),
            Start::Session(project) => {
                let device = self.device.clone().filter(|_| self.has_machine(&project));
                (Some(project), self.name.read(cx).value().trim().to_owned(), device)
            }
        };
        let title = if name.is_empty() { title_of(&message) } else { name };
        let title = if title.is_empty() && with_files {
            let name = self.pictures.papers.first_name().map(title_of);
            name.unwrap_or_else(|| self.language.get("picture").to_string())
        } else {
            title
        };
        if title.is_empty() {
            self.error = project.map(|_| self.language.get("start_empty"));
            return cx.notify();
        }
        (self.creating, self.error) = (true, None);
        self.call(
            Call::CreateSession(NewSession { project, title, device, tools: self.start_tools.clone() }),
            Pending::Start { message },
        );
        cx.notify();
    }

    pub fn started(&mut self, session: String, message: String, window: &mut Window, cx: &mut Context<Self>) {
        (self.creating, self.start) = (false, None);
        self.start_tools.clear();
        self.open(session, window, cx);
        if !message.is_empty() || !self.pictures.is_empty() {
            self.message.update(cx, |state, cx| state.set_value("", window, cx));
            self.ask(message, cx);
        }
        self.message.update(cx, |state, cx| state.focus(window, cx));
    }

    /// Lets the user choose a device. Without `auto` it must be a certain one.
    pub fn device_menu(
        &self,
        id: &'static str,
        chosen: Option<String>,
        auto: bool,
        choose: fn(&mut Self, Option<String>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let usual = self.language.get("device_auto");
        let devices = self.overview().devices.iter().map(|device| {
            let offline = if device.online { String::new() } else { format!(" ({})", self.language.get("offline")) };
            (Some(device.id.clone()), SharedString::from(format!("{}{offline}", device.name)))
        });
        let all: Vec<_> = auto.then(|| (None, usual.clone())).into_iter().chain(devices).collect();
        let name = all.iter().find(|(id, _)| *id == chosen).map_or(usual, |(_, name)| name.clone());
        let maisbot = cx.entity().downgrade();
        Button::new(id).small().label(name).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            all.iter().fold(menu, |menu, (id, name)| {
                let (maisbot, id, checked) = (maisbot.clone(), id.clone(), *id == chosen);
                menu.item(PopupMenuItem::new(name.clone()).checked(checked).on_click(move |_, _, cx| {
                    _ = maisbot.update(cx, |this, cx| {
                        choose(this, id.clone());
                        cx.notify();
                    });
                }))
            })
        })
    }

    pub fn render_start(&self, start: &Start, cx: &mut Context<Self>) -> AnyElement {
        let text = |key| self.language.get(key);
        let page = v_flex().id("start").size_full().p_4().overflow_y_scroll();
        let field = div().w_full().border_1().border_color(cx.theme().border).rounded_md().overflow_hidden();
        let Start::Session(id) = start else {
            let form = v_flex()
                .w_full()
                .max_w(scaled(680.))
                .gap_3()
                .child(h_flex().justify_center().child(crate::newyear::mascot(cx)))
                .child(div().text_xl().text_center().child(text("chat_title")))
                .child(field.child(self.render_composer(None, true, cx)))
                .child(self.hint(text("chat_hint"), cx).text_center());
            return page.items_center().justify_center().child(form).into_any_element();
        };
        let project = self.projects().iter().find(|project| project.id == *id);
        let name = project.map(|project| project.name.clone()).unwrap_or_default();
        let section = |title| v_flex().w_full().gap_1().items_start().child(text(title));
        let device = self.has_machine(id).then(|| {
            let menu = self.device_menu("session-device", self.device.clone(), true, |this, id| this.device = id, cx);
            section("device").child(menu).child(self.hint(text("device_hint"), cx))
        });
        let id = id.clone();
        let settings = Button::new("start-project").small().label(text("project_settings"));
        let settings =
            settings.on_click(cx.listener(move |this, _, window, cx| this.open_panel(Kind::Project(id.clone()), window, cx)));
        let input = Input::new(&self.name).aria_label(text("session_name"));
        let form = v_flex()
            .w_full()
            .max_w(scaled(680.))
            .gap_5()
            .items_start()
            .child(h_flex().w_full().gap_2().text_lg().child(text("new_session")).child(self.hint(name.into(), cx).truncate()))
            .child(
                section("name")
                    .child(div().w(scaled(320.)).max_w_full().child(input))
                    .child(self.hint(text("session_name_hint"), cx)),
            )
            .children(device)
            .child(section("ai_and_model").children(self.model_button(cx)))
            .child(section("first_task").child(field.child(self.render_composer(None, false, cx))))
            .child(section("files_and_network").child(self.hint(text("project_wide"), cx)).child(settings));
        page.items_start().child(form).into_any_element()
    }
}
