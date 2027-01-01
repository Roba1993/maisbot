//! All tools of all agents: those for the VM, for the web, and what the hub offers from connectors and plugins.
//! Claude Code and Codex get them from an MCP server (HTTP on this machine), the own agent directly.
//! Codex must not start programs outside the VM, so this cannot be a program of its own.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, bail};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use maisbot_protocol::{Local, LocalHello, SearchWith, ToolResult, ToolSpec, Turn};
use serde_json::{Value, json};
use tokio::net::{TcpListener, UnixStream};

use crate::{
    Settings,
    tools::{self, Vm},
    web::{SEARCH, Web},
};

/// Files are written through this.
const BODY: usize = 24 * 1024 * 1024;

type Shared<T> = Arc<Mutex<T>>;

#[derive(Clone)]
pub struct Offers {
    pub address: String,
    socket: PathBuf,
    /// The key of every chat, which Codex keeps for many turns.
    keys: Shared<HashMap<String, String>>,
    /// The running turn by key.
    turns: Shared<HashMap<String, Running>>,
    web: Arc<Web>,
}

#[derive(Clone)]
struct Running {
    token: String,
    /// Whether it has a VM.
    machine: bool,
    /// Whether the hub has tools for it.
    hub: bool,
    web: bool,
    /// Whether files may not change yet.
    plan: bool,
    search: SearchWith,
}

/// Lets a chat use the tools as long as its turn runs.
pub struct Access {
    turns: Shared<HashMap<String, Running>>,
    pub key: String,
}

impl Drop for Access {
    fn drop(&mut self) {
        self.turns.lock().unwrap().remove(&self.key);
    }
}

impl Offers {
    pub async fn new(settings: &Settings, web: Web) -> Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let address = format!("http://{}/mcp", listener.local_addr()?);
        let socket = settings.socket.clone();
        let offers = Self { address, socket, keys: Default::default(), turns: Default::default(), web: Arc::new(web) };
        // Without an answer to GET the agents know that there are no messages on our own.
        let app = Router::new().route("/mcp", post(answer)).layer(DefaultBodyLimit::max(BODY)).with_state(offers.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        Ok(offers)
    }

    /// Nothing if there are no tools for this turn.
    pub fn open(&self, turn: &Turn) -> Option<Access> {
        let running = Running {
            token: turn.token.clone(),
            machine: turn.machine,
            hub: turn.tools.is_some(),
            web: turn.web,
            plan: turn.plan,
            search: turn.search,
        };
        if !running.machine && !running.hub && !running.web {
            return None;
        }
        let chat = format!("{} {:?}", turn.session, turn.agent);
        let new = || rand::random::<[u8; 32]>().iter().map(|byte| format!("{byte:02x}")).collect();
        let key = self.keys.lock().unwrap().entry(chat).or_insert_with(new).clone();
        self.turns.lock().unwrap().insert(key.clone(), running);
        Some(Access { turns: self.turns.clone(), key })
    }

    fn running(&self, key: &str) -> Result<Running> {
        self.turns.lock().unwrap().get(key).cloned().context("this turn is over")
    }

    /// The tools of a turn, for the agent that needs no detour over HTTP.
    pub async fn list(&self, key: &str) -> Result<Vec<Value>> {
        list(&self.socket, self.running(key)?).await
    }

    /// Content blocks, and whether the tool failed.
    pub async fn call(&self, key: &str, name: &str, arguments: &Value) -> Result<(Value, bool)> {
        call(self, self.running(key)?, name, arguments).await
    }
}

async fn request<T: serde::de::DeserializeOwned>(socket: &Path, hello: LocalHello) -> Result<T> {
    let stream = UnixStream::connect(socket).await.context("the hub is not reachable")?;
    let (mut tx, mut rx) = Local::new(stream).split();
    tx.send(&hello).await?;
    rx.next().await?.context("this turn is over")
}

async fn list(socket: &Path, turn: Running) -> Result<Vec<Value>> {
    let token = turn.token;
    let tools: Vec<ToolSpec> = if turn.hub { request(socket, LocalHello::Tools { token }).await? } else { Vec::new() };
    let machine = if turn.machine { tools::tools() } else { Vec::new() };
    let web = if turn.web { Web::tools() } else { Vec::new() };
    let tool = |tool: ToolSpec| {
        let schema: Value = serde_json::from_str(&tool.schema).unwrap_or(json!({"type": "object"}));
        json!({"name": tool.name, "description": tool.description, "inputSchema": schema})
    };
    Ok(machine.into_iter().chain(web).chain(tools.into_iter().map(tool)).collect())
}

async fn call(offers: &Offers, turn: Running, name: &str, arguments: &Value) -> Result<(Value, bool)> {
    if turn.machine {
        let vm = Vm { socket: offers.socket.clone(), token: turn.token.clone() };
        if turn.plan && matches!(name, "Write" | "Edit") {
            bail!("the user wants a plan first; show it with propose_plan and do not change files before the user has agreed");
        }
        if tools::is_known(name) {
            return Ok((tools::call(&vm, name, arguments).await?, false));
        }
        if let Some(command) = tools::as_command(name, arguments) {
            return Ok((tools::call(&vm, "Bash", &command).await?, false));
        }
    }
    // The hub knows the address and the key.
    if turn.web && turn.search == SearchWith::Searxng && name == SEARCH {
        let query = arguments["query"].as_str().context("query is missing")?.to_owned();
        let result: ToolResult = request(&offers.socket, LocalHello::Search { token: turn.token, query }).await?;
        return Ok((serde_json::from_str(&result.content)?, result.failed));
    }
    if turn.web
        && let Some(result) = offers.web.call(name, arguments, turn.search).await
    {
        return Ok((json!([{"type": "text", "text": result?}]), false));
    }
    let (token, name) = (turn.token, name.to_owned());
    let arguments = if arguments.is_null() { "{}".into() } else { arguments.to_string() };
    let result: ToolResult = request(&offers.socket, LocalHello::CallTool { token, name, arguments }).await?;
    Ok((serde_json::from_str(&result.content)?, result.failed))
}

async fn answer(State(offers): State<Offers>, headers: HeaderMap, Json(message): Json<Value>) -> Response {
    let key = headers.get("authorization").and_then(|value| value.to_str().ok()).and_then(|value| value.strip_prefix("Bearer "));
    let turn = key.and_then(|key| offers.turns.lock().unwrap().get(key).cloned());
    let Some(turn) = turn else { return StatusCode::UNAUTHORIZED.into_response() };
    if message["id"].is_null() {
        return StatusCode::ACCEPTED.into_response();
    }
    let params = &message["params"];
    let result = match message["method"].as_str().unwrap_or_default() {
        "initialize" => Some(json!({"protocolVersion": params["protocolVersion"], "capabilities": {"tools": {}},
            "serverInfo": {"name": "maisbot", "version": env!("CARGO_PKG_VERSION")}})),
        "ping" => Some(json!({})),
        "tools/list" => Some(json!({"tools": list(&offers.socket, turn).await.unwrap_or_default()})),
        // Every failure goes back to the model, so it can react.
        "tools/call" => {
            Some(match call(&offers, turn, params["name"].as_str().unwrap_or_default(), &params["arguments"]).await {
                Ok((content, failed)) => json!({"content": content, "isError": failed}),
                Err(error) => json!({"content": [{"type": "text", "text": format!("{error:#}")}], "isError": true}),
            })
        }
        _ => None,
    };
    let mut answer = json!({"jsonrpc": "2.0", "id": message["id"]});
    match result {
        Some(result) => answer["result"] = result,
        None => answer["error"] = json!({"code": -32601, "message": "unknown method"}),
    }
    Json(answer).into_response()
}
