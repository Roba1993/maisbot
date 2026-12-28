//! The central server: connects clients, the agent bridge and runners.
mod db;
mod files;
mod runner_link;
mod turns;

use std::{
    collections::{HashMap, VecDeque},
    convert::Infallible,
    env, fs,
    io::Write,
    os::unix::fs::{OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{
        DefaultBodyLimit, Json, Path as UrlPath, Query, Request, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt, stream};
use robos_protocol::{
    AgentEvent, Entry, ExecInput, ExecOutput, ExecRequest, ExecSpec, FromBridge, FromRunner, Local, LocalHello, NewSession,
    SessionInfo, ToBridge, ToRunner, TurnRequest, TurnStarted, VERSION, decode, encode,
};
use serde::Deserialize;
use subtle::ConstantTimeEq;
use tokio::{
    net::{TcpListener, UnixListener, UnixStream},
    sync::{mpsc, oneshot, watch},
    time::{interval, timeout},
};

use db::{Db, FileState};
use files::Recorded;
use runner_link::Link;

const OUTPUT_LIMIT: usize = 32 * 1024 * 1024;
const BODY_LIMIT: usize = 256 * 1024 * 1024;
const PING: Duration = Duration::from_secs(20);
/// How long a command of a running turn waits for a device that just went away.
const RUNNER_BACK: Duration = Duration::from_secs(60);

struct Hub {
    code: String,
    db: Db,
    /// Connected devices by id.
    runners: watch::Sender<HashMap<String, Arc<Link>>>,
    bridge: watch::Sender<Option<mpsc::UnboundedSender<ToBridge>>>,
    state: Mutex<HubState>,
}

#[derive(Default)]
struct HubState {
    /// Sessions that run a turn; sending or dropping ends it.
    working: HashMap<String, oneshot::Sender<()>>,
    /// Where the events of the agents go, by turn.
    turns: HashMap<i64, mpsc::UnboundedSender<AgentEvent>>,
    /// Tokens of turns in progress. Removing one ends all commands opened with it.
    tokens: HashMap<String, (String, watch::Sender<()>)>,
}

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

fn check_session(session: &str) -> Result<(), ApiError> {
    let ok = (1..=40).contains(&session.len()) && session.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit());
    if ok { Ok(()) } else { Err(bad_request("a session name has 1 to 40 characters from a-z and 0-9")) }
}

fn check_model(model: &str) -> Result<(), ApiError> {
    let ok = model.len() <= 80
        && model.starts_with(|c: char| c.is_ascii_alphanumeric())
        && model.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._[]".contains(&b));
    if ok { Ok(()) } else { Err(bad_request("invalid model name")) }
}

fn random_code() -> String {
    rand::random::<[u8; 32]>().iter().map(|b| format!("{b:02x}")).collect()
}

/// Reads the device code or creates it on the first start.
fn device_code(data: &Path) -> Result<String> {
    let path = data.join("device-code");
    if let Ok(code) = fs::read_to_string(&path) {
        let code = code.trim().to_string();
        if code.len() < 32 {
            bail!("{} is too short", path.display());
        }
        return Ok(code);
    }
    let code = random_code();
    let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
    writeln!(file, "{code}")?;
    tracing::info!("new device code for runners and the command line: {code}");
    Ok(code)
}

impl Hub {
    fn new(code: String, db: Db) -> Arc<Self> {
        Arc::new(Self { code, db, runners: Default::default(), bridge: watch::Sender::new(None), state: Default::default() })
    }

    /// Why the session cannot work right now, if its device is missing.
    fn missing_device(&self, session: &str) -> Result<Option<String>> {
        let runners = self.runners.borrow();
        Ok(match self.db.device_of(session)? {
            Some((id, name)) => (!runners.contains_key(&id)).then(|| format!("the device {name} is not connected")),
            None => runners.is_empty().then(|| "no device is connected".into()),
        })
    }

    /// Waits for the session's device. A new session gets one of the connected devices.
    async fn device(&self, session: &str) -> Result<Arc<Link>> {
        let mut runners = self.runners.subscribe();
        loop {
            if let Some((id, _)) = self.db.device_of(session)? {
                let runners = runners.wait_for(|all| all.contains_key(&id)).await?;
                return Ok(runners[&id].clone());
            }
            let connected: Vec<String> = runners.wait_for(|all| !all.is_empty()).await?.keys().cloned().collect();
            self.db.assign_device(session, &connected)?;
        }
    }

    /// The device with the session's VM running. Waits until it is connected.
    async fn machine(&self, session: &str, wake: bool) -> Result<Arc<Link>> {
        loop {
            let link = self.device(session).await?;
            let ready = link.ready(session);
            let mut ready = ready.lock().await;
            if *ready && !wake {
                return Ok(link.clone());
            }
            match link.ensure_vm(session).await {
                Ok(new) => {
                    *ready = true;
                    if new && self.db.forget_states(session)? {
                        bail!("the VM of this session was deleted and its files with it; the next message starts in an empty VM");
                    }
                    return Ok(link.clone());
                }
                // The device went away meanwhile; wait for it again.
                Err(_) if link.is_closed() => tokio::time::sleep(Duration::from_millis(200)).await,
                Err(error) => return Err(error),
            }
        }
    }

    /// For requests that should fail rather than wait for a device.
    async fn machine_now(&self, session: &str) -> Result<Arc<Link>> {
        if let Some(reason) = self.missing_device(session)? {
            bail!(reason);
        }
        timeout(RUNNER_BACK, self.machine(session, true)).await.context("the device does not answer")?
    }

    /// Records the files of the session in its VM if they changed since the last time.
    async fn record_files(&self, link: &Arc<Link>, session: &str, turn: Option<i64>) -> Result<()> {
        let last = self.db.last_state(session)?.unwrap_or(FileState { number: 0, commit: String::new() });
        let number = last.number + 1;
        if let Some(Recorded { commit, files, skipped }) = files::record(link, session, number, &last.commit).await?
            && commit != last.commit
        {
            self.db.add_state(session, turn, &FileState { number, commit }, files)?;
            if !skipped.is_empty() {
                let text =
                    format!("not part of this state, because they are Git repositories of their own: {}", skipped.join(", "));
                self.db.append(session, turn, &Entry::Note { text })?;
            }
        }
        Ok(())
    }
}

async fn require_code(State(hub): State<Arc<Hub>>, request: Request, next: Next) -> Response {
    let given = request.headers().get(AUTHORIZATION).and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
    match given {
        Some(code) if bool::from(code.as_bytes().ct_eq(hub.code.as_bytes())) => next.run(request).await,
        _ => StatusCode::UNAUTHORIZED.into_response(),
    }
}

async fn runner_socket(State(hub): State<Arc<Hub>>, upgrade: WebSocketUpgrade) -> Response {
    upgrade.on_upgrade(async move |socket| {
        if let Err(error) = serve_runner(hub, socket).await {
            tracing::warn!("runner: {error:#}");
        }
    })
}

async fn serve_runner(hub: Arc<Hub>, socket: WebSocket) -> Result<()> {
    let (mut sink, mut source) = socket.split();
    let hello = timeout(Duration::from_secs(10), source.next()).await?.context("closed before hello")??;
    let FromRunner::Hello { version, id, name } = decode(&hello.into_data())? else { bail!("no hello") };
    if version != VERSION {
        let reason = format!("hub speaks protocol {VERSION}, runner {version}; update both to the same version");
        sink.send(Message::Binary(encode(&ToRunner::Refused(reason.clone())).into())).await?;
        bail!(reason);
    }
    if id.len() != 32 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        bail!("invalid device id");
    }
    let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
    hub.db.see_device(&id, &name)?;
    sink.send(Message::Binary(encode(&ToRunner::Welcome).into())).await?;
    let (to, mut outgoing) = mpsc::channel(64);
    let link = Link::new(id, name, to);
    tracing::info!(device = link.name, "runner connected");
    // A device that connects again replaces its old, dead connection.
    hub.runners.send_modify(|all| {
        if let Some(old) = all.insert(link.id.clone(), link.clone()) {
            old.close();
        }
    });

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
                Message::Binary(data) => link.receive(decode(&data)?),
                Message::Close(_) => bail!("connection closed"),
                _ => {}
            }
        }
    };
    let result: Result<()> = tokio::select! { r = write => r, r = read => r };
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
            }
            tracing::warn!("agent bridge disconnected");
            result
        }
        LocalHello::Exec { token, spec } => {
            let grant = hub.state.lock().unwrap().tokens.get(&token).map(|(session, alive)| (session.clone(), alive.subscribe()));
            let Some((session, mut alive)) = grant else {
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
    }
}

/// Stores the message and starts its turn, or queues it behind the current one.
async fn turn(State(hub): State<Arc<Hub>>, Json(request): Json<TurnRequest>) -> Result<Json<TurnStarted>, ApiError> {
    check_session(&request.session)?;
    request.model.as_deref().map_or(Ok(()), check_model)?;
    let (turn, seq) = hub.db.queue_turn(&request.session, request.agent, request.model.as_deref(), &request.prompt)?;
    turns::start(&hub, &request.session)?;
    Ok(Json(TurnStarted { turn, seq }))
}

/// Stops the current turn and everything that waits behind it.
async fn stop(State(hub): State<Arc<Hub>>, UrlPath(session): UrlPath<String>) -> Result<StatusCode, ApiError> {
    check_session(&session)?;
    hub.db.stop_waiting(&session)?;
    turns::stop(&hub, &session);
    Ok(StatusCode::NO_CONTENT)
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
    UrlPath(session): UrlPath<String>,
    Query(query): Query<EventsQuery>,
) -> Result<Response, ApiError> {
    check_session(&session)?;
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
                match hub.db.events(&session, after, 200) {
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

async fn sessions(State(hub): State<Arc<Hub>>) -> Result<Json<Vec<SessionInfo>>, ApiError> {
    Ok(Json(hub.db.sessions()?))
}

/// Creates a session on a chosen device. Without this call a session starts with its first use.
async fn create(State(hub): State<Arc<Hub>>, Json(request): Json<NewSession>) -> Result<StatusCode, ApiError> {
    check_session(&request.session)?;
    if hub.db.device_of(&request.session)?.is_some() {
        return Err(ApiError(StatusCode::CONFLICT, "this session already has a device".into()));
    }
    let devices: Vec<String> = match &request.device {
        Some(name) => hub.db.devices_named(name)?,
        None => hub.runners.borrow().keys().cloned().collect(),
    };
    match (&request.device, devices.len()) {
        (_, 0) => return Err(ApiError(StatusCode::NOT_FOUND, "no such device".into())),
        (Some(_), 2..) => return Err(ApiError(StatusCode::CONFLICT, "several devices have this name; rename one".into())),
        _ => hub.db.assign_device(&request.session, &devices)?,
    }
    Ok(StatusCode::NO_CONTENT)
}

/// All changes since the first recorded state, read from the VM.
async fn diff(State(hub): State<Arc<Hub>>, UrlPath(session): UrlPath<String>) -> Result<Vec<u8>, ApiError> {
    check_session(&session)?;
    match (hub.db.first_state(&session)?, hub.db.last_state(&session)?) {
        (Some(first), Some(last)) => {
            let link = hub.machine_now(&session).await?;
            Ok(files::diff(&link, &session, &first.commit, &last.commit, OUTPUT_LIMIT).await?)
        }
        _ => Err(ApiError(StatusCode::NOT_FOUND, "this session has no files".into())),
    }
}

const IMPORT: &str = r#"set -e
[ -z "$(ls -A)" ] || { echo "the session already holds files" >&2; exit 1; }
tar -xzf - --no-same-owner
git init -q
git add -A
git commit -q --allow-empty -m Import"#;

/// Unpacks a `tar.gz` into the empty project folder of the session.
async fn import(State(hub): State<Arc<Hub>>, UrlPath(session): UrlPath<String>, body: Bytes) -> Result<StatusCode, ApiError> {
    check_session(&session)?;
    let link = hub.machine_now(&session).await?;
    let result = link.open(&session, ExecSpec::sh(IMPORT, [])).await?.collect(&body[..], OUTPUT_LIMIT).await?;
    if result.code != 0 {
        return Err(bad_request(String::from_utf8_lossy(&result.stderr).trim()));
    }
    hub.record_files(&link, &session, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn exec(State(hub): State<Arc<Hub>>, body: Bytes) -> Result<Vec<u8>, ApiError> {
    let ExecRequest { session, spec, stdin } = decode(&body).map_err(|_| bad_request("unreadable request"))?;
    check_session(&session)?;
    let link = hub.machine_now(&session).await?;
    let result = link.open(&session, spec).await?.collect(&stdin[..], OUTPUT_LIMIT).await?;
    Ok(encode(&result))
}

/// Time for a minimal command from the hub to the VM and back, in milliseconds.
async fn latency(State(hub): State<Arc<Hub>>, UrlPath(session): UrlPath<String>) -> Result<Json<Vec<f64>>, ApiError> {
    check_session(&session)?;
    let link = hub.machine_now(&session).await?;
    let mut times = Vec::new();
    for _ in 0..30 {
        let start = Instant::now();
        link.open(&session, ExecSpec::new(["true"])).await?.collect(&[][..], 1024).await?;
        times.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    Ok(Json(times))
}

async fn status(State(hub): State<Arc<Hub>>) -> Json<serde_json::Value> {
    Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "devices": hub.runners.borrow().values().map(|r| r.name.clone()).collect::<Vec<_>>(),
        "agents": hub.bridge.borrow().is_some(),
        "working": hub.state.lock().unwrap().working.keys().collect::<Vec<_>>(),
    }))
}

fn app(hub: Arc<Hub>) -> Router {
    Router::new()
        .route("/runner", get(runner_socket))
        .route("/api/turn", post(turn))
        .route("/api/stop/{session}", post(stop))
        .route("/api/events/{session}", get(events))
        .route("/api/sessions", get(sessions).post(create))
        .route("/api/diff/{session}", get(diff))
        .route("/api/import/{session}", post(import))
        .route("/api/exec", post(exec))
        .route("/api/latency/{session}", get(latency))
        .route("/api/status", get(status))
        .layer(DefaultBodyLimit::max(BODY_LIMIT))
        .layer(middleware::from_fn_with_state(hub.clone(), require_code))
        .with_state(hub)
}

async fn stop_signal() {
    let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal handler");
    tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let data = PathBuf::from(env::var("ROBOS_DATA").context("set ROBOS_DATA to the hub's data folder")?);
    let socket = PathBuf::from(env::var("ROBOS_SOCKET").context("set ROBOS_SOCKET to the path of the local socket")?);
    let listen = env::var("ROBOS_LISTEN").unwrap_or_else(|_| "127.0.0.1:8470".into());
    let hub = Hub::new(device_code(&data)?, Db::open(&data.join("robos.db"))?);
    let waiting = hub.db.recover()?;

    // A socket left over from the last run would block the new one.
    if fs::symlink_metadata(&socket).is_ok() {
        fs::remove_file(&socket)?;
    }
    let local = UnixListener::bind(&socket).context("local socket")?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o660))?;
    tokio::spawn(local_socket(hub.clone(), local));

    let listener = TcpListener::bind(&listen).await?;
    tracing::info!("hub listens on {listen}");
    for session in waiting {
        turns::start(&hub, &session)?;
    }
    tokio::select! {
        result = axum::serve(listener, app(hub)) => result?,
        () = stop_signal() => {}
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn start() -> (String, Arc<Hub>) {
        let hub = Hub::new("c".repeat(64), Db::memory());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap().to_string();
        tokio::spawn(axum::serve(listener, app(hub.clone())).into_future());
        (address, hub)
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
    async fn every_route_needs_the_device_code() {
        let (address, _hub) = start().await;
        for path in [
            "/runner",
            "/api/status",
            "/api/sessions",
            "/api/events/a",
            "/api/diff/a",
            "/api/latency/a",
            "/api/turn",
            "/api/exec",
        ] {
            assert!(first_line(&address, path, "wrong").await.contains("401"), "{path}");
        }
        assert!(first_line(&address, "/api/status", &"c".repeat(64)).await.contains("200"));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_stopped_turn_ends_its_token_and_frees_the_session() {
        let (_, hub) = start().await;
        hub.db.queue_turn("a", robos_protocol::Agent::Claude, None, "x").unwrap();
        turns::start(&hub, "a").unwrap();
        // No device is connected, so the turn waits visibly.
        let entries = async || hub.db.events("a", 0, 10).unwrap().into_iter().map(|r| r.entry).collect::<Vec<_>>();
        while entries().await.len() < 2 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(matches!(entries().await[1], Entry::Waiting { .. }));
        turns::stop(&hub, "a");
        while entries().await.last() != Some(&Entry::Stopped) || !hub.state.lock().unwrap().working.is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(hub.state.lock().unwrap().tokens.is_empty());
    }

    #[test]
    fn names_are_checked() {
        assert!(check_session("shop1").is_ok());
        assert!(["", "a b", "--x", "A", "../a"].iter().all(|s| check_session(s).is_err()));
        assert!(check_model("claude-opus-5-6").is_ok());
        assert!(["", "--tools", "a b"].iter().all(|m| check_model(m).is_err()));
    }
}
