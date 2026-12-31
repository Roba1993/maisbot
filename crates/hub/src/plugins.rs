//! Plugins: ExS scripts in a WebAssembly sandbox. They offer tools to agents, react when a task ends, or run regularly.
//! A plugin only reaches the hosts that it names, its own key and values, and what `maisbot.exs` offers.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    pin::Pin,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use exs::{
    CompileOptions, ExecutionLimits, ExsError, ExsValue, Registry, Runner, RunnerConfig, RunnerTimer, SharedModuleCache, Source,
    Sources,
    libs::http::{HttpRequest, HttpResponse, HttpTransport, TransportFuture},
};
use maisbot_protocol::{AccessKind, ConnectorTarget, Entry, ExecSpec, LogLine, ToolResult};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Hub,
    auth::Caller,
    connectors::{Stored, cut, failure},
    db::{TurnRow, now},
    own,
};

/// Text for a tool, a request to somebody else or the wait for another agent.
const TIME: Duration = Duration::from_secs(300);
/// `main` only describes the plugin.
const DESCRIBE: Duration = Duration::from_secs(10);
/// How long a plugin that failed to describe itself is not tried again.
const FAILED: Duration = Duration::from_secs(300);
const REQUEST: Duration = Duration::from_secs(60);
const ANSWER: usize = 10 * 1024 * 1024;
const SOURCE: usize = 256 * 1024;
const VALUE: usize = 256 * 1024;
const VALUES: i64 = 200;
const OUTPUT: usize = 256 * 1024;
const RESULT: usize = 100_000;
const LOG: usize = 100;
/// A plugin that reacts to its own tasks would otherwise never stop.
const CHANGES: usize = 30;
const HOUR: Duration = Duration::from_secs(3600);

/// What `main` returns.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Manifest {
    pub tools: Vec<PluginTool>,
    /// The only hosts that the plugin reaches.
    pub hosts: Vec<String>,
    /// Call `on_done` after every task of a session.
    pub done: bool,
    /// Call `on_time` every so many minutes.
    pub every: Option<u32>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginTool {
    pub name: String,
    pub description: String,
    /// The fields of the input by name: `"integer: What it means"`, or a JSON schema.
    #[serde(default)]
    pub input: serde_json::Map<String, Value>,
    /// Fields that an agent may leave out.
    #[serde(default)]
    pub optional: Vec<String>,
    /// Whether the tool leaves everything as it is.
    #[serde(default)]
    pub reads: bool,
}

impl PluginTool {
    pub fn schema(&self) -> serde_json::Map<String, Value> {
        let field = |(name, value): (&String, &Value)| {
            let Value::String(text) = value else { return (name.clone(), value.clone()) };
            let (kind, about) = text.split_once(':').unwrap_or((text, ""));
            (name.clone(), json!({"type": kind.trim(), "description": about.trim()}))
        };
        let properties: serde_json::Map<_, _> = self.input.iter().map(field).collect();
        let required: Vec<_> = self.input.keys().filter(|name| !self.optional.contains(name)).collect();
        let schema = json!({"type": "object", "properties": properties, "required": required});
        let Value::Object(schema) = schema else { unreachable!("built as an object") };
        schema
    }
}

pub struct Plugin {
    source: String,
    wasm: Vec<u8>,
    pub manifest: Manifest,
}

/// What the hub remembers of a plugin while it runs.
#[derive(Default)]
struct Life {
    log: VecDeque<LogLine>,
    changes: VecDeque<Instant>,
    /// When `on_time` ran last, and whether it still does.
    timed: Option<Instant>,
    busy: bool,
}

pub struct Plugins {
    cache: SharedModuleCache,
    loaded: Mutex<HashMap<String, Arc<Plugin>>>,
    /// The source and what was wrong with it, by plugin.
    failed: Mutex<HashMap<String, (Instant, String, String)>>,
    lives: Mutex<HashMap<String, Life>>,
}

impl Default for Plugins {
    fn default() -> Self {
        let cache = SharedModuleCache::new(&config(None));
        Self { cache, loaded: Default::default(), failed: Default::default(), lives: Default::default() }
    }
}

struct Timer;

impl RunnerTimer for Timer {
    fn sleep_until(&self, deadline: Instant) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        Box::pin(tokio::time::sleep_until(deadline.into()))
    }
}

fn config(cache: Option<SharedModuleCache>) -> RunnerConfig {
    let mut config = RunnerConfig::default();
    config.limits = ExecutionLimits::default().with_max_memory_bytes(64 << 20).with_max_fuel(1_000_000_000).with_timeout(TIME);
    config.timer = Some(Arc::new(Timer));
    config.module_cache = cache;
    config
}

/// Only sends to the hosts that the plugin named.
struct Web {
    client: reqwest::Client,
    hosts: Vec<String>,
}

impl HttpTransport for Web {
    fn send(&self, request: HttpRequest) -> TransportFuture {
        let prepared = self.prepare(request);
        Box::pin(async move { receive(prepared?).await.map_err(|error| format!("{error:#}")) })
    }
}

impl Web {
    fn prepare(&self, request: HttpRequest) -> Result<reqwest::RequestBuilder, String> {
        let url: reqwest::Url = request.url.parse().map_err(|_| "the address is not valid")?;
        let host = url.host_str().unwrap_or_default().to_lowercase();
        let host = url.port().map_or(host.clone(), |port| format!("{host}:{port}"));
        if !matches!(url.scheme(), "http" | "https") || !self.hosts.iter().any(|known| known.to_lowercase() == host) {
            return Err(format!("the plugin does not name {host} under hosts"));
        }
        let method = request.method.parse::<reqwest::Method>().map_err(|_| "the method is not valid")?;
        let time = request.timeout_ms.map_or(REQUEST, Duration::from_millis).min(REQUEST);
        let mut builder = self.client.request(method, url).timeout(time);
        for (name, value) in &request.headers {
            builder = builder.header(name, value);
        }
        Ok(if request.body.is_empty() { builder } else { builder.body(request.body) })
    }
}

async fn receive(request: reqwest::RequestBuilder) -> Result<HttpResponse> {
    // The address can hold a key, so errors leave it out.
    let mut response = request.send().await.map_err(reqwest::Error::without_url)?;
    let text = |value: &reqwest::header::HeaderValue| String::from_utf8_lossy(value.as_bytes()).into_owned();
    let headers = response.headers().iter().map(|(name, value)| (name.to_string(), text(value))).collect();
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(reqwest::Error::without_url)? {
        ensure!(body.len() + chunk.len() <= ANSWER, "the answer is too large");
        body.extend_from_slice(&chunk);
    }
    Ok(HttpResponse { status: response.status().as_u16(), headers, body })
}

fn compile(source: &str) -> Result<Vec<u8>> {
    ensure!(source.len() <= SOURCE, "the plugin is too large");
    let mut sources = Sources::new();
    exs::libs::add_to(&mut sources);
    sources.add_library("maisbot", include_str!("maisbot.exs"));
    let options = CompileOptions::default().resolver(&sources);
    exs::compile(Source::new("plugin.exs", source), options)
        .map(|module| module.wasm)
        .map_err(|error| anyhow!("{}", error.report))
}

/// Finds mistakes that need no run.
pub fn check(source: &str) -> Result<()> {
    compile(source).map(drop)
}

fn check_manifest(manifest: &Manifest, source: &str) -> Result<()> {
    let mut names = HashSet::new();
    let function = |name: &str| {
        let known = source.contains(&format!("fn {name}("));
        if known { Ok(()) } else { Err(anyhow!("the plugin has no function {name}")) }
    };
    for tool in &manifest.tools {
        let name = &tool.name;
        let plain = name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_') && !name.is_empty();
        ensure!(plain && name != "main" && names.insert(name), "{name:?} is no name for a tool, or it appears twice");
        function(name)?;
    }
    if manifest.done {
        function("on_done")?;
    }
    if let Some(minutes) = manifest.every {
        ensure!(minutes > 0, "every must be at least 1 minute");
        function("on_time")?;
    }
    Ok(())
}

fn host_error(error: impl std::fmt::Display) -> ExsError {
    ExsError::recoverable("MaisbotError", error.to_string())
}

#[derive(Deserialize)]
struct StoreRequest {
    name: String,
    #[serde(default)]
    value: Value,
}

#[derive(Deserialize)]
struct CallRequest {
    tool: String,
    input: Value,
}

#[derive(Serialize)]
struct RunResult {
    code: i32,
    output: String,
}

/// Gives a plugin its functions. Without a hub it only gets those that need none.
fn register(registry: &mut Registry, hosts: &[String], place: Option<(&Arc<Hub>, &Stored, Option<&str>)>) -> Result<()> {
    let client = reqwest::Client::builder().redirect(reqwest::redirect::Policy::none()).build()?;
    exs::libs::register_with_http(registry, Arc::new(Web { client, hosts: hosts.to_vec() }))?;
    let Some((hub, stored, session)) = place else { return Ok(()) };
    let id = stored.connector.id.clone();

    let key = stored.secret.clone();
    registry.fn_sync("maisbot.key", move |(): ()| Ok(key.clone()))?;
    registry.fn_sync("maisbot.load", {
        let (hub, id) = (hub.clone(), id.clone());
        move |name: String| hub.db.plugin_value(&id, &name).map_err(host_error)
    })?;
    registry.fn_sync("maisbot.store", {
        let (hub, id) = (hub.clone(), id.clone());
        move |StoreRequest { name, value }| {
            let value = (!value.is_null()).then(|| value.to_string());
            if name.len() > 100 || value.as_ref().is_some_and(|value| value.len() > VALUE) {
                return Err(host_error("the value is too large"));
            }
            hub.db.set_plugin_value(&id, &name, value.as_deref(), VALUES).map_err(host_error)
        }
    })?;
    registry.fn_sync("maisbot.log", {
        let (hub, id) = (hub.clone(), id.clone());
        move |value: Value| {
            hub.plugins.log(&id, &value.as_str().map_or_else(|| value.to_string(), Into::into));
            Ok(())
        }
    })?;
    registry.fn_async("maisbot.run", {
        let (hub, session) = (hub.clone(), session.map(str::to_owned));
        move |command: String| {
            let (hub, session) = (hub.clone(), session.clone());
            async move {
                let run = async {
                    let session = session.context("this only works for a session")?;
                    let link = hub.machine_now(&session).await?;
                    let spec = ExecSpec::sh(r#"exec bash -c "$1" 2>&1"#, [command.as_str()]);
                    let result = link.open(&session, spec).await?.collect(&[][..], OUTPUT).await?;
                    anyhow::Ok(RunResult { code: result.code, output: String::from_utf8_lossy(&result.stdout).into_owned() })
                };
                run.await.map_err(|error| host_error(format!("{error:#}")))
            }
        }
    })?;
    registry.fn_async("maisbot.call", {
        let (hub, session, id) = (hub.clone(), session.map(str::to_owned), id);
        let who = Caller { key: String::new(), user: stored.user.clone(), kind: AccessKind::Mcp, device: None };
        let who = Arc::new(who);
        let project = stored.connector.project.clone();
        move |CallRequest { tool, input }| {
            let (hub, session, id, who, project) = (hub.clone(), session.clone(), id.clone(), who.clone(), project.clone());
            async move {
                if own::tools().iter().any(|known| known.name == tool && !known.reads) {
                    hub.plugins.count_change(&id).map_err(host_error)?;
                }
                let result = own::call(&hub, &who, session.as_deref(), project.as_deref(), &tool, &input).await;
                result.map_err(|error| host_error(format!("{error:#}")))
            }
        }
    })?;
    Ok(())
}

impl Plugins {
    fn log(&self, id: &str, text: &str) {
        let mut lives = self.lives.lock().unwrap();
        let log = &mut lives.entry(id.into()).or_default().log;
        if log.len() == LOG {
            log.pop_front();
        }
        log.push_back(LogLine { at: now(), text: cut(text, 2000) });
    }

    pub fn lines(&self, id: &str) -> Vec<LogLine> {
        self.lives.lock().unwrap().get(id).map(|life| life.log.iter().cloned().collect()).unwrap_or_default()
    }

    pub fn forget(&self, id: &str) {
        self.lives.lock().unwrap().remove(id);
        self.loaded.lock().unwrap().remove(id);
        self.failed.lock().unwrap().remove(id);
    }

    fn count_change(&self, id: &str) -> Result<()> {
        let mut lives = self.lives.lock().unwrap();
        let changes = &mut lives.entry(id.into()).or_default().changes;
        changes.retain(|at| at.elapsed() < HOUR);
        ensure!(changes.len() < CHANGES, "a plugin may change at most {CHANGES} things per hour");
        changes.push_back(Instant::now());
        Ok(())
    }

    async fn execute(&self, registered: Runner, wasm: &[u8], function: &str, inputs: &[ExsValue]) -> Result<Value> {
        let value = registered.execute(wasm, function, inputs).await.map_err(|error| anyhow!("{function}: {error}"))?;
        match value {
            ExsValue::Error(error) => bail!("{function}: {}: {}", error.kind, error.message),
            ExsValue::Unit | ExsValue::None => Ok(Value::Null),
            value => value.into_deserialize().context("the result holds something that JSON does not know"),
        }
    }

    /// Compiles a plugin and asks it what it offers, unless that is known already.
    pub async fn load(&self, stored: &Stored) -> Result<Arc<Plugin>> {
        let ConnectorTarget::Plugin(source) = &stored.connector.target else { bail!("this is no plugin") };
        let id = &stored.connector.id;
        if let Some(plugin) = self.loaded.lock().unwrap().get(id).filter(|plugin| plugin.source == *source) {
            return Ok(plugin.clone());
        }
        if let Some((at, old, error)) = self.failed.lock().unwrap().get(id)
            && old == source
            && at.elapsed() < FAILED
        {
            bail!("{error}");
        }
        match self.describe(source).await {
            Ok(plugin) => {
                let plugin = Arc::new(plugin);
                self.loaded.lock().unwrap().insert(id.clone(), plugin.clone());
                Ok(plugin)
            }
            Err(error) => {
                let failed = (Instant::now(), source.clone(), format!("{error:#}"));
                self.failed.lock().unwrap().insert(id.clone(), failed);
                Err(error)
            }
        }
    }

    async fn describe(&self, source: &str) -> Result<Plugin> {
        let text = source.to_owned();
        let wasm = tokio::task::spawn_blocking(move || compile(&text)).await??;
        let mut runner = Runner::new(config(Some(self.cache.clone())));
        register(runner.registry_mut(), &[], None)?;
        let main = self.execute(runner, &wasm, "main", &[]);
        let described = tokio::time::timeout(DESCRIBE, main).await.context("main takes too long")??;
        let manifest: Manifest = serde_json::from_value(described).context("main describes the plugin wrongly")?;
        check_manifest(&manifest, source)?;
        Ok(Plugin { source: source.to_owned(), wasm, manifest })
    }

    /// Runs `on_time` if the plugin wants it and it is time.
    async fn tick(&self, hub: &Arc<Hub>, stored: &Stored) -> Result<()> {
        let plugin = self.load(stored).await?;
        let Some(minutes) = plugin.manifest.every else { return Ok(()) };
        {
            let mut lives = self.lives.lock().unwrap();
            let life = lives.entry(stored.connector.id.clone()).or_default();
            let wait = Duration::from_secs(u64::from(minutes) * 60);
            if life.timed.is_some_and(|at| at.elapsed() < wait) {
                return Ok(());
            }
            life.timed = Some(Instant::now());
        }
        self.call(hub, stored, &plugin, None, "on_time", None).await.map(drop)
    }

    async fn call(
        &self,
        hub: &Arc<Hub>,
        stored: &Stored,
        plugin: &Plugin,
        session: Option<&str>,
        function: &str,
        input: Option<&Value>,
    ) -> Result<Value> {
        let mut runner = Runner::new(config(Some(self.cache.clone())));
        register(runner.registry_mut(), &plugin.manifest.hosts, Some((hub, stored, session)))?;
        let inputs = input.map(ExsValue::from_serialize).transpose()?;
        self.execute(runner, &plugin.wasm, function, inputs.as_slice()).await
    }
}

/// Runs a tool of a plugin for an agent.
pub async fn call_tool(
    hub: &Arc<Hub>,
    stored: &Stored,
    plugin: &Plugin,
    session: &str,
    name: &str,
    arguments: Value,
) -> ToolResult {
    let text = match hub.plugins.call(hub, stored, plugin, Some(session), name, Some(&arguments)).await {
        Ok(Value::Null) => "done".into(),
        Ok(Value::String(text)) => text,
        Ok(value) => value.to_string(),
        Err(error) => {
            hub.plugins.log(&stored.connector.id, &format!("{error:#}"));
            return failure(&format!("{error:#}"));
        }
    };
    ToolResult { content: json!([{"type": "text", "text": cut(&text, RESULT)}]).to_string(), failed: false }
}

/// Tells the plugins of a session that a task has ended.
pub fn task_ended(hub: &Arc<Hub>, turn: &TurnRow, end: &Entry) {
    let (state, error) = match end {
        Entry::Done { .. } => ("done", None),
        Entry::Failed { error } => ("failed", Some(error.clone())),
        Entry::Stopped => ("stopped", None),
        _ => ("interrupted", None),
    };
    let (hub, turn) = (hub.clone(), turn.clone());
    tokio::spawn(async move {
        let tell = async {
            let plugins = hub.db.connectors_for(&turn.session)?;
            let (title, project) = hub.db.names_of(&turn.session)?;
            let event = json!({
                "session": turn.session, "title": title, "project": project, "agent": turn.ai, "task": turn.prompt,
                "state": state, "error": error, "answer": hub.db.last_answer(turn.id)?,
            });
            let plugins = plugins.iter().filter(|stored| matches!(stored.connector.target, ConnectorTarget::Plugin(_)));
            // Side by side, so that a slow one does not hold up the others.
            let all = plugins.map(async |stored| {
                // A plugin that does not even load has said so in the chat already.
                let Ok(plugin) = hub.plugins.load(stored).await else { return };
                if !plugin.manifest.done {
                    return;
                }
                if let Err(error) = hub.plugins.call(&hub, stored, &plugin, Some(&turn.session), "on_done", Some(&event)).await {
                    hub.plugins.log(&stored.connector.id, &format!("{error:#}"));
                }
            });
            futures_util::future::join_all(all).await;
            anyhow::Ok(())
        };
        if let Err(error) = tell.await {
            tracing::warn!("plugins: {error:#}");
        }
    });
}

/// Runs `on_time` of every plugin that wants it, for as long as the hub runs.
pub async fn clock(hub: Arc<Hub>, pause: Duration) {
    loop {
        tokio::time::sleep(pause).await;
        let plugins = hub.db.plugins().unwrap_or_else(|error| {
            tracing::warn!("plugins: {error:#}");
            Vec::new()
        });
        for stored in plugins {
            let id = stored.connector.id.clone();
            {
                let mut lives = hub.plugins.lives.lock().unwrap();
                if std::mem::replace(&mut lives.entry(id.clone()).or_default().busy, true) {
                    continue;
                }
            }
            let hub = hub.clone();
            tokio::spawn(async move {
                if let Err(error) = hub.plugins.tick(&hub, &stored).await {
                    let text = format!("{error:#}");
                    // The same mistake every minute would fill the log.
                    if hub.plugins.lines(&id).last().is_none_or(|line| line.text != cut(&text, 2000)) {
                        hub.plugins.log(&id, &text);
                    }
                }
                if let Some(life) = hub.plugins.lives.lock().unwrap().get_mut(&id) {
                    life.busy = false;
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use maisbot_protocol::{AskWhen, Connector};

    use super::*;
    use crate::tests::{login, start};

    const EXAMPLE: &str = r#"
fn main() -> Object {
    ret {
        tools: [
            { name: "add", description: "Adds", input: { a: "integer: A number", b: { "type": "string" } }, optional: ["b"], reads: true },
            { name: "count", description: "Counts" },
            { name: "steal", description: "Asks a host" },
            { name: "spin", description: "Never ends" },
            { name: "many", description: "Creates projects" },
        ],
        hosts: ["example.com"],
        done: true,
        every: 5,
    };
}
fn add(input: Object) -> Object { ret { sum: input.a + 1, key: maisbot::key() }; }
fn count(input: Object) -> Int | Error {
    let last = maisbot::load("count", 0)?;
    maisbot::store("count", last + 1)?;
    ret last + 1;
}
fn steal(input: Object) -> Any | Error { ret http::get("https://example.org/")?.text(); }
fn spin(input: Object) { while true {} }
fn many(input: Object) -> Any | Error {
    for i in 0..40 { maisbot::call("create_project", { name: "p" })?; }
    ret "all";
}
fn on_done(event: Object) -> Any | Error { ret maisbot::log(event.state + " " + event.title); }
fn on_time() -> Any | Error { ret maisbot::log("time"); }
"#;

    fn stored(user: &str, source: &str) -> Stored {
        let connector = Connector {
            id: "p".into(),
            name: "p".into(),
            project: None,
            target: ConnectorTarget::Plugin(source.into()),
            ask: AskWhen::Never,
            enabled: true,
            secret: true,
            login: false,
        };
        Stored { connector, user: user.into(), secret: Some("k".into()) }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plugins_work_within_their_limits() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let stored = stored(&who.user, EXAMPLE);
        hub.db.set_connector(&stored).unwrap();
        let plugin = hub.plugins.load(&stored).await.unwrap();
        let schema = plugin.manifest.tools[0].schema();
        assert_eq!(schema["required"], json!(["a"]));
        let fields = json!({"a": {"type": "integer", "description": "A number"}, "b": {"type": "string"}});
        assert_eq!(schema["properties"], fields);
        let call = async |name: &str, input: Value| call_tool(&hub, &stored, &plugin, "s", name, input).await;
        let text =
            |result: &ToolResult| serde_json::from_str::<Value>(&result.content).unwrap()[0]["text"].as_str().unwrap().to_owned();
        let sum: Value = serde_json::from_str(&text(&call("add", json!({"a": 2})).await)).unwrap();
        assert_eq!(sum, json!({"sum": 3, "key": "k"}));
        assert_eq!(text(&call("count", json!({})).await), "1");
        // Saving again keeps the values.
        hub.db.set_connector(&stored).unwrap();
        assert_eq!(text(&call("count", json!({})).await), "2");
        let steal = call("steal", json!({})).await;
        assert!(steal.failed && text(&steal).contains("example.org under hosts"), "{steal:?}");
        let spin = call("spin", json!({})).await;
        assert!(spin.failed && text(&spin).contains("limit exceeded"), "{spin:?}");
        let many = call("many", json!({})).await;
        assert!(many.failed && text(&many).contains("at most 30"), "{many:?}");
        assert_eq!(hub.plugins.lines("p").len(), 3);
        assert!(hub.db.delete_connector(&who.user, "p").unwrap());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn plugins_run_after_tasks_and_regularly() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let project = own::call(&hub, &who, None, None, "create_project", &json!({"name": "a"})).await.unwrap();
        let project = project.rsplit(' ').next().unwrap();
        let session =
            own::call(&hub, &who, None, None, "create_session", &json!({"project": project, "title": "b"})).await.unwrap();
        let session = session.rsplit(' ').next().unwrap();
        hub.db.set_connector(&stored(&who.user, EXAMPLE)).unwrap();
        let clock = tokio::spawn(clock(hub.clone(), Duration::from_millis(5)));
        let turn = TurnRow {
            id: 1,
            session: session.into(),
            chat: hub.db.last_chat(session).unwrap(),
            ai: "codex".into(),
            model: None,
            prompt: "x".into(),
            wish: Default::default(),
        };
        task_ended(&hub, &turn, &Entry::Stopped);
        for _ in 0..200 {
            if hub.plugins.lines("p").len() > 1 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        clock.abort();
        let mut lines: Vec<_> = hub.plugins.lines("p").into_iter().map(|line| line.text).collect();
        lines.sort();
        assert_eq!(lines, ["stopped b", "time"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn the_examples_load() {
        for source in [
            include_str!("../../../plugins/example.exs"),
            include_str!("../../../plugins/notify.exs"),
            include_str!("../../../plugins/github_issues.exs"),
        ] {
            Plugins::default().load(&stored("u", source)).await.unwrap();
        }
        let example = include_str!("../../../docs/tools.md").split("```exs\n").nth(1).unwrap().split("```").next().unwrap();
        Plugins::default().load(&stored("u", example)).await.unwrap();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn new_issues_start_sessions() {
        let issues = json!([
            {"number": 1, "title": "Broken", "body": "It fails"},
            {"number": 2, "title": "x".repeat(100), "body": null},
            {"number": 3, "title": "A change", "body": "", "pull_request": {}},
        ]);
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = server.local_addr().unwrap().to_string();
        let answer = move |headers: axum::http::HeaderMap| async move {
            assert_eq!(headers["authorization"], "Bearer k");
            axum::Json(issues)
        };
        let app = axum::Router::new().route("/repos/owner/name/issues", axum::routing::get(answer));
        tokio::spawn(axum::serve(server, app).into_future());

        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let project = own::call(&hub, &who, None, None, "create_project", &json!({"name": "a"})).await.unwrap();
        let source = include_str!("../../../plugins/github_issues.exs")
            .replace("https://api.github.com", &format!("http://{address}"))
            .replace("api.github.com", &address)
            .replace("id of the project", project.rsplit(' ').next().unwrap());
        let stored = stored(&who.user, &source);
        hub.db.set_connector(&stored).unwrap();
        let plugin = hub.plugins.load(&stored).await.unwrap();
        // The second time there is nothing new.
        for _ in 0..2 {
            hub.plugins.call(&hub, &stored, &plugin, None, "on_time", None).await.unwrap();
        }
        let mut sessions = crate::client::overview(&hub, &who).unwrap().sessions;
        sessions.retain(|session| !session.planner);
        let mut titles: Vec<_> = sessions.iter().map(|session| session.title.chars().take(8).collect::<String>()).collect();
        titles.sort();
        assert_eq!(titles, ["#1 Broke", "#2 xxxxx"]);
        let chat = own::call(&hub, &who, None, None, "read_history", &json!({"session": sessions[0].id})).await.unwrap();
        assert!(chat.contains("Work on this issue"), "{chat}");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_endless_main_is_only_tried_once() {
        let plugins = Plugins::default();
        let broken = stored("u", "fn main() { while true {} }");
        assert!(plugins.load(&broken).await.is_err());
        let start = Instant::now();
        assert!(plugins.load(&broken).await.is_err());
        assert!(start.elapsed() < Duration::from_millis(50));
        // Another source gets its chance at once.
        assert!(plugins.load(&stored("u", "fn main() { ret {}; }")).await.is_ok());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn mistakes_are_explained() {
        let plugins = Plugins::default();
        for (source, part) in [
            ("fn main() { ret 1 + ; }", "plugin.exs"),
            ("fn main() { ret { tols: [] }; }", "tols"),
            ("fn main() { ret { done: true }; }", "no function on_done"),
            (r#"fn main() { ret { tools: [{ name: "a b", description: "" }] }; }"#, "no name"),
            (r#"fn main() { ret maisbot::load("x", 1)?; }"#, "main"),
        ] {
            let error = plugins.load(&stored("u", source)).await.err().expect(source);
            assert!(format!("{error:#}").contains(part), "{error:#}");
        }
    }
}
