//! The central server: connects clients, the agent bridge and runners.
mod runner_link;

use std::{
    collections::HashMap,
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
        DefaultBodyLimit, Json, Path as UrlPath, Request, State, WebSocketUpgrade,
        ws::{Message, WebSocket},
    },
    http::{StatusCode, header::AUTHORIZATION},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use futures_util::{SinkExt, StreamExt, stream};
use robos_protocol::{
    Agent, AgentEvent, ExecInput, ExecOutput, ExecRequest, ExecSpec, FromBridge, FromRunner, Local, LocalHello, ToBridge,
    ToRunner, Turn, TurnRequest, VERSION, decode, encode,
};
use subtle::ConstantTimeEq;
use tokio::{
    net::{TcpListener, UnixListener, UnixStream},
    sync::{mpsc, watch},
    time::{interval, timeout},
};

use runner_link::Link;

const OUTPUT_LIMIT: usize = 32 * 1024 * 1024;
const BODY_LIMIT: usize = 256 * 1024 * 1024;
const PING: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Hub {
    code: String,
    state: Mutex<HubState>,
}

#[derive(Default)]
struct HubState {
    runner: Option<Arc<Link>>,
    bridge: Option<mpsc::UnboundedSender<ToBridge>>,
    /// Turns in progress by session.
    turns: HashMap<String, mpsc::UnboundedSender<AgentEvent>>,
    /// Tokens of turns in progress. Removing one ends all commands opened with it.
    tokens: HashMap<String, (String, watch::Sender<()>)>,
    /// The agents' own chat ids. Kept in memory until milestone 2.
    threads: HashMap<(String, Agent), String>,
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
    fn runner(&self) -> Result<Arc<Link>> {
        self.state.lock().unwrap().runner.clone().context("no runner is connected")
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
    let FromRunner::Hello { version, device } = decode(&hello.into_data())? else { bail!("no hello") };
    if version != VERSION {
        let reason = format!("hub speaks protocol {VERSION}, runner {version}; update both to the same version");
        sink.send(Message::Binary(encode(&ToRunner::Refused(reason.clone())).into())).await?;
        bail!(reason);
    }
    sink.send(Message::Binary(encode(&ToRunner::Welcome).into())).await?;
    let (to, mut outgoing) = mpsc::channel(64);
    let link = Link::new(device, to);
    tracing::info!(device = link.device, "runner connected");
    if let Some(old) = hub.state.lock().unwrap().runner.replace(link.clone()) {
        old.close();
    }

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
    let mut state = hub.state.lock().unwrap();
    if state.runner.as_ref().is_some_and(|current| Arc::ptr_eq(current, &link)) {
        state.runner = None;
    }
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
            hub.state.lock().unwrap().bridge = Some(to.clone());
            tracing::info!("agent bridge connected");
            let result: Result<()> = loop {
                tokio::select! {
                    Some(message) = outgoing.recv() => if let Err(error) = tx.send(&message).await { break Err(error) },
                    message = rx.next::<FromBridge>() => match message {
                        Ok(Some(FromBridge { session, event })) => {
                            if let Some(turn) = hub.state.lock().unwrap().turns.get(&session) {
                                turn.send(event).ok();
                            }
                        }
                        Ok(None) => break Ok(()),
                        Err(error) => break Err(error),
                    }
                }
            };
            let mut state = hub.state.lock().unwrap();
            if state.bridge.as_ref().is_some_and(|current| current.same_channel(&to)) {
                state.bridge = None;
                // Dropping the senders ends all waiting turns.
                state.turns.clear();
            }
            tracing::warn!("agent bridge disconnected");
            result
        }
        LocalHello::Exec { token, spec } => {
            let grant = hub.state.lock().unwrap().tokens.get(&token).map(|(session, alive)| (session.clone(), alive.subscribe()));
            let Some((session, mut alive)) = grant else {
                return tx.send(&ExecOutput::Failed("this turn is over".into())).await;
            };
            let mut exec = match hub.runner() {
                Ok(link) => match link.open(&session, spec).await {
                    Ok(exec) => exec,
                    Err(error) => return tx.send(&ExecOutput::Failed(format!("{error:#}"))).await,
                },
                Err(error) => return tx.send(&ExecOutput::Failed(format!("{error:#}"))).await,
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

/// Reserves the session for one turn; cleans up however the turn ends.
struct ActiveTurn {
    hub: Arc<Hub>,
    session: String,
    agent: Agent,
    token: String,
    finished: bool,
}

impl Drop for ActiveTurn {
    fn drop(&mut self) {
        let mut state = self.hub.state.lock().unwrap();
        state.tokens.remove(&self.token);
        state.turns.remove(&self.session);
        if !self.finished
            && let Some(bridge) = &state.bridge
        {
            bridge.send(ToBridge::Cancel { session: self.session.clone() }).ok();
        }
    }
}

/// Runs one turn. The turn ends when the client disconnects.
async fn turn(State(hub): State<Arc<Hub>>, Json(request): Json<TurnRequest>) -> Result<Response, ApiError> {
    check_session(&request.session)?;
    request.model.as_deref().map_or(Ok(()), check_model)?;
    let (events_tx, events) = mpsc::unbounded_channel();
    let active = {
        let mut state = hub.state.lock().unwrap();
        if state.turns.contains_key(&request.session) {
            return Err(ApiError(StatusCode::CONFLICT, "this session is already working".into()));
        }
        state.turns.insert(request.session.clone(), events_tx);
        let token = random_code();
        state.tokens.insert(token.clone(), (request.session.clone(), watch::Sender::new(())));
        ActiveTurn { hub: hub.clone(), session: request.session.clone(), agent: request.agent, token, finished: false }
    };
    hub.runner()?.ensure_vm(&request.session).await?;
    {
        let state = hub.state.lock().unwrap();
        let bridge = state.bridge.as_ref().context("the agent bridge is not connected")?;
        bridge
            .send(ToBridge::Turn(Turn {
                thread: state.threads.get(&(request.session.clone(), request.agent)).cloned(),
                token: active.token.clone(),
                session: request.session,
                agent: request.agent,
                model: request.model,
                prompt: request.prompt,
            }))
            .context("the agent bridge is gone")?;
    }
    let lines = stream::unfold((active, events), async |(mut active, mut events)| {
        if active.finished {
            return None;
        }
        let event = events.recv().await.unwrap_or_else(|| AgentEvent::Failed { error: "the agent bridge stopped".into() });
        match &event {
            AgentEvent::Thread { id } => {
                let key = (active.session.clone(), active.agent);
                active.hub.state.lock().unwrap().threads.insert(key, id.clone());
            }
            AgentEvent::Done { .. } | AgentEvent::Failed { .. } => active.finished = true,
            _ => {}
        }
        let mut line = serde_json::to_string(&event).expect("events always serialize");
        line.push('\n');
        Some((Ok::<_, Infallible>(line), (active, events)))
    });
    Ok(([("content-type", "application/x-ndjson")], Body::from_stream(lines)).into_response())
}

async fn exec(State(hub): State<Arc<Hub>>, body: Bytes) -> Result<Vec<u8>, ApiError> {
    let ExecRequest { session, spec, stdin } = decode(&body).map_err(|_| bad_request("unreadable request"))?;
    check_session(&session)?;
    let link = hub.runner()?;
    link.ensure_vm(&session).await?;
    let result = link.open(&session, spec).await?.collect(stdin.into_vec(), OUTPUT_LIMIT).await?;
    Ok(encode(&result))
}

/// Time for a minimal command from the hub to the VM and back, in milliseconds.
async fn latency(State(hub): State<Arc<Hub>>, UrlPath(session): UrlPath<String>) -> Result<Json<Vec<f64>>, ApiError> {
    check_session(&session)?;
    let link = hub.runner()?;
    link.ensure_vm(&session).await?;
    let mut times = Vec::new();
    for _ in 0..30 {
        let start = Instant::now();
        link.open(&session, ExecSpec::new(["true"])).await?.collect(Vec::new(), 1024).await?;
        times.push(start.elapsed().as_secs_f64() * 1000.0);
    }
    Ok(Json(times))
}

async fn status(State(hub): State<Arc<Hub>>) -> Json<serde_json::Value> {
    let state = hub.state.lock().unwrap();
    Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "runner": state.runner.as_ref().map(|r| &r.device),
        "agents": state.bridge.is_some(),
        "working": state.turns.keys().collect::<Vec<_>>(),
    }))
}

fn app(hub: Arc<Hub>) -> Router {
    Router::new()
        .route("/runner", get(runner_socket))
        .route("/api/turn", post(turn))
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
    let hub = Arc::new(Hub { code: device_code(&data)?, ..Default::default() });

    // A socket left over from the last run would block the new one.
    if fs::symlink_metadata(&socket).is_ok() {
        fs::remove_file(&socket)?;
    }
    let local = UnixListener::bind(&socket).context("local socket")?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o660))?;
    tokio::spawn(local_socket(hub.clone(), local));

    let listener = TcpListener::bind(&listen).await?;
    tracing::info!("hub listens on {listen}");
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
        let hub = Arc::new(Hub { code: "c".repeat(64), ..Default::default() });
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

    #[tokio::test]
    async fn every_route_needs_the_device_code() {
        let (address, _hub) = start().await;
        for path in ["/runner", "/api/status", "/api/latency/a", "/api/turn", "/api/exec"] {
            assert!(first_line(&address, path, "wrong").await.contains("401"), "{path}");
        }
        assert!(first_line(&address, "/api/status", &"c".repeat(64)).await.contains("200"));
    }

    #[tokio::test]
    async fn a_token_ends_with_its_turn() {
        let hub = Arc::new(Hub::default());
        let (alive, mut watching) = watch::channel(());
        hub.state.lock().unwrap().tokens.insert("t".into(), ("a".into(), alive));
        drop(ActiveTurn { hub: hub.clone(), session: "a".into(), agent: Agent::Claude, token: "t".into(), finished: true });
        assert!(watching.changed().await.is_err());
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
