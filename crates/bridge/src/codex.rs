//! Runs turns through one permanent `codex app-server`. Codex reaches the VM through a WebSocket on
//! this machine, which the bridge connects to `codex-exec-server` in the VM.
use std::{
    collections::{HashMap, HashSet},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use maisbot_protocol::{
    Account, Agent, AgentEvent, AiLogin, ExecInput, ExecOutput, ExecSpec, Limit, LoginWay, Model, Picture, REPO_DIR, Turn, Usage,
};
use serde_bytes::ByteBuf;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    process::{Child, Command},
    sync::{mpsc, oneshot},
};
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{ErrorResponse, Request, Response},
    },
};

use crate::{Events, MACHINE, ONLY_CHAT, Settings, TOOL_TIMEOUT, exec, show, web};

type Shared<T> = Arc<Mutex<T>>;

pub struct Codex {
    settings: Settings,
    server: tokio::sync::Mutex<Option<Arc<Server>>>,
    endpoint: String,
    /// Tokens of turns in progress; only these may open the endpoint.
    tokens: Shared<HashSet<String>>,
}

/// Version of the hub's tools, whether there is a VM, and whether there is the web.
type Setup = (Option<String>, bool, bool);

struct Server {
    to: mpsc::UnboundedSender<Value>,
    next: AtomicU64,
    routes: Shared<Routes>,
    /// Chats this process already knows, with what they were loaded with.
    loaded: Mutex<HashMap<String, Setup>>,
    _child: Child,
}

#[derive(Default)]
struct Routes {
    closed: bool,
    answers: HashMap<u64, oneshot::Sender<Result<Value>>>,
    threads: HashMap<String, mpsc::UnboundedSender<Value>>,
    /// Who waits for the end of a login.
    login: Option<mpsc::UnboundedSender<Value>>,
}

/// Only the VM exists for Codex; without this file it would also offer the server itself.
const ENVIRONMENTS: &str = "include_local = false\n";

/// Everything that reaches beyond the VM or into the user's account, such as connected apps.
const OFF: [&str; 20] = [
    "apps",
    "browser_use",
    "browser_use_external",
    "browser_use_full_cdp_access",
    "computer_use",
    "external_agent_memory_import",
    "goals",
    "hooks",
    "image_generation",
    "in_app_browser",
    "in_app_local_automation",
    "multi_agent",
    "pets",
    "plugin_sharing",
    "plugins",
    "remote_plugin",
    "send_message_to_user_async",
    "skill_mcp_dependency_install",
    "tool_suggest",
    "workspace_dependencies",
];

impl Server {
    async fn start(settings: &Settings) -> Result<Arc<Self>> {
        std::fs::create_dir_all(&settings.codex_home)?;
        std::fs::write(settings.codex_home.join("environments.toml"), ENVIRONMENTS)?;
        let mut child = Command::new(&settings.codex)
            .arg("app-server")
            .args(OFF.iter().flat_map(|feature| ["--disable", feature]))
            .args(["-c", "web_search=\"disabled\""])
            // Agents that Codex starts itself would work without the user seeing or counting them.
            .args(["-c", "agents.enabled=false"])
            // Their files are on the server, so nobody in the VM could read them.
            .args(["-c", "skills.bundled.enabled=false"])
            .env("CODEX_HOME", &settings.codex_home)
            .envs(settings.env.iter().map(|(name, value)| (name, value)))
            .current_dir(&settings.work)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("Codex could not start")?;
        let mut stdin = child.stdin.take().context("no stdin")?;
        let mut lines = BufReader::new(child.stdout.take().context("no stdout")?).lines();
        let (to, mut outgoing) = mpsc::unbounded_channel::<Value>();
        tokio::spawn(async move {
            while let Some(message) = outgoing.recv().await {
                if stdin.write_all(format!("{message}\n").as_bytes()).await.is_err() {
                    break;
                }
            }
        });
        let routes = Shared::<Routes>::default();
        tokio::spawn({
            let (routes, to) = (routes.clone(), to.downgrade());
            async move {
                while let Ok(Some(line)) = lines.next_line().await {
                    let Ok(mut message) = serde_json::from_str::<Value>(&line) else {
                        continue;
                    };
                    let is_request = message["method"].is_string();
                    if is_request && !message["id"].is_null() {
                        // With approvals off nothing should ask; refuse instead of waiting forever.
                        tracing::warn!(method = %message["method"], "refused a request of Codex");
                        if let Some(to) = to.upgrade() {
                            to.send(json!({"id": message["id"], "error": {"code": -32601, "message": "not supported"}})).ok();
                        }
                    } else if is_request {
                        let mut routes = routes.lock().unwrap();
                        if message["method"] == "account/login/completed"
                            && let Some(login) = &routes.login
                        {
                            login.send(message["params"].take()).ok();
                            continue;
                        }
                        let thread = message["params"]["threadId"].as_str().unwrap_or_default();
                        if let Some(tx) = routes.threads.get(thread)
                            && tx.send(message.clone()).is_err()
                        {
                            let thread = thread.to_owned();
                            routes.threads.remove(&thread);
                        }
                    } else if let Some(tx) = message["id"].as_u64().and_then(|id| routes.lock().unwrap().answers.remove(&id)) {
                        let answer = match message.get("error") {
                            Some(error) => Err(anyhow!("Codex: {}", error["message"].as_str().unwrap_or("unknown error"))),
                            None => Ok(message["result"].take()),
                        };
                        tx.send(answer).ok();
                    }
                }
                // Dropping the senders wakes everyone who still waits.
                *routes.lock().unwrap() = Routes { closed: true, ..Default::default() };
            }
        });
        let server = Self { to, next: AtomicU64::new(1), routes, loaded: Default::default(), _child: child };
        let client = json!({"name": "maisbot", "title": "maisbot", "version": env!("CARGO_PKG_VERSION")});
        server.request("initialize", json!({"clientInfo": client, "capabilities": {"experimentalApi": true}})).await?;
        server.to.send(json!({"method": "initialized", "params": {}})).ok();
        Ok(Arc::new(server))
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut routes = self.routes.lock().unwrap();
            if routes.closed {
                bail!("Codex has stopped");
            }
            routes.answers.insert(id, tx);
        }
        self.to.send(json!({"id": id, "method": method, "params": params})).ok();
        rx.await.context("Codex has stopped")?
    }
}

/// Stops the turn in Codex if ours ends first.
struct Running {
    server: Arc<Server>,
    thread: String,
    turn: Option<String>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.server.routes.lock().unwrap().threads.remove(&self.thread);
        if let Some(turn) = &self.turn {
            let id = self.server.next.fetch_add(1, Ordering::Relaxed);
            let params = json!({"threadId": self.thread, "turnId": turn});
            self.server.to.send(json!({"id": id, "method": "turn/interrupt", "params": params})).ok();
        }
    }
}

struct Grant(Shared<HashSet<String>>, String);

impl Drop for Grant {
    fn drop(&mut self) {
        self.0.lock().unwrap().remove(&self.1);
    }
}

/// What one message of Codex stands for. Tools show up when they start, and what they said when they end.
fn events(message: &Value) -> Vec<AgentEvent> {
    let params = &message["params"];
    let item = &params["item"];
    let id = item["id"].as_str().unwrap_or_default();
    let ended = match message["method"].as_str() {
        Some("item/agentMessage/delta") => {
            return params["delta"].as_str().map(|text| AgentEvent::Delta { text: text.into() }).into_iter().collect();
        }
        Some("item/started") => false,
        Some("item/completed") => true,
        _ => return Vec::new(),
    };
    let tool = |name: &str, input: Value| show::tool(id, name, &input);
    let failed = matches!(item["status"].as_str(), Some("failed" | "declined"));
    match item["type"].as_str().unwrap_or_default() {
        "agentMessage" if ended => item["text"].as_str().map(|text| AgentEvent::Text { text: text.into() }).into_iter().collect(),
        "commandExecution" if ended => {
            let mut text = item["aggregatedOutput"].as_str().unwrap_or_default().trim_end().to_owned();
            if let Some(code) = item["exitCode"].as_i64().filter(|code| *code != 0) {
                text.push_str(&format!("\n[exit code {code}]"));
            }
            vec![show::output(id, &text, failed)]
        }
        "commandExecution" => vec![tool("Bash", json!({"command": item["command"]}))],
        "fileChange" if ended => {
            let changes = item["changes"].as_array().map(Vec::as_slice).unwrap_or_default();
            let paths: Vec<_> = changes.iter().filter_map(|change| change["path"].as_str()).collect();
            let more: Vec<_> = changes.iter().filter_map(|change| change["diff"].as_str()).collect();
            let (name, detail) = ("Edit".into(), show::short(&paths.join(", ")));
            let mut all = vec![AgentEvent::Tool { id: id.into(), name, detail, more: show::kept(&more.join("\n")) }];
            all.extend(failed.then(|| show::output(id, "the change did not work", true)));
            all
        }
        "webSearch" if ended => {
            // Nothing but the search itself says what it looked for; opening a result has an address.
            let action = &item["action"];
            let detail = [&item["query"], &action["query"], &action["url"]].into_iter().filter_map(Value::as_str);
            let detail = detail.into_iter().find(|text| !text.is_empty());
            detail.map(|detail| tool("WebSearch", json!({"query": detail}))).into_iter().collect()
        }
        "mcpToolCall" if ended => {
            let error = item["error"]["message"].as_str();
            let text = error.map_or_else(|| show::text_of(&item["result"]["content"]), Into::into);
            vec![show::output(id, &text, failed || error.is_some())]
        }
        "mcpToolCall" => vec![tool(item["tool"].as_str().unwrap_or_default(), item["arguments"].clone())],
        _ => Vec::new(),
    }
}

/// Ends a login that nobody waits for any more.
struct OpenLogin {
    server: Arc<Server>,
    id: Option<String>,
}

impl Drop for OpenLogin {
    fn drop(&mut self) {
        if let Some(login) = &self.id {
            let id = self.server.next.fetch_add(1, Ordering::Relaxed);
            let params = json!({"loginId": login});
            self.server.to.send(json!({"id": id, "method": "account/login/cancel", "params": params})).ok();
        }
    }
}

fn account(state: &Value) -> Account {
    let account = &state["account"];
    let text = |name: &str| account[name].as_str().unwrap_or_default().to_owned();
    match account["type"].as_str() {
        None if state["requiresOpenaiAuth"] == true => Account::LoggedOut,
        None => Account::Unknown,
        Some("apiKey") => Account::LoggedIn { name: String::new(), plan: "API".into() },
        Some(_) => Account::LoggedIn { name: text("email"), plan: text("planType") },
    }
}

fn limits(answer: &Value) -> Vec<Limit> {
    let limit = |name: &str| {
        let window = &answer["rateLimits"][name];
        Some(Limit {
            agent: Agent::Codex,
            minutes: window["windowDurationMins"].as_u64()?,
            percent: window["usedPercent"].as_f64()?.round() as u8,
            resets: window["resetsAt"].as_i64()? * 1000,
        })
    };
    [limit("primary"), limit("secondary")].into_iter().flatten().collect()
}

impl Codex {
    /// Models that the user's account offers, and the name of the usual one.
    pub async fn models(&self) -> Result<(Vec<Model>, Option<String>)> {
        let answer = self.server().await?.request("model/list", json!({})).await?;
        let models = answer["data"].as_array().context("no models")?;
        let usual = models.iter().find(|model| model["isDefault"] == true).and_then(|model| model["model"].as_str());
        let models = models.iter().filter_map(|model| {
            let name = model["model"].as_str()?;
            let label = model["displayName"].as_str().filter(|label| !label.is_empty()).unwrap_or(name);
            Some(Model { name: name.into(), label: label.into(), shown: true, added: false })
        });
        Ok((models.collect(), usual.map(Into::into)))
    }

    pub async fn account(&self) -> Result<Account> {
        let state = self.server().await?.request("account/read", json!({})).await?;
        Ok(account(&state))
    }

    /// Asks for the limits of the subscription, if there is one.
    pub async fn limits(&self) -> Result<Vec<Limit>> {
        Ok(limits(&self.server().await?.request("account/rateLimits/read", Value::Null).await?))
    }

    /// Logs in with a code for the provider's page or with a key. `show` gets the page and the code.
    pub async fn log_in(&self, way: &LoginWay, show: impl Fn(AiLogin)) -> Result<()> {
        let params = match way {
            LoginWay::Subscription => json!({"type": "chatgptDeviceCode"}),
            LoginWay::Key(key) => json!({"type": "apiKey", "apiKey": key}),
            LoginWay::Console => bail!("Codex has no such login"),
        };
        let server = self.server().await?;
        let (tx, mut ends) = mpsc::unbounded_channel();
        server.routes.lock().unwrap().login = Some(tx);
        let started = server.request("account/login/start", params).await?;
        if let Some(id) = started["loginId"].as_str() {
            // Dropping this in the middle cancels the login.
            let mut open = OpenLogin { server: server.clone(), id: Some(id.into()) };
            let text = |name: &str| started[name].as_str().map(Into::into);
            show(AiLogin { link: text("verificationUrl"), code: text("userCode"), ..Default::default() });
            loop {
                let end = ends.recv().await.context("Codex has stopped")?;
                if end["loginId"].as_str() == Some(id) {
                    open.id = None;
                    if end["success"] != true {
                        bail!("{}", end["error"].as_str().unwrap_or("the login was not finished"));
                    }
                    break;
                }
            }
        }
        self.renew().await;
        Ok(())
    }

    pub async fn log_out(&self) -> Result<()> {
        self.server().await?.request("account/logout", Value::Null).await?;
        self.renew().await;
        Ok(())
    }

    /// The next turn gets a new process. Others keep the old one until they end.
    async fn renew(&self) {
        *self.server.lock().await = None;
    }

    pub async fn new(settings: Settings) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let endpoint = format!("ws://{}", listener.local_addr()?);
        let tokens = Shared::<HashSet<String>>::default();
        tokio::spawn(accept(listener, settings.clone(), tokens.clone()));
        Ok(Self { settings, server: Default::default(), endpoint, tokens })
    }

    async fn server(&self) -> Result<Arc<Server>> {
        let mut current = self.server.lock().await;
        if let Some(server) = current.as_ref().filter(|s| !s.routes.lock().unwrap().closed) {
            return Ok(server.clone());
        }
        Ok(current.insert(Server::start(&self.settings).await?).clone())
    }

    pub async fn turn(&self, turn: &Turn, offered: Option<(&str, &str)>, send: &Events) -> Result<()> {
        self.tokens.lock().unwrap().insert(turn.token.clone());
        let _grant = Grant(self.tokens.clone(), turn.token.clone());
        let mut server = self.server().await?;
        let setup = (turn.tools.clone(), turn.machine, turn.web);
        let outdated = turn
            .thread
            .as_ref()
            .is_some_and(|thread| server.loaded.lock().unwrap().get(thread).is_some_and(|known| *known != setup));
        if outdated {
            // Codex fixes the tools of a chat when it loads it.
            self.renew().await;
            server = self.server().await?;
        }
        // Without a login Codex would repeat its request for a long time.
        if account(&server.request("account/read", json!({})).await?) == Account::LoggedOut {
            // Only a new process knows of a login made meanwhile.
            self.renew().await;
            send.send(AgentEvent::Account { agent: turn.agent, account: Account::LoggedOut });
            bail!(crate::no_login(turn.agent));
        }
        let mut places = json!([]);
        if turn.machine {
            // A chat keeps using the connection it knows under an id, so every turn needs a new one.
            let environment = format!("vm-{}", &turn.token[..16]);
            let add = json!({"environmentId": environment, "execServerUrl": self.endpoint, "authBearerToken": turn.token});
            server.request("environment/add", add).await?;
            places = json!([{"environmentId": environment, "cwd": REPO_DIR}]);
        }
        // The VM is the sandbox, so Codex needs none of its own.
        let sandbox = if turn.machine { "danger-full-access" } else { "read-only" };
        let machine = format!("Your commands run on the project machine. {MACHINE}");
        let mut hint = vec![if turn.machine { machine.as_str() } else { ONLY_CHAT }];
        hint.extend((turn.web && offered.is_some()).then_some(web::HINT));
        hint.extend(turn.rules.as_deref());
        let mut start = json!({"approvalPolicy": "never", "sandbox": sandbox, "developerInstructions": hint.join("\n\n")});
        if let Some((address, key)) = offered {
            // The hub asks the user itself.
            let hub = json!({"url": address, "http_headers": {"Authorization": format!("Bearer {key}")},
                "tool_timeout_sec": TOOL_TIMEOUT.as_secs(), "default_tools_approval_mode": "approve"});
            start["config"]["mcp_servers"] = json!({"hub": hub});
        }
        if turn.web {
            // It runs at the provider.
            start["config"]["web_search"] = json!("live");
        }
        if let Some(model) = &turn.model {
            start["model"] = json!(model);
        }
        let thread = match &turn.thread {
            Some(id) => {
                if !server.loaded.lock().unwrap().contains_key(id) {
                    start["threadId"] = json!(id);
                    start["excludeTurns"] = json!(true);
                    server.request("thread/resume", start).await?;
                }
                id.clone()
            }
            None => {
                start["environments"] = places.clone();
                let answer = server.request("thread/start", start).await?;
                answer["thread"]["id"].as_str().context("Codex gave no chat id")?.to_owned()
            }
        };
        server.loaded.lock().unwrap().insert(thread.clone(), setup);
        send.send(AgentEvent::Thread { id: thread.clone() });

        let (tx, mut messages) = mpsc::unbounded_channel();
        server.routes.lock().unwrap().threads.insert(thread.clone(), tx);
        let mut running = Running { server: server.clone(), thread: thread.clone(), turn: None };
        let mut parts = vec![json!({"type": "text", "text": turn.prompt})];
        let picture = |one: &Picture| json!({"type": "image", "url": format!("data:{};base64,{}", one.kind, one.data)});
        parts.extend(turn.pictures.iter().map(picture));
        let mut input = json!({"threadId": thread, "environments": places, "input": parts});
        if let Some(model) = &turn.model {
            input["model"] = json!(model);
        }
        let answer = server.request("turn/start", input).await?;
        running.turn = answer["turn"]["id"].as_str().map(Into::into);

        let mut usage = Usage::default();
        while let Some(message) = messages.recv().await {
            events(&message).into_iter().for_each(|event| send.send(event));
            let params = &message["params"];
            match message["method"].as_str().unwrap_or_default() {
                "thread/tokenUsage/updated" => {
                    // One request to the model; a turn has several.
                    let last = &params["tokenUsage"]["last"];
                    usage.input += last["inputTokens"].as_u64().unwrap_or(0);
                    usage.output += last["outputTokens"].as_u64().unwrap_or(0);
                }
                "turn/completed" if params["turn"]["id"].as_str() == running.turn.as_deref() => {
                    running.turn = None;
                    let turn = &params["turn"];
                    if turn["status"] != "completed" {
                        let status = turn["status"].as_str().unwrap_or("failed");
                        bail!("{}", turn["error"]["message"].as_str().unwrap_or(status));
                    }
                    if let Ok(answer) = server.request("account/rateLimits/read", Value::Null).await {
                        send.send(AgentEvent::Limits { limits: limits(&answer) });
                    }
                    send.send(AgentEvent::Done { usage });
                    return Ok(());
                }
                _ => {}
            }
        }
        bail!("Codex has stopped")
    }
}

async fn accept(listener: TcpListener, settings: Settings, tokens: Shared<HashSet<String>>) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            continue;
        };
        let (settings, tokens) = (settings.clone(), tokens.clone());
        tokio::spawn(async move {
            if let Err(error) = connect(stream, &settings, tokens).await {
                tracing::warn!("Codex connection to the VM: {error:#}");
            }
        });
    }
}

/// Connects one WebSocket of Codex to `codex-exec-server` in the VM: one message is one line.
async fn connect(stream: TcpStream, settings: &Settings, tokens: Shared<HashSet<String>>) -> Result<()> {
    let mut token = String::new();
    #[allow(clippy::result_large_err, clippy::unnecessary_wraps)]
    // The signature comes from tungstenite.
    let check = |request: &Request, response: Response| {
        let given = request.headers().get("authorization").and_then(|v| v.to_str().ok()).and_then(|v| v.strip_prefix("Bearer "));
        token = given.unwrap_or_default().to_owned();
        Ok::<_, ErrorResponse>(response)
    };
    let (mut sink, mut source) = accept_hdr_async(stream, check).await?.split();
    if !tokens.lock().unwrap().contains(&token) {
        // Codex repeats a refused connection for 50 s, but takes this answer as final.
        while let Some(message) = source.next().await {
            let Ok(request) = serde_json::from_slice::<Value>(&message?.into_data()) else {
                continue;
            };
            if !request["id"].is_null() {
                let error = json!({"code": -32000, "message": "this turn is over"});
                sink.send(Message::text(json!({"id": request["id"], "error": error}).to_string())).await?;
                break;
            }
        }
        return Ok(());
    }
    let (mut tx, mut rx) =
        exec::open(&settings.socket, &token, ExecSpec::new(["codex-exec-server", "--listen", "stdio"])).await?;
    let forward = async {
        while let Some(message) = source.next().await {
            let mut line = match message? {
                Message::Text(text) => text.as_bytes().to_vec(),
                Message::Binary(data) => data.to_vec(),
                Message::Close(_) => break,
                _ => continue,
            };
            line.push(b'\n');
            for chunk in line.chunks(maisbot_protocol::CHUNK) {
                tx.send(&ExecInput::Data(ByteBuf::from(chunk))).await?;
            }
        }
        anyhow::Ok(())
    };
    let back = async {
        let mut buffer = Vec::new();
        while let Some(output) = rx.next().await? {
            match output {
                ExecOutput::Stdout(data) => {
                    // Only the new part can hold line ends.
                    let mut from = buffer.len();
                    buffer.extend_from_slice(&data);
                    while let Some(end) = buffer[from..].iter().position(|b| *b == b'\n').map(|p| p + from) {
                        let line: Vec<u8> = buffer.drain(..=end).collect();
                        from = 0;
                        sink.send(Message::text(String::from_utf8_lossy(&line[..end]).into_owned())).await?;
                    }
                }
                ExecOutput::Stderr(data) => {
                    tracing::debug!("exec-server: {}", String::from_utf8_lossy(&data))
                }
                ExecOutput::Exit(code) => bail!("exec-server ended with code {code}"),
                ExecOutput::Failed(error) => bail!(error),
            }
        }
        anyhow::Ok(())
    };
    tokio::select! { r = forward => r, r = back => r }
}
