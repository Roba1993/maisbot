//! State and layout of the whole window.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::Duration,
};

use futures_channel::mpsc::UnboundedSender;
use futures_util::StreamExt;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    spinner::Spinner,
    tab::{Tab, TabBar},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{
    API_VERSION, Account, Ai, BrowserInput, CONSOLE, Call, ClientMessage, ConsoleInput, DeviceLoad, FRAME, FolderPlace,
    LOGIN_NEEDED, Login, Overview, Permission, ProjectInfo, Reply, Role, ServerMessage, SessionInfo, TurnRequest, preview_url,
};

use crate::{
    access::AccessView,
    ais::{self, AisView},
    automations::AutomationsView,
    browser::{Browser, key_input},
    changes::{Changes, Range},
    chat::Chat,
    connectors::{ConnectorsView, Wanted},
    console::Console,
    files::Files,
    find::{FindView, OpenSearch},
    folders::{self, Picker, Plan, last_name},
    look::{self, scaled},
    panels::{self, Kind, Panel, SPANS, since},
    pictures::Pictures,
    platform::{self, Connection, Event, Settings},
    publish::{Publish, Step},
    services::{self, ServicesView},
    skills::SkillsView,
    speech::Speech,
    start::Start,
    switches::Whose,
    tasks::TasksView,
    text::Language,
};

/// Of the side bar; it grows with the text.
const SIDEBAR: f32 = 240.;
/// If less than this is left beside the side bar, it and the session take turns.
const NARROW: f32 = 620.;

fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width < scaled(SIDEBAR).to_pixels(window.rem_size()) + px(NARROW)
}

/// Of the tab bar, so that its lower line meets the one of the side bar.
const TAB_HEIGHT: f32 = 28.;

/// The views of a session. Only one is shown at a time, on every screen size.
#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum View {
    #[default]
    Chat,
    /// Tasks and sessions of the project, beside its planner.
    Tasks,
    Automations,
    Sessions,
    Skills,
    Changes,
    Files,
    Browser,
    Console,
    Services,
    Machine,
}

const TABS: [(View, &str); 7] = [
    (View::Chat, "chat"),
    (View::Changes, "changes"),
    (View::Files, "files"),
    (View::Browser, "browser"),
    (View::Console, "console"),
    (View::Services, "services"),
    (View::Machine, "performance"),
];

/// The page of a project: its planner with what belongs to it.
const PROJECT_TABS: [(View, &str); 5] = [
    (View::Chat, "planner"),
    (View::Tasks, "task_list"),
    (View::Automations, "automations"),
    (View::Sessions, "sessions"),
    (View::Skills, "skills"),
];

/// How often the browser page looks for servers in the VM.
const PORTS_PAUSE: Duration = Duration::from_secs(3);

/// What to do with the answer to a call.
pub enum Pending {
    /// The new session gets this message.
    Start {
        message: String,
    },
    /// The session has another device now.
    Moved,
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
    Ports {
        session: String,
    },
    Picture {
        id: String,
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
    Services(services::Wanted),
    /// A task was saved; the fields for it are empty again.
    Task,
    Automation,
    Skills {
        project: String,
        path: Option<String>,
    },
    Publish {
        session: String,
        step: Step,
        call: Box<Call>,
    },
    Search {
        text: String,
    },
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

pub struct Maisbot {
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
    /// Projects whose sessions the side bar shows.
    pub unfolded: HashSet<String>,
    pub chat: Option<Chat>,
    pub changes: Changes,
    pub files: Files,
    pub browser: Browser,
    pub console: Console,
    pub services: ServicesView,
    pub tasks: TasksView,
    pub find: FindView,
    pub skills: SkillsView,
    /// Sessions with something that the user has not looked at.
    pub unseen: HashSet<String>,
    /// Whether the side bar and the page of the project show archived sessions.
    pub archive_open: bool,
    pub automations: AutomationsView,
    /// A new project that opens as soon as it is known.
    wanted: Option<String>,
    /// Open while a new project is described.
    pub picker: Option<Picker>,
    /// Settings, shown instead of the session.
    pub panel: Option<Panel>,
    /// Shown instead of the changes while they are written to the folder.
    pub plan: Option<Plan>,
    /// Shown instead of the changes while they are published.
    pub publish: Option<Publish>,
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
    pub menu: bool,
    /// Chosen in the side bar. Without a session there is always a page for a new chat.
    pub start: Option<Start>,
    /// Whether the hub is about to create a session.
    pub creating: bool,
    /// For a new session.
    pub name: Entity<InputState>,
    /// The device for a new session. Without one the hub chooses.
    pub device: Option<String>,
    /// What the new session gets differently from its project.
    pub start_tools: BTreeMap<String, bool>,
    pub hub: Entity<InputState>,
    pub message: Entity<TextareaState>,
    pub pictures: Pictures,
    pub speech: Speech,
    pub error: Option<SharedString>,
    /// What devices and VMs use, with the last minutes.
    pub load: Vec<DeviceLoad>,
    _watch_load: Task<()>,
    _watch_ports: Task<()>,
    _watch_services: Task<()>,
    _watch_pictures: Task<()>,
    connection: Task<()>,
    _subscriptions: Vec<Subscription>,
}

impl Maisbot {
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
                    this.send_message(window, cx);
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
        let look = cx.observe_window_appearance(window, |this, window, cx| look::apply(&this.settings, window, cx));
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
            services: ServicesView::new(window, cx),
            tasks: TasksView::new(window, cx),
            find: FindView::new(window, cx),
            skills: SkillsView::default(),
            unseen: HashSet::new(),
            archive_open: false,
            automations: AutomationsView::new(window, cx),
            wanted: None,
            picker: None,
            panel: None,
            plan: None,
            publish: None,
            writing: false,
            settings,
            language,
            send: None,
            next_id: 0,
            pending: HashMap::new(),
            overview: Overview::default(),
            unfolded: HashSet::new(),
            chat: None,
            loading: None,
            ai: None,
            models: HashMap::new(),
            tabs: HashMap::new(),
            menu: true,
            start: None,
            creating: false,
            name,
            device: None,
            start_tools: BTreeMap::new(),
            hub,
            message,
            pictures: Pictures::default(),
            speech: Speech::default(),
            error: None,
            load: Vec::new(),
            _watch_load: Self::watch_load(window, cx),
            _watch_ports: Self::watch_ports(window, cx),
            _watch_services: Self::watch_services(window, cx),
            _watch_pictures: Self::watch_pictures(cx),
            connection: Task::ready(()),
            _subscriptions: subscriptions,
        };
        look::apply(&this.settings, window, cx);
        this.begin(window, cx);
        // On macOS an app goes on without its window. Hidden instead of closed, a click on the icon in the Dock
        // brings the window back as it was.
        #[cfg(target_os = "macos")]
        {
            let maisbot = cx.weak_entity();
            window.on_window_should_close(cx, move |window, cx| {
                maisbot.update(cx, |this, cx| this.hush(window, cx)).ok();
                cx.hide();
                false
            });
        }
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
        (self.start, self.creating) = (None, false);
        self.unfolded.clear();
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
                    this.creating = false;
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
                let known = |overview: &Overview, id: &str| overview.sessions.iter().any(|info| info.id == id);
                let gone = |chat: &Chat| known(&self.overview, &chat.session) && !known(&overview, &chat.session);
                let gone = self.chat.as_ref().is_some_and(gone);
                self.look_for_news(&overview, window);
                self.overview = overview;
                if let Some(project) = self.wanted.take() {
                    self.open_project(&project, window, cx);
                }
                self.open_login_page(cx);
                if !matches!(self.state, State::Connected) {
                    // The first message after the login.
                    self.state = State::Connected;
                    self.send = Some(send.clone());
                    platform::save(&self.settings);
                    self.follow();
                    self.show_view(window, cx);
                    self.use_linked_code(window, cx);
                    if self.unfolded.is_empty() {
                        let first = self.overview.projects.iter().find(|project| !project.chats);
                        self.unfolded.extend(first.map(|project| project.id.clone()));
                    }
                }
                if gone {
                    // Deleted, perhaps in another window.
                    self.close_views(window);
                    self.chat = None;
                }
                if let Some(Start::Session(id)) = &self.start
                    && !self.overview.projects.iter().any(|project| project.id == *id)
                {
                    self.start = None;
                }
            }
            ServerMessage::Records { session, records } => {
                if let Some(chat) = self.chat.as_mut().filter(|chat| chat.session == session) {
                    for record in records {
                        chat.add(record, cx);
                    }
                    chat.show_goal();
                }
            }
            ServerMessage::Draft { session, number, text } => {
                if let Some(chat) = self.chat.as_mut().filter(|chat| chat.session == session) {
                    chat.write(number, &text, cx);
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
                (Some(Pending::Start { message }), Ok(Reply::Created(id))) => self.started(id, message, window, cx),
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
                (Some(Pending::Picture { id }), Ok(Reply::Picture(picture))) => self.pictures.receive(id, picture),
                (Some(Pending::Ports { session }), result) => {
                    if self.shows(&session) && self.browser.open {
                        // An error is no news: the VM is perhaps just stopping.
                        self.browser.ports = if let Ok(Reply::Ports(ports)) = result { Some(ports) } else { None };
                        // Then the button does without a question.
                        self.browser.asks &= self.browser.ports.as_ref().is_none_or(|ports| ports.len() != 1);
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
                (Some(Pending::Search { text }), Ok(Reply::Found(hits))) => self.found(&text, hits),
                (Some(Pending::Task), Ok(_)) => self.tasks.close(),
                (Some(Pending::Automation), Ok(_)) => self.automations.close(),
                (Some(Pending::Services(wanted)), result) => self.services_answer(wanted, result, window, cx),
                (Some(Pending::Ais(wanted, call)), result) => self.ais_answer(wanted, *call, result, window, cx),
                (Some(Pending::Panel), Ok(_)) => self.panel = None,
                (Some(Pending::Moved), Ok(_)) => {
                    if let Some(panel) = &mut self.panel {
                        (panel.busy, panel.device) = (false, None);
                    }
                }
                (Some(Pending::NewProject), Ok(Reply::Created(id))) => {
                    self.picker = None;
                    self.open_project(&id, window, cx);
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
                (Some(Pending::Skills { project, path }), result) => self.skills_answer(&project, path, result),
                (Some(Pending::Publish { session, step, call }), result) => {
                    self.publish_answer((session, step, *call), result, window, cx);
                }
                (_, Err(error)) => {
                    self.creating = false;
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
        self.unseen.remove(&session);
        if self.chat.as_ref().is_none_or(|chat| chat.session != session) {
            self.close_views(window);
            self.stop_reading(cx);
            self.speech.keep();
            self.chat = Some(Chat::new(session));
            self.pictures.forget();
            self.tasks.close();
            self.automations.close();
            self.changes.clear(cx);
            self.files = Files::default();
            (self.plan, self.publish, self.writing) = (None, None, false);
            self.follow();
            self.ask_load();
        }
        self.error = None;
        self.menu = false;
        (self.picker, self.panel, self.start) = (None, None, None);
        self.show_view(window, cx);
        cx.notify();
    }

    pub fn send_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.end_dictation(window, cx) {
            // The last words are still on their way; with them this is called again.
            return;
        }
        let text = self.message.read(cx).value().trim().to_string();
        if self.starting().is_some() {
            return self.start_session(cx);
        }
        // Without a connection the text stays in the field.
        let nothing = text.is_empty() && self.pictures.attached.is_empty();
        if nothing || !self.pictures.is_ready() || self.send.is_none() || !self.may_edit() {
            return;
        }
        self.message.update(cx, |state, cx| state.set_value("", window, cx));
        self.ask(text, cx);
    }

    pub fn ask(&mut self, prompt: String, cx: &mut Context<Self>) {
        let Some(chat) = &self.chat else { return };
        let Some(ai) = self.chosen_ai() else { return };
        chat.scroll_to_end();
        let (session, ai, model) = (chat.session.clone(), ai.id.clone(), self.chosen_model(ai));
        let request = TurnRequest { session, ai, model, prompt, pictures: self.pictures.take() };
        self.error = None;
        self.show_tab(View::Chat);
        self.call(Call::Send(request), Pending::Nothing);
        cx.notify();
    }

    /// The AI that gets the next message: the chosen one, otherwise the first that can answer.
    pub fn chosen_ai(&self) -> Option<&Ai> {
        let mut ais = self.overview.ais.iter().filter(|ai| ai.enabled);
        let chosen = ais.clone().find(|ai| Some(&ai.id) == self.ai.as_ref());
        chosen.or_else(|| ais.clone().find(|ai| ai.is_ready())).or_else(|| ais.next())
    }

    /// Without a model the hub takes the standard one. Own servers may have none.
    pub fn chosen_model(&self, ai: &Ai) -> Option<String> {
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

    pub fn current(&self) -> Option<&SessionInfo> {
        let session = &self.chat.as_ref()?.session;
        self.overview.sessions.iter().find(|info| info.id == *session)
    }

    /// Whether the field for messages is on the screen.
    pub fn shows_composer(&self, window: &Window) -> bool {
        let covered = self.panel.is_some() || self.picker.is_some();
        let hidden = self.menu && is_narrow(window);
        !covered && !hidden && (self.starting().is_some() || (self.tab() == View::Chat && self.may_edit()))
    }

    pub fn may_edit(&self) -> bool {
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
        look::apply(&self.settings, window, cx);
        cx.notify();
    }

    pub fn set_size(&mut self, size: u16, window: &mut Window, cx: &mut Context<Self>) {
        self.settings.size = size;
        platform::save(&self.settings);
        look::apply(&self.settings, window, cx);
        if let Some(chat) = &self.chat {
            chat.remeasure();
        }
        cx.notify();
    }

    pub fn language_button(&self, cx: &mut Context<Self>) -> Button {
        let button = Button::new("language").ghost().small().label(self.language.get("language"));
        button.on_click(cx.listener(|this, _, window, cx| this.set_language(this.language.next(), window, cx)))
    }

    /// Whether sessions of the project have files and a VM.
    pub fn has_machine(&self, project: &str) -> bool {
        self.overview.projects.iter().any(|known| known.id == project && known.machine)
    }

    /// The line above the side bar and the session.
    pub fn bar(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        h_flex().w_full().h(scaled(TAB_HEIGHT)).flex_none().bg(theme.tab_bar).border_b_1().border_color(theme.border)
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
            .h(scaled(28.))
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
            Kind::Settings | Kind::Ais | Kind::Access | Kind::Connectors | Kind::Load | Kind::Find => (String::new(), None),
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
        (self.menu, self.picker, self.error) = (false, None, None);
        cx.notify();
    }

    pub fn save_panel(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.panel else { return };
        let name = panel.name.read(cx).value().trim().to_owned();
        let call = match panel.kind.clone() {
            Kind::Settings | Kind::Ais | Kind::Access | Kind::Connectors | Kind::Load | Kind::Find => return,
            Kind::Project(project) => {
                let Some(network) = panel.network.read(cx) else {
                    self.error = Some(self.language.get("internet_hosts_wrong"));
                    return cx.notify();
                };
                Call::ChangeProject { project, name, network, machine: panel.machine, large: panel.large }
            }
            Kind::Session(session) => Call::RenameSession { session, title: name },
        };
        self.error = None;
        self.call(call, Pending::Panel);
        cx.notify();
    }

    /// Gives the session the device that was chosen on its page.
    pub fn move_panel(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.panel else { return };
        if let (Kind::Session(session), Some(device)) = (panel.kind.clone(), panel.device.clone()) {
            (panel.busy, self.error) = (true, None);
            self.call(Call::MoveSession { session, device }, Pending::Moved);
            cx.notify();
        }
    }

    pub fn delete_panel(&mut self, cx: &mut Context<Self>) {
        let Some(panel) = &mut self.panel else { return };
        cx.notify();
        if !std::mem::replace(&mut panel.confirm, true) {
            return;
        }
        let call = match panel.kind.clone() {
            Kind::Settings | Kind::Ais | Kind::Access | Kind::Connectors | Kind::Load | Kind::Find => return,
            Kind::Project(project) => Call::DeleteProject { project },
            Kind::Session(session) => Call::DeleteSession { session },
        };
        (panel.busy, self.error) = (true, None);
        self.call(call, Pending::Panel);
    }

    pub fn choose_ai(&mut self, ai: String, model: Option<String>) {
        match model {
            Some(model) => self.models.insert(ai.clone(), model),
            None => self.models.remove(&ai),
        };
        self.ai = Some(ai);
    }

    /// Lets the user choose the AI and its model in one menu.
    pub fn model_button(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let current = self.chosen_ai()?;
        let chosen = |ai: &Ai| self.chosen_model(ai).or_else(|| ai.preferred().map(|model| model.name.clone()));
        let used = chosen(current);
        let mut groups = Vec::new();
        for ai in self.overview.ais.iter().filter(|ai| ai.enabled) {
            let usual = ai.preferred().map(|model| &model.name);
            let models = ai.models.iter().filter(|model| model.shown || Some(&model.name) == usual).map(|model| {
                let standard =
                    if Some(&model.name) == usual { format!(" ({})", self.language.get("is_standard")) } else { String::new() };
                let checked = ai.id == current.id && Some(&model.name) == used.as_ref();
                (Some(model.name.clone()), SharedString::from(format!("{}{standard}", model.label)), checked)
            });
            let mut models: Vec<_> = models.collect();
            if models.is_empty() {
                // The agents have not told their models yet.
                models.push((None, ai.name.clone().into(), ai.id == current.id));
            }
            let state = match ai.account {
                Account::LoggedOut => format!(" ({})", self.language.get("not_logged_in")),
                _ => String::new(),
            };
            groups.push((ai.id.clone(), SharedString::from(format!("{}{state}", ai.name)), models));
        }
        let shown = current.models.iter().find(|model| Some(&model.name) == used.as_ref());
        let label = shown.map_or(current.name.clone(), |model| format!("{} · {}", current.name, model.label));
        let maisbot = cx.entity().downgrade();
        let button = Button::new("model").small().ghost().label(label).dropdown_caret(true);
        Some(button.dropdown_menu_with_anchor(Anchor::BottomLeft, move |menu, _, _| {
            let menu = menu.scrollable(true).max_h(px(420.));
            groups.iter().enumerate().fold(menu, |menu, (ix, (ai, name, models))| {
                let menu = if ix > 0 { menu.separator() } else { menu };
                models.iter().fold(menu.label(name.clone()), |menu, (model, label, checked)| {
                    let (maisbot, ai, model) = (maisbot.clone(), ai.clone(), model.clone());
                    menu.item(PopupMenuItem::new(label.clone()).checked(*checked).on_click(move |_, _, cx| {
                        _ = maisbot.update(cx, |this, cx| {
                            this.choose_ai(ai.clone(), model.clone());
                            cx.notify();
                        });
                    }))
                })
            })
        }))
    }

    pub fn open_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Without a device only a chat can start right away.
        let files =
            if self.overview.devices.iter().any(|device| device.online) { folders::Files::Empty } else { folders::Files::Chat };
        self.picker = Some(Picker::new(files, window, cx));
        (self.menu, self.panel, self.error) = (false, None, None);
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

    /// The buttons that bring the changes out of the session.
    fn folder_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let info = self.current().filter(|_| self.may_edit())?;
        let text = |key| self.language.get(key);
        let project = self.overview.projects.iter().find(|project| project.id == info.project)?;
        let write = project.folder.as_ref().map(|folder| {
            let button = Button::new("folder-apply").small().label(text("to_folder")).tooltip(folder.path.clone());
            let button = button.disabled(self.writing);
            button.on_click(cx.listener(|this, _, _, cx| {
                this.publish = None;
                this.apply(None, cx);
            }))
        });
        let undo = info.applied.then(|| {
            let button = Button::new("folder-undo").small().ghost().label(text("undo_folder")).disabled(self.writing);
            button.on_click(cx.listener(|this, _, _, cx| {
                this.publish = None;
                this.change_folder(|session| Call::Undo { session }, cx);
            }))
        });
        let publish = Button::new("publish-open-page").small().label(text("publish_open")).selected(self.publish.is_some());
        let publish = publish.on_click(cx.listener(|this, _, window, cx| this.open_publish(window, cx)));
        let bar = h_flex().w_full().p_2().gap_2().border_b_1().border_color(cx.theme().border);
        Some(bar.children(write).children(undo).child(publish))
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

    /// Opens the web server of the VM in the user's own browser. With several or none a small window tells more.
    pub fn preview(&mut self, cx: &mut Context<Self>) {
        match self.browser.ports.as_deref() {
            Some(&[port]) => self.open_preview(port, cx),
            _ => self.browser.asks = true,
        }
        cx.notify();
    }

    pub fn open_preview(&mut self, port: u16, cx: &mut Context<Self>) {
        self.browser.asks = false;
        if let Some(chat) = &self.chat {
            self.call(Call::Preview { session: chat.session.clone(), port }, Pending::Preview);
        }
        cx.notify();
    }

    fn watch_ports(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            while this.update(cx, |this, _| this.ask_ports()).is_ok() {
                cx.background_executor().timer(PORTS_PAUSE).await;
            }
        })
    }

    /// Asks while the browser of the VM is shown, one question at a time.
    fn ask_ports(&mut self) {
        let waits = self.pending.values().any(|pending| matches!(pending, Pending::Ports { .. }));
        if let Some(chat) = self.chat.as_ref().filter(|_| self.browser.open && !waits) {
            let session = chat.session.clone();
            self.call(Call::Ports { session: session.clone() }, Pending::Ports { session });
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
        if tab == View::Skills {
            self.ask_skills();
        }
        // Without the pause until the next regular question.
        self.ask_load();
        self.ask_services();
    }

    fn close_views(&mut self, window: &mut Window) {
        self.browser.clear(window);
        self.console.clear();
        self.tell(Call::CloseBrowser);
        self.tell(Call::CloseConsole);
    }

    pub fn shows_services(&self) -> bool {
        self.send.is_some() && self.chat.is_some() && self.panel.is_none() && self.tab() == View::Services
    }

    pub fn waits(&self, for_this: impl Fn(&Pending) -> bool) -> bool {
        self.pending.values().any(for_this)
    }

    pub fn shows_machine(&self) -> bool {
        self.chat.is_some() && self.panel.is_none() && self.tab() == View::Machine
    }

    /// Whether the open session has more than its chat.
    fn shows_files(&self) -> bool {
        self.current().is_none_or(|info| self.has_machine(&info.project) && !info.planner)
    }

    fn tabs(&self) -> &'static [(View, &'static str)] {
        if self.current().is_some_and(|info| info.planner) {
            &PROJECT_TABS
        } else if self.shows_files() {
            &TABS
        } else {
            &TABS[..1]
        }
    }

    fn tab(&self) -> View {
        let open = self.chat.as_ref().and_then(|chat| self.tabs.get(&chat.session)).copied().unwrap_or_default();
        if self.tabs().iter().any(|(tab, _)| *tab == open) { open } else { View::Chat }
    }

    pub fn show_chat(&mut self, cx: &mut Context<Self>) {
        self.show_tab(View::Chat);
        cx.notify();
    }

    pub fn archive(&mut self, session: String, archived: bool, cx: &mut Context<Self>) {
        self.error = None;
        self.call(Call::ArchiveSession { session, archived }, if archived { Pending::Panel } else { Pending::Nothing });
        cx.notify();
    }

    pub fn show_tasks(&mut self, cx: &mut Context<Self>) {
        self.show_tab(View::Tasks);
        cx.notify();
    }

    /// Opens the planner of the project, or waits until the hub has told about it.
    pub fn open_project(&mut self, project: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.unfolded.insert(project.into());
        let planner = self.overview.sessions.iter().find(|info| info.planner && info.project == project);
        match planner.map(|info| info.id.clone()) {
            Some(planner) => {
                self.wanted = None;
                self.open(planner, window, cx);
            }
            None => self.wanted = Some(project.into()),
        }
    }

    fn show_tab(&mut self, tab: View) {
        if let Some(chat) = &self.chat {
            self.tabs.insert(chat.session.clone(), tab);
        }
    }

    /// The tabs of the session and the view of the open one.
    fn render_session(&self, narrow: bool, window: &Window, cx: &mut Context<Self>) -> Div {
        let open = self.tab();
        let shown = self.tabs();
        let tabs = TabBar::new("tabs")
            .selected_index(shown.iter().position(|(tab, _)| *tab == open).unwrap_or_default())
            .children(shown.iter().map(|(_, key)| Tab::new().label(self.language.get(key))))
            .on_click(cx.listener(|this, ix: &usize, window, cx| {
                if let Some((tab, _)) = this.tabs().get(*ix) {
                    this.show_tab(*tab);
                }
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
        let start = self.starting();
        let shows_tabs = start.is_none() && self.picker.is_none() && self.panel.is_none();
        let device = self.current().filter(|_| shows_tabs && !narrow && self.shows_files());
        let device = device.and_then(|info| Some((info.device.clone()?, Kind::Session(info.id.clone()))));
        let device = device.map(|(name, kind)| {
            let button = Button::new("device").xsmall().ghost().label(name).tooltip(self.language.get("move_session"));
            let button = button.on_click(cx.listener(move |this, _, window, cx| this.open_panel(kind.clone(), window, cx)));
            div().flex_none().self_center().px_2().child(button)
        });
        let bar = self
            .bar(cx)
            .children(menu)
            .when(shows_tabs, |bar| {
                bar.items_start().child(div().h(scaled(TAB_HEIGHT)).flex_1().min_w_0().overflow_hidden().child(tabs))
            })
            .children(device);
        let view = match open {
            _ if self.panel.is_some() => {
                let render = |panel: &Panel| match panel.kind {
                    Kind::Access => self.render_access(panel.page(self.language, cx), cx).into_any_element(),
                    Kind::Ais => self.render_ais(panel.page(self.language, cx), cx).into_any_element(),
                    Kind::Connectors => self.render_connectors(panel.page(self.language, cx), cx).into_any_element(),
                    Kind::Find => self.render_find(panel.page(self.language, cx), cx).into_any_element(),
                    Kind::Load => self.render_loads(panel.page(self.language, cx), cx).into_any_element(),
                    _ => panel.render(
                        &self.overview,
                        self.language,
                        self.error.is_some(),
                        &self.settings,
                        self.render_move(panel, cx).or_else(|| self.render_project_tools(panel, cx)),
                        cx,
                    ),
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
            _ if start.is_some() => {
                div().size_full().children(start.map(|start| self.render_start(&start, cx))).into_any_element()
            }
            View::Chat => self.render_chat(cx).into_any_element(),
            View::Tasks => self.render_tasks(cx).into_any_element(),
            View::Automations => self.render_automations(cx).into_any_element(),
            View::Sessions => self.render_sessions(cx).into_any_element(),
            View::Skills => self.render_skills(cx).into_any_element(),
            View::Changes => {
                let view = match (&self.plan, &self.publish) {
                    (_, Some(publish)) => self.render_publish(publish, cx),
                    (Some(plan), _) => plan.render(self.language, self.writing, cx),
                    _ => self.changes.render(self.language, self.last_state(), narrow, cx),
                };
                let view = div().flex_1().min_h_0().w_full().child(view);
                v_flex().size_full().children(self.folder_bar(cx)).child(view).into_any_element()
            }
            View::Files => self.files.render(self.language, narrow, cx),
            View::Browser => self.browser.render(self.language, cx),
            View::Console => self.console.render(self.language, window, cx),
            View::Services => self.render_services(cx).into_any_element(),
            View::Machine => self.render_machine(cx).into_any_element(),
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
                            text.text_sm().font_family(cx.theme().mono_font_family.clone()).max_h(scaled(200.)).overflow_hidden()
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

    /// The field for messages with everything that belongs to it.
    pub fn render_composer(&self, stop: Option<String>, model: bool, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let stop = stop.map(|session| {
            let button = Button::new("stop").small().danger().label(text("stop"));
            button
                .on_click(cx.listener(move |this, _, _, _| this.call(Call::Stop { session: session.clone() }, Pending::Nothing)))
        });
        let session = self.chat.as_ref().map(|chat| Whose::Session(chat.session.clone()));
        let whose = self.starting().map(Whose::Next).or(session);
        let label = if matches!(self.starting(), Some(Start::Session(_))) { "start_session" } else { "send" };
        let waits = self.send.is_none() || self.creating || self.speech.will_send() || !self.pictures.is_ready();
        let send = Button::new("send").small().primary().disabled(waits).label(text(label));
        let send = send.on_click(cx.listener(|this, _, window, cx| this.send_message(window, cx)));
        let maisbot = cx.entity().downgrade();
        let field = Textarea::new(&self.message).aria_label(text("message")).disabled(self.speech.is_hearing());
        let field = field.on_paste(move |item, _, cx| maisbot.update(cx, |this, cx| this.paste(item, cx)).unwrap_or_default());
        v_flex()
            .w_full()
            .p_2()
            .gap_2()
            .bg(cx.theme().sidebar)
            .drag_over::<ExternalPaths>(|style, _, _, cx| style.bg(cx.theme().accent))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _, cx| this.attach_paths(paths.paths(), cx)))
            // The field takes no keys while somebody speaks, but Enter still sends.
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let typing = this.message.read(cx).focus_handle(cx).is_focused(window);
                if typing && this.speech.is_hearing() && event.keystroke.key == "enter" && !event.keystroke.modifiers.shift {
                    this.send_message(window, cx);
                    cx.stop_propagation();
                }
            }))
            .children(self.render_attached(cx))
            .child(field)
            .children(self.render_speech(cx))
            .children(self.render_missing_login(self.chosen_ai(), cx))
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .children(model.then(|| self.model_button(cx)).flatten())
                    .children(whose.and_then(|whose| self.tools_button(whose, cx)))
                    .child(div().flex_1())
                    .children(stop)
                    .child(self.picture_button(cx))
                    .child(self.dictate_button(cx))
                    .child(send),
            )
    }

    /// What the AIs may use in all sessions of the project.
    fn render_project_tools(&self, panel: &Panel, cx: &mut Context<Self>) -> Option<Div> {
        let Kind::Project(id) = &panel.kind else { return None };
        let button = self.tools_button(Whose::Project(id.clone()), cx)?;
        let hint = self.hint(self.language.get("tools_project_hint"), cx);
        Some(v_flex().w_full().items_start().gap_1().child(div().ml(scaled(-8.)).child(button)).child(hint))
    }

    fn render_chat(&self, cx: &mut Context<Self>) -> Div {
        let Some(chat) = &self.chat else { return div() };
        let busy = self.current().is_some_and(|info| info.working || info.waiting > 0);
        let works = self.current().is_some_and(|info| info.working) && !chat.is_lively();
        let works = works.then(|| {
            let line = h_flex().w_full().max_w(scaled(820.)).mx_auto().px_4().py_1().gap_2();
            line.child(Spinner::new().small()).child(self.hint(self.language.get("works"), cx))
        });
        let composer = self.may_edit().then(|| {
            let composer = self.render_composer(busy.then(|| chat.session.clone()), true, cx);
            composer.border_t_1().border_color(cx.theme().border)
        });
        let planner = self.current().is_some_and(|info| info.planner);
        let history = if planner && chat.is_empty() {
            self.render_new_plan(cx).into_any_element()
        } else {
            chat.render(self.language, self.may_edit(), self.speech.reading(), self.known_pictures(), cx).into_any_element()
        };
        let tasks = if planner { self.render_task_bar(cx) } else { None };
        let archived = self.current().is_some_and(|info| info.archived);
        let archived = archived.then(|| self.hint(self.language.get("is_archived"), cx).w_full().px_4().py_1());
        let below = v_flex().w_full().flex_none().children(works).children(tasks).children(archived).children(composer);
        v_flex().size_full().min_w_0().child(history).child(below)
    }
}

impl Render for Maisbot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let large = self.render_large(cx);
        let root = v_flex().size_full().relative().bg(cx.theme().background).text_color(cx.theme().foreground);
        let root = root.on_action(cx.listener(|this, _: &OpenSearch, window, cx| this.open_search(window, cx)));
        if let State::LoggedOut(reason) = &self.state {
            return root.child(self.render_login(reason.clone(), cx));
        }
        let proof = self.access.proof.as_ref().map(|proof| self.render_proof(proof, cx));
        let (narrow, border) = (is_narrow(window), cx.theme().border);
        if narrow {
            let view = if self.menu { self.render_sidebar(cx) } else { self.render_session(true, window, cx) };
            // A phone needs its height for the session itself.
            let status = self.menu.then(|| self.render_status(cx));
            return root.child(div().flex_1().min_h_0().w_full().child(view)).children(proof).children(status).children(large);
        }
        let status = self.render_status(cx);
        let column = || div().h_full().min_w_0();
        root.child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_start()
                .child(column().w(scaled(SIDEBAR)).flex_none().border_r_1().border_color(border).child(self.render_sidebar(cx)))
                .child(column().flex_1().child(self.render_session(false, window, cx))),
        )
        .children(proof)
        .child(status)
        .children(large)
    }
}
