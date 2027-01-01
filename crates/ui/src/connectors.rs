//! The page for tools beyond the VM: MCP servers that the hub offers to agents.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    clipboard::Clipboard,
    h_flex,
    input::{Editor, EditorState, Input, InputState, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{
    AskWhen, Call, Connector, ConnectorTarget, LogLine, Reply, Role, Server, ServerCheck, ServerRun, ServerSecrets, ServerState,
    Sudo, ToolInfo, WEB,
};

use crate::{
    access::ago,
    app::{Maisbot, Pending},
    look::scaled,
};

const ASK: [(AskWhen, &str); 3] =
    [(AskWhen::Changes, "ask_changes"), (AskWhen::Always, "ask_always"), (AskWhen::Never, "ask_never")];

/// What the hub says if a pasted key needs its passphrase.
const LOCKED: &str = "the key has a passphrase; enter it too";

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
    /// Only for servers: a private key with its passphrase, and a password for `sudo`.
    key: Entity<TextareaState>,
    passphrase: Entity<InputState>,
    sudo: Entity<InputState>,
    /// The pasted key has a passphrase.
    locked: bool,
    /// Replacing a stored key needs a second click.
    replace: bool,
    /// Source of a plugin.
    source: Option<Entity<EditorState>>,
    log: Vec<LogLine>,
    /// What ran on a server, and what the hub found there.
    runs: Vec<ServerRun>,
    check: Option<ServerCheck>,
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
    Server(String),
    Runs(String),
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
            ConnectorTarget::Server(server) => server.address.as_str(),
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
        let (passphrase, sudo) = (input(""), input(""));
        for hidden in [&secret, &passphrase, &sudo] {
            hidden.update(cx, |state, cx| state.set_masked(true, window, cx));
        }
        let key = cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 8));
        self.error = None;
        self.connectors.edit = Some(Edit {
            name,
            target,
            secret,
            key,
            passphrase,
            sudo,
            locked: false,
            replace: false,
            source,
            log: Vec::new(),
            runs: Vec::new(),
            check: None,
            connector,
            tools: None,
            busy: false,
            link: None,
            confirm: false,
        });
        self.load_log();
        self.check_server();
        cx.notify();
    }

    /// Looks whether the hub can work on the open server.
    fn check_server(&mut self) {
        if let Some(edit) = &mut self.connectors.edit
            && matches!(edit.connector.target, ConnectorTarget::Server(_))
            && !edit.connector.id.is_empty()
        {
            (edit.busy, edit.check) = (true, None);
            let id = edit.connector.id.clone();
            self.call(Call::CheckServer { id: id.clone() }, Pending::Connectors(Wanted::Server(id)));
        }
    }

    /// Whether the open server has another address or login than the stored one.
    fn server_changed(&self, cx: &App) -> bool {
        let Some(edit) = &self.connectors.edit else { return false };
        let (ConnectorTarget::Server(server), Some(stored)) = (&edit.connector.target, self.stored_server()) else {
            return false;
        };
        let typed = if server.password { edit.secret.read(cx).value() } else { edit.key.read(cx).value() };
        server.password != stored.password
            || self.sudo(server, cx) != stored.sudo
            || !typed.is_empty()
            || !edit.sudo.read(cx).value().is_empty()
            || edit.target.read(cx).value().trim() != stored.address
    }

    /// The open server as the hub has it.
    fn stored_server(&self) -> Option<&Server> {
        let id = &self.connectors.edit.as_ref()?.connector.id;
        match &self.connectors.list.iter().flatten().find(|stored| stored.id == *id)?.target {
            ConnectorTarget::Server(server) => Some(server),
            _ => None,
        }
    }

    /// Where the password for `sudo` comes from, as the form stands.
    fn sudo(&self, server: &Server, cx: &App) -> Sudo {
        let typed = self.connectors.edit.as_ref().is_some_and(|edit| !edit.sudo.read(cx).value().trim().is_empty());
        let kept = self.stored_server().is_some_and(|stored| stored.sudo == Sudo::Own);
        match server.sudo {
            Sudo::Login if server.password => Sudo::Login,
            _ if typed => Sudo::Own,
            Sudo::Own if kept => Sudo::Own,
            _ => Sudo::None,
        }
    }

    fn change_server(&mut self, change: impl FnOnce(&mut Server), cx: &mut Context<Self>) {
        self.change_connector(
            |connector| {
                if let ConnectorTarget::Server(server) = &mut connector.target {
                    change(server);
                }
            },
            cx,
        );
    }

    /// The user says that the key belongs to the server.
    fn trust_server(&mut self, cx: &mut Context<Self>) {
        if let Some(edit) = &mut self.connectors.edit
            && let (ConnectorTarget::Server(server), Some(check)) = (&mut edit.connector.target, &edit.check)
        {
            server.known = Some(check.shown.clone());
            self.save_connector(cx);
        }
    }

    /// Asks for the log of the open plugin or server.
    fn load_log(&mut self) {
        if let Some(edit) = &self.connectors.edit
            && matches!(edit.connector.target, ConnectorTarget::Server(_))
            && !edit.connector.id.is_empty()
        {
            let id = edit.connector.id.clone();
            self.call(Call::ServerLog { id: id.clone() }, Pending::Connectors(Wanted::Runs(id)));
        } else if let Some(edit) = &self.connectors.edit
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
        self.store_connector(false, cx);
    }

    /// With `new_key`, the hub makes a key for the server.
    fn store_connector(&mut self, new_key: bool, cx: &mut Context<Self>) {
        let sudo = match self.connectors.edit.as_ref().map(|edit| &edit.connector.target) {
            Some(ConnectorTarget::Server(server)) => self.sudo(server, cx),
            _ => Sudo::None,
        };
        let Some(edit) = &mut self.connectors.edit else { return };
        let read = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        edit.connector.name = read(&edit.name);
        let target = read(&edit.target);
        edit.connector.target = match &edit.connector.target {
            ConnectorTarget::Server(server) => ConnectorTarget::Server(Server { address: target, sudo, ..server.clone() }),
            ConnectorTarget::Http(_) => ConnectorTarget::Http(target),
            ConnectorTarget::Command(_) => ConnectorTarget::Command(target),
            ConnectorTarget::Hub => ConnectorTarget::Hub,
            ConnectorTarget::Plugin(_) => ConnectorTarget::Plugin(
                edit.source.as_ref().map(|source| source.read(cx).value().to_string()).unwrap_or_default(),
            ),
        };
        let filled = |text: String| Some(text).filter(|text| !text.is_empty());
        let by_key = matches!(&edit.connector.target, ConnectorTarget::Server(server) if !server.password);
        let secret = match by_key {
            true if new_key => None,
            true => filled(edit.key.read(cx).value().trim().to_owned()),
            false => filled(read(&edit.secret)),
        };
        let server = ServerSecrets {
            sudo: filled(read(&edit.sudo)).filter(|_| sudo == Sudo::Own),
            passphrase: filled(edit.passphrase.read(cx).value().to_string()).filter(|_| by_key),
            new_key,
        };
        edit.replace = false;
        (edit.busy, edit.tools, edit.link, edit.check) = (true, None, None, None);
        let connector = edit.connector.clone();
        self.error = None;
        self.call(Call::SaveConnector { connector, secret, server }, Pending::Connectors(Wanted::Saved));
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
            (Wanted::List, Ok(Reply::Connectors(list))) => {
                // The hub makes the key of a server, and forgets what was confirmed if the address is another one.
                if let Some(edit) = edit
                    && let ConnectorTarget::Server(server) = &mut edit.connector.target
                    && let Some(ConnectorTarget::Server(stored)) =
                        list.iter().find(|stored| stored.id == edit.connector.id).map(|stored| &stored.target)
                {
                    // Another way to log in may be chosen that is not saved yet.
                    if (server.password, server.sudo) == (stored.password, stored.sudo) {
                        server.clone_from(stored);
                    }
                }
                self.connectors.list = Some(list);
            }
            (Wanted::Saved, Ok(Reply::Created(id))) => {
                if let Some(edit) = edit {
                    edit.connector.id = id.clone();
                    edit.connector.secret |= !edit.secret.read(cx).value().is_empty();
                    for typed in [&edit.secret, &edit.passphrase, &edit.sudo] {
                        typed.update(cx, |state, cx| state.set_value("", window, cx));
                    }
                    edit.key.update(cx, |state, cx| state.set_value("", window, cx));
                    edit.locked = false;
                    // The hub reaches these itself, so the user sees right away whether they work.
                    edit.busy = !matches!(edit.connector.target, ConnectorTarget::Command(_)) && edit.connector.enabled;
                    if matches!(edit.connector.target, ConnectorTarget::Server(_)) {
                        self.check_server();
                    } else if edit.busy {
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
            (Wanted::Server(id), Ok(Reply::Server(check))) => {
                if let Some(edit) = edit.as_mut().filter(|edit| edit.connector.id == id) {
                    (edit.busy, edit.check) = (false, Some(check));
                }
            }
            (Wanted::Runs(id), Ok(Reply::ServerLog(runs))) => {
                if let Some(edit) = edit.as_mut().filter(|edit| edit.connector.id == id) {
                    edit.runs = runs;
                }
            }
            (Wanted::Log(id), Ok(Reply::PluginLog(lines))) => {
                if let Some(edit) = edit.as_mut().filter(|edit| edit.connector.id == id) {
                    edit.log = lines;
                }
            }
            (_, Err(error)) => {
                if let Some(edit) = edit {
                    (edit.busy, edit.confirm) = (false, false);
                    edit.locked |= error == LOCKED;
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
            let kind = match &connector.target {
                ConnectorTarget::Http(_) => "MCP",
                ConnectorTarget::Command(_) => "MCP · VM",
                ConnectorTarget::Hub => "Maisbot",
                ConnectorTarget::Plugin(_) => "Plugin",
                ConnectorTarget::Server(_) => "SSH",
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
                // Nobody can tell from a command whether it only reads.
                ask: if matches!(target, ConnectorTarget::Server(_)) { AskWhen::Always } else { AskWhen::Changes },
                target,
                enabled: true,
                secret: false,
                login: false,
            };
            let button = Button::new(id).small().label(text(id));
            button.on_click(cx.listener(move |this, _, window, cx| this.edit_connector(new.clone(), window, cx)))
        };
        let buttons = [
            add("add_server", ConnectorTarget::Server(Server { password: true, ..Default::default() }), cx),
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
                .children(self.render_search(cx))
                .children(rows)
                .child(h_flex().gap_2().flex_wrap().children(buttons)),
        )
    }

    fn render_connector(&self, page: Stateful<Div>, edit: &Edit, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let connector = &edit.connector;
        let steps = match &connector.target {
            ConnectorTarget::Server(server) => self.render_server(edit, server, cx),
            _ => Vec::new(),
        };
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
            (ConnectorTarget::Hub | ConnectorTarget::Server(_), _) => None,
            (_, true) => Some("key_kept"),
            (ConnectorTarget::Http(_), _) => Some("key_hint"),
            (ConnectorTarget::Plugin(_), _) => Some("key_hint_plugin"),
            (ConnectorTarget::Command(_), _) => Some("key_hint_vm"),
        };
        match &connector.target {
            ConnectorTarget::Server(_) => {
                fields.push(field(&edit.target, "address", Some("server_hint")));
                fields.extend(steps);
            }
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
        let server = matches!(connector.target, ConnectorTarget::Server(_));
        let ask =
            ASK.iter().enumerate().filter(|(_, (when, _))| !server || *when != AskWhen::Changes).map(|(ix, (when, label))| {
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
            row(
                "ask_before",
                ask,
                Some(match connector.ask {
                    AskWhen::Never if server => "ask_never_hint_server",
                    AskWhen::Never => "ask_never_hint",
                    _ if server => "ask_hint_server",
                    _ => "ask_hint",
                }),
            ),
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
        let runs = (server && !connector.id.is_empty()).then(|| {
            let reload = Button::new("runs-reload").xsmall().label(text("reload"));
            let reload = reload.on_click(cx.listener(|this, _, _, _| this.load_log()));
            let lines = edit.runs.iter().map(|run| {
                let end = run.code.map_or(text("run_unknown"), |code| format!("{} {code}", text("run_code")).into());
                let session = run.session.clone().map_or(text("run_deleted"), Into::into);
                v_flex()
                    .w_full()
                    .child(self.hint(format!("{} · {end} · {session}", ago(run.at, self.language)).into(), cx))
                    .child(div().text_sm().font_family(cx.theme().mono_font_family.clone()).child(run.command.clone()))
            });
            v_flex()
                .w_full()
                .gap_1()
                .child(h_flex().gap_2().child(text("log")).child(reload))
                .when(edit.runs.is_empty(), |log| log.child(self.hint(text("log_empty"), cx)))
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
                .children(log)
                .children(runs),
        )
    }

    /// How far the connection to a server is, and what the user has to do next.
    fn render_server(&self, edit: &Edit, server: &Server, cx: &mut Context<Self>) -> Vec<Div> {
        let text = |key| self.language.get(key);
        let part = || v_flex().w_full().gap_1();
        let mono = |line: String| div().w_full().text_sm().font_family(cx.theme().mono_font_family.clone()).child(line);
        let way = |ix: usize, password: bool, label| {
            let button = Button::new(("server-login", ix)).small().selected(server.password == password).label(text(label));
            button.on_click(cx.listener(move |this, _, _, cx| {
                // What was found belongs to the other way.
                if let Some(edit) = &mut this.connectors.edit {
                    edit.check = None;
                }
                let stored = this.stored_server().map(|stored| (stored.password, stored.sudo));
                let sudo = match stored {
                    Some((before, sudo)) if before == password || sudo == Sudo::Own => sudo,
                    _ if password => Sudo::Login,
                    _ => Sudo::None,
                };
                this.change_server(|server| (server.password, server.sudo) = (password, sudo), cx);
            }))
        };
        let ways = h_flex().gap_2().child(way(0, true, "server_password")).child(way(1, false, "server_by_key"));
        let hint = if server.password { "server_password_hint" } else { "server_by_key_hint" };
        let mut parts = vec![part().child(text("server_login")).child(ways).child(self.hint(text(hint), cx))];
        let stored = self.stored_server();
        let same_way = stored.is_some_and(|stored| stored.password == server.password);
        let own_sudo = stored.is_some_and(|stored| stored.sudo == Sudo::Own) && server.sudo == Sudo::Own;
        if server.password {
            parts.push(
                part()
                    .child(text("server_password"))
                    .child(Input::new(&edit.secret).aria_label(text("server_password")))
                    .children(same_way.then(|| self.hint(text("server_password_kept"), cx))),
            );
            let same = Checkbox::new("server-sudo-same").checked(server.sudo == Sudo::Login).label(text("server_sudo_same"));
            let same = same.on_click(cx.listener(|this, on: &bool, _, cx| {
                let kept = this.stored_server().is_some_and(|stored| stored.sudo == Sudo::Own);
                let sudo = if *on {
                    Sudo::Login
                } else if kept {
                    Sudo::Own
                } else {
                    Sudo::None
                };
                this.change_server(|server| server.sudo = sudo, cx);
            }));
            let hint = (server.sudo == Sudo::Login).then(|| self.hint(text("server_sudo_same_hint"), cx));
            parts.push(part().child(same).children(hint));
        } else {
            let label = if edit.replace { "server_key_make_really" } else { "server_key_make" };
            let make = Button::new("server-key-make").small().disabled(edit.busy).label(text(label));
            let make = make.on_click(cx.listener(move |this, _, _, cx| {
                // The stored one may be in use on the server.
                if let Some(edit) = &mut this.connectors.edit
                    && same_way
                    && !std::mem::replace(&mut edit.replace, true)
                {
                    return cx.notify();
                }
                this.store_connector(true, cx);
            }));
            let hint = if same_way { "server_private_key_kept" } else { "server_private_key_hint" };
            let field = Textarea::new(&edit.key).aria_label(text("server_private_key"));
            parts.push(
                part()
                    .child(text("server_private_key"))
                    .child(div().w_full().text_sm().font_family(cx.theme().mono_font_family.clone()).child(field))
                    .child(self.hint(text(hint), cx))
                    .child(h_flex().child(make)),
            );
            if edit.locked {
                parts.push(
                    part()
                        .child(text("server_passphrase"))
                        .child(Input::new(&edit.passphrase).aria_label(text("server_passphrase")))
                        .child(self.hint(text("server_passphrase_hint"), cx)),
                );
            }
        }
        if !server.password || server.sudo != Sudo::Login {
            let remove = own_sudo.then(|| {
                let button = Button::new("server-sudo-remove").small().label(text("remove"));
                h_flex().child(button.on_click(cx.listener(|this, _, _, cx| {
                    this.change_server(|server| server.sudo = Sudo::None, cx);
                })))
            });
            parts.push(
                part()
                    .child(text("server_sudo"))
                    .child(Input::new(&edit.sudo).aria_label(text("server_sudo")))
                    .child(self.hint(text(if own_sudo { "server_sudo_kept" } else { "server_sudo_hint" }), cx))
                    .children(remove),
            );
        }
        if let Some(check) = &edit.check {
            let trust = |label| {
                let button = Button::new("server-trust").small().disabled(edit.busy).label(text(label));
                h_flex().child(button.on_click(cx.listener(|this, _, _, cx| this.trust_server(cx))))
            };
            parts.push(match check.state {
                ServerState::New => part()
                    .child(text("server_new"))
                    .child(mono(check.print.clone()))
                    .child(self.hint(text("server_new_hint"), cx))
                    .child(trust("server_trust")),
                ServerState::Changed => part()
                    .child(div().text_color(cx.theme().danger).child(text("server_changed")))
                    .child(mono(check.print.clone()))
                    .child(self.hint(text("server_changed_hint"), cx))
                    .child(trust("server_trust_new")),
                ServerState::Refused if server.password => part().child(text("server_refused_password")),
                ServerState::Refused => part().child(text("server_refused")),
                ServerState::Ready => part().child(text("server_ready")),
            });
        }
        if server.password && !edit.connector.id.is_empty() || !server.key.is_empty() {
            let copy = Clipboard::new("server-key").small().label(text("copy")).value(server.invitation());
            let again = Button::new("server-check").small().disabled(edit.busy).label(text("server_check"));
            let again = again.on_click(cx.listener(|this, _, _, cx| {
                // The hub tries what is stored, so a change has to be saved first. That also checks.
                if this.server_changed(cx) {
                    return this.save_connector(cx);
                }
                this.error = None;
                this.check_server();
                cx.notify();
            }));
            // Who is in already needs no invitation.
            let ready = edit.check.as_ref().is_some_and(|check| check.state == ServerState::Ready);
            parts.push(if ready || server.password {
                part().child(h_flex().child(again))
            } else {
                part()
                    .child(text("server_key"))
                    .child(mono(server.invitation()))
                    .child(self.hint(text("server_key_hint"), cx))
                    .child(h_flex().gap_2().child(copy).child(again))
            });
        }
        parts
    }
}
