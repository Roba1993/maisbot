//! What goes on running in the VM of the session: to start, look at and stop.
use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Call, Reply, Service, Services};

use crate::{
    app::{Maisbot, Pending},
    look::scaled,
    panels::length,
};

const PAUSE: Duration = Duration::from_secs(3);

pub struct ServicesView {
    /// The session with its services, once they are known.
    seen: Option<(String, Services)>,
    name: Entity<InputState>,
    command: Entity<InputState>,
    /// The open output with the name of its service.
    log: Option<(String, SharedString)>,
    scroll: ScrollHandle,
    /// The service that is about to start or stop.
    busy: Option<String>,
}

/// An answer that belongs to this page.
pub enum Wanted {
    List(String),
    Log(String),
    /// Something was started; the fields for it are empty again.
    Started,
    Stopped,
}

impl ServicesView {
    pub fn new(window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx));
        let command = cx.new(|cx| InputState::new(window, cx));
        cx.subscribe_in(&command, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.start_new_service(cx);
            }
        })
        .detach();
        Self { seen: None, name, command, log: None, scroll: ScrollHandle::new(), busy: None }
    }
}

/// A name for a command that nobody named: its first word without the folder.
fn short(command: &str) -> String {
    let word = command.split_whitespace().next().unwrap_or_default().rsplit('/').next().unwrap_or_default();
    let name: String = word.chars().filter(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | '.')).take(40).collect();
    let name = name.trim_start_matches(|c: char| !c.is_alphanumeric());
    if name.is_empty() { "service".into() } else { name.into() }
}

impl Maisbot {
    /// Asks again and again while somebody can see the list.
    pub fn watch_services(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            while this.update(cx, |this, _| this.ask_services()).is_ok() {
                cx.background_executor().timer(PAUSE).await;
            }
        })
    }

    pub fn ask_services(&mut self) {
        if !self.shows_services() || self.waits(|pending| matches!(pending, Pending::Services(Wanted::List(_) | Wanted::Log(_))))
        {
            return;
        }
        // The answer was lost with the connection.
        if !self.waits(|pending| matches!(pending, Pending::Services(_))) {
            self.services.busy = None;
        }
        let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()) else { return };
        if self.services.seen.as_ref().is_some_and(|(known, _)| *known != session) {
            (self.services.seen, self.services.log, self.services.busy) = (None, None, None);
        }
        self.call(Call::Services { session: session.clone() }, Pending::Services(Wanted::List(session.clone())));
        if let Some((name, _)) = &self.services.log {
            let name = name.clone();
            self.call(Call::ServiceLog { session, name: name.clone() }, Pending::Services(Wanted::Log(name)));
        }
    }

    pub fn services_answer(
        &mut self,
        wanted: Wanted,
        result: Result<Reply, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match (wanted, result) {
            (Wanted::List(session), Ok(Reply::Services(services))) => self.services.seen = Some((session, services)),
            (Wanted::Log(name), Ok(Reply::ServiceLog(text))) => {
                if let Some((open, old)) = &mut self.services.log
                    && *open == name
                    && *old != text
                {
                    *old = text.into();
                    self.services.scroll.scroll_to_bottom();
                }
            }
            // The next question tells more.
            (Wanted::List(_) | Wanted::Log(_), _) => {}
            (wanted, result) => {
                self.services.busy = None;
                match result {
                    Ok(_) if matches!(wanted, Wanted::Started) => {
                        for input in [&self.services.name, &self.services.command] {
                            input.update(cx, |state, cx| state.set_value("", window, cx));
                        }
                    }
                    Ok(_) => {}
                    Err(error) => self.error = Some(self.language.get(&error)),
                }
                self.ask_services();
            }
        }
    }

    fn start_service(&mut self, name: String, command: String, folder: Option<String>, wanted: Wanted, cx: &mut Context<Self>) {
        let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()) else { return };
        if self.services.busy.is_some() || !self.may_edit() {
            return;
        }
        self.error = None;
        self.services.busy = Some(name.clone());
        self.call(Call::StartService { session, name, command, folder }, Pending::Services(wanted));
        cx.notify();
    }

    fn start_new_service(&mut self, cx: &mut Context<Self>) {
        let read = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        let (name, command) = (read(&self.services.name), read(&self.services.command));
        if !command.is_empty() {
            let name = if name.is_empty() { short(&command) } else { name };
            self.start_service(name, command, None, Wanted::Started, cx);
        }
    }

    fn stop_service(&mut self, name: String, forget: bool, cx: &mut Context<Self>) {
        let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()) else { return };
        if self.services.busy.is_some() {
            return;
        }
        if forget && self.services.log.as_ref().is_some_and(|(open, _)| *open == name) {
            self.services.log = None;
        }
        self.error = None;
        self.services.busy = Some(name.clone());
        self.call(Call::StopService { session, name, forget }, Pending::Services(Wanted::Stopped));
        cx.notify();
    }

    fn service_state(&self, service: &Service) -> SharedString {
        let text = |key| self.language.get(key);
        match service {
            Service { runs: true, started: 0, .. } => text("runs"),
            Service { runs: true, started, .. } => {
                format!("{} {}", text("running_for"), length((crate::platform::now() - started) / 60_000)).into()
            }
            Service { stopped: true, .. } => text("service_stopped"),
            Service { code: Some(0), .. } | Service { code: None, .. } => text("service_ended"),
            Service { code: Some(code), .. } => format!("{} {code}", text("service_failed")).into(),
        }
    }

    fn render_service(&self, ix: usize, service: &Service, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let theme = cx.theme();
        let failed = !service.runs && !service.stopped && service.code.is_some_and(|code| code != 0);
        let color = if service.runs {
            theme.success
        } else if failed {
            theme.danger
        } else {
            theme.muted_foreground
        };
        let (muted, border, mono) = (theme.muted_foreground, theme.border, theme.mono_font_family.clone());
        // A server that was started some other way has no output here and cannot start again.
        let foreign = service.name.starts_with('#');
        let busy = self.services.busy.is_some();
        let open = self.services.log.as_ref().filter(|(name, _)| *name == service.name);
        let title = if foreign { text("other_server") } else { service.name.clone().into() };
        let ports = service.ports.iter().filter(|_| self.may_edit()).map(|port| {
            let port = *port;
            let button = Button::new(("service-port", usize::from(port))).small().label(format!("{} {port}", text("open_port")));
            button.on_click(cx.listener(move |this, _, _, cx| this.open_preview(port, "/", cx)))
        });
        let ports: Vec<_> = ports.collect();
        let output = (!foreign).then(|| {
            let name = service.name.clone();
            let button = Button::new(("service-log", ix)).small().ghost().label(text("output")).selected(open.is_some());
            button.on_click(cx.listener(move |this, _, _, cx| {
                let shown = this.services.log.as_ref().is_some_and(|(open, _)| *open == name);
                this.services.log = (!shown).then(|| (name.clone(), SharedString::default()));
                this.ask_services();
                cx.notify();
            }))
        });
        let change = self.may_edit().then(|| {
            let one = service.clone();
            let label = text(if service.runs { "stop" } else { "start" });
            let button = Button::new(("service-change", ix)).small().label(label).disabled(busy);
            button.on_click(cx.listener(move |this, _, _, cx| {
                let one = one.clone();
                if one.runs {
                    this.stop_service(one.name, false, cx);
                } else {
                    this.start_service(one.name, one.command, Some(one.folder), Wanted::Stopped, cx);
                }
            }))
        });
        let forget = (self.may_edit() && !service.runs).then(|| {
            let name = service.name.clone();
            let button = Button::new(("service-forget", ix)).small().ghost().label(text("delete")).disabled(busy);
            button.on_click(cx.listener(move |this, _, _, cx| this.stop_service(name.clone(), true, cx)))
        });
        let head = h_flex()
            .gap_2()
            .flex_wrap()
            .child(div().flex_none().size_2().rounded_full().bg(color))
            .child(div().font_weight(FontWeight::BOLD).child(title))
            .child(div().text_sm().text_color(if failed { color } else { muted }).child(self.service_state(service)))
            .child(div().flex_1())
            .children(ports)
            .children(output)
            .children(change)
            .children(forget);
        let command = div().text_xs().font_family(mono.clone()).text_color(muted).child(service.command.clone());
        let log = open.map(|(_, log)| {
            let log = if log.is_empty() { text("no_output") } else { log.trim_end().to_owned().into() };
            let back = cx.theme().muted;
            let page = div().id(("service-text", ix)).w_full().max_h(scaled(320.)).overflow_y_scroll();
            page.track_scroll(&self.services.scroll).p_2().rounded_md().bg(back).text_xs().font_family(mono).child(log)
        });
        v_flex().w_full().gap_1().p_3().border_1().border_color(border).rounded_md().child(head).child(command).children(log)
    }

    pub fn render_services(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let page = v_flex().id("services").size_full().p_4().items_start().overflow_y_scroll();
        let form = self.may_edit().then(|| {
            let start = Button::new("service-start").primary().label(text("start")).loading(self.services.busy.is_some());
            let start = start.on_click(cx.listener(|this, _, _, cx| this.start_new_service(cx)));
            let field = |name, width: f32, input: &Entity<InputState>| {
                let label = div().text_xs().text_color(cx.theme().muted_foreground).child(text(name));
                v_flex().gap_1().flex_grow_1().min_w(scaled(width)).child(label).child(Input::new(input))
            };
            h_flex()
                .w_full()
                .gap_2()
                .items_end()
                .flex_wrap()
                .child(field("command", 260., &self.services.command))
                .child(field("name_optional", 160., &self.services.name).flex_grow_0())
                .child(start)
        });
        let session = self.chat.as_ref().map(|chat| &chat.session);
        let seen = self.services.seen.as_ref().filter(|(known, _)| Some(known) == session).map(|(_, services)| services);
        let hint = match seen {
            None => text("loading"),
            Some(services) if services.all.is_empty() => text("no_services"),
            Some(Services { machine: false, .. }) => text("machine_off"),
            Some(_) => text("services_hint"),
        };
        let all = seen.map(|services| &services.all[..]).unwrap_or_default();
        let rows: Vec<_> = all.iter().enumerate().map(|(ix, service)| self.render_service(ix, service, cx)).collect();
        page.child(v_flex().w_full().max_w(scaled(900.)).gap_3().children(form).child(self.hint(hint, cx)).children(rows))
    }
}

#[cfg(test)]
mod tests {
    use super::short;

    #[test]
    fn commands_get_a_name() {
        assert_eq!(short("npm run dev"), "npm");
        assert_eq!(short("./target/debug/server --port 1"), "server");
        assert_eq!(short("  "), "service");
    }
}
