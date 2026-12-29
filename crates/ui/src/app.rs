//! State and layout of the whole window.
use std::{collections::HashMap, time::Duration};

use futures_channel::mpsc::UnboundedSender;
use futures_util::StreamExt;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputEvent, InputState, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use robos_api::{
    API_VERSION, Account, Ai, BrowserInput, CONSOLE, Call, ClientMessage, ConsoleInput, DeviceLoad, FRAME, FolderPlace,
    LOGIN_NEEDED, Login, NewSession, Overview, Permission, ProjectInfo, Reply, Role, ServerMessage, SessionInfo, TurnRequest,
    preview_url,
};

use crate::{
    access::AccessView,
    ais::{self, AisView},
    browser::{Browser, key_input},
    changes::{Changes, Range},
    chat::Chat,
    connectors::{ConnectorsView, Wanted},
    console::Console,
    files::Files,
    folders::{self, Picker, Plan, last_name},
    look,
    panels::{self, Kind, Panel, SPANS, since},
    platform::{self, Connection, Event, Settings},
    speech::Speech,
    text::Language,
};

/// Below this width the side bar and the session take turns.
const NARROW: f32 = 860.;

/// Of the tab bar, so that its lower line meets the one of the side bar.
const TAB_HEIGHT: f32 = 28.;

/// The views of a session. Only one is shown at a time, on every screen size.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum View {
    #[default]
    Chat,
    Changes,
    Files,
    Browser,
    Console,
}

const TABS: [(View, &str); 5] = [
    (View::Chat, "chat"),
    (View::Changes, "changes"),
    (View::Files, "files"),
    (View::Browser, "browser"),
    (View::Console, "console"),
];

/// What to do with the answer to a call.
pub enum Pending {
    OpenSession,
    Diff {
        session: String,
    },
    Files {
        session: String,
    },
    File {
        session: String,
        path: String,
    },
    Preview,
    Folders,
    Folder {
        path: String,
    },
    NewProject,
    Apply {
        session: String,
    },
    Usage {
        span: usize,
    },
    Panel,
    Access,
    AccessChanged,
    Pair {
        code: String,
    },
    /// With the call that needs the confirmation.
    AskProof(Box<(Call, Pending)>),
    AwaitProof,
    Connectors(Wanted),
    /// With the call, to send it again after the passkey was used.
    Ais(ais::Wanted, Box<Call>),
    Load,
    Nothing,
}

pub enum State {
    /// With the reason if a login failed.
    LoggedOut(Option<SharedString>),
    Connecting,
    Connected,
}

pub struct Robos {
    pub settings: Settings,
    pub language: Language,
    pub state: State,
    pub access: AccessView,
    pub connectors: ConnectorsView,
    pub ais: AisView,
    pub send: Option<UnboundedSender<String>>,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    overview: Overview,
    project: Option<String>,
    pub chat: Option<Chat>,
    pub changes: Changes,
    pub files: Files,
    pub browser: Browser,
    pub console: Console,
    /// Open while a new project is described.
    pub picker: Option<Picker>,
    /// Settings, shown instead of the session.
    pub panel: Option<Panel>,
    /// Shown instead of the changes while they are written to the folder.
    pub plan: Option<Plan>,
    writing: bool,
    /// A diff is on its way, and whether the files changed again since.
    loading: Option<bool>,
    /// Id of the chosen AI.
    ai: Option<String>,
    /// The chosen model of each AI.
    models: HashMap<String, String>,
    /// The open view of each session.
    tabs: HashMap<String, View>,
    /// Whether a narrow window shows the side bar.
    menu: bool,
    /// Whether the line for a new session is open.
    form: bool,
    name: Entity<InputState>,
    /// The device for a new session. Without one the hub chooses.
    device: Option<String>,
    pub hub: Entity<InputState>,
    pub message: Entity<TextareaState>,
    pub speech: Speech,
    pub error: Option<SharedString>,
    /// What devices and VMs use, with the last minutes.
    pub load: Vec<DeviceLoad>,
    _watch_load: Task<()>,
    connection: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Robos {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let settings = platform::load();
        let language = Language::find(&settings.language);
        let name = cx.new(|cx| InputState::new(window, cx));
        let hub = cx.new(|cx| InputState::new(window, cx).default_value(settings.hub.clone()));
        let access = AccessView::new(window, cx);
        let ais = AisView::new(window, cx);
        let message = cx.new(|cx| {
            let state = TextareaState::new(window, cx).auto_grow(1, 8).submit_on_enter(true);
            state.placeholder(language.get("message_hint"))
        });
        let enter = |event: &InputEvent| matches!(event, InputEvent::PressEnter { shift: false, .. });
        let subscriptions = vec![
            cx.subscribe_in(&message, window, move |this, _, event, window, cx| {
                if enter(event) {
                    this.send_message(window, cx);
                }
            }),
            cx.subscribe_in(&name, window, move |this, _, event, window, cx| {
                if enter(event) {
                    this.submit_form(window, cx);
                }
            }),
            cx.subscribe_in(&access.code, window, move |this, _, event, window, cx| {
                if enter(event) {
                    this.submit_code(window, cx);
                }
            }),
            cx.subscribe_in(&ais.code, window, move |this, _, event, window, cx| {
                if enter(event) {
                    this.send_login_code(window, cx);
                }
            }),
        ];
        let look = cx.observe_window_appearance(window, |this, window, cx| look::apply(&this.settings.look, window, cx));
        let subscriptions = subscriptions.into_iter().chain([look]).collect();
        let mut this = Self {
            state: State::LoggedOut(None),
            access,
            connectors: ConnectorsView::default(),
            ais,
            changes: Changes::new(cx),
            files: Files::default(),
            browser: Browser::new(window, cx),
            console: Console::new(cx),
            picker: None,
            panel: None,
            plan: None,
            writing: false,
            settings,
            language,
            send: None,
            next_id: 0,
            pending: HashMap::new(),
            overview: Overview::default(),
            project: None,
            chat: None,
            loading: None,
            ai: None,
            models: HashMap::new(),
            tabs: HashMap::new(),
            menu: true,
            form: false,
            name,
            device: None,
            hub,
            message,
            speech: Speech::default(),
            error: None,
            load: Vec::new(),
            _watch_load: Self::watch_load(window, cx),
            connection: Task::ready(()),
            _subscriptions: subscriptions,
        };
        look::apply(&this.settings.look, window, cx);
        this.begin(window, cx);
        this
    }

    pub fn log_out(&mut self, reason: Option<SharedString>, cx: &mut Context<Self>) {
        self.settings.key.clear();
        self.end_speech(cx);
        self.access.clear();
        (self.panel, self.picker, self.menu) = (None, None, true);
        platform::save(&self.settings);
        self.connection = Task::ready(());
        self.send = None;
        (self.overview, self.load) = (Overview::default(), Vec::new());
        self.chat = None;
        self.project = None;
        self.changes.clear(cx);
        self.state = State::LoggedOut(reason);
        cx.notify();
    }

    /// Keeps a connection open until the login is refused. After a loss it goes on where it was.
    pub fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state = State::Connecting;
        cx.notify();
        let url = platform::socket_url(&self.settings.hub);
        let login = Login { version: API_VERSION, key: self.settings.key.clone() };
        let login = serde_json::to_string(&login).expect("login serializes");
        self.connection = cx.spawn_in(window, async move |this, cx| {
            loop {
                let Connection { send, mut events } = platform::connect(url.clone());
                send.unbounded_send(login.clone()).ok();
                loop {
                    let alive = match events.next().await {
                        Some(Event::Message(text)) => {
                            let Ok(message) = serde_json::from_str(&text) else { continue };
                            this.update_in(cx, |this, window, cx| this.receive(message, &send, window, cx))
                        }
                        Some(Event::Binary(data)) => {
                            this.update_in(cx, |this, window, cx| this.receive_binary(&data, window, cx))
                        }
                        Some(Event::Closed) | None => break,
                    };
                    if alive.is_err() {
                        return;
                    }
                }
                let lost = this.update_in(cx, |this, window, cx| {
                    this.send = None;
                    this.browser.clear(window);
                    this.console.open = false;
                    this.pending.clear();
                    this.drop_proof();
                    this.loading = None;
                    this.state = State::Connecting;
                    cx.notify();
                });
                if lost.is_err() {
                    return;
                }
                cx.background_executor().timer(Duration::from_secs(1)).await;
            }
        });
    }

    pub fn call(&mut self, call: Call, pending: Pending) {
        let Some(send) = &self.send else { return };
        self.next_id += 1;
        let message = ClientMessage { id: self.next_id, call };
        if send.unbounded_send(serde_json::to_string(&message).expect("calls serialize")).is_ok() {
            self.pending.insert(self.next_id, pending);
        }
    }

    fn receive_binary(&mut self, data: &[u8], window: &mut Window, cx: &mut Context<Self>) {
        match data.split_first() {
            Some((&FRAME, jpeg)) if self.browser.open => self.browser.show(jpeg, window),
            Some((&CONSOLE, output)) if self.console.open => self.console.print(output),
            _ => return,
        }
        cx.notify();
    }

    fn receive(&mut self, message: ServerMessage, send: &UnboundedSender<String>, window: &mut Window, cx: &mut Context<Self>) {
        match message {
            ServerMessage::Refused(reason) => {
                let reason = (reason != LOGIN_NEEDED).then(|| reason.into());
                return self.log_out(reason, cx);
            }
            ServerMessage::Overview(overview) => {
                self.overview = overview;
                self.open_login_page(cx);
                if !matches!(self.state, State::Connected) {
                    // The first message after the login.
                    self.state = State::Connected;
                    self.send = Some(send.clone());
                    platform::save(&self.settings);
                    self.follow();
                    self.show_view(window, cx);
                    self.use_linked_code(window, cx);
                }
                let known = |id: &str| self.overview.sessions.iter().any(|info| info.id == id);
                if self.chat.as_ref().is_some_and(|chat| !known(&chat.session)) {
                    // Deleted, perhaps in another window.
                    self.close_views(window);
                    self.chat = None;
                }
                if !self.overview.projects.iter().any(|project| Some(&project.id) == self.project.as_ref()) {
                    self.project = self.overview.projects.first().map(|project| project.id.clone());
                }
            }
            ServerMessage::Records { session, records } => {
                if let Some(chat) = self.chat.as_mut().filter(|chat| chat.session == session) {
                    for record in records {
                        chat.add(record, cx);
                    }
                }
            }
            ServerMessage::FilesChanged { session } => {
                if self.chat.as_ref().is_some_and(|chat| chat.session == session) {
                    self.load_changes();
                    self.load_files();
                }
            }
            ServerMessage::Page { url } => self.browser.set_address(url, window, cx),
            ServerMessage::BrowserClosed { reason } => {
                self.browser.clear(window);
                self.browser.closed = Some(reason.into());
            }
            ServerMessage::ConsoleClosed { reason } => {
                self.console.open = false;
                self.console.closed = Some(reason.into());
            }
            ServerMessage::Answer { id, result } => match (self.pending.remove(&id), result) {
                (Some(Pending::OpenSession), Ok(Reply::Created(id))) => self.open(id, window, cx),
                (Some(Pending::Diff { session }), result) => {
                    let again = self.loading.take() == Some(true);
                    if self.chat.as_ref().is_some_and(|chat| chat.session == session) {
                        match result {
                            Ok(Reply::Diff(patch)) => self.changes.set(patch, cx),
                            Err(error) => self.error = Some(error.into()),
                            Ok(_) => {}
                        }
                    }
                    if again {
                        self.load_changes();
                    }
                }
                (Some(Pending::Files { session }), Ok(Reply::Files(paths))) => {
                    if self.shows(&session) {
                        self.files.set_paths(paths);
                    }
                }
                (Some(Pending::File { session, path }), Ok(Reply::File(text))) => {
                    if self.shows(&session) {
                        self.files.show(path, text, cx);
                    }
                }
                (Some(Pending::Preview), Ok(Reply::Preview { port, path })) => {
                    match preview_url(&self.settings.hub, port, &path) {
                        Some(url) => cx.open_url(&url),
                        None => self.error = Some(self.language.get("bad_address")),
                    }
                }
                (Some(Pending::Load), Ok(Reply::Load(devices))) => self.receive_load(devices),
                (Some(Pending::Folders), Ok(Reply::Folders(list))) => {
                    if let Some(picker) = &mut self.picker {
                        picker.list = Some(list);
                    }
                }
                (Some(Pending::Folder { path }), Ok(Reply::Folder(info))) => {
                    if let Some(picker) = &mut self.picker {
                        if picker.name.read(cx).value().trim().is_empty() {
                            let name = last_name(&path).to_owned();
                            picker.name.update(cx, |state, cx| state.set_value(name, window, cx));
                        }
                        (picker.busy, picker.chosen) = (false, Some((path, info)));
                    }
                }
                (Some(Pending::Usage { span }), Ok(Reply::Usage(rows))) => {
                    if let Some(panel) = &mut self.panel {
                        panel.usage[span] = Some(rows);
                    }
                }
                (Some(Pending::Access), Ok(Reply::Access(data))) => self.access.data = Some(data),
                (Some(Pending::Access), Ok(Reply::Recovery(codes))) => {
                    self.access.codes = Some(codes);
                    self.call(Call::Access, Pending::Access);
                }
                (Some(Pending::Access), Ok(Reply::Key(key))) => {
                    self.access.key = Some(cx.new(|cx| InputState::new(window, cx).default_value(key)));
                    self.call(Call::Access, Pending::Access);
                }
                (Some(Pending::AskProof(wanted)), Ok(reply)) => {
                    let (call, pending) = *wanted;
                    self.proof_asked(reply, call, pending, cx);
                }
                (Some(Pending::AwaitProof), Ok(Reply::Proven(came))) => self.proof_came(came),
                (Some(Pending::AskProof(_) | Pending::AwaitProof), Err(error)) => {
                    self.drop_proof();
                    self.error = Some(self.language.get(&error));
                }
                (Some(Pending::AccessChanged), Ok(_)) => {
                    self.access.confirmed = self.access.found.as_ref().is_some_and(|(_, info)| info.proof);
                    self.access.found = None;
                    self.access.code.update(cx, |state, cx| state.set_value("", window, cx));
                    self.call(Call::Access, Pending::Access);
                }
                (Some(Pending::Pair { code }), Ok(Reply::Pair(info))) => self.access.found = Some((code, info)),
                (Some(Pending::Connectors(wanted)), result) => self.connectors_answer(wanted, result, window, cx),
                (Some(Pending::Ais(wanted, call)), result) => self.ais_answer(wanted, *call, result, window, cx),
                (Some(Pending::Panel), Ok(_)) => self.panel = None,
                (Some(Pending::NewProject), Ok(Reply::Created(id))) => {
                    self.picker = None;
                    self.menu = true;
                    self.project = Some(id);
                    self.form = false;
                    self.open_form(window, cx);
                }
                (Some(Pending::Apply { session }), result) => {
                    self.writing = false;
                    match result {
                        Ok(Reply::Plan { plan, commit }) if self.shows(&session) => {
                            self.plan = Some(Plan { plan, commit: Some(commit) });
                        }
                        Ok(Reply::Undone(plan)) if self.shows(&session) => self.plan = Some(Plan { plan, commit: None }),
                        Err(error) => {
                            self.plan = None;
                            self.error = Some(error.into());
                        }
                        Ok(_) => {}
                    }
                }
                (_, Err(error)) => {
                    if let Some(picker) = &mut self.picker {
                        picker.busy = false;
                    }
                    if let Some(panel) = &mut self.panel {
                        (panel.busy, panel.confirm) = (false, false);
                    }
                    self.error = Some(self.language.get(&error));
                }
                _ => {}
            },
        }
        cx.notify();
    }

    fn follow(&mut self) {
        if let Some(chat) = &self.chat {
            let call = Call::Follow { session: chat.session.clone(), after: chat.last };
            self.call(call, Pending::Nothing);
        }
    }

    /// One request at a time; what changes meanwhile is loaded right after it.
    fn load_changes(&mut self) {
        if let Some(again) = &mut self.loading {
            *again = true;
            return;
        }
        if let Some(chat) = &self.chat {
            let session = chat.session.clone();
            self.loading = Some(false);
            let Range { from, to } = self.changes.range;
            self.call(Call::Diff { session: session.clone(), from, to }, Pending::Diff { session });
        }
    }

    fn shows(&self, session: &str) -> bool {
        self.chat.as_ref().is_some_and(|chat| chat.session == session)
    }

    pub fn show_range(&mut self, range: Range, cx: &mut Context<Self>) {
        self.changes.range = range;
        self.load_changes();
        cx.notify();
    }

    fn load_files(&mut self) {
        let Some(chat) = &self.chat else { return };
        let session = chat.session.clone();
        self.call(Call::Files { session: session.clone() }, Pending::Files { session: session.clone() });
        if let Some(path) = self.files.path().map(str::to_owned) {
            self.call(Call::File { session: session.clone(), path: path.clone() }, Pending::File { session, path });
        }
    }

    pub fn open_file(&mut self, path: String, cx: &mut Context<Self>) {
        if let Some(chat) = &self.chat {
            let session = chat.session.clone();
            self.call(Call::File { session: session.clone(), path: path.clone() }, Pending::File { session, path });
            cx.notify();
        }
    }

    pub fn open(&mut self, session: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.chat.as_ref().is_none_or(|chat| chat.session != session) {
            self.close_views(window);
            self.stop_reading(cx);
            self.chat = Some(Chat::new(session));
            self.changes.clear(cx);
            self.files = Files::default();
            (self.plan, self.writing) = (None, false);
            self.follow();
            self.ask_load();
        }
        self.error = None;
        self.menu = false;
        (self.picker, self.panel) = (None, None);
        self.show_view(window, cx);
        cx.notify();
    }

    fn submit_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_string();
        if name.is_empty() {
            return;
        }
        if let (true, Some(project)) = (std::mem::take(&mut self.form), self.project.clone()) {
            let device = self.device.clone().filter(|_| self.has_machine(&project));
            self.call(Call::CreateSession(NewSession { project, title: name, device }), Pending::OpenSession);
        }
        self.name.update(cx, |state, cx| state.set_value("", window, cx));
        cx.notify();
    }

    fn open_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        (self.form, self.device) = (!self.form, None);
        self.name.update(cx, |state, cx| {
            state.set_value("", window, cx);
            state.focus(window, cx);
        });
        cx.notify();
    }

    fn send_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.message.read(cx).value().trim().to_string();
        // Without a connection the text stays in the field.
        if text.is_empty() || self.send.is_none() || self.speech.is_hearing() || !self.may_edit() {
            return;
        }
        self.message.update(cx, |state, cx| state.set_value("", window, cx));
        self.ask(text, cx);
    }

    pub fn ask(&mut self, prompt: String, cx: &mut Context<Self>) {
        let Some(chat) = &self.chat else { return };
        let Some(ai) = self.chosen_ai() else { return };
        chat.scroll_to_end();
        let request = TurnRequest { session: chat.session.clone(), ai: ai.id.clone(), model: self.chosen_model(ai), prompt };
        self.error = None;
        self.show_tab(View::Chat);
        self.call(Call::Send(request), Pending::Nothing);
        cx.notify();
    }

    /// The AI that gets the next message: the chosen one, otherwise the first that can answer.
    fn chosen_ai(&self) -> Option<&Ai> {
        let mut ais = self.overview.ais.iter().filter(|ai| ai.enabled);
        let chosen = ais.clone().find(|ai| Some(&ai.id) == self.ai.as_ref());
        chosen.or_else(|| ais.clone().find(|ai| ai.is_ready())).or_else(|| ais.next())
    }

    /// Without a model the hub takes the standard one. Own servers may have none.
    fn chosen_model(&self, ai: &Ai) -> Option<String> {
        let mut shown = ai.models.iter().filter(|model| model.shown).map(|model| &model.name);
        let chosen = self.models.get(&ai.id).filter(|name| shown.clone().any(|model| model == *name));
        chosen.or_else(|| shown.next().filter(|_| ai.is_own() && ai.standard.is_none())).cloned()
    }

    pub fn overview(&self) -> &Overview {
        &self.overview
    }

    pub fn projects(&self) -> &[ProjectInfo] {
        &self.overview.projects
    }

    pub fn permit(&mut self, id: String, permission: Permission) {
        if let Some(chat) = &self.chat {
            let session = chat.session.clone();
            self.call(Call::Permit { session, id, permission }, Pending::Nothing);
        }
    }

    fn current(&self) -> Option<&SessionInfo> {
        let session = &self.chat.as_ref()?.session;
        self.overview.sessions.iter().find(|info| info.id == *session)
    }

    /// Whether the field for messages is on the screen.
    pub fn shows_composer(&self, window: &Window) -> bool {
        let covered = self.panel.is_some() || self.picker.is_some();
        let hidden = self.menu && window.viewport_size().width < px(NARROW);
        self.chat.is_some() && !covered && !hidden && self.tab() == View::Chat && self.may_edit()
    }

    fn may_edit(&self) -> bool {
        let Some(project) = self.current().map(|info| &info.project) else { return false };
        self.overview.projects.iter().any(|p| p.id == *project && p.role >= Role::Editor)
    }

    pub fn hint(&self, text: SharedString, cx: &Context<Self>) -> Div {
        div().text_sm().text_color(cx.theme().muted_foreground).child(text)
    }

    pub fn set_language(&mut self, language: Language, window: &mut Window, cx: &mut Context<Self>) {
        self.language = language;
        // The voice speaks the language of the user.
        self.end_speech(cx);
        self.settings.language = language.code().into();
        platform::save(&self.settings);
        let hint = language.get("message_hint");
        self.message.update(cx, |state, cx| state.set_placeholder(hint, window, cx));
        cx.notify();
    }

    pub fn set_look(&mut self, look: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.look = look.into();
        platform::save(&self.settings);
        look::apply(look, window, cx);
        cx.notify();
    }

    pub fn language_button(&self, cx: &mut Context<Self>) -> Button {
        let button = Button::new("language").ghost().small().label(self.language.get("language"));
        button.on_click(cx.listener(|this, _, window, cx| this.set_language(this.language.next(), window, cx)))
    }

    /// Whether sessions of the project have files and a VM.
    fn has_machine(&self, project: &str) -> bool {
        self.overview.projects.iter().any(|known| known.id == project && known.machine)
    }

    /// Lets the user choose where the VM of a new session runs.
    fn device_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        self.project.as_ref().filter(|project| self.has_machine(project))?;
        let auto = self.language.get("device_auto");
        let devices: Vec<_> = self
            .overview
            .devices
            .iter()
            .map(|device| {
                let offline = if device.online { String::new() } else { format!(" ({})", self.language.get("offline")) };
                (device.id.clone(), SharedString::from(format!("{}{offline}", device.name)))
            })
            .collect();
        let chosen = self.device.clone();
        let name = devices.iter().find(|(id, _)| Some(id) == chosen.as_ref()).map_or(auto.clone(), |(_, name)| name.clone());
        let robos = cx.entity().downgrade();
        let label = format!("{}: {name}", self.language.get("device"));
        let button = Button::new("session-device").small().ghost().label(label).dropdown_caret(true);
        Some(button.dropdown_menu(move |menu, _, _| {
            let all =
                std::iter::once((None, auto.clone())).chain(devices.iter().map(|(id, name)| (Some(id.clone()), name.clone())));
            all.fold(menu, |menu, (id, name)| {
                let (robos, checked) = (robos.clone(), id == chosen);
                menu.item(PopupMenuItem::new(name).checked(checked).on_click(move |_, _, cx| {
                    _ = robos.update(cx, |this, cx| {
                        this.device = id.clone();
                        cx.notify();
                    });
                }))
            })
        }))
    }

    fn more_button(&self, id: impl Into<ElementId>, name: &str, kind: Kind, cx: &mut Context<Self>) -> Button {
        // With the name, because screen readers only have this text.
        let hint = format!("{}: {name}", self.language.get("settings"));
        let button = Button::new(id).small().ghost().icon(IconName::Ellipsis).tooltip(hint);
        button.on_click(cx.listener(move |this, _, window, cx| this.open_panel(kind.clone(), window, cx)))
    }

    /// A line of the tree. The name fills it, so that it can be hit easily.
    fn tree_row(&self, button: Button, look: Row, more: Option<Button>, cx: &Context<Self>) -> Div {
        let Row { icon, label, indent, selected } = look;
        // A button centers its own label, so the name comes as a child of full width.
        let name = h_flex().w_full().min_w_0().gap_1p5().children(icon.map(|icon| Icon::new(icon).small()));
        let name = name.child(div().flex_1().min_w_0().truncate().child(label.clone()));
        let button = button.accessibility_label(label).child(name);
        let theme = cx.theme();
        let (active, hover) = (theme.sidebar_accent, theme.accent);
        h_flex()
            .w_full()
            .h(px(28.))
            .pl(px(indent))
            .pr_1()
            .when(selected, |row| row.bg(active))
            .when(!selected, |row| row.hover(|row| row.bg(hover)))
            .child(div().flex_1().min_w_0().child(button.small().text().w_full()))
            .children(more)
    }

    fn render_sidebar(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let form = |cx: &mut Context<Self>| {
            let submit = cx.listener(|this, _, window, cx| this.submit_form(window, cx));
            let name = Input::new(&self.name).small().aria_label(text("session_name"));
            let add = Button::new("add").small().primary().label(text("add")).on_click(submit);
            v_flex()
                .w_full()
                .px_2()
                .py_1()
                .gap_1()
                .items_start()
                .child(h_flex().w_full().gap_2().child(div().flex_1().min_w_0().child(name)).child(add))
                .children(self.device_button(cx))
        };
        let mut rows = Vec::new();
        for (ix, project) in self.overview.projects.iter().enumerate() {
            let id = project.id.clone();
            let open = self.project.as_ref() == Some(&project.id);
            let icon = if open { IconName::FolderOpen } else { IconName::Folder };
            let button = Button::new(("project", ix)).toggled(open);
            let button = button.on_click(cx.listener(move |this, _, _, cx| {
                this.project = Some(id.clone());
                cx.notify();
            }));
            let more = open.then(|| self.more_button(("project-more", ix), &project.name, Kind::Project(project.id.clone()), cx));
            rows.push(self.tree_row(button, Row::new(Some(icon), project.name.clone(), 8.), more, cx));
            if !open {
                continue;
            }
            for (ix, info) in self.overview.sessions.iter().enumerate().filter(|(_, info)| info.project == project.id) {
                let id = info.id.clone();
                let sign = if info.asks {
                    "? "
                } else if info.working {
                    "● "
                } else if info.waiting > 0 {
                    "… "
                } else if info.failed {
                    "! "
                } else {
                    ""
                };
                let shown = self.chat.as_ref().is_some_and(|chat| chat.session == info.id);
                let button = Button::new(("session", ix)).toggled(shown);
                let button = button.on_click(cx.listener(move |this, _, window, cx| this.open(id.clone(), window, cx)));
                let more = shown.then(|| self.more_button(("session-more", ix), &info.title, Kind::Session(info.id.clone()), cx));
                let look = Row { selected: shown, ..Row::new(None, format!("{sign}{}", info.title), 28.) };
                rows.push(self.tree_row(button, look, more, cx));
            }
            if project.role >= Role::Editor {
                let button = Button::new("new-session");
                let button = button.on_click(cx.listener(|this, _, window, cx| this.open_form(window, cx)));
                rows.push(self.tree_row(button, Row::new(Some(IconName::Plus), text("new_session"), 28.), None, cx));
                if self.form {
                    rows.push(form(cx));
                }
            }
        }
        let look = Row { selected: self.picker.is_some(), ..Row::new(Some(IconName::Plus), text("new_project"), 8.) };
        let new = Button::new("new-project");
        let new = new.on_click(cx.listener(|this, _, window, cx| this.open_picker(window, cx)));
        let head = self.bar(cx).px_3().child(self.hint(text("projects"), cx));
        v_flex().size_full().bg(cx.theme().sidebar).child(head).child(
            v_flex()
                .id("projects")
                .flex_1()
                .min_h_0()
                .py_1()
                .items_start()
                .overflow_y_scroll()
                .when(rows.is_empty(), |list| list.child(self.hint(text("no_projects"), cx).px_3().py_1()))
                .children(rows)
                .child(div().h_2())
                .child(self.tree_row(new, look, None, cx)),
        )
    }

    /// The line above the side bar and the session.
    fn bar(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        h_flex().w_full().h(px(TAB_HEIGHT)).flex_none().bg(theme.tab_bar).border_b_1().border_color(theme.border)
    }

    /// The line at the bottom: what is connected, and the ways to the settings.
    fn render_status(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let online = self.overview.devices.iter().filter(|device| device.online).map(|device| device.name.as_str());
        let online = online.collect::<Vec<_>>().join(", ");
        let state = if matches!(self.state, State::Connecting) {
            text("connecting")
        } else if online.is_empty() {
            text("no_device")
        } else if !self.overview.agents {
            text("agents_starting")
        } else {
            format!("● {online}").into()
        };
        let dark = cx.theme().is_dark();
        let open = self.panel.as_ref().is_some_and(|panel| panels::TABS.iter().any(|(kind, _)| *kind == panel.kind));
        let settings = Button::new("settings").xsmall().ghost().label(text("settings")).selected(open);
        let settings = settings.on_click(cx.listener(|this, _, window, cx| this.open_panel(Kind::Settings, window, cx)));
        let look = Button::new("look").xsmall().ghost().icon(if dark { IconName::Sun } else { IconName::Moon });
        let look = look.tooltip(text("look_switch")).on_click(cx.listener(move |this, _, window, cx| {
            this.set_look(if dark { "light" } else { "dark" }, window, cx);
        }));
        let theme = cx.theme();
        h_flex()
            .w_full()
            .h(px(28.))
            .flex_none()
            .px_2()
            .gap_1()
            .bg(theme.status_bar)
            .border_t_1()
            .border_color(theme.border)
            .child(div().flex_1().min_w_0().truncate().px_1().text_xs().text_color(theme.muted_foreground).child(state))
            .children([self.load_button(cx), settings, look])
    }

    pub fn browse_folders(&mut self, device: String, path: Option<String>, cx: &mut Context<Self>) {
        if let Some(picker) = &mut self.picker {
            (picker.device, picker.list) = (Some(device.clone()), None);
            self.error = None;
            self.call(Call::Folders { device, path }, Pending::Folders);
            cx.notify();
        }
    }

    pub fn scan_folder(&mut self, place: FolderPlace, cx: &mut Context<Self>) {
        if let Some(picker) = &mut self.picker {
            picker.busy = true;
            self.error = None;
            let path = place.path.clone();
            self.call(Call::ScanFolder(place), Pending::Folder { path });
            cx.notify();
        }
    }

    pub fn create_project(&mut self, cx: &mut Context<Self>) {
        let Some(picker) = &mut self.picker else { return };
        match picker.read(cx) {
            Ok(new) => {
                picker.busy = true;
                self.error = None;
                self.call(Call::CreateProject(new), Pending::NewProject);
            }
            Err(missing) => self.error = Some(self.language.get(missing)),
        }
        cx.notify();
    }

    pub fn open_panel(&mut self, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        let (name, project) = match &kind {
            Kind::Settings | Kind::Ais | Kind::Access | Kind::Connectors | Kind::Load => (String::new(), None),
            Kind::Project(id) => {
                let project = self.overview.projects.iter().find(|project| project.id == *id);
                (project.map(|project| project.name.clone()).unwrap_or_default(), project.cloned())
            }
            Kind::Session(id) => {
                let session = self.overview.sessions.iter().find(|session| session.id == *id);
                (session.map(|session| session.title.clone()).unwrap_or_default(), None)
            }
        };
        if kind == Kind::Settings {
            for (span, days) in SPANS.into_iter().enumerate() {
                self.call(Call::Usage { since: since(days) }, Pending::Usage { span });
            }
        }
        if kind == Kind::Access {
            (self.access.found, self.access.codes, self.access.key) = (None, None, None);
            self.access.confirmed = false;
            self.call(Call::Access, Pending::Access);
        }
        if kind == Kind::Ais {
            self.ais.close();
        }
        if kind == Kind::Connectors {
            self.open_connectors();
        }
        self.panel = Some(Panel::new(kind, &name, project.as_ref(), window, cx));
        self.ask_load();
        (self.menu, self.form, self.picker, self.error) = (false, false, None, None);
        cx.notify();
    }

    pub fn save_panel(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.panel else { return };
        let name = panel.name.read(cx).value().trim().to_owned();
        let call = match panel.kind.clone() {
            Kind::Settings | Kind::Ais | Kind::Access | Kind::Connectors | Kind::Load => return,
            Kind::Project(project) => {
                let Some(network) = panel.network.read(cx) else {
                    self.error = Some(self.language.get("internet_hosts_wrong"));
                    return cx.notify();
                };
                Call::ChangeProject { project, name, network, machine: panel.machine }
            }
            Kind::Session(session) => Call::RenameSession { session, title: name },
        };
        self.error = None;
        self.call(call, Pending::Panel);
        cx.notify();
    }

    pub fn delete_panel(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.panel else { return };
        cx.notify();
        if !std::mem::replace(&mut panel.confirm, true) {
            return;
        }
        let call = match panel.kind.clone() {
            Kind::Settings | Kind::Ais | Kind::Access | Kind::Connectors | Kind::Load => return,
            Kind::Project(project) => Call::DeleteProject { project },
            Kind::Session(session) => Call::DeleteSession { session },
        };
        (panel.busy, self.error) = (true, None);
        self.call(call, Pending::Panel);
    }

    /// Lets the user choose the AI and its model in one menu.
    fn model_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let current = self.chosen_ai()?;
        let model = self.chosen_model(current);
        let standard = |ai: &Ai| match &ai.standard {
            Some(name) => format!("{} ({name})", self.language.get("standard_model")),
            None => self.language.get("standard_model").to_string(),
        };
        let mut groups = Vec::new();
        for ai in self.overview.ais.iter().filter(|ai| ai.enabled) {
            let models = ai.models.iter().filter(|model| model.shown).map(|model| Some(model.name.clone()));
            // An own server cannot choose by itself.
            let usual = !ai.is_own() || ai.standard.is_some() || !ai.models.iter().any(|model| model.shown);
            let models = std::iter::once(None).filter(|_| usual).chain(models).map(|name| {
                let label = name.clone().unwrap_or_else(|| standard(ai));
                let checked = ai.id == current.id && name == model;
                (name, SharedString::from(label), checked)
            });
            let models: Vec<_> = models.collect();
            let state = match ai.account {
                Account::LoggedOut => format!(" ({})", self.language.get("not_logged_in")),
                _ => String::new(),
            };
            groups.push((ai.id.clone(), SharedString::from(format!("{}{state}", ai.name)), models));
        }
        let label = format!("{} · {}", current.name, model.unwrap_or_else(|| standard(current)));
        let robos = cx.entity().downgrade();
        let button = Button::new("model").small().ghost().label(label).dropdown_caret(true);
        Some(button.dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
            let menu = menu.scrollable(true).max_h(px(420.));
            groups.iter().enumerate().fold(menu, |menu, (ix, (ai, name, models))| {
                let menu = if ix > 0 { menu.separator() } else { menu };
                models.iter().fold(menu.label(name.clone()), |menu, (model, label, checked)| {
                    let (robos, ai, model) = (robos.clone(), ai.clone(), model.clone());
                    menu.item(PopupMenuItem::new(label.clone()).checked(*checked).on_click(move |_, _, cx| {
                        _ = robos.update(cx, |this, cx| {
                            this.ai = Some(ai.clone());
                            match &model {
                                Some(model) => this.models.insert(ai.clone(), model.clone()),
                                None => this.models.remove(&ai),
                            };
                            cx.notify();
                        });
                    }))
                })
            })
        }))
    }

    fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Without a device only a chat can start right away.
        let files =
            if self.overview.devices.iter().any(|device| device.online) { folders::Files::Empty } else { folders::Files::Chat };
        self.picker = Some(Picker::new(files, window, cx));
        (self.menu, self.form, self.panel, self.error) = (false, false, None, None);
        cx.notify();
    }

    pub fn choose_files(&mut self, files: folders::Files, cx: &mut Context<Self>) {
        let Some(picker) = &mut self.picker else { return };
        picker.files = files;
        let online: Vec<_> = self.overview.devices.iter().filter(|device| device.online).map(|d| d.id.clone()).collect();
        if let (folders::Files::Folder, None, [device]) = (files, &picker.device, &online[..]) {
            self.browse_folders(device.clone(), None, cx);
        }
        cx.notify();
    }

    /// Shows what happens in the folder; with the commit from there it is done.
    pub fn apply(&mut self, commit: Option<String>, cx: &mut Context<Self>) {
        self.change_folder(|session| Call::Apply { session, commit }, cx);
    }

    fn change_folder(&mut self, call: impl FnOnce(String) -> Call, cx: &mut Context<Self>) {
        let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()) else { return };
        (self.writing, self.error) = (true, None);
        self.call(call(session.clone()), Pending::Apply { session });
        cx.notify();
    }

    /// The buttons for the project's folder, if it has one.
    fn folder_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let info = self.current().filter(|_| self.may_edit())?;
        let folder = self.overview.projects.iter().find(|project| project.id == info.project)?.folder.as_ref()?;
        let write = Button::new("folder-apply").small().label(self.language.get("to_folder")).tooltip(folder.path.clone());
        let undo = Button::new("folder-undo").small().ghost().label(self.language.get("undo_folder"));
        Some(
            h_flex()
                .w_full()
                .p_2()
                .gap_2()
                .border_b_1()
                .border_color(cx.theme().border)
                .child(write.disabled(self.writing).on_click(cx.listener(|this, _, _, cx| this.apply(None, cx))))
                .when(info.applied, |bar| {
                    let undo = undo.disabled(self.writing);
                    bar.child(undo.on_click(cx.listener(|this, _, _, cx| {
                        this.change_folder(|session| Call::Undo { session }, cx);
                    })))
                }),
        )
    }

    fn last_state(&self) -> i64 {
        self.current().and_then(|info| info.saved).unwrap_or(0)
    }

    pub fn browse(&mut self, input: BrowserInput) {
        if self.browser.open {
            self.tell(Call::Browser(input));
        } else if let BrowserInput::Open { .. } = input {
            // The browser was closed; opening it again takes a moment, so the address is sent after it.
            self.open_browser();
            self.tell(Call::Browser(input));
        }
    }

    /// Sends a key that types nothing.
    pub fn press(&mut self, key: &str) {
        if let Some(input) = key_input(&Keystroke { key: key.into(), ..Default::default() }) {
            self.browse(input);
        }
    }

    /// Inputs come fast and nobody waits for their answer.
    fn tell(&mut self, call: Call) {
        self.call(call, Pending::Nothing);
    }

    fn open_browser(&mut self) {
        let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()).filter(|_| self.may_edit()) else { return };
        let (width, height) = self.browser.size();
        self.browser.open = true;
        self.browser.closed = None;
        self.tell(Call::OpenBrowser { session, width, height });
    }

    pub fn browser_bounds(&mut self, bounds: Bounds<Pixels>) {
        if let Some(input) = self.browser.resized(bounds) {
            self.tell(Call::Browser(input));
        }
    }

    pub fn preview(&mut self, cx: &mut Context<Self>) {
        if let (Some(chat), Some(port)) = (&self.chat, self.browser.port(cx)) {
            self.call(Call::Preview { session: chat.session.clone(), port }, Pending::Preview);
        }
    }

    pub fn reopen_console(&mut self) {
        let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()).filter(|_| self.may_edit()) else { return };
        if !self.console.open && self.send.is_some() {
            self.console.clear();
            self.console.open = true;
            let (columns, rows) = self.console.size();
            self.tell(Call::OpenConsole { session, columns, rows });
        }
    }

    pub fn console_size(&mut self, columns: u16, rows: u16, cx: &mut Context<Self>) {
        if let Some(input) = self.console.resized(columns, rows) {
            if self.console.open {
                self.tell(Call::Console(input));
            }
            cx.notify();
        }
    }

    pub fn type_in_console(&mut self, text: String) {
        if self.console.open {
            self.console.scroll_down();
            self.tell(Call::Console(ConsoleInput::Text(text)));
        }
    }

    /// Starts what the open tab needs. Pictures of the page only come while somebody looks.
    fn show_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.tab();
        if tab == View::Browser && !self.browser.open && self.send.is_some() {
            self.open_browser();
        } else if tab != View::Browser && self.browser.open {
            self.browser.clear(window);
            self.tell(Call::CloseBrowser);
        }
        if tab == View::Console {
            self.reopen_console();
            self.console.focus(window, cx);
        }
    }

    fn close_views(&mut self, window: &mut Window) {
        self.browser.clear(window);
        self.console.clear();
        self.tell(Call::CloseBrowser);
        self.tell(Call::CloseConsole);
    }

    /// Whether the open session has more than its chat.
    fn shows_files(&self) -> bool {
        self.current().is_none_or(|info| self.has_machine(&info.project))
    }

    fn tab(&self) -> View {
        if !self.shows_files() {
            return View::Chat;
        }
        self.chat.as_ref().and_then(|chat| self.tabs.get(&chat.session)).copied().unwrap_or_default()
    }

    fn show_tab(&mut self, tab: View) {
        if let Some(chat) = &self.chat {
            self.tabs.insert(chat.session.clone(), tab);
        }
    }

    /// The tabs of the session and the view of the open one.
    fn render_session(&self, narrow: bool, window: &Window, cx: &mut Context<Self>) -> Div {
        let open = self.tab();
        let shown = if self.shows_files() { &TABS[..] } else { &TABS[..1] };
        let tabs = TabBar::new("tabs")
            .selected_index(shown.iter().position(|(tab, _)| *tab == open).unwrap_or_default())
            .children(shown.iter().map(|(_, key)| Tab::new().label(self.language.get(key))))
            .on_click(cx.listener(|this, ix: &usize, window, cx| {
                this.show_tab(TABS[*ix].0);
                this.show_view(window, cx);
                cx.notify();
            }));
        let menu = narrow.then(|| {
            let button = Button::new("menu").small().ghost().icon(IconName::Menu).tooltip(self.language.get("menu"));
            button.on_click(cx.listener(|this, _, _, cx| {
                this.menu = true;
                cx.notify();
            }))
        });
        let device = self.current().filter(|_| !narrow && self.shows_files() && self.picker.is_none() && self.panel.is_none());
        let device = device.and_then(|info| info.device.clone());
        let device = device
            .map(|name| div().flex_none().self_center().px_3().text_xs().text_color(cx.theme().muted_foreground).child(name));
        let shows_tabs = self.chat.is_some() && self.picker.is_none() && self.panel.is_none();
        let bar = self
            .bar(cx)
            .children(menu)
            .when(shows_tabs, |bar| bar.items_start().child(div().h(px(TAB_HEIGHT)).flex_1().min_w_0().child(tabs)))
            .children(device);
        let view = match open {
            _ if self.panel.is_some() => {
                let render = |panel: &Panel| match panel.kind {
                    Kind::Access => self.render_access(panel.page(self.language, cx), cx).into_any_element(),
                    Kind::Ais => self.render_ais(panel.page(self.language, cx), cx).into_any_element(),
                    Kind::Connectors => self.render_connectors(panel.page(self.language, cx), cx).into_any_element(),
                    Kind::Load => self.render_loads(panel.page(self.language, cx), cx).into_any_element(),
                    _ => panel.render(&self.overview, self.language, self.error.is_some(), &self.settings.look, cx),
                };
                div().size_full().children(self.panel.as_ref().map(render)).into_any_element()
            }
            _ if self.picker.is_some() => {
                let picker = self
                    .picker
                    .as_ref()
                    .map(|picker| picker.render(&self.overview.devices, &self.settings.hub, self.language, cx));
                div().size_full().children(picker).into_any_element()
            }
            View::Chat => self.render_chat(cx).into_any_element(),
            View::Changes => {
                let view = match &self.plan {
                    Some(plan) => plan.render(self.language, self.writing, cx),
                    None => self.changes.render(self.language, self.last_state(), narrow, cx),
                };
                let view = div().flex_1().min_h_0().w_full().child(view);
                v_flex().size_full().children(self.folder_bar(cx)).child(view).into_any_element()
            }
            View::Files => self.files.render(self.language, cx),
            View::Browser => self.browser.render(self.language, cx),
            View::Console => self.console.render(self.language, window, cx),
        };
        let error = self.error.clone().map(|error| {
            let close = Button::new("error-close").small().ghost().label(self.language.get("close"));
            h_flex()
                .w_full()
                .px_4()
                .py_1()
                .gap_2()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_color(cx.theme().danger)
                        // The report of a compiler points at characters.
                        .when(error.contains('\n'), |text| {
                            text.text_sm().font_family(cx.theme().mono_font_family.clone()).max_h(px(200.)).overflow_hidden()
                        })
                        .child(error),
                )
                .child(close.on_click(cx.listener(|this, _, _, cx| {
                    this.error = None;
                    cx.notify();
                })))
        });
        let view = div().flex_1().min_h_0().w_full().child(view);
        v_flex().size_full().min_w_0().child(bar).children(error).child(view)
    }

    fn render_chat(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let Some(chat) = &self.chat else {
            // Somebody new needs an AI before anything else.
            let ais = &self.overview.ais;
            let none = self.overview.manages_ais && self.overview.agents && !ais.iter().any(Ai::is_ready);
            let missing = none.then(|| self.render_missing_login(None, cx)).flatten();
            let page = v_flex().size_full().p_4().gap_3().items_center().justify_center();
            let new = self.overview.projects.is_empty().then(|| {
                let button = Button::new("first-project").small().label(text("new_project"));
                button.on_click(cx.listener(|this, _, window, cx| this.open_picker(window, cx)))
            });
            let hint = text(if new.is_some() { "no_projects" } else { "pick_session" });
            return page.child(self.hint(hint, cx)).children(new).children(missing);
        };
        let info = self.current();
        let busy = info.is_some_and(|info| info.working || info.waiting > 0);
        let missing = self.render_missing_login(self.chosen_ai(), cx);
        v_flex().size_full().min_w_0().child(chat.render(self.language, self.may_edit(), self.speech.reading(), cx)).when(
            self.may_edit(),
            |view| {
                view.child(
                    v_flex()
                        .p_2()
                        .gap_2()
                        .bg(cx.theme().sidebar)
                        .border_t_1()
                        .border_color(cx.theme().border)
                        .child(Textarea::new(&self.message).aria_label(text("message")).disabled(self.speech.is_hearing()))
                        .children(self.render_speech(cx))
                        .children(missing)
                        .child(
                            h_flex()
                                .gap_2()
                                .flex_wrap()
                                .children(self.model_button(cx))
                                .child(div().flex_1())
                                .when(busy, |row| {
                                    let session = chat.session.clone();
                                    row.child(Button::new("stop").small().danger().label(text("stop")).on_click(cx.listener(
                                        move |this, _, _, _| this.call(Call::Stop { session: session.clone() }, Pending::Nothing),
                                    )))
                                })
                                .child(self.dictate_button(cx))
                                .child(
                                    Button::new("send")
                                        .small()
                                        .primary()
                                        .disabled(self.send.is_none() || self.speech.is_hearing())
                                        .label(text("send"))
                                        .on_click(cx.listener(|this, _, window, cx| this.send_message(window, cx))),
                                ),
                        ),
                )
            },
        )
    }
}

/// How a line of the tree looks.
struct Row {
    icon: Option<IconName>,
    label: SharedString,
    indent: f32,
    selected: bool,
}

impl Row {
    fn new(icon: Option<IconName>, label: impl Into<SharedString>, indent: f32) -> Self {
        Self { icon, label: label.into(), indent, selected: false }
    }
}

impl Render for Robos {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let root = v_flex().size_full().bg(cx.theme().background).text_color(cx.theme().foreground);
        if let State::LoggedOut(reason) = &self.state {
            return root.child(self.render_login(reason.clone(), cx));
        }
        let proof = self.access.proof.as_ref().map(|proof| self.render_proof(proof, cx));
        let (narrow, border) = (window.viewport_size().width < px(NARROW), cx.theme().border);
        if narrow {
            let view = if self.menu { self.render_sidebar(cx) } else { self.render_session(true, window, cx) };
            // A phone needs its height for the session itself.
            let status = self.menu.then(|| self.render_status(cx));
            return root.child(div().flex_1().min_h_0().w_full().child(view)).children(proof).children(status);
        }
        let status = self.render_status(cx);
        let column = || div().h_full().min_w_0();
        root.child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_start()
                .child(column().w(px(240.)).flex_none().border_r_1().border_color(border).child(self.render_sidebar(cx)))
                .child(column().flex_1().child(self.render_session(false, window, cx))),
        )
        .children(proof)
        .child(status)
    }
}
