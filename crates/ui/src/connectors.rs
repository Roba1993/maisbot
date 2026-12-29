//! The page for tools beyond the VM: MCP servers that the hub offers to agents.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Editor, EditorState, Input, InputState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{AskWhen, Call, Connector, ConnectorTarget, LogLine, Reply, Role, ToolInfo, WEB};

use crate::{
    access::ago,
    app::{Maisbot, Pending},
    look::scaled,
};

const ASK: [(AskWhen, &str); 3] =
    [(AskWhen::Changes, "ask_changes"), (AskWhen::Always, "ask_always"), (AskWhen::Never, "ask_never")];

#[derive(Default)]
pub struct ConnectorsView {
    pub list: Option<Vec<Connector>>,
    edit: Option<Edit>,
}

struct Edit {
    connector: Connector,
    name: Entity<InputState>,
    target: Entity<InputState>,
    secret: Entity<InputState>,
    /// Source of a plugin.
    source: Option<Entity<EditorState>>,
    log: Vec<LogLine>,
    /// What the server answered when it was tried.
    tools: Option<Vec<ToolInfo>>,
    busy: bool,
    /// The page of a login that has started.
    link: Option<String>,
    /// Deleting needs a second click.
    confirm: bool,
}

/// An answer that belongs to this page.
pub enum Wanted {
    List,
    Saved,
    Deleted,
    Tools(String),
    Log(String),
    Link(String),
    Login(String),
}

impl Maisbot {
    pub fn load_connectors(&mut self) {
        self.call(Call::Connectors, Pending::Connectors(Wanted::List));
    }

    pub fn open_connectors(&mut self) {
        self.connectors.edit = None;
        self.load_connectors();
    }

    fn edit_connector(&mut self, connector: Connector, window: &mut Window, cx: &mut Context<Self>) {
        let target = match &connector.target {
            ConnectorTarget::Http(target) | ConnectorTarget::Command(target) => target.as_str(),
            ConnectorTarget::Hub | ConnectorTarget::Plugin(_) => "",
        };
        let source = match &connector.target {
            ConnectorTarget::Plugin(source) => Some(cx.new(|cx| {
                // ExS looks enough like Rust for its colors.
                EditorState::new(window, cx).language("rust").default_value(source.clone())
            })),
            _ => None,
        };
        let mut input = |text: &str| cx.new(|cx| InputState::new(window, cx).default_value(text.to_owned()));
        let (name, target, secret) = (input(&connector.name), input(target), input(""));
        secret.update(cx, |state, cx| state.set_masked(true, window, cx));
        self.error = None;
        self.connectors.edit = Some(Edit {
            name,
            target,
            secret,
            source,
            log: Vec::new(),
            connector,
            tools: None,
            busy: false,
            link: None,
            confirm: false,
        });
        self.load_log();
        cx.notify();
    }

    /// Asks for the log of the open plugin.
    fn load_log(&mut self) {
        if let Some(edit) = &self.connectors.edit
            && matches!(edit.connector.target, ConnectorTarget::Plugin(_))
            && !edit.connector.id.is_empty()
        {
            let id = edit.connector.id.clone();
            self.call(Call::PluginLog { id: id.clone() }, Pending::Connectors(Wanted::Log(id)));
        }
    }

    fn change_connector(&mut self, change: impl FnOnce(&mut Connector), cx: &mut Context<Self>) {
        if let Some(edit) = &mut self.connectors.edit {
            change(&mut edit.connector);
        }
        cx.notify();
    }

    fn save_connector(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.connectors.edit else { return };
        let read = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        edit.connector.name = read(&edit.name);
        let target = read(&edit.target);
        edit.connector.target = match edit.connector.target {
            ConnectorTarget::Http(_) => ConnectorTarget::Http(target),
            ConnectorTarget::Command(_) => ConnectorTarget::Command(target),
            ConnectorTarget::Hub => ConnectorTarget::Hub,
            ConnectorTarget::Plugin(_) => ConnectorTarget::Plugin(
                edit.source.as_ref().map(|source| source.read(cx).value().to_string()).unwrap_or_default(),
            ),
        };
        let secret = Some(read(&edit.secret)).filter(|secret| !secret.is_empty());
        (edit.busy, edit.tools, edit.link) = (true, None, None);
        let connector = edit.connector.clone();
        self.error = None;
        self.call(Call::SaveConnector { connector, secret }, Pending::Connectors(Wanted::Saved));
        cx.notify();
    }

    /// Opens the login page of the server. The browser may refuse the first time, because the address takes a moment.
    fn log_in_connector(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.connectors.edit else { return };
        cx.notify();
        if let Some(link) = &edit.link {
            return cx.open_url(link);
        }
        (edit.busy, edit.tools) = (true, None);
        let id = edit.connector.id.clone();
        self.error = None;
        self.call(Call::LogInConnector { id: id.clone() }, Pending::Connectors(Wanted::Link(id)));
    }

    fn delete_connector(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.connectors.edit else { return };
        cx.notify();
        if std::mem::replace(&mut edit.confirm, true) {
            edit.busy = true;
            let id = edit.connector.id.clone();
            self.call(Call::DeleteConnector { id }, Pending::Connectors(Wanted::Deleted));
        }
    }

    /// Handles an answer for this page.
    pub fn connectors_answer(&mut self, wanted: Wanted, result: Result<Reply, String>, window: &mut Window, cx: &mut App) {
        let edit = &mut self.connectors.edit;
        match (wanted, result) {
            (Wanted::List, Ok(Reply::Connectors(list))) => self.connectors.list = Some(list),
            (Wanted::Saved, Ok(Reply::Created(id))) => {
                if let Some(edit) = edit {
                    edit.connector.id = id.clone();
                    edit.connector.secret |= !edit.secret.read(cx).value().is_empty();
                    edit.secret.update(cx, |state, cx| state.set_value("", window, cx));
                    // The hub reaches these itself, so the user sees right away whether they work.
                    edit.busy = !matches!(edit.connector.target, ConnectorTarget::Command(_)) && edit.connector.enabled;
                    if edit.busy {
                        self.call(Call::TestConnector { id: id.clone() }, Pending::Connectors(Wanted::Tools(id)));
                    } else {
                        self.connectors.edit = None;
                    }
                }
                self.load_connectors();
            }
            (Wanted::Deleted, Ok(_)) => {
                self.connectors.edit = None;
                self.load_connectors();
            }
            (Wanted::Tools(id), Ok(Reply::Tools(tools))) => {
                if let Some(edit) = edit.as_mut().filter(|edit| edit.connector.id == id) {
                    (edit.busy, edit.tools) = (false, Some(tools));
                }
                self.load_log();
            }
            (Wanted::Link(id), Ok(Reply::Link(link))) => {
                if let Some(edit) = edit.as_mut().filter(|edit| edit.connector.id == id) {
                    cx.open_url(&link);
                    (edit.busy, edit.link) = (false, Some(link));
                    self.call(Call::AwaitLogin { id: id.clone() }, Pending::Connectors(Wanted::Login(id)));
                }
            }
            (Wanted::Login(id), result) => {
                if let Some(edit) = edit.as_mut().filter(|edit| edit.connector.id == id && edit.link.is_some()) {
                    edit.link = None;
                    match result {
                        Ok(_) => {
                            (edit.connector.login, edit.connector.secret, edit.busy) = (true, false, true);
                            self.error = None;
                            self.call(Call::TestConnector { id: id.clone() }, Pending::Connectors(Wanted::Tools(id)));
                        }
                        Err(error) => self.error = Some(self.language.get(&error)),
                    }
                }
                self.load_connectors();
            }
            (Wanted::Log(id), Ok(Reply::PluginLog(lines))) => {
                if let Some(edit) = edit.as_mut().filter(|edit| edit.connector.id == id) {
                    edit.log = lines;
                }
            }
            (_, Err(error)) => {
                if let Some(edit) = edit {
                    (edit.busy, edit.confirm) = (false, false);
                }
                self.error = Some(self.language.get(&error));
            }
            _ => {}
        }
    }

    pub fn render_connectors(&self, page: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        match &self.connectors.edit {
            Some(edit) => self.render_connector(page, edit, cx),
            None => self.render_connector_list(page, cx),
        }
    }

    fn render_connector_list(&self, page: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let list = self.connectors.list.as_deref().unwrap_or_default();
        let rows = list.iter().enumerate().map(|(ix, connector)| {
            let scope = match &connector.project {
                Some(id) => self.projects().iter().find(|project| project.id == *id).map_or("?".into(), |p| p.name.clone()),
                None => text("all_projects").to_string(),
            };
            let kind = match connector.target {
                ConnectorTarget::Http(_) => "MCP",
                ConnectorTarget::Command(_) => "MCP · VM",
                ConnectorTarget::Hub => "Maisbot",
                ConnectorTarget::Plugin(_) => "Plugin",
            };
            let edit = Button::new(("connector", ix)).small().label(text("edit"));
            let known = connector.clone();
            let edit = edit.on_click(cx.listener(move |this, _, window, cx| this.edit_connector(known.clone(), window, cx)));
            h_flex()
                .w_full()
                .gap_2()
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().truncate().child(connector.name.clone()))
                        .child(self.hint(format!("{kind} · {scope}").into(), cx)),
                )
                .child(edit)
                .children(self.usual_switch(&connector.id, cx))
        });
        let rows: Vec<_> = rows.collect();
        let web = h_flex()
            .w_full()
            .gap_2()
            .child(v_flex().flex_1().min_w_0().child(text("web")).child(self.hint(text("web_hint"), cx)))
            .children(self.usual_switch(WEB, cx));
        let add = |id: &'static str, target: ConnectorTarget, cx: &mut Context<Self>| {
            let new = Connector {
                id: String::new(),
                name: if target == ConnectorTarget::Hub { "Maisbot".into() } else { String::new() },
                project: None,
                target,
                ask: AskWhen::Changes,
                enabled: true,
                secret: false,
                login: false,
            };
            let button = Button::new(id).small().label(text(id));
            button.on_click(cx.listener(move |this, _, window, cx| this.edit_connector(new.clone(), window, cx)))
        };
        let buttons = [
            add("add_mcp", ConnectorTarget::Http(String::new()), cx),
            add("add_mcp_vm", ConnectorTarget::Command(String::new()), cx),
            add("add_plugin", ConnectorTarget::Plugin(include_str!("../../../plugins/example.exs").into()), cx),
            add("add_notify", ConnectorTarget::Plugin(include_str!("../../../plugins/notify.exs").into()), cx),
            add("add_issues", ConnectorTarget::Plugin(include_str!("../../../plugins/github_issues.exs").into()), cx),
            add("add_hub", ConnectorTarget::Hub, cx),
        ];
        page.child(
            v_flex()
                .w_full()
                .max_w(scaled(640.))
                .gap_3()
                .child(self.hint(text("connectors_hint"), cx))
                .child(web)
                .children(rows)
                .child(h_flex().gap_2().flex_wrap().children(buttons)),
        )
    }

    fn render_connector(&self, page: Stateful<Div>, edit: &Edit, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let connector = &edit.connector;
        let field = |state: &Entity<InputState>, label: &'static str, hint: Option<&'static str>| {
            v_flex()
                .w_full()
                .gap_1()
                .child(text(label))
                .child(Input::new(state).aria_label(text(label)))
                .children(hint.map(|hint| self.hint(text(hint), cx)))
        };
        let mut fields = vec![field(&edit.name, "name", None)];
        let hint = match (&connector.target, connector.secret) {
            (ConnectorTarget::Hub, _) => None,
            (_, true) => Some("key_kept"),
            (ConnectorTarget::Http(_), _) => Some("key_hint"),
            (ConnectorTarget::Plugin(_), _) => Some("key_hint_plugin"),
            (ConnectorTarget::Command(_), _) => Some("key_hint_vm"),
        };
        match connector.target {
            ConnectorTarget::Http(_) => fields.push(field(&edit.target, "address", None)),
            ConnectorTarget::Command(_) => fields.push(field(&edit.target, "command", Some("command_hint"))),
            ConnectorTarget::Hub => fields.push(self.hint(text("hub_hint"), cx)),
            ConnectorTarget::Plugin(_) => {}
        }
        fields.extend(edit.source.as_ref().map(|source| {
            let editor = Editor::new(source).aria_label(text("source")).w_full().h(scaled(420.));
            v_flex()
                .w_full()
                .gap_1()
                .child(text("source"))
                .child(div().w_full().text_sm().font_family(cx.theme().mono_font_family.clone()).child(editor))
                .child(self.hint(text("source_hint"), cx))
        }));
        fields.extend(hint.map(|hint| field(&edit.secret, "key", Some(hint))));
        if matches!(connector.target, ConnectorTarget::Http(_)) && !connector.id.is_empty() {
            let (label, hint) = match (&edit.link, connector.login) {
                (Some(_), _) => ("open_login", "login_waiting"),
                (None, true) => ("login_again", "login_kept"),
                (None, false) => ("login_browser", "login_hint"),
            };
            let button = Button::new("connector-login").small().disabled(edit.busy).label(text(label));
            let button = button.on_click(cx.listener(|this, _, _, cx| this.log_in_connector(cx)));
            fields.push(
                v_flex()
                    .w_full()
                    .gap_1()
                    .child(text("login_name"))
                    .child(h_flex().child(button))
                    .child(self.hint(text(hint), cx)),
            );
        }
        let choice = |id: (&'static str, usize), on: bool, label: SharedString| Button::new(id).small().selected(on).label(label);
        let mut scopes = vec![
            choice(("scope", 0), connector.project.is_none(), text("all_projects"))
                .on_click(cx.listener(|this, _, _, cx| this.change_connector(|connector| connector.project = None, cx))),
        ];
        for (ix, project) in self.projects().iter().filter(|project| project.role >= Role::Owner).enumerate() {
            let id = project.id.clone();
            let button = choice(("scope", ix + 1), connector.project.as_ref() == Some(&id), project.name.clone().into());
            scopes.push(button.on_click(cx.listener(move |this, _, _, cx| {
                let id = Some(id.clone());
                this.change_connector(|connector| connector.project = id, cx);
            })));
        }
        let ask = ASK.iter().enumerate().map(|(ix, (when, label))| {
            choice(("ask", ix), connector.ask == *when, text(label))
                .on_click(cx.listener(|this, _, _, cx| this.change_connector(|connector| connector.ask = *when, cx)))
        });
        let ask: Vec<_> = ask.collect();
        let state = [(true, "on"), (false, "off")].into_iter().enumerate().map(|(ix, (on, label))| {
            choice(("enabled", ix), connector.enabled == on, text(label))
                .on_click(cx.listener(move |this, _, _, cx| this.change_connector(|connector| connector.enabled = on, cx)))
        });
        let state: Vec<_> = state.collect();
        let row = |label, buttons: Vec<Button>, hint: Option<&'static str>| {
            v_flex()
                .gap_1()
                .child(text(label))
                .child(h_flex().gap_2().flex_wrap().children(buttons))
                .children(hint.map(|hint| self.hint(text(hint), cx)))
        };
        let rows = [
            row("used_in", scopes, None),
            row("ask_before", ask, Some(if connector.ask == AskWhen::Never { "ask_never_hint" } else { "ask_hint" })),
            row("state_name", state, None),
        ];
        let save = Button::new("connector-save").small().primary().disabled(edit.busy).label(text("save"));
        let save = save.on_click(cx.listener(|this, _, _, cx| this.save_connector(cx)));
        let back = Button::new("connector-back").small().label(text("back")).on_click(cx.listener(|this, _, _, cx| {
            (this.connectors.edit, this.error) = (None, None);
            cx.notify();
        }));
        let delete = (!connector.id.is_empty()).then(|| {
            let label = if edit.confirm { "delete_really" } else { "delete" };
            let button = Button::new("connector-delete").small().danger().disabled(edit.busy).label(text(label));
            button.on_click(cx.listener(|this, _, _, cx| this.delete_connector(cx)))
        });
        let tools = edit.tools.as_ref().map(|tools| {
            v_flex()
                .w_full()
                .gap_1()
                .child(format!("{} {}", tools.len(), text(if tools.len() == 1 { "tool_found" } else { "tools_found" })))
                .children(tools.iter().map(|tool| {
                    let asks = if tool.asks { format!(" · {}", text("asks")) } else { String::new() };
                    v_flex()
                        .w_full()
                        .child(div().text_sm().font_family(cx.theme().mono_font_family.clone()).child(tool.name.clone()))
                        .child(self.hint(format!("{}{asks}", tool.description).into(), cx))
                }))
        });
        let log = (edit.source.is_some() && !connector.id.is_empty()).then(|| {
            let reload = Button::new("log-reload").xsmall().label(text("reload"));
            let reload = reload.on_click(cx.listener(|this, _, _, _| this.load_log()));
            let lines = edit.log.iter().rev().map(|line| {
                v_flex()
                    .w_full()
                    .child(self.hint(ago(line.at, self.language), cx))
                    .child(div().text_sm().font_family(cx.theme().mono_font_family.clone()).child(line.text.clone()))
            });
            v_flex()
                .w_full()
                .gap_1()
                .child(h_flex().gap_2().child(text("log")).child(reload))
                .when(edit.log.is_empty(), |log| log.child(self.hint(text("log_empty"), cx)))
                .children(lines)
        });
        let width = if edit.source.is_some() { 960. } else { 640. };
        page.child(
            v_flex()
                .w_full()
                .max_w(scaled(width))
                .gap_4()
                .children(fields)
                .children(rows)
                .child(h_flex().gap_2().child(save).child(back).child(div().flex_1()).children(delete))
                .when(edit.busy, |page| page.child(self.hint(text("trying"), cx)))
                .children(tools)
                .children(log),
        )
    }
}
