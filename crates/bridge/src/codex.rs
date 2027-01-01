//! Runs turns through one permanent `codex app-server`. Its own tools are off; it only gets those of Maisbot.
use std::{
    collections::HashMap,
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use crate::{Events, Settings, TOOL_TIMEOUT, show};
use anyhow::{Context, Result, anyhow, bail};
use maisbot_protocol::{Account, Agent, AgentEvent, AiLogin, Effort, Limit, LoginWay, Model, Picture, Turn, Usage};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, Command},
    sync::{mpsc, oneshot},
};

type Shared<T> = Arc<Mutex<T>>;

pub struct Codex {
    settings: Settings,
    server: tokio::sync::Mutex<Option<Arc<Server>>>,
    /// By model, as Codex told it last.
    efforts: Shared<HashMap<String, Efforts>>,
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

/// Codex has no place of its own to work in; without this file it would offer the server itself.
const ENVIRONMENTS: &str = "include_local = false\n";

/// Its own tools, and everything that reaches into the user's account, such as connected apps.
const OFF: [&str; 24] = [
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
    "shell_tool",
    "skill_mcp_dependency_install",
    "sleep_tool",
    "tool_suggest",
    "unified_exec",
    "view_image",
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

/// How long a model can think, from short to long.
struct Efforts {
    usual: String,
    options: Vec<String>,
}

impl Efforts {
    fn level(&self, wanted: Option<Effort>) -> &str {
        let first = |names: &[&'static str]| names.iter().copied().find(|name| self.options.iter().any(|option| option == name));
        let found = match wanted {
            None => None,
            Some(Effort::Low) => first(&["low", "minimal"]),
            Some(Effort::High) => first(&["high"]),
            Some(Effort::Max) => first(&["max", "xhigh", "high"]),
        };
        found.unwrap_or(&self.usual)
    }
}

impl Codex {
    /// Models that the user's account offers, and the name of the usual one.
    pub async fn models(&self) -> Result<(Vec<Model>, Option<String>)> {
        let answer = self.server().await?.request("model/list", json!({})).await?;
        let models = answer["data"].as_array().context("no models")?;
        let efforts = models.iter().filter_map(|model| {
            let options = model["supportedReasoningEfforts"].as_array()?.iter();
            let options = options.filter_map(|option| option["reasoningEffort"].as_str().map(Into::into)).collect();
            let usual = model["defaultReasoningEffort"].as_str()?.to_owned();
            Some((model["model"].as_str()?.to_owned(), Efforts { usual, options }))
        });
        *self.efforts.lock().unwrap() = efforts.collect();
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

    pub fn new(settings: Settings) -> Self {
        Self { settings, server: Default::default(), efforts: Default::default() }
    }

    async fn server(&self) -> Result<Arc<Server>> {
        let mut current = self.server.lock().await;
        if let Some(server) = current.as_ref().filter(|s| !s.routes.lock().unwrap().closed) {
            return Ok(server.clone());
        }
        Ok(current.insert(Server::start(&self.settings).await?).clone())
    }

    pub async fn turn(&self, turn: &Turn, offered: Option<(&str, &str)>, send: &Events) -> Result<()> {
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
        let mut hint = crate::hint(turn, offered.is_some());
        if turn.machine {
            hint.insert_str(
                0,
                "Your own tool apply_patch does not work here; change files with Edit and Write. \
                 If you do not see these tools, find them with tool_search.\n\n",
            );
        }
        let mut start = json!({"approvalPolicy": "never", "sandbox": "read-only", "developerInstructions": hint});
        if let Some((address, key)) = offered {
            // The hub asks the user itself.
            let hub = json!({"url": address, "http_headers": {"Authorization": format!("Bearer {key}")},
                "tool_timeout_sec": TOOL_TIMEOUT.as_secs(), "default_tools_approval_mode": "approve"});
            start["config"]["mcp_servers"] = json!({"hub": hub});
        }
        if turn.web && offered.is_none() {
            // A turn that does nothing but search. It runs at the provider.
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
                start["environments"] = json!([]);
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
        let mut input = json!({"threadId": thread, "environments": [], "input": parts});
        if let Some(model) = &turn.model {
            input["model"] = json!(model);
            // Codex keeps it for the next turns, so the usual one has to be said too.
            if let Some(efforts) = self.efforts.lock().unwrap().get(model) {
                input["effort"] = json!(efforts.level(turn.effort));
            }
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
