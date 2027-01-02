//! State and layout of the whole window.
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    time::Duration,
};

use futures_channel::mpsc::UnboundedSender;
use futures_util::StreamExt;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{InputEvent, InputState, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{
    API_VERSION, AccessKind, Account, Ai, CONSOLE, Call, ChatInfo, ClientMessage, DeviceLoad, FRAME, FolderPlace, LOGIN_NEEDED,
    Login, Overview, Permission, ProjectInfo, Reply, Role, ScreenInput, ServerMessage, SessionInfo, TurnRequest,
};

use crate::{
    access::AccessView,
    ais::{self, AisView},
    automations::AutomationsView,
    chat::{Chat, WIDTH},
    connectors::{ConnectorsView, Wanted},
    console::Console,
    files::{Files, SaveFile},
    find::{FindView, OpenSearch},
    folders::{self, Picker, Plan, last_name},
    frame,
    look::{self, scaled},
    memory::MemoryView,
    panels::{Kind, Panel, Part, SPANS, TABS, since},
    pictures::Pictures,
    platform::{self, Connection, Event, Settings},
    publish::{Publish, Step},
    runners::RunnersView,
    screen::{Screen, key_input},
    search::SearchView,
    servers::Web,
    services::{self, ServicesView},
    size::SizeForm,
    skills::SkillsView,
    speech::Speech,
    start::Start,
    switches::Whose,
    talk::{Ways, Wishes},
    tasks::TasksView,
    text::Language,
    tree::Sign,
    views::{Seen, Tabs, View},
};

/// Of the side bar; it grows with the text.
const SIDEBAR: f32 = 240.;
/// If less than this is left beside the side bar, it and the session take turns.
const NARROW: f32 = 620.;

pub fn is_narrow(window: &Window) -> bool {
    window.viewport_size().width < scaled(SIDEBAR).to_pixels(window.rem_size()) + px(NARROW)
}

/// Height of the line above a session, and of the first and last line of the side bar.
pub const BAR: f32 = 38.;

/// What to do with the answer to a call.
pub enum Pending {
    /// A note is saved.
    Memory,
    /// The new session gets this message.
    Start {
        message: String,
    },
    /// An empty chat of this session.
    NewChat {
        session: String,
    },
    /// A copy of a chat in a new VM, with the message that it was made before.
    Forked {
        text: String,
    },
    /// The VM of the session runs.
    StartVm {
        session: String,
    },
    /// The VM of the session has stopped.
    StopVm {
        session: String,
    },
    /// The session has another device now.
    Moved,
    Files {
        session: String,
    },
    Changed {
        session: String,
    },
    Moments {
        session: String,
    },
    /// The text of a file, or with `old` the one that it is compared with.
    File {
        session: String,
        path: String,
        at: maisbot_api::Point,
        old: bool,
    },
    SaveFile {
        session: String,
        path: String,
    },
    InVm {
        session: String,
    },
    Picture {
        id: String,
    },
    AddDocument {
        ticket: u64,
    },
    /// The original comes, to be saved under this name.
    Document {
        name: String,
    },
    /// Opens in the user's own browser, with this path.
    Preview {
        path: String,
    },
    /// Opens in the view of the interface.
    Web {
        session: String,
        number: u8,
        path: String,
    },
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
    /// The page closes.
    Panel,
    /// The page of a project stays.
    Saved,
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
    WebSearch(Box<Call>),
    Load,
    Nothing,
}

/// What happens in a new session after it has opened.
pub enum Then {
    /// The AI gets this message.
    Ask(String),
    /// It only stands in the field.
    Write(String),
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
    pub search: SearchView,
    pub send: Option<UnboundedSender<String>>,
    next_id: u64,
    pending: HashMap<u64, Pending>,
    overview: Overview,
    /// Projects and VMs whose lines the side bar shows, by their ids.
    pub unfolded: HashSet<String>,
    pub chat: Option<Chat>,
    pub files: Files,
    /// Those of the sessions that were open before, with texts that are not saved.
    pub other_files: HashMap<String, Files>,
    pub screen: Screen,
    pub web: Web,
    /// Of the open session, by the numbers of their tabs.
    pub consoles: BTreeMap<u8, Console>,
    pub services: ServicesView,
    pub tasks: TasksView,
    pub find: FindView,
    pub skills: SkillsView,
    /// Chats with something that the user has not looked at.
    pub unseen: HashSet<i64>,
    /// Messages of the system about chats, to take them away again.
    pub shown: HashMap<i64, SharedString>,
    /// Projects whose archive is open.
    pub archives: HashSet<String>,
    /// VMs of which the side bar shows all chats.
    pub all_chats: HashSet<String>,
    pub automations: AutomationsView,
    pub memory: MemoryView,
    /// A new project that opens as soon as it is known.
    wanted: Option<String>,
    /// A new session that opens as soon as its chat is known.
    opening: Option<(String, Then)>,
    /// Open while a new project is described.
    pub picker: Option<Picker>,
    /// Whether the mouse went down on the bar and may move the window.
    pub grabbed: bool,
    /// Settings, shown instead of the session.
    pub panel: Option<Panel>,
    /// Shown instead of the changes while they are written to the folder.
    pub plan: Option<Plan>,
    /// Shown instead of the changes while they are published.
    pub publish: Option<Publish>,
    pub writing: bool,
    /// A diff is on its way, and whether the files changed again since.
    pub loading: Option<bool>,
    /// Id of the chosen AI.
    ai: Option<String>,
    /// The chosen model of each AI.
    models: HashMap<String, String>,
    pub tabs: HashMap<String, Tabs>,
    pub seen: Seen,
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
    pub wishes: Wishes,
    pub speech: Speech,
    pub error: Option<SharedString>,
    /// What devices and VMs use, with the last minutes.
    pub load: Vec<DeviceLoad>,
    /// The device whose default size is being changed.
    pub device_size: Option<(String, SizeForm)>,
    pub runners: RunnersView,
    _watch_load: Task<()>,
    _watch_vm: Task<()>,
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
        let search = SearchView::new(window, cx);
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
        let (here, this) = (window.window_handle(), cx.weak_entity());
        cx.on_system_notification_response(move |response, cx| {
            let Some(Ok(chat)) = response.tag.split('.').next().map(str::parse) else { return };
            here.update(cx, |_, window, cx| {
                cx.activate(true);
                window.activate_window();
                this.update(cx, |this, cx| this.open_news(chat, window, cx)).ok();
            })
            .ok();
        });
        let look = cx.observe_window_appearance(window, |this, window, cx| {
            look::apply(&this.settings, window, cx);
            this.files.repaint(cx);
        });
        let subscriptions = subscriptions.into_iter().chain([look]).collect();
        let mut this = Self {
            state: State::LoggedOut(None),
            access,
            connectors: ConnectorsView::default(),
            search,
            ais,
            files: Files::default(),
            other_files: HashMap::new(),
            screen: Screen::new(window, cx),
            web: Web::default(),
            consoles: BTreeMap::new(),
            services: ServicesView::new(window, cx),
            tasks: TasksView::new(window, cx),
            find: FindView::new(window, cx),
            skills: SkillsView::default(),
            unseen: HashSet::new(),
            shown: HashMap::new(),
            archives: HashSet::new(),
            all_chats: HashSet::new(),
            automations: AutomationsView::new(window, cx),
            memory: MemoryView::new(window, cx),
            wanted: None,
            opening: None,
            picker: None,
            grabbed: false,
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
            seen: Seen::default(),
            menu: true,
            start: None,
            creating: false,
            name,
            device: None,
            start_tools: BTreeMap::new(),
            hub,
            message,
            wishes: Default::default(),
            pictures: Pictures::default(),
            speech: Speech::default(),
            error: None,
            load: Vec::new(),
            device_size: None,
            runners: RunnersView::default(),
            _watch_load: Self::watch_load(window, cx),
            _watch_vm: Self::watch_vm(window, cx),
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
        self.ais.clear();
        self.connectors = ConnectorsView::default();
        (self.panel, self.picker, self.menu) = (None, None, true);
        platform::save(&self.settings);
        self.connection = Task::ready(());
        self.send = None;
        (self.overview, self.load) = (Overview::default(), Vec::new());
        self.chat = None;
        (self.start, self.creating) = (None, false);
        self.unfolded.clear();
        (self.files, self.other_files) = (Files::default(), HashMap::new());
        self.state = State::LoggedOut(reason);
        cx.notify();
    }

    /// Keeps a connection open until the login is refused. After a loss it goes on where it was.
    pub fn connect(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.state = State::Connecting;
        cx.notify();
        let url = platform::socket_url(&self.settings.hub, "/client");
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
                    this.screen.clear(window);
                    this.consoles.values_mut().for_each(|console| console.open = false);
                    this.pending.clear();
                    this.pictures.papers.lose();
                    (this.creating, this.opening) = (false, None);
                    this.drop_proof();
                    this.loading = None;
                    this.files.lose();
                    this.other_files.values_mut().for_each(Files::lose);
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
            Some((&FRAME, jpeg)) if self.screen.open => self.screen.show(jpeg, self.language, window),
            Some((&CONSOLE, [number, output @ ..])) => match self.consoles.get_mut(number).filter(|console| console.open) {
                Some(console) => console.print(output),
                None => return,
            },
            _ => return,
        }
        cx.notify();
    }

    fn receive(&mut self, message: ServerMessage, send: &UnboundedSender<String>, window: &mut Window, cx: &mut Context<Self>) {
        match message {
            ServerMessage::Refused(reason) => {
                if reason == LOGIN_NEEDED {
                    return self.log_out(None, cx);
                }
                // With another version the login itself is still good, so it is there again after an update.
                let key = self.settings.key.clone();
                self.log_out(Some(reason.into()), cx);
                self.settings.key = key;
                return platform::save(&self.settings);
            }
            ServerMessage::Overview(overview) => {
                let known = |overview: &Overview, id: i64| overview.chats.iter().any(|info| info.id == id);
                let gone = |chat: &&Chat| known(&self.overview, chat.id) && !known(&overview, chat.id);
                let gone = self.chat.as_ref().filter(gone).map(|chat| chat.session.clone());
                self.look_for_news(&overview, window, cx);
                self.overview = overview;
                self.refresh_ai(window, cx);
                if let Some(project) = self.wanted.take() {
                    self.open_project(&project, Part::Sessions, window, cx);
                }
                if let Some((session, then)) = self.opening.take() {
                    self.open_new(session, then, window, cx);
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
                    if platform::was_in_settings() {
                        self.open_panel(Kind::Settings, window, cx);
                    }
                    if self.unfolded.is_empty() {
                        let first = self.overview.projects.iter().find(|project| !project.chats);
                        let first = first.map(|project| project.id.clone());
                        let mine = |info: &&SessionInfo| !info.planner && !info.archived && Some(&info.project) == first.as_ref();
                        let last = self.overview.sessions.iter().filter(mine).max_by_key(|info| (info.working, info.at));
                        self.unfolded = last.map(|info| info.id.clone()).into_iter().chain(first).collect();
                    }
                }
                if let Some(session) = gone {
                    // Deleted, perhaps in another window.
                    self.chat = None;
                    if self.overview.sessions.iter().any(|info| info.id == session) {
                        let (panel, picker, start) = (self.panel.take(), self.picker.take(), self.start.take());
                        self.open(session, window, cx);
                        (self.panel, self.picker, self.start) = (panel, picker, start);
                    } else {
                        self.close_views(window);
                    }
                }
                if let Some(Start::Session(id)) = &self.start
                    && !self.overview.projects.iter().any(|project| project.id == *id)
                {
                    self.start = None;
                }
            }
            ServerMessage::Records { chat: id, records } => {
                if let Some(chat) = self.chat.as_mut().filter(|chat| chat.id == id) {
                    let mut back = false;
                    for record in records {
                        if let Some(new) = chat.after(&record) {
                            (*chat, back) = (new, true);
                            break;
                        }
                        chat.add(record, self.language, cx);
                    }
                    chat.show_goal();
                    if back {
                        self.follow();
                    }
                }
            }
            ServerMessage::Draft { chat: id, number, text } => {
                if let Some(chat) = self.chat.as_mut().filter(|chat| chat.id == id) {
                    chat.write(number, &text, cx);
                }
            }
            ServerMessage::SummingUp { chat: id, now } => {
                if let Some(chat) = self.chat.as_mut().filter(|chat| chat.id == id) {
                    chat.sums_up = now;
                }
            }
            ServerMessage::FilesChanged { session } => {
                if self.chat.as_ref().is_some_and(|chat| chat.session == session) {
                    self.load_files();
                }
            }
            ServerMessage::Program { command } => self.screen.set_command(command, window, cx),
            ServerMessage::ScreenClosed { reason } => {
                self.screen.clear(window);
                self.screen.closed = Some(reason.into());
            }
            ServerMessage::ConsoleClosed { number, reason } => {
                if let Some(console) = self.consoles.get_mut(&number) {
                    (console.open, console.closed) = (false, Some(reason.into()));
                }
            }
            ServerMessage::Answer { id, result } => match (self.pending.remove(&id), result) {
                (Some(Pending::Start { message }), Ok(Reply::Created(id))) => self.open_new(id, Then::Ask(message), window, cx),
                (Some(Pending::Forked { text }), Ok(Reply::Created(id))) => self.open_new(id, Then::Write(text), window, cx),
                (Some(Pending::NewChat { session }), Ok(Reply::Chat(id))) => {
                    self.unfolded.insert(session.clone());
                    self.open_chat(session, id, window, cx);
                    self.message.update(cx, |state, cx| state.focus(window, cx));
                }
                (
                    Some(
                        pending @ (Pending::Files { .. }
                        | Pending::Changed { .. }
                        | Pending::Moments { .. }
                        | Pending::File { .. }
                        | Pending::SaveFile { .. }),
                    ),
                    result,
                ) => self.files_answer(pending, result, window, cx),
                (Some(Pending::Picture { id }), Ok(Reply::Picture(picture))) => self.pictures.receive(id, picture),
                (Some(Pending::AddDocument { ticket }), result) => {
                    let document = match result {
                        Ok(Reply::Document(document)) => Some(document),
                        Ok(_) => None,
                        Err(error) => {
                            self.error = Some(self.language.get(&error));
                            None
                        }
                    };
                    self.pictures.papers.receive(ticket, document);
                }
                (Some(Pending::Document { name }), Ok(Reply::Data(data))) => self.save_document(name, data, cx),
                (Some(Pending::InVm { session }), result) => self.vm_answer(session, result, window, cx),
                (Some(Pending::Web { session, number, path }), Ok(Reply::Preview(url))) => {
                    self.web_answer((&session, number), &(url + &path), window, cx);
                }
                (Some(Pending::Web { number, .. }), Err(error)) => self.web_refused(number, &error, cx),
                (Some(Pending::Preview { path }), Ok(Reply::Preview(url))) => cx.open_url(&(url + &path)),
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
                    if self.access.found.take().is_some() {
                        self.runners.connected();
                    }
                    self.access.code.update(cx, |state, cx| state.set_value("", window, cx));
                    self.call(Call::Access, Pending::Access);
                }
                (Some(Pending::Pair { code }), Ok(Reply::Pair(info))) => {
                    // Runners have a page of their own.
                    if info.kind == AccessKind::Runner && !self.shows_panel(&Kind::Runners) {
                        self.open_panel(Kind::Runners, window, cx);
                        self.runners.connect();
                    }
                    self.access.found = Some((code, info));
                }
                (Some(Pending::Connectors(wanted)), result) => self.connectors_answer(wanted, result, window, cx),
                (Some(Pending::Search { text }), Ok(Reply::Found(hits))) => self.found(&text, hits),
                (Some(Pending::Task), Ok(_)) => self.tasks.close(),
                (Some(Pending::Automation), Ok(_)) => self.automations.close(),
                (Some(Pending::Memory), Ok(_)) => self.memory.close(),
                (Some(Pending::Services(wanted)), result) => self.services_answer(wanted, result, window, cx),
                (Some(Pending::WebSearch(call)), result) => self.search_answer(*call, result, window, cx),
                (Some(Pending::Ais(wanted, call)), result) => self.ais_answer(wanted, *call, result, window, cx),
                (Some(Pending::Panel), Ok(_)) => self.panel = None,
                (Some(Pending::Saved), Ok(_)) => {
                    if let Some(panel) = &mut self.panel {
                        panel.saved = true;
                    }
                }
                (Some(Pending::Moved), Ok(_)) => {
                    if let Some(panel) = &mut self.panel {
                        (panel.busy, panel.device) = (false, None);
                    }
                }
                (Some(Pending::NewProject), Ok(Reply::Created(id))) => {
                    self.picker = None;
                    self.unfolded.insert(id.clone());
                    self.open_project(&id, Part::Sessions, window, cx);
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
            let call = Call::Follow { session: chat.session.clone(), chat: chat.id, after: chat.last };
            self.call(call, Pending::Nothing);
        }
    }

    pub fn shows(&self, session: &str) -> bool {
        self.chat.as_ref().is_some_and(|chat| chat.session == session)
    }

    /// The chats of a session, first the ones at work and then the ones that somebody wrote in last.
    pub fn chats_of(&self, session: &str) -> Vec<&ChatInfo> {
        let mut chats: Vec<_> = self.overview.chats.iter().filter(|chat| chat.session == session).collect();
        chats.sort_by_key(|chat| std::cmp::Reverse((chat.working, chat.waiting > 0, chat.at, chat.id)));
        chats
    }

    /// Opens the session with the chat that was used last.
    pub fn open(&mut self, session: String, window: &mut Window, cx: &mut Context<Self>) {
        let shown = self.chat.as_ref().filter(|chat| chat.session == session).map(|chat| chat.id);
        if let Some(chat) = shown.or_else(|| self.chats_of(&session).first().map(|chat| chat.id)) {
            self.open_chat(session, chat, window, cx);
        }
    }

    /// Opens a session that the hub has just made, as soon as its chat is known.
    fn open_new(&mut self, session: String, then: Then, window: &mut Window, cx: &mut Context<Self>) {
        if self.chats_of(&session).is_empty() {
            self.opening = Some((session, then));
            return;
        }
        self.unfolded.insert(session.clone());
        match then {
            Then::Ask(message) => self.started(session, message, window, cx),
            Then::Write(text) => self.forked(session, text, window, cx),
        }
    }

    pub fn open_chat(&mut self, session: String, chat: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.unseen.remove(&chat);
        if let Some(tag) = self.shown.remove(&chat) {
            cx.dismiss_system_notification(&tag).detach();
        }
        let (same_vm, same) = self.chat.as_ref().map_or((false, false), |old| (old.session == session, old.id == chat));
        if !same {
            self.stop_reading(cx);
            self.speech.keep();
            self.wishes.plan = false;
            self.pictures.forget();
        }
        // Everything but the chat belongs to the VM and stays.
        if !same_vm {
            self.close_views(window);
            self.tasks.close();
            self.automations.close();
            let files = std::mem::replace(&mut self.files, self.other_files.remove(&session).unwrap_or_default());
            if let Some(old) = &self.chat {
                self.other_files.insert(old.session.clone(), files);
            }
            (self.plan, self.publish, self.writing) = (None, None, false);
        }
        if !same {
            self.chat = Some(Chat::new(session, chat));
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
        let nothing = text.is_empty() && self.pictures.is_empty();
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
        let (session, chat) = (chat.session.clone(), Some(chat.id));
        let (ai, model) = (ai.id.clone(), self.chosen_model(ai));
        // The planner plans in any case.
        let plan = self.wishes.plan && !self.current().is_some_and(|info| info.planner);
        let effort = self.wishes.effort;
        let (pictures, documents) = (self.pictures.take(), self.pictures.papers.take());
        let request = TurnRequest { session, chat, ai, model, prompt, pictures, documents, effort, plan, summarize: false };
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

    pub fn current_chat(&self) -> Option<&ChatInfo> {
        let id = self.chat.as_ref()?.id;
        self.overview.chats.iter().find(|info| info.id == id)
    }

    /// The name of a chat. An empty one has none yet.
    pub fn chat_name(&self, info: &ChatInfo) -> SharedString {
        if info.title.is_empty() { self.language.get("new_chat") } else { info.title.clone().into() }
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
        self.files.repaint(cx);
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

    /// The line above the session.
    fn bar(&self, cx: &Context<Self>) -> Div {
        let theme = cx.theme();
        // Lies below the rest, so that the open tab covers it and belongs to its view.
        let line = div().absolute().left_0().bottom_0().w_full().h_px().bg(theme.border);
        let bar = h_flex().relative().w_full().h(scaled(BAR)).flex_none().gap_2().bg(theme.tab_bar).child(line);
        self.moves_window(bar, cx)
    }

    /// Where the user is, at the end of the line with the tabs.
    fn render_title(&self, cx: &Context<Self>) -> Option<Div> {
        let title = || h_flex().flex_1().min_w(scaled(120.)).justify_end().pl_2().pr_4().gap_1p5().text_sm();
        let project = |id: &str| self.projects().iter().find(|project| project.id == id).map(|project| project.name.clone());
        let page = match self.panel.as_ref().map(|panel| &panel.kind) {
            Some(Kind::Project(id)) => Some(project(id)),
            Some(Kind::Session(_) | Kind::Chat(..)) => None,
            Some(kind) => Some(TABS.iter().any(|(tab, _)| tab == kind).then(|| self.language.get("settings").to_string())),
            None if self.picker.is_some() => Some(None),
            None => self.starting().map(|start| if let Start::Session(id) = start { project(&id) } else { None }),
        };
        if let Some(name) = page {
            return name.map(|name| title().child(div().min_w_0().truncate().child(name)));
        }
        let info = self.current()?;
        let project = self.projects().iter().find(|project| project.id == info.project && !project.chats);
        let (muted, name) = (cx.theme().muted_foreground, project.map(|project| SharedString::from(project.name.clone())));
        // The project, the VM and the chat. Without a VM a chat is all there is.
        let place = if info.planner {
            Some(self.language.get("planner"))
        } else {
            project.map(|_| SharedString::from(info.title.clone()))
        };
        let last = if project.is_some() {
            self.current_chat().map(|chat| self.chat_name(chat))
        } else {
            Some(info.title.clone().into())
        };
        let before = name.into_iter().chain(place).map(|name| {
            let name = div().min_w_0().truncate().child(name);
            h_flex().flex_none().max_w(relative(0.3)).gap_1p5().text_color(muted).child(name).child("/")
        });
        Some(title().children(before).children(last.map(|name| div().min_w_0().truncate().child(name))))
    }

    /// Whether it matters which device a VM is on.
    pub fn several_devices(&self) -> bool {
        self.overview.devices.len() > 1
    }

    /// Below the side bar: how many VMs run, or what is missing. A click shows all devices with their VMs.
    pub fn render_foot(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let vms = self.overview.sessions.iter().filter(|info| info.runs).count();
        let (ready, state) = if matches!(self.state, State::Connecting) {
            (false, text("connecting"))
        } else if !self.overview.devices.iter().any(|device| device.online) {
            (false, text("no_device"))
        } else if !self.overview.agents {
            (false, text("agents_starting"))
        } else {
            let state = match vms {
                0 => text("no_vm_runs"),
                1 => text("one_vm_runs"),
                _ => text("vms_run").replace("{}", &vms.to_string()).into(),
            };
            (true, state)
        };
        let theme = cx.theme();
        let dot = div().flex_none().size(scaled(7.)).rounded_full();
        let dot = match (ready, vms) {
            (true, 1..) => dot.bg(theme.success),
            // As beside a VM that is off.
            (true, 0) => dot.border_1().border_color(theme.muted_foreground),
            (false, _) => dot.bg(theme.warning),
        };
        let line = h_flex()
            .w_full()
            .gap(scaled(10.))
            .text_color(theme.muted_foreground)
            .child(dot)
            .child(div().flex_1().min_w_0().truncate().child(state))
            .child(gpui_kit::component::Icon::new(gpui_kit::assets::IconName::Activity).flex_none());
        let open = self.panel.as_ref().is_some_and(|panel| panel.kind == Kind::Load);
        let button = Button::new("load").accessibility_label(text("load")).tooltip(text("load"));
        let button = button.small().compact().text().w_full().child(line);
        let button = button.on_click(cx.listener(|this, _, window, cx| this.open_panel(Kind::Load, window, cx)));
        let (active, hover) = (theme.sidebar_accent, theme.accent);
        let row = h_flex().size_full().pl(scaled(8.)).pr(scaled(4.)).rounded(theme.radius).child(button);
        let row = if open { row.bg(active) } else { row.hover(|row| row.bg(hover)) };
        div().w_full().h(scaled(BAR)).flex_none().px_1p5().py_1().border_t_1().border_color(theme.border).child(row)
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
        let name = match &kind {
            Kind::Settings
            | Kind::Ais
            | Kind::Access
            | Kind::Runners
            | Kind::Connectors
            | Kind::Memory
            | Kind::Server
            | Kind::Load
            | Kind::Find
            | Kind::Automations => None,
            Kind::Project(id) => self.overview.projects.iter().find(|project| project.id == *id).map(|project| &project.name),
            Kind::Session(id) => self.overview.sessions.iter().find(|session| session.id == *id).map(|session| &session.title),
            Kind::Chat(_, id) => self.overview.chats.iter().find(|chat| chat.id == *id).map(|chat| &chat.title),
        };
        let name = name.cloned().unwrap_or_default();
        if kind == Kind::Server {
            self.check_addresses(cx);
            for (span, days) in SPANS.into_iter().enumerate() {
                self.call(Call::Usage { since: since(days) }, Pending::Usage { span });
            }
        }
        if kind == Kind::Runners {
            self.runners = Default::default();
            self.device_size = None;
        }
        if matches!(kind, Kind::Access | Kind::Runners) {
            (self.access.found, self.access.codes, self.access.key) = (None, None, None);
            (self.access.confirmed, self.access.details) = (false, false);
            self.call(Call::Access, Pending::Access);
        }
        // They lie over the VM or the chat that they are about.
        match &kind {
            Kind::Session(id) if !self.shows(id) => self.open(id.clone(), window, cx),
            Kind::Chat(session, id) if self.chat.as_ref().is_none_or(|chat| chat.id != *id) => {
                self.open_chat(session.clone(), *id, window, cx);
            }
            _ => {}
        }
        self.tasks.close();
        self.memory.close();
        self.automations.close();
        if kind == Kind::Ais {
            self.open_first_ai(window, cx);
        }
        if kind == Kind::Connectors {
            self.open_connectors(cx);
            self.fill_search(window, cx);
        }
        let mut panel = Panel::new(kind, &name, &self.overview, window, cx);
        if let Kind::Session(id) = &panel.kind {
            let info = self.overview.sessions.iter().find(|info| info.id == *id);
            panel.machine = info.is_some_and(|info| self.has_machine(&info.project));
            if panel.machine {
                self.tabs.entry(id.clone()).or_default().settings = true;
            }
        }
        self.panel = Some(panel);
        self.ask_load();
        (self.menu, self.picker, self.error) = (false, None, None);
        cx.notify();
    }

    /// Saves, and then starts the VM again, so that its new size and network count at once.
    pub fn save_and_restart(&mut self, cx: &mut Context<Self>) {
        let Some(Kind::Session(session)) = self.panel.as_ref().map(|panel| panel.kind.clone()) else { return };
        let works = self.overview.sessions.iter().any(|info| info.id == session && info.working);
        if let Some(panel) = &mut self.panel
            && works
            && !std::mem::replace(&mut panel.confirm_restart, true)
        {
            return cx.notify();
        }
        if self.save_panel(cx) {
            self.restart_vm(session, cx);
        }
    }

    pub fn restart_vm(&mut self, session: String, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.panel {
            panel.confirm_restart = false;
        }
        self.error = None;
        self.call(Call::RestartSession { session: session.clone() }, Pending::StopVm { session });
        cx.notify();
    }

    /// Returns whether everything could be read.
    pub fn save_panel(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(panel) = &mut self.panel else { return false };
        let name = panel.name.read(cx).value().trim().to_owned();
        let chat = matches!(panel.kind, Kind::Chat(..));
        let call = match panel.kind.clone() {
            Kind::Settings
            | Kind::Ais
            | Kind::Access
            | Kind::Runners
            | Kind::Connectors
            | Kind::Memory
            | Kind::Server
            | Kind::Load
            | Kind::Find
            | Kind::Automations => return false,
            Kind::Project(project) => {
                let Some(network) = panel.network.read(cx) else {
                    self.error = Some(self.language.get("internet_hosts_wrong"));
                    cx.notify();
                    return false;
                };
                Call::ChangeProject { project, name, network, machine: panel.machine, size: panel.size.read(cx) }
            }
            Kind::Session(session) => {
                let info = self.overview.sessions.iter().find(|info| info.id == session);
                let owner = info.is_some_and(|info| {
                    self.overview.projects.iter().any(|project| project.id == info.project && project.role >= Role::Owner)
                });
                if panel.machine && owner {
                    let Some(network) = panel.own_network(cx) else {
                        self.error = Some(self.language.get("internet_hosts_wrong"));
                        cx.notify();
                        return false;
                    };
                    let call = Call::ChangeVm { session: session.clone(), network, size: panel.own_size(cx) };
                    self.call(call, Pending::Nothing);
                }
                Call::RenameSession { session, title: name }
            }
            Kind::Chat(session, chat) => Call::RenameChat { session, chat, title: name },
        };
        self.error = None;
        self.call(call, if chat { Pending::Panel } else { Pending::Saved });
        cx.notify();
        true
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
            Kind::Settings
            | Kind::Ais
            | Kind::Access
            | Kind::Runners
            | Kind::Connectors
            | Kind::Memory
            | Kind::Server
            | Kind::Load
            | Kind::Find
            | Kind::Automations => return,
            Kind::Project(project) => Call::DeleteProject { project },
            Kind::Session(session) => Call::DeleteSession { session },
            Kind::Chat(session, chat) => Call::DeleteChat { session, chat },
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
        let ai = self.chosen_ai()?;
        self.model_menu("model", Some(&ai.id), self.chosen_model(ai), true, Self::choose_ai, cx)
    }

    /// Without a model it is the standard one. `quiet` if it stands beside other things.
    pub fn model_menu(
        &self,
        id: &'static str,
        ai: Option<&str>,
        model: Option<String>,
        quiet: bool,
        choose: fn(&mut Self, String, Option<String>),
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let known = self.overview.ais.iter().find(|known| Some(known.id.as_str()) == ai);
        let current = known.or_else(|| self.chosen_ai())?;
        let used = model.or_else(|| current.preferred().map(|model| model.name.clone()));
        let mut groups = Vec::new();
        let mut ais: Vec<_> = self.overview.ais.iter().filter(|ai| ai.enabled).collect();
        // The user's own ones first, and last those that cannot answer now.
        ais.sort_by_key(|ai| (ai.account == Account::LoggedOut, !ai.is_own()));
        for ai in ais {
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
        let button = Button::new(id).small().label(label).dropdown_caret(true);
        let (button, anchor) = if quiet { (button.ghost(), Anchor::BottomRight) } else { (button, Anchor::TopLeft) };
        Some(button.dropdown_menu_with_anchor(anchor, move |menu, _, _| {
            let menu = menu.scrollable(true).max_h(px(420.));
            groups.iter().enumerate().fold(menu, |menu, (ix, (ai, name, models))| {
                let menu = if ix > 0 { menu.separator() } else { menu };
                models.iter().fold(menu.label(name.clone()), |menu, (model, label, checked)| {
                    let (maisbot, ai, model) = (maisbot.clone(), ai.clone(), model.clone());
                    menu.item(PopupMenuItem::new(label.clone()).checked(*checked).on_click(move |_, _, cx| {
                        _ = maisbot.update(cx, |this, cx| {
                            choose(this, ai.clone(), model.clone());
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

    /// Brings the changes out of the session.
    pub fn folder_menu(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let info = self.current().filter(|_| self.may_edit())?;
        let project = self.overview.projects.iter().find(|project| project.id == info.project)?;
        let (language, writing, applied, folder) = (self.language, self.writing, info.applied, project.folder.is_some());
        let maisbot = cx.entity().downgrade();
        let button = Button::new("files-more").small().ghost().icon(IconName::Ellipsis).tooltip(language.get("more"));
        let menu = button.dropdown_menu(move |menu, _, _| {
            let item = |key: &str, act: fn(&mut Self, &mut Window, &mut Context<Self>)| {
                let maisbot = maisbot.clone();
                PopupMenuItem::new(language.get(key)).on_click(move |_, window, cx| {
                    _ = maisbot.update(cx, |this, cx| act(this, window, cx));
                })
            };
            let write = item("to_folder", |this, _, cx| {
                this.publish = None;
                this.apply(None, cx);
            });
            let undo = item("undo_applied", |this, _, cx| {
                this.publish = None;
                this.change_folder(|session| Call::Undo { session }, cx);
            });
            let menu = if folder { menu.item(write.disabled(writing)) } else { menu };
            let menu = if applied { menu.item(undo.disabled(writing)) } else { menu };
            menu.item(item("publish_open", |this, window, cx| this.open_publish(window, cx)))
        });
        Some(menu.on_open_change(Self::covers(cx)))
    }

    pub fn last_state(&self) -> i64 {
        self.current().and_then(|info| info.saved).unwrap_or(0)
    }

    pub fn use_screen(&mut self, input: ScreenInput) {
        if self.screen.open {
            self.tell(Call::Screen(input));
        } else if let ScreenInput::Run { .. } = input {
            // The screen was closed; opening it again takes a moment, so the command is sent after it.
            self.open_screen();
            self.tell(Call::Screen(input));
        }
    }

    /// Sends a key that types nothing.
    pub fn press(&mut self, key: &str) {
        if let Some(input) = key_input(&Keystroke { key: key.into(), ..Default::default() }) {
            self.use_screen(input);
        }
    }

    /// Inputs come fast and nobody waits for their answer.
    pub fn tell(&mut self, call: Call) {
        self.call(call, Pending::Nothing);
    }

    fn open_screen(&mut self) {
        let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()).filter(|_| self.may_edit()) else { return };
        self.screen.open = true;
        self.screen.closed = None;
        self.tell(Call::OpenScreen { session });
    }

    /// Opens a web server of the VM in the user's own browser.
    pub fn open_preview(&mut self, port: u16, path: &str, cx: &mut Context<Self>) {
        if let Some(chat) = &self.chat {
            self.call(Call::Preview { session: chat.session.clone(), port }, Pending::Preview { path: path.into() });
        }
        cx.notify();
    }

    /// Starts what the open tab needs. Pictures of the screen only come while somebody looks.
    pub fn show_view(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.tab();
        if self.screen.open && tab != View::Screen {
            self.screen.clear(window);
            self.tell(Call::CloseScreen);
        }
        if tab == View::Screen && !self.screen.open && self.send.is_some() {
            // The picture and the message are of another one.
            self.screen.clear(window);
            self.open_screen();
        }
        self.look_at_web(window, cx);
        if tab == View::Console {
            self.reopen_console(window, cx);
        }
        // Without the pause until the next regular question.
        self.ask_load();
        self.ask_services();
        self.ask_vm();
    }

    fn close_views(&mut self, window: &mut Window) {
        self.screen.clear(window);
        self.web.clear();
        self.end_consoles();
        self.tell(Call::CloseScreen);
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

    pub fn show_chat(&mut self, cx: &mut Context<Self>) {
        self.show_tab(View::Chat);
        cx.notify();
    }

    pub fn archive(&mut self, session: String, archived: bool, cx: &mut Context<Self>) {
        self.error = None;
        self.call(Call::ArchiveSession { session, archived }, if archived { Pending::Panel } else { Pending::Nothing });
        cx.notify();
    }

    /// Stops the VM of a session. Icons are for narrow places.
    pub fn stop_button(&self, id: impl Into<ElementId>, info: &SessionInfo, icon: bool, cx: &mut Context<Self>) -> Button {
        let session = info.id.clone();
        let label = self.language.get("stop_session");
        let button = Button::new(id).small();
        let button = if icon {
            button.ghost().icon(IconName::Square).tooltip(format!("{label}: {}", info.title))
        } else {
            button.label(label)
        };
        // The files of an AI that was working are stored first.
        let stops = self.waits(|p| matches!(p, Pending::StopVm { session } if *session == info.id));
        button.loading(stops).on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.error = None;
            this.call(Call::StopSession { session: session.clone() }, Pending::StopVm { session: session.clone() });
            cx.notify();
        }))
    }

    /// Starts the VM of a session, or stops it if it runs. Nothing where there is no VM or the user may not.
    pub fn power_button(&self, id: &str, info: &SessionInfo, icon: bool, cx: &mut Context<Self>) -> Option<Button> {
        if info.planner || info.archived || !self.has_machine(&info.project) || !self.edits(&info.project) {
            return None;
        }
        let id = SharedString::from(format!("{id}-{}", info.id));
        if info.runs {
            return Some(self.stop_button(id, info, icon, cx));
        }
        let session = info.id.clone();
        let label = self.language.get("start_vm");
        let button = Button::new(id).small();
        let button = match icon {
            true => button.ghost().icon(IconName::Play).tooltip(format!("{label}: {}", info.title)),
            false => button.label(label),
        };
        let starts = self.waits(|p| matches!(p, Pending::StartVm { session } if *session == info.id));
        Some(button.loading(starts).on_click(cx.listener(move |this, _, _, cx| {
            cx.stop_propagation();
            this.error = None;
            this.call(Call::StartSession { session: session.clone() }, Pending::StartVm { session: session.clone() });
            cx.notify();
        })))
    }

    /// Asks the hub for an empty chat in the same VM.
    pub fn new_chat(&mut self, session: String, cx: &mut Context<Self>) {
        self.error = None;
        self.call(Call::NewChat { session: session.clone() }, Pending::NewChat { session });
        cx.notify();
    }

    /// The way to an empty chat in the same VM. Chats without a VM have a button of their own in the side bar.
    fn new_chat_button(&self, cx: &mut Context<Self>) -> Option<Button> {
        let chat = self.chat.as_ref().filter(|chat| self.starting().is_none() && chat.has_talk())?;
        let info = self.current()?;
        if !info.planner && !self.shows_files() {
            return None;
        }
        let session = chat.session.clone();
        let hint = self.language.get(if info.planner { "new_chat_planner_hint" } else { "new_chat_hint" });
        let button = Button::new("chat-new")
            .small()
            .ghost()
            .icon(gpui_kit::assets::IconName::SquarePen)
            .label(self.language.get("new_chat"));
        Some(button.tooltip(hint).on_click(cx.listener(move |this, _, _, cx| this.new_chat(session.clone(), cx))))
    }

    /// Opens the page of a project, or waits until the hub has told about it.
    pub fn open_project(&mut self, project: &str, part: Part, window: &mut Window, cx: &mut Context<Self>) {
        if !self.projects().iter().any(|known| known.id == project) {
            self.wanted = Some(project.into());
            return;
        }
        let kind = Kind::Project(project.into());
        if self.panel.as_ref().is_none_or(|panel| panel.kind != kind) {
            self.open_panel(kind, window, cx);
        }
        self.show_part(part, cx);
    }

    pub fn show_part(&mut self, part: Part, cx: &mut Context<Self>) {
        if let Some(panel) = &mut self.panel {
            (panel.part, self.error) = (part, None);
        }
        if part == Part::Skills {
            self.ask_skills();
        }
        self.menu = false;
        cx.notify();
    }

    /// The tabs of the session and the view of the open one.
    fn render_session(&self, narrow: bool, window: &Window, cx: &mut Context<Self>) -> Div {
        let open = self.tab();
        let menu = narrow.then(|| {
            let button = Button::new("menu").small().ghost().icon(IconName::Menu).tooltip(self.language.get("menu"));
            button.on_click(cx.listener(|this, _, _, cx| {
                this.menu = true;
                cx.notify();
            }))
        });
        let start = self.starting();
        let shows_tabs = start.is_none() && self.picker.is_none() && self.panel.is_none();
        // With only one there is nothing to choose.
        let several = self.several_devices();
        let device = self.current().filter(|_| several && shows_tabs && !narrow && self.shows_files());
        let device = device.and_then(|info| Some((info.device.clone()?, Kind::Session(info.id.clone()))));
        let device = device.map(|(name, kind)| {
            let button = Button::new("device").xsmall().ghost().label(name).tooltip(self.language.get("move_session"));
            let button = button.on_click(cx.listener(move |this, _, window, cx| this.open_panel(kind.clone(), window, cx)));
            div().flex_none().child(button)
        });
        let title = if narrow { None } else { self.render_title(cx) };
        let bar = self
            .bar(cx)
            .when(narrow, |bar| bar.pl(frame::room(window)))
            .children(menu)
            .child(self.render_tabs(cx))
            .children(title)
            .children(device);
        let view = match open {
            _ if self.panel.is_some() => {
                let render = |panel: &Panel| match panel.kind {
                    Kind::Settings => self.render_general(cx).into_any_element(),
                    Kind::Server => self.render_hub(panel, cx).into_any_element(),
                    Kind::Access => self.render_access(narrow, cx),
                    Kind::Runners => self.render_runners(narrow, cx),
                    Kind::Ais => self.render_ais(narrow, cx),
                    Kind::Connectors => self.render_connectors(narrow, cx),
                    Kind::Memory => self.render_all_memory(Panel::page(), cx).into_any_element(),
                    Kind::Find => self.render_find(Panel::page(), cx).into_any_element(),
                    Kind::Load => self.render_loads(Panel::page(), cx).into_any_element(),
                    Kind::Automations => self.render_automations(Panel::page(), cx).into_any_element(),
                    Kind::Project(ref id) if panel.part != Part::Settings => match panel.part {
                        Part::Tasks => self.render_tasks(cx).into_any_element(),
                        Part::Skills => self.render_skills(cx).into_any_element(),
                        Part::Tools => {
                            Panel::page().children(self.render_tools(Whose::Project(id.clone()), cx)).into_any_element()
                        }
                        Part::Memory => self.render_memory(cx).into_any_element(),
                        Part::Sessions | Part::Settings => self.render_sessions(cx).into_any_element(),
                    },
                    _ => panel.render(
                        &self.overview,
                        self.language,
                        self.error.is_some(),
                        [self.render_vm_state(panel, cx), self.render_vm_tools(panel, cx), self.render_move(panel, cx)],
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
            View::Chat => self.render_chat(narrow, cx).into_any_element(),
            View::Files => self.render_files(narrow, cx),
            View::Screen => self.screen.render(self.language, cx),
            View::Web => self.render_web(cx),
            View::Console => self.render_consoles(window, cx),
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
    pub fn render_composer(&self, stop: Option<(String, i64)>, model: bool, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let stop = stop.map(|(session, chat)| {
            let button = Button::new("stop").small().icon(IconName::Square).tooltip(text("stop"));
            button.on_click(cx.listener(move |this, _, _, _| {
                this.call(Call::Stop { session: session.clone(), chat: Some(chat) }, Pending::Nothing);
            }))
        });
        let plans = self.starting().is_none() && self.current().is_some_and(|info| info.planner);
        let session = self.chat.as_ref().map(|chat| Whose::Session(chat.session.clone()));
        let whose = self.starting().map(Whose::Next).or(session);
        let waits = self.send.is_none() || self.creating || self.speech.will_send() || !self.pictures.is_ready();
        let send = Button::new("send").small().primary().disabled(waits);
        let send = match self.starting() {
            Some(Start::Session(_)) => send.label(text("start_session")),
            _ => send.icon(IconName::ArrowUp).tooltip(text("send")),
        };
        let send = send.on_click(cx.listener(|this, _, window, cx| this.send_message(window, cx)));
        let maisbot = cx.entity().downgrade();
        let field = Textarea::new(&self.message).aria_label(text("message")).disabled(self.speech.is_hearing());
        let field = field.appearance(false).bordered(false);
        let field = field.on_paste(move |item, _, cx| maisbot.update(cx, |this, cx| this.paste(item, cx)).unwrap_or_default());
        let theme = cx.theme();
        let buttons = h_flex().flex_none().gap_1().children(stop).child(send);
        let frame = v_flex()
            .w_full()
            .p_1p5()
            .gap_1p5()
            .bg(if theme.is_dark() { theme.sidebar } else { white() })
            .border_1()
            .border_color(theme.input)
            .rounded(theme.radius_lg)
            .children(self.render_attached(cx))
            .child(h_flex().w_full().gap_1().items_end().child(div().flex_1().min_w_0().child(field)).child(buttons));
        v_flex()
            .w_full()
            .gap_1()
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
            .child(frame)
            .children(self.render_speech(cx))
            .children(self.render_missing_login(self.chosen_ai(), cx))
            .child(
                h_flex()
                    .w_full()
                    .gap_0p5()
                    .flex_wrap()
                    .child(self.attach_button(cx))
                    .child(self.dictate_button(cx))
                    .children(whose.and_then(|whose| self.tools_button(whose, cx)))
                    .children((!plans).then(|| self.plan_button(cx)))
                    .children(self.new_chat_button(cx))
                    .child(
                        // In a narrow window they go to the next line together.
                        h_flex()
                            .ml_auto()
                            .min_w_0()
                            .gap_0p5()
                            .children(model.then(|| self.effort_button(cx)))
                            .children(model.then(|| self.model_button(cx)).flatten())
                            .children(self.fill_place(cx)),
                    ),
            )
    }

    fn render_chat(&self, touch: bool, cx: &mut Context<Self>) -> Div {
        let Some(chat) = &self.chat else { return div() };
        let info = self.current_chat();
        let (working, waiting) = info.map_or((false, false), |info| (info.working, info.waiting > 0));
        // Another chat of the VM works, so this one is only planned.
        let planned = waiting && !working;
        let others = self.current().is_some_and(|info| info.working || info.waiting > 0);
        let files = self.current().is_some_and(|info| self.has_machine(&info.project));
        let works = planned || (working && (chat.sums_up || !chat.is_lively()));
        let works = works.then(|| {
            let line = h_flex().w_full().max_w(scaled(WIDTH)).mx_auto().px_4().py_1().gap_2();
            if planned {
                return line.child(Sign::Waits.render(cx)).child(self.hint(self.language.get("chat_planned"), cx));
            }
            line.child(Spinner::new().small())
                .child(self.hint(self.language.get(if chat.sums_up { "sums_up" } else { "works" }), cx))
        });
        let composer = self.may_edit().then(|| {
            let column = v_flex().w_full().max_w(scaled(WIDTH)).mx_auto().px_4().pt_1().pb_2().gap_2();
            let composer = self.render_composer((working || waiting).then(|| (chat.session.clone(), chat.id)), true, cx);
            column.child(composer)
        });
        let planner = self.current().is_some_and(|info| info.planner);
        let history = if planner && chat.is_empty() {
            self.render_new_plan(cx).into_any_element()
        } else {
            let ways = Ways { files, back: self.may_edit() && !others, fork: self.may_edit() && !planner, touch };
            let project = self.current().map(|info| info.project.clone()).unwrap_or_default();
            let notes = (project, self.may_edit().then(|| self.overview.memories.clone()));
            chat.render(self.language, ways, notes, self.speech.reading(), self.known_pictures(), cx).into_any_element()
        };
        let tasks = if planner { self.render_task_bar(cx) } else { None };
        let archived = self.current().is_some_and(|info| info.archived);
        let archived = archived
            .then(|| self.hint(self.language.get("is_archived"), cx).w_full().max_w(scaled(WIDTH)).mx_auto().px_4().py_1());
        let below = v_flex()
            .w_full()
            .flex_none()
            .children(works)
            .children(self.render_steps(cx))
            .children(tasks)
            .children(archived)
            .children(composer);
        v_flex().size_full().min_w_0().child(history).child(below)
    }
}

impl Render for Maisbot {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.web.begin(window);
        let large = self.render_large(cx);
        let root = v_flex().size_full().relative().bg(cx.theme().background).text_color(cx.theme().foreground);
        let root = root.on_action(cx.listener(|this, _: &OpenSearch, window, cx| this.open_search(window, cx)));
        let root = root.on_action(cx.listener(|this, _: &SaveFile, _, cx| this.save_file(cx)));
        if let State::LoggedOut(reason) = &self.state {
            let bar = self.moves_window(div().absolute().top_0().left_0().w_full().h(scaled(BAR)), cx);
            return root.child(self.render_login(reason.clone(), cx)).child(bar);
        }
        let proof = self.access.proof.as_ref().map(|proof| self.render_proof(proof, cx));
        let (narrow, border) = (is_narrow(window), cx.theme().border);
        if narrow {
            let view = if self.menu { self.render_sidebar(true, window, cx) } else { self.render_session(true, window, cx) };
            return root.child(div().flex_1().min_h_0().w_full().child(view)).children(proof).children(large);
        }
        let column = || div().h_full().min_w_0();
        root.child(
            h_flex()
                .flex_1()
                .min_h_0()
                .w_full()
                .items_start()
                .child(
                    column()
                        .w(scaled(SIDEBAR))
                        .flex_none()
                        .border_r_1()
                        .border_color(border)
                        .child(self.render_sidebar(false, window, cx)),
                )
                .child(column().flex_1().child(self.render_session(false, window, cx))),
        )
        .children(proof)
        .children(large)
    }
}
