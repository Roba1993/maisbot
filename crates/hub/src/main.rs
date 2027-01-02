//! The central server: connects clients, the agent bridge and runners.
mod addresses;
mod ais;
mod archive;
mod auth;
mod automations;
mod back;
mod backup;
mod chats;
mod check;
mod client;
mod command;
mod connectors;
mod db;
mod delete;
mod device_menu;
mod documents;
mod editing;
mod files;
mod folder;
mod git;
mod history;
mod live;
mod load;
mod memory;
mod moving;
mod oauth;
mod own;
mod plugins;
mod preview;
mod room;
mod runner_link;
mod search;
mod servers;
mod services;
mod skills;
mod talk;
mod tasks;
mod turns;
mod voice;

use std::{
    collections::{HashMap, HashSet, VecDeque},
    convert::Infallible,
    env, fs,
    net::SocketAddr,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use axum::{
    Extension, Router,
    body::{Body, Bytes},
    extract::{
        ConnectInfo, DefaultBodyLimit, Json, Path as UrlPath, Query, Request, State, WebSocketUpgrade,
        ws::{Message, WebSocket, rejection::WebSocketUpgradeRejection},
    },
    http::{
        HeaderMap, HeaderValue, StatusCode,
        header::{CACHE_CONTROL, CONTENT_SECURITY_POLICY, REFERRER_POLICY, X_CONTENT_TYPE_OPTIONS},
    },
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt, stream};
use maisbot_protocol::{
    AccessKind, Account, Agent, AgentEvent, AiLogin, Call, Created, Entry, ExecInput, ExecOutput, ExecRequest, ExecSpec,
    FromBridge, FromRunner, Limit, Local, LocalHello, MESSAGE_LIMIT, Model, Network, NewProject, NewSession, ProjectInfo, Reply,
    Role, SessionInfo, Size, ToBridge, ToRunner, TurnRequest, TurnStarted, VERSION, decode, encode,
};
use serde::Deserialize;
use tokio::{
    net::{TcpListener, UnixListener, UnixStream},
    sync::{Semaphore, mpsc, oneshot, watch},
    time::{interval, timeout},
};
use tower::ServiceBuilder;
use tower_http::{services::ServeDir, set_header::SetResponseHeaderLayer};

use addresses::Addresses;
use auth::{Auth, Caller};
use connectors::{Permissions, Toolbox};
use db::Db;
use files::{Files, Place, Saved};
use runner_link::Link;

const OUTPUT_LIMIT: usize = 32 * 1024 * 1024;
const BODY_LIMIT: usize = 256 * 1024 * 1024;
/// Shortest time between two synchronizations of the files during a turn.
const SYNC_PAUSE: Duration = Duration::from_secs(2);
/// Pause before asking a device again that had no place for a VM.
const VM_FULL: Duration = Duration::from_secs(3);
const PING: Duration = Duration::from_secs(20);
/// How long a command of a running turn waits for a device that just went away.
const RUNNER_BACK: Duration = Duration::from_secs(60);

struct Hub {
    auth: Auth,
    db: Db,
    files: Files,
    max_agents: usize,
    /// Places for working agents.
    places: Arc<Semaphore>,
    /// What the agents reported about models and subscriptions.
    reports: watch::Sender<Reports>,
    /// Connected devices by id.
    runners: watch::Sender<HashMap<String, Arc<Link>>>,
    bridge: watch::Sender<Option<mpsc::UnboundedSender<ToBridge>>>,
    state: Mutex<HubState>,
    /// What the AIs are writing right now, by chat.
    drafts: watch::Sender<HashMap<i64, Draft>>,
    /// Chats that an AI sums up at the moment.
    summing: watch::Sender<HashSet<i64>>,
    plugins: plugins::Plugins,
    models: Arc<voice::Models>,
    logins: oauth::Logins,
    /// Address of the SearXNG that came with the hub.
    searxng: Option<String>,
}

#[derive(Default)]
struct Draft {
    number: u64,
    text: String,
}

#[derive(Default)]
struct Reports {
    /// With the one that the agent takes by itself.
    models: Vec<(Agent, Vec<Model>, Option<String>)>,
    limits: Vec<Limit>,
    accounts: HashMap<Agent, Account>,
    logins: HashMap<Agent, AiLogin>,
}

#[derive(Default)]
struct HubState {
    /// Sessions that run a turn; sending or dropping ends it.
    working: HashMap<String, oneshot::Sender<()>>,
    /// Where the events of the agents go, by turn.
    turns: HashMap<i64, mpsc::UnboundedSender<AgentEvent>>,
    /// Turns in progress by their token. Removing one ends everything opened with it.
    tokens: HashMap<String, Grant>,
    permissions: Permissions,
    previews: preview::Targets,
    servers: preview::Servers,
    syncs: HashMap<String, Arc<tokio::sync::Mutex<()>>>,
}

/// What a turn may use while it runs.
struct Grant {
    session: String,
    turn: i64,
    toolbox: Arc<Toolbox>,
    alive: watch::Sender<()>,
}

#[derive(Debug)]
struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, self.1).into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self(StatusCode::BAD_GATEWAY, format!("{error:#}"))
    }
}

fn bad_request(text: &str) -> ApiError {
    ApiError(StatusCode::BAD_REQUEST, text.into())
}

fn check_name(name: &str) -> Result<(), ApiError> {
    let ok = !name.trim().is_empty() && name.chars().count() <= 100 && !name.contains(|c: char| c.is_control());
    if ok { Ok(()) } else { Err(bad_request("a name has 1 to 100 characters")) }
}

fn check_network(network: &Network) -> Result<(), ApiError> {
    if network.internet.is_valid() {
        return Ok(());
    }
    Err(bad_request("write 1 to 50 names such as example.com or *.example.com, no numeric addresses"))
}

fn check_size(size: &Size) -> Result<(), ApiError> {
    if size.is_valid() {
        Ok(())
    } else {
        Err(bad_request("a VM has 1 to 64 processors, 1 to 256 GB of memory and 4 to 1000 GB of disk"))
    }
}

fn check_model(model: &str) -> Result<(), ApiError> {
    let ok = model.len() <= 200
        && model.starts_with(|c: char| c.is_ascii_alphanumeric())
        && model.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._[]:/@+".contains(&b));
    if ok { Ok(()) } else { Err(bad_request("invalid model name")) }
}

fn random_code() -> String {
    rand::random::<[u8; 32]>().iter().map(|b| format!("{b:02x}")).collect()
}

impl Hub {
    fn new(
        auth: Auth,
        db: Db,
        files: Files,
        models: voice::Models,
        searxng: Option<String>,
        max_agents: usize,
    ) -> Result<Arc<Self>> {
        db.first_user()?;
        let (runners, bridge) = (Default::default(), watch::Sender::new(None));
        Ok(Arc::new(Self {
            auth,
            db,
            files,
            max_agents,
            places: Arc::new(Semaphore::new(max_agents)),
            reports: Default::default(),
            runners,
            bridge,
            state: Default::default(),
            drafts: Default::default(),
            summing: Default::default(),
            plugins: Default::default(),
            models: Arc::new(models),
            logins: Default::default(),
            searxng,
        }))
    }

    /// Why the session cannot work right now, if its device is missing.
    fn missing_device(&self, session: &str) -> Result<Option<String>> {
        if !self.db.has_machine(session)? {
            return Ok(None);
        }
        let runners = self.runners.borrow();
        Ok(match self.db.device_of(session)? {
            Some((id, name)) => (!runners.contains_key(&id)).then(|| format!("the device {name} is not connected")),
            None => runners.is_empty().then(|| "no device is connected".into()),
        })
    }

    /// The device of the session if its VM runs.
    fn running_machine(&self, session: &str) -> Result<Option<Arc<Link>>> {
        let Some((device, _)) = self.db.device_of(session)? else { return Ok(None) };
        let link = self.runners.borrow().get(&device).cloned();
        // Locked while the VM starts.
        Ok(link.filter(|link| link.ready(session).try_lock().is_ok_and(|ready| *ready)))
    }

    /// Waits for the session's device. A new session gets one of the connected devices.
    async fn device(&self, session: &str) -> Result<Arc<Link>> {
        if !self.db.has_machine(session)? {
            bail!("the chats of this project have no files and VMs");
        }
        let (mut runners, mut data) = (self.runners.subscribe(), self.db.changed.subscribe());
        loop {
            data.borrow_and_update();
            if let Some((id, _)) = self.db.device_of(session)? {
                let runners = runners.wait_for(|all| all.contains_key(&id)).await?;
                return Ok(runners[&id].clone());
            }
            let connected: Vec<String> = runners.wait_for(|all| !all.is_empty()).await?.keys().cloned().collect();
            if !self.db.assign_device(session, &connected)? {
                // None of them may be used for this project, or an old VM is not gone yet; wait for a change.
                tokio::select! { changed = runners.changed() => changed?, changed = data.changed() => changed? }
            }
        }
    }

    /// The device with the session's VM running. Waits until it is connected.
    async fn machine(&self, session: &str, wake: bool) -> Result<Arc<Link>> {
        let mut told = false;
        loop {
            let link = self.device(session).await?;
            match self.wake(&link, session, wake).await {
                Ok(true) => return Ok(link),
                Ok(false) => {
                    if !std::mem::replace(&mut told, true) {
                        let reason = format!("all {} VMs of the device {} are in use", link.max_vms, link.name);
                        self.db.append(session, None, &Entry::Waiting { reason })?;
                    }
                    tokio::time::sleep(VM_FULL).await;
                }
                // The device went away meanwhile; wait for it again.
                Err(_) if link.is_closed() => tokio::time::sleep(Duration::from_millis(200)).await,
                Err(error) => return Err(error),
            }
        }
    }

    /// Makes the VM of the session run with its files. `check` also looks at one that has run before. False if the device has
    /// no place for it right now.
    async fn wake(&self, link: &Arc<Link>, session: &str, check: bool) -> Result<bool> {
        let ready = link.ready(session);
        let mut ready = ready.lock().await;
        if *ready && !check {
            return Ok(true);
        }
        let Some(started) = link.ensure_vm(session, self.db.network(session)?, self.db.size(session)?).await? else {
            return Ok(false);
        };
        if let Some(live) = self.db.live(session)?
            && self.files.restore(link, &self.place(session)?, &live).await?
            // A session that never ran just gets its first files.
            && self.db.last_snapshot(session)?.is_some()
        {
            let text = "the VM was new; its files were restored from the hub".into();
            self.db.append(session, None, &Entry::Note { text })?;
        }
        if started {
            self.db.set_stopped(session, false)?;
            link.loads.lock().unwrap().started(session);
        }
        if started || !*ready {
            services::wake(link, session, self.db.services(session)?);
        }
        *ready = true;
        drop(ready);
        if started {
            // Tells the interfaces.
            self.runners.send_modify(|_| {});
        }
        Ok(true)
    }

    /// For requests that should fail rather than wait for a device.
    async fn machine_now(&self, session: &str) -> Result<Arc<Link>> {
        if let Some(reason) = self.missing_device(session)? {
            bail!(reason);
        }
        timeout(RUNNER_BACK, self.machine(session, true)).await.context("the device does not answer")?
    }

    fn place(&self, session: &str) -> Result<Place> {
        Ok(Place { project: self.db.project_of(session)?, session: session.into() })
    }

    /// One synchronization at a time per session.
    fn granted<T>(&self, token: &str, read: impl FnOnce(&Grant) -> T) -> Option<T> {
        self.state.lock().unwrap().tokens.get(token).map(read)
    }

    fn sync_lock(&self, session: &str) -> Arc<tokio::sync::Mutex<()>> {
        self.state.lock().unwrap().syncs.entry(session.into()).or_default().clone()
    }

    /// Copies changed files from the VM to the hub. Returns paths that Git could not take in.
    async fn sync_files(&self, link: &Arc<Link>, session: &str) -> Result<Vec<String>> {
        let last = self.db.live(session)?;
        let Some(Saved { snapshot, skipped }) = self.files.sync(link, &self.place(session)?, last.as_ref()).await? else {
            return Ok(Vec::new());
        };
        if last.as_ref() != Some(&snapshot) {
            self.db.set_live(session, &snapshot)?;
        }
        Ok(skipped)
    }

    /// Synchronizes the files and keeps them as a numbered state if they changed since the last one.
    async fn save_files(&self, link: &Arc<Link>, session: &str, turn: Option<i64>) -> Result<()> {
        let lock = self.sync_lock(session);
        let _only = lock.lock().await;
        let skipped = self.sync_files(link, session).await?;
        let (Some(mut new), last) = (self.db.live(session)?, self.db.last_snapshot(session)?) else { return Ok(()) };
        if last.as_ref().is_some_and(|last| (&last.commit, &last.head) == (&new.commit, &new.head)) {
            return Ok(());
        }
        new.number = last.as_ref().map_or(0, |last| last.number) + 1;
        let files = self.files.keep(&self.place(session)?, last.as_ref(), &new).await?;
        let total = self.files.total(&self.place(session)?, &self.db.base(session)?, &new.commit).await?;
        self.db.add_snapshot(session, turn, &new, files, total)?;
        if !skipped.is_empty() {
            let text = format!("not stored, because they are Git repositories of their own: {}", skipped.join(", "));
            self.db.append(session, turn, &Entry::Note { text })?;
        }
        Ok(())
    }

    /// Keeps the hub's copy of the files close to the VM for as long as it is polled.
    async fn follow_files(&self, link: &Arc<Link>, session: &str) {
        let mut pause = SYNC_PAUSE;
        loop {
            tokio::time::sleep(pause).await;
            let start = Instant::now();
            let lock = self.sync_lock(session);
            let _only = lock.lock().await;
            if let Err(error) = self.sync_files(link, session).await {
                tracing::debug!(session, "files not synchronized: {error:#}");
            }
            // Large projects are synchronized less often, so the work of the agent stays fast.
            pause = SYNC_PAUSE.max(start.elapsed() * 5);
        }
    }

    /// Changes between two states; see `Call::Diff`.
    async fn session_diff(&self, who: &Caller, session: &str, from: Option<i64>, to: Option<i64>) -> Result<Vec<u8>, ApiError> {
        self.may_session(who, session, Role::Viewer)?;
        let numbered = |number| {
            let found = self.db.numbered_snapshot(session, number)?;
            found.map(|state| state.commit).ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "there is no such state".into()))
        };
        let from = from.map_or_else(|| Ok(self.db.base(session)?), numbered)?;
        let to = match to {
            Some(number) => numbered(number)?,
            None => match self.db.live(session)? {
                Some(live) => live.commit,
                None => return Ok(Vec::new()),
            },
        };
        Ok(self.files.diff(&self.place(session)?, &from, &to).await?)
    }

    /// Fails like for an unknown project if the user is no member.
    fn may_project(&self, who: &Caller, project: &str, needed: Role) -> Result<(), ApiError> {
        allow(self.db.role_in_project(&who.user, project)?, needed)
    }

    fn may_session(&self, who: &Caller, session: &str, needed: Role) -> Result<(), ApiError> {
        allow(self.db.role_in_session(&who.user, session)?, needed)
    }
}

fn allow(role: Option<Role>, needed: Role) -> Result<(), ApiError> {
    match role {
        Some(role) if role >= needed => Ok(()),
        Some(_) => Err(ApiError(StatusCode::FORBIDDEN, "your role in this project does not allow this".into())),
        None => Err(ApiError(StatusCode::NOT_FOUND, "not found".into())),
    }
}

/// Programs send their key in the header. Browsers use the connection of the interface instead.
async fn require_key(State(hub): State<Arc<Hub>>, mut request: Request, next: Next) -> Response {
    match hub.bearer(request.headers()) {
        Some(who) if who.kind == AccessKind::App => {
            request.extensions_mut().insert(who);
            next.run(request).await
        }
        _ => StatusCode::UNAUTHORIZED.into_response(),
    }
}

/// A key of a runner opens nothing else than this connection.
async fn runner_socket(
    State(hub): State<Arc<Hub>>,
    headers: HeaderMap,
    upgrade: Result<WebSocketUpgrade, WebSocketUpgradeRejection>,
) -> Response {
    let Some(who) = hub.bearer(&headers).filter(|who| who.kind == AccessKind::Runner) else {
        return StatusCode::UNAUTHORIZED.into_response();
    };
    let upgrade = match upgrade {
        Ok(upgrade) => upgrade,
        Err(error) => return error.into_response(),
    };
    upgrade.on_upgrade(async move |socket| {
        if let Err(error) = serve_runner(hub, who, socket).await {
            tracing::warn!("runner: {error:#}");
        }
    })
}

async fn serve_runner(hub: Arc<Hub>, who: Caller, socket: WebSocket) -> Result<()> {
    let (mut sink, mut source) = socket.split();
    let hello = timeout(Duration::from_secs(10), source.next()).await?.context("closed before hello")??;
    let FromRunner::Hello { version, id, name, max_vms, cpus, memory, usual } = decode(&hello.into_data())? else {
        bail!("no hello")
    };
    if version != VERSION {
        let reason = format!("hub speaks protocol {VERSION}, runner {version}; update both to the same version");
        sink.send(Message::Binary(encode(&ToRunner::Refused(reason.clone())).into())).await?;
        bail!(reason);
    }
    if who.device.as_ref() != Some(&id) {
        bail!("this key belongs to another device");
    }
    let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
    hub.db.see_device(&id, &who.user, &name)?;
    sink.send(Message::Binary(encode(&ToRunner::Welcome).into())).await?;
    let (to, mut outgoing) = mpsc::channel(64);
    let link = Link::new(id, name, max_vms, (cpus, memory), to);
    *link.usual.lock().unwrap() = usual;
    tracing::info!(device = link.name, "runner connected");
    // A device that connects again replaces its old, dead connection.
    hub.runners.send_modify(|all| {
        if let Some(old) = all.insert(link.id.clone(), link.clone()) {
            old.close();
        }
    });

    let removals = hub.db.removals(&link.id)?;
    tokio::spawn({
        let (hub, link) = (hub.clone(), link.clone());
        async move {
            for session in removals {
                link.remove_vm(&session).await.ok();
            }
            if let Err(error) = services::return_all(&hub, &link).await {
                tracing::warn!("services: {error:#}");
            }
        }
    });

    let menu = tokio::spawn(device_menu::send(hub.clone(), who.user.clone(), link.clone()));

    let write = async {
        let mut ping = interval(PING);
        loop {
            let message = tokio::select! {
                Some(message) = outgoing.recv() => Message::Binary(encode(&message).into()),
                _ = ping.tick() => Message::Ping(Default::default()),
            };
            sink.send(message).await?;
        }
    };
    let read = async {
        loop {
            // The runner answers pings, so silence means that it is gone.
            let message = timeout(PING * 3, source.next()).await.context("runner does not answer")?;
            match message.context("connection closed")?? {
                Message::Binary(data) => match decode(&data)? {
                    FromRunner::VmRemoved { session } => hub.db.removed(&link.id, &session)?,
                    FromRunner::Usual(usual) => {
                        *link.usual.lock().unwrap() = usual;
                        hub.runners.send_modify(|_| {});
                    }
                    FromRunner::Ask { session, action } => {
                        tokio::spawn(device_menu::answer(hub.clone(), who.clone(), link.clone(), session, action));
                    }
                    message => {
                        if link.receive(message) {
                            // Tells the interfaces.
                            hub.runners.send_modify(|_| {});
                        }
                    }
                },
                Message::Close(_) => bail!("connection closed"),
                _ => {}
            }
        }
    };
    let result: Result<()> = tokio::select! {
        r = write => r,
        r = read => r,
        () = hub.revoked(&who.key) => Err(anyhow::anyhow!("the device was blocked")),
    };
    menu.abort();
    link.close();
    hub.runners.send_if_modified(|all| {
        let ours = all.get(&link.id).is_some_and(|current| Arc::ptr_eq(current, &link));
        if ours {
            all.remove(&link.id);
        }
        ours
    });
    result
}

async fn local_socket(hub: Arc<Hub>, listener: UnixListener) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let hub = hub.clone();
                tokio::spawn(async move {
                    if let Err(error) = serve_local(hub, stream).await {
                        tracing::warn!("local connection: {error:#}");
                    }
                });
            }
            Err(error) => {
                tracing::error!("local socket: {error}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

async fn serve_local(hub: Arc<Hub>, stream: UnixStream) -> Result<()> {
    let (mut tx, mut rx) = Local::new(stream).split();
    match timeout(Duration::from_secs(10), rx.next::<LocalHello>()).await??.context("closed before hello")? {
        LocalHello::Bridge { version } => {
            if version != VERSION {
                bail!("bridge speaks protocol {version}, hub {VERSION}");
            }
            let (to, mut outgoing) = mpsc::unbounded_channel();
            hub.bridge.send_replace(Some(to.clone()));
            tracing::info!("agent bridge connected");
            let result: Result<()> = loop {
                tokio::select! {
                    Some(message) = outgoing.recv() => if let Err(error) = tx.send(&message).await { break Err(error) },
                    message = rx.next::<FromBridge>() => match message {
                        Ok(Some(FromBridge { event: AgentEvent::Models { agent, models, usual }, .. })) => {
                            hub.reports.send_modify(|reports| {
                                reports.models.retain(|(known, ..)| *known != agent);
                                reports.models.push((agent, models, usual));
                                reports.models.sort_by_key(|(agent, ..)| *agent as u8);
                            });
                        }
                        Ok(Some(FromBridge { event: AgentEvent::Limits { limits }, .. })) => {
                            hub.reports.send_modify(|reports| {
                                reports.limits.retain(|old| !limits.iter().any(|new| (new.agent, new.minutes) == (old.agent, old.minutes)));
                                reports.limits.extend(limits);
                                reports.limits.sort_by_key(|limit| (limit.agent as u8, limit.minutes));
                            });
                        }
                        Ok(Some(FromBridge { event: AgentEvent::Account { agent, account }, .. })) => {
                            hub.reports.send_modify(|reports| {
                                let old = reports.accounts.insert(agent, account.clone());
                                if old.is_some_and(|old| old != account) {
                                    // They belong to the account.
                                    reports.limits.retain(|limit| limit.agent != agent);
                                }
                            });
                        }
                        Ok(Some(FromBridge { event: AgentEvent::Login { agent, login }, .. })) => {
                            hub.reports.send_modify(|reports| match login {
                                Some(login) => drop(reports.logins.insert(agent, login)),
                                None => drop(reports.logins.remove(&agent)),
                            });
                        }
                        Ok(Some(FromBridge { turn, event })) => {
                            if let Some(turn) = hub.state.lock().unwrap().turns.get(&turn) {
                                turn.send(event).ok();
                            }
                        }
                        Ok(None) => break Ok(()),
                        Err(error) => break Err(error),
                    }
                }
            };
            let ours = hub.bridge.send_if_modified(|current| {
                let ours = current.as_ref().is_some_and(|c| c.same_channel(&to));
                if ours {
                    *current = None;
                }
                ours
            });
            if ours {
                // Dropping the senders ends all turns in progress.
                hub.state.lock().unwrap().turns.clear();
                hub.reports.send_modify(|reports| (reports.accounts, reports.logins) = Default::default());
            }
            tracing::warn!("agent bridge disconnected");
            result
        }
        LocalHello::Exec { token, spec } => {
            let Some((session, mut alive)) = hub.granted(&token, |grant| (grant.session.clone(), grant.alive.subscribe())) else {
                return tx.send(&ExecOutput::Failed("this turn is over".into())).await;
            };
            let open = async {
                let link = timeout(RUNNER_BACK, hub.machine(&session, false)).await.context("the device is not connected")??;
                link.open(&session, spec).await
            };
            let mut exec = tokio::select! {
                exec = open => match exec {
                    Ok(exec) => exec,
                    Err(error) => return tx.send(&ExecOutput::Failed(format!("{error:#}"))).await,
                },
                _ = alive.changed() => return Ok(()),
            };
            let input = exec.input();
            let feed = async {
                while let Some(message) = rx.next::<ExecInput>().await? {
                    input.send(message).await?;
                }
                anyhow::Ok(())
            };
            let read = async {
                loop {
                    let output = exec.next().await;
                    let last = matches!(output, ExecOutput::Exit(_) | ExecOutput::Failed(_));
                    tx.send(&output).await?;
                    if last {
                        return anyhow::Ok(());
                    }
                }
            };
            // Whoever ends first ends the command: its exit, a closed client or the end of the turn.
            tokio::select! { r = read => r, r = feed => r, _ = alive.changed() => Ok(()) }
        }
        LocalHello::Tools { token } => {
            let grant = hub.granted(&token, |grant| (grant.toolbox.clone(), grant.session.clone()));
            let tools = grant.map(|(toolbox, session)| anyhow::Ok(toolbox.chat_tools(hub.db.has_machine(&session)?)));
            tx.send(&tools.transpose()?.unwrap_or_default()).await
        }
        LocalHello::CallTool { token, name, arguments } => {
            let grant = |grant: &Grant| (grant.session.clone(), grant.turn, grant.toolbox.clone(), grant.alive.subscribe());
            let Some((session, turn, toolbox, over)) = hub.granted(&token, grant) else {
                return tx.send(&connectors::failure("this turn is over")).await;
            };
            let call = hub.call_from_chat(&toolbox, (&session, turn), &name, &arguments, over);
            // Nobody asks the user for an agent that no longer waits.
            let result = tokio::select! { result = call => result, _ = rx.next::<()>() => return Ok(()) };
            tx.send(&result).await
        }
        LocalHello::Search { token, query } => {
            let Some((session, mut alive)) = hub.granted(&token, |grant| (grant.session.clone(), grant.alive.subscribe())) else {
                return tx.send(&connectors::failure("this turn is over")).await;
            };
            let search = hub.search_for(&session, &query);
            let result = tokio::select! { result = search => result, _ = rx.next::<()>() => return Ok(()), _ = alive.changed() => return Ok(()) };
            tx.send(&result).await
        }
    }
}

/// Stores the message and starts its turn, or queues it behind the current one.
async fn turn(
    State(hub): State<Arc<Hub>>,
    Extension(who): Extension<Caller>,
    Json(request): Json<TurnRequest>,
) -> Result<Json<TurnStarted>, ApiError> {
    hub.may_session(&who, &request.session, Role::Editor)?;
    let (turn, seq) = hub.queue(&request, None)?;
    turns::start(&hub, &request.session)?;
    Ok(Json(TurnStarted { turn, seq }))
}

/// Stops the current turn and everything that waits behind it.
async fn stop(
    State(hub): State<Arc<Hub>>,
    Extension(who): Extension<Caller>,
    UrlPath(session): UrlPath<String>,
) -> Result<StatusCode, ApiError> {
    hub.may_session(&who, &session, Role::Editor)?;
    for turn in hub.db.stop_waiting(&session, None)? {
        plugins::task_ended(&hub, &turn, &Entry::Stopped);
    }
    turns::stop(&hub, &session, None);
    Ok(StatusCode::NO_CONTENT)
}

/// The same requests as over the connection of the interface, one at a time.
async fn call(
    State(hub): State<Arc<Hub>>,
    Extension(who): Extension<Caller>,
    Json(call): Json<Call>,
) -> Result<Json<Reply>, ApiError> {
    Ok(Json(client::answer(&hub, &who, call).await?))
}

#[derive(Deserialize)]
struct EventsQuery {
    #[serde(default)]
    after: i64,
    #[serde(default)]
    follow: bool,
}

/// The history from a number on, one JSON record per line. With `follow` it goes on with new ones.
async fn events(
    State(hub): State<Arc<Hub>>,
    Extension(who): Extension<Caller>,
    UrlPath(session): UrlPath<String>,
    Query(query): Query<EventsQuery>,
) -> Result<Response, ApiError> {
    hub.may_session(&who, &session, Role::Viewer)?;
    let latest = hub.db.latest.subscribe();
    let start = (query.after, latest, VecDeque::new());
    let lines = stream::unfold(start, move |(mut after, mut latest, mut page)| {
        let (hub, session) = (hub.clone(), session.clone());
        async move {
            loop {
                if let Some(record) = page.pop_front() {
                    let mut line = serde_json::to_string(&record).expect("records always serialize");
                    line.push('\n');
                    return Some((Ok::<_, Infallible>(line), (after, latest, page)));
                }
                latest.borrow_and_update();
                match hub.db.events(&session, None, after, 200) {
                    Ok(records) => page = records.into(),
                    Err(error) => {
                        tracing::error!("history: {error:#}");
                        return None;
                    }
                }
                if let Some(record) = page.back() {
                    after = record.seq;
                } else if !query.follow {
                    return None;
                } else if timeout(PING, latest.changed()).await.is_err() {
                    // An empty line shows both sides that the connection still stands.
                    return Some((Ok("\n".into()), (after, latest, page)));
                }
            }
        }
    });
    Ok(([("content-type", "application/x-ndjson")], Body::from_stream(lines)).into_response())
}

async fn projects(State(hub): State<Arc<Hub>>, Extension(who): Extension<Caller>) -> Result<Json<Vec<ProjectInfo>>, ApiError> {
    Ok(Json(hub.db.projects(&who.user)?))
}

async fn create_project(
    State(hub): State<Arc<Hub>>,
    Extension(who): Extension<Caller>,
    Json(request): Json<NewProject>,
) -> Result<Json<Created>, ApiError> {
    Ok(Json(Created { id: hub.create_project(&who, &request).await? }))
}

async fn sessions(State(hub): State<Arc<Hub>>, Extension(who): Extension<Caller>) -> Result<Json<Vec<SessionInfo>>, ApiError> {
    Ok(Json(hub.db.sessions(&who.user)?))
}

async fn create_session(
    State(hub): State<Arc<Hub>>,
    Extension(who): Extension<Caller>,
    Json(request): Json<NewSession>,
) -> Result<Json<Created>, ApiError> {
    Ok(Json(Created { id: hub.create_session(&who, &request).await? }))
}

async fn diff(
    State(hub): State<Arc<Hub>>,
    Extension(who): Extension<Caller>,
    UrlPath(session): UrlPath<String>,
) -> Result<Vec<u8>, ApiError> {
    hub.session_diff(&who, &session, None, None).await
}

/// Browsers are known by their cookie. Others send their key as the first message.
async fn client_socket(
    State(hub): State<Arc<Hub>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let browser = hub.browser(&headers);
    if browser.is_none() {
        hub.auth.attempt(hub.auth.address(&headers, peer))?;
    }
    Ok(upgrade.max_message_size(MESSAGE_LIMIT).max_frame_size(MESSAGE_LIMIT).on_upgrade(async move |socket| {
        if let Err(error) = client::serve(hub, browser, socket).await {
            tracing::info!("interface: {error:#}");
        }
    }))
}

async fn exec(State(hub): State<Arc<Hub>>, Extension(who): Extension<Caller>, body: Bytes) -> Result<Vec<u8>, ApiError> {
    let ExecRequest { session, spec, stdin } = decode(&body).map_err(|_| bad_request("unreadable request"))?;
    hub.may_session(&who, &session, Role::Editor)?;
    let link = hub.machine_now(&session).await?;
    let result = link.open(&session, spec).await?.collect(&stdin[..], OUTPUT_LIMIT).await?;
    let lock = hub.sync_lock(&session);
    let _only = lock.lock().await;
    hub.sync_files(&link, &session).await?;
    Ok(encode(&result))
}

/// Time for a minimal command from the hub to the VM and back, in milliseconds.
async fn latency(
    State(hub): State<Arc<Hub>>,
    Extension(who): Extension<Caller>,
    UrlPath(session): UrlPath<String>,
) -> Result<Json<Vec<f64>>, ApiError> {
    hub.may_session(&who, &session, Role::Editor)?;
    let link = hub.machine_now(&session).await?;
    let mut times = Vec::new();
    for _ in 0..30 {
        let start = Instant::now();
        link.open(&session, ExecSpec::new(["true"])).await?.collect(&[][..], 1024).await?;
        times.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    Ok(Json(times))
}

async fn status(State(hub): State<Arc<Hub>>, Extension(who): Extension<Caller>) -> Result<Json<client::Status>, ApiError> {
    Ok(Json(client::status(&hub, &who)?))
}

fn app(hub: Arc<Hub>) -> Router {
    Router::new()
        .route("/api/turn", post(turn))
        .route("/api/stop/{session}", post(stop))
        .route("/api/events/{session}", get(events))
        .route("/api/sessions", get(sessions).post(create_session))
        .route("/api/projects", get(projects).post(create_project))
        .route("/api/diff/{session}", get(diff))
        .route("/api/call", post(call))
        .route("/api/exec", post(exec))
        .route("/api/latency/{session}", get(latency))
        .route("/api/status", get(status))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn_with_state(hub.clone(), require_key))
        .route("/mcp", post(own::serve))
        .route("/voice-models/{*name}", get(voice::serve))
        .route("/runner", get(runner_socket))
        .route("/client", get(client_socket))
        .route(check::PATH, get(check::serve))
        .merge(auth::routes())
        .merge(oauth::routes())
        .with_state(hub)
}

/// The interface for browsers. It holds no secrets, so it needs no login.
fn interface(app: Router, folder: Option<&Path>, web: Option<&str>) -> Result<Router> {
    let Some(folder) = folder else { return Ok(app) };
    // Only the hub itself may give this page code or receive data from it. It shows previews in a frame and checks their address.
    let previews = web.unwrap_or("'none'");
    let check =
        web.map(|web| format!(" {web}{path} {}{path}", web.replacen("http", "ws", 1), path = check::PATH)).unwrap_or_default();
    let policy = format!(
        "default-src 'none'; script-src 'self' 'wasm-unsafe-eval' 'unsafe-inline'; connect-src 'self'{check}; worker-src 'self'; \
         style-src 'unsafe-inline'; img-src 'self' blob: data:; font-src 'self' data:; frame-src {previews}; \
         frame-ancestors 'none'; base-uri 'none'; form-action 'none'"
    );
    let policy = HeaderValue::from_str(&policy).context("MAISBOT_URL")?;
    let header = |name, value| SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value));
    let files = ServiceBuilder::new()
        .layer(SetResponseHeaderLayer::overriding(CONTENT_SECURITY_POLICY, policy))
        .layer(header(X_CONTENT_TYPE_OPTIONS, "nosniff"))
        .layer(header(REFERRER_POLICY, "no-referrer"))
        .layer(header(CACHE_CONTROL, "no-cache"))
        .service(ServeDir::new(folder).precompressed_gzip());
    Ok(app.fallback_service(files))
}

async fn stop_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal handler");
    tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
}

#[tokio::main]
async fn main() -> Result<()> {
    let mut words = env::args().skip(1);
    if let (Some(documents::PROGRAM), Some(name)) = (words.next().as_deref(), words.next()) {
        return documents::program(&name).await;
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let data = PathBuf::from(env::var("MAISBOT_DATA").context("set MAISBOT_DATA to the hub's data folder")?);
    match env::args().nth(1).as_deref() {
        Some("backup") => return backup::write(&data),
        Some("reset-login") => {
            let origin = Addresses::load()?.url;
            println!("Open {origin}, choose \"Use a code\" and enter: {}", auth::new_setup_code(&data)?);
            return Ok(());
        }
        Some(other) => bail!("unknown command {other}"),
        None => {}
    }
    let socket = PathBuf::from(env::var("MAISBOT_SOCKET").context("set MAISBOT_SOCKET to the path of the local socket")?);
    let listen = env::var("MAISBOT_LISTEN").unwrap_or_else(|_| "127.0.0.1:8470".into());
    let max_agents = env::var("MAISBOT_MAX_AGENTS").map_or(Ok(8), |count| count.parse()).context("MAISBOT_MAX_AGENTS")?;
    anyhow::ensure!(max_agents > 0, "MAISBOT_MAX_AGENTS must be at least 1");
    let hub = Hub::new(
        Auth::new(&Addresses::load()?, &data)?,
        Db::open(&data)?,
        Files::new(&data.join("files"))?,
        voice::Models::new(data.join("voice"), env::var("MAISBOT_VOICE_URL").ok()),
        search::from_env()?,
        max_agents,
    )?;
    let (cut, waiting) = hub.db.recover()?;
    if hub.auth.web().is_none() {
        tracing::warn!("MAISBOT_WEB_URL is not set, so Maisbot cannot show web pages from the VMs");
    }
    if !hub.db.has_passkeys()? {
        let code = auth::new_setup_code(&data)?;
        tracing::info!("nobody has a passkey yet; open {} and enter this code: {code}", hub.auth.origin());
    }

    // A socket left over from the last run would block the new one.
    if fs::symlink_metadata(&socket).is_ok() {
        fs::remove_file(&socket)?;
    }
    let local = UnixListener::bind(&socket).context("local socket")?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o660))?;
    tokio::spawn(local_socket(hub.clone(), local));

    let listener = TcpListener::bind(&listen).await?;
    tracing::info!("hub listens on {listen}");
    for turn in &cut {
        plugins::task_ended(&hub, turn, &Entry::Interrupted);
    }
    tasks::recover(&hub).await?;
    for session in waiting {
        turns::start(&hub, &session)?;
    }
    tokio::spawn(plugins::clock(hub.clone(), Duration::from_secs(15)));
    tokio::spawn(automations::clock(hub.clone(), Duration::from_secs(20)));
    let web = env::var_os("MAISBOT_WEB").map(PathBuf::from);
    let app = interface(app(hub.clone()), web.as_deref(), hub.auth.web())?;
    let app = preview::route(hub, app);
    tokio::select! {
        result = axum::serve(listener, app.into_make_service_with_connect_info::<SocketAddr>()) => result?,
        () = stop_signal() => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use maisbot_protocol::{API_VERSION, Call, ClientMessage, Login, ServerMessage};

    use super::*;

    pub async fn start() -> (String, Arc<Hub>) {
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let folder = env::temp_dir().join(format!("maisbot-hub-{}-{count}", std::process::id()));
        let auth =
            Auth::new(&Addresses::new("http://localhost:8470", Some("http://web.localhost:8470"), false).unwrap(), &folder)
                .unwrap();
        let hub = Hub::new(
            auth,
            Db::memory(),
            Files::new(&folder.join("files")).unwrap(),
            voice::Models::new(folder.join("voice"), Some(String::new())),
            None,
            8,
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        let app = app(hub.clone()).into_make_service_with_connect_info::<SocketAddr>();
        tokio::spawn(axum::serve(listener, app).into_future());
        (address, hub)
    }

    /// Somebody who is logged in, and the key.
    pub fn login(hub: &Hub, kind: AccessKind, device: Option<&str>) -> (Caller, String) {
        let (key, user) = (random_code(), hub.db.first_user().unwrap());
        if let Some(device) = device {
            hub.db.see_device(device, &user, "d").unwrap();
        }
        let new = db::NewKey { hash: &auth::hash(&key), user: &user, kind, name: "test", address: "", device };
        hub.db.add_key(&new).unwrap();
        (hub.caller(&key).unwrap(), key)
    }

    async fn first_line(address: &str, path: &str, code: &str) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut socket = tokio::net::TcpStream::connect(address).await.unwrap();
        let request = format!("GET {path} HTTP/1.1\r\nhost: x\r\nauthorization: Bearer {code}\r\nconnection: close\r\n\r\n");
        socket.write_all(request.as_bytes()).await.unwrap();
        let mut answer = String::new();
        socket.read_to_string(&mut answer).await.unwrap();
        answer.lines().next().unwrap().into()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn every_route_needs_the_right_key() {
        let (address, hub) = start().await;
        let (_, app) = login(&hub, AccessKind::App, None);
        let (_, browser) = login(&hub, AccessKind::Browser, None);
        let (_, runner) = login(&hub, AccessKind::Runner, Some(&"a".repeat(32)));
        for path in [
            "/runner",
            "/api/status",
            "/api/sessions",
            "/api/projects",
            "/api/events/a",
            "/api/diff/a",
            "/api/latency/a",
            "/api/turn",
            "/api/exec",
            "/api/call",
        ] {
            // A stolen cookie does not work as a key of a program, and runners get nothing but their connection.
            let others = if path == "/runner" { [&app, &browser] } else { [&runner, &browser] };
            for key in ["", "wrong", others[0], others[1]] {
                assert!(first_line(&address, path, key).await.contains("401"), "{path}");
            }
        }
        assert!(first_line(&address, "/api/status", &app).await.contains("200"));
        for (key, name, answer) in [("wrong", "vocab.txt.br", "401"), (&app, "secret", "404"), (&app, "vocab.txt.br", "502")] {
            assert!(first_line(&address, &format!("/voice-models/nemotron-3/{name}"), key).await.contains(answer), "{name}");
        }
        // Let in, but this is no WebSocket.
        assert!(first_line(&address, "/runner", &runner).await.contains("400"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stopped_turn_ends_its_token_and_frees_the_session() {
        let (_, hub) = start().await;
        let project = hub.db.create_project(&hub.db.first_user().unwrap(), &NewProject::named("p"), None).unwrap();
        let id = hub.db.create_session(&project, "a", None, None).unwrap();
        let a = id.as_str();
        hub.db.queue_turn(a, None, ("claude", "Claude"), None, "x", &[], &[], None, Default::default()).unwrap();
        turns::start(&hub, a).unwrap();
        // No device is connected, so the turn waits visibly.
        let entries = async || hub.db.events(a, None, 0, 10).unwrap().into_iter().map(|r| r.entry).collect::<Vec<_>>();
        while entries().await.len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(matches!(entries().await[1], Entry::Waiting { .. }));
        turns::stop(&hub, a, None);
        while entries().await.last() != Some(&Entry::Stopped) || !hub.state.lock().unwrap().working.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(hub.state.lock().unwrap().tokens.is_empty());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_interface_logs_in_and_follows_a_session() {
        use tokio_tungstenite::{connect_async, tungstenite::Message as Ws};
        let (address, hub) = start().await;
        let connect = async |key: String| {
            let (mut socket, _) = connect_async(format!("ws://{address}/client")).await.unwrap();
            let login = serde_json::to_string(&Login { version: API_VERSION, key }).unwrap();
            socket.send(Ws::Text(login.into())).await.unwrap();
            socket
        };
        let mut wrong = connect("x".repeat(64)).await;
        let answer = wrong.next().await.unwrap().unwrap().into_data();
        assert!(matches!(serde_json::from_slice(&answer).unwrap(), ServerMessage::Refused(_)));

        let mut socket = connect(login(&hub, AccessKind::App, None).1).await;
        let project = hub.db.create_project(&hub.db.first_user().unwrap(), &NewProject::named("p"), None).unwrap();
        let session = hub.db.create_session(&project, "s", None, None).unwrap();
        for (id, call) in [
            Call::Follow { session: session.clone(), chat: hub.db.last_chat(&session).unwrap(), after: 0 },
            Call::Send(TurnRequest {
                session: session.clone(),
                ai: "codex".into(),
                model: None,
                prompt: "hi".into(),
                ..Default::default()
            }),
            Call::Stop { session: "unknown".into(), chat: None },
        ]
        .into_iter()
        .enumerate()
        {
            let message = serde_json::to_string(&ClientMessage { id: id as u64, call }).unwrap();
            socket.send(Ws::Text(message.into())).await.unwrap();
        }
        let (mut entries, mut answers, mut working) = (0, Vec::new(), false);
        while entries < 2 || answers.len() < 3 || !working {
            let data = timeout(Duration::from_secs(5), socket.next()).await.unwrap().unwrap().unwrap();
            if !data.is_text() {
                continue;
            }
            match serde_json::from_slice(&data.into_data()).unwrap() {
                ServerMessage::Records { records, .. } => entries += records.len(),
                ServerMessage::Answer { id, result } => answers.push((id, result.is_ok())),
                ServerMessage::Overview(overview) => working |= overview.sessions.iter().any(|s| s.working),
                _ => {}
            }
        }
        assert_eq!(answers, [(0, true), (1, true), (2, false)]);
    }

    #[test]
    fn names_are_checked() {
        assert!(check_name("Shop 1 äöü").is_ok());
        assert!(["", "  ", "a\nb"].iter().all(|s| check_name(s).is_err()));
        assert!(check_model("claude-opus-5-6").is_ok());
        assert!(["", "--tools", "a b"].iter().all(|m| check_model(m).is_err()));
    }
}
