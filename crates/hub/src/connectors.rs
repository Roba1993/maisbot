//! Tools beyond the VM. The hub talks to MCP servers itself, so agents never see addresses or secrets.
use std::{
    collections::{HashMap, HashSet, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use futures_util::future::join_all;
use maisbot_protocol::{
    AccessKind, AskWhen, Connector, ConnectorTarget, Entry, ExecInput, ExecOutput, ExecSpec, MEMORY, Permission, ServerSecrets,
    ToolInfo, ToolResult, ToolSpec, WEB,
};
use reqwest::header::{HeaderName, HeaderValue};
use rmcp::{
    RoleClient, ServiceExt,
    model::{CallToolRequestParams, ClientCapabilities, ClientConfig, Implementation, Tool, ToolAnnotations},
    service::RunningService,
    transport::{
        StreamableHttpClientTransport, async_rw::AsyncRwTransport, streamable_http_client::StreamableHttpClientTransportConfig,
    },
};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncWriteExt, DuplexStream},
    sync::{oneshot, watch},
    time::timeout,
};

use crate::{
    ApiError, Hub,
    auth::Caller,
    bad_request, check_name, command,
    db::new_id,
    documents, git, memory, oauth, own,
    plugins::{self, Plugin},
    runner_link::Link,
    servers, services, talk, tasks,
};

/// A server that starts in a VM may have to download itself first.
const CONNECT: Duration = Duration::from_secs(60);
const CALL: Duration = Duration::from_secs(600);
/// How long a question to the user stays open. The agent holds its place meanwhile.
const ANSWER: Duration = Duration::from_secs(3600);
/// Agents put their own prefix in front, and 64 characters are the most that all models take.
const NAME: usize = 48;
const TOOLS: usize = 200;
const DESCRIPTION: usize = 8_000;
const SCHEMA: usize = 64 * 1024;
/// All tools of a turn together; the bridge gets them in one message.
const SPECS: usize = 2 * 1024 * 1024;
/// One message of a server.
const MESSAGE: usize = 8 * 1024 * 1024;
const PAGES: usize = 10;
const RESULT: usize = 100_000;
const PICTURES: usize = 2 * 1024 * 1024;
const DETAIL: usize = 10_000;
/// How many tools a search shows, and how many characters about each.
const FOUND: usize = 40;
const ABOUT: usize = 140;
/// The two tools of agents without a VM.
/// Stands for the connector of the hub's own tools.
const MAISBOT: &str = "maisbot";
const FIND: &str = "find_tools";
const RUN: &str = "run_tool";

/// A connector with its secret, which stays inside the hub.
#[derive(Debug, Clone)]
pub struct Stored {
    pub connector: Connector,
    pub user: String,
    pub secret: Option<String>,
}

enum Source {
    /// The connection is made again when the device was away for a moment.
    Mcp(Stored, tokio::sync::Mutex<Arc<Client>>),
    /// The hub itself, in the name of the connector's owner, but only in this project if there is one.
    Hub(Caller, Option<String>),
    Plugin(Stored, Arc<Plugin>),
    /// A computer that the hub reaches over SSH.
    Server(Stored),
    /// What Maisbot itself offers every agent with a VM.
    Machine,
    /// What the planner of a project works with.
    Planner,
    /// How every agent asks and tells the user something.
    Talk,
    Memory,
    /// What the user attached to messages.
    Documents,
}

type Client = RunningService<RoleClient, ClientConfig>;

struct Offer {
    spec: ToolSpec,
    /// What the server itself calls the tool.
    name: String,
    ask: AskWhen,
    asks: bool,
    /// Id, name and owner of the connector.
    connector: String,
    label: String,
    owner: String,
    source: Arc<Source>,
    /// An agent without a VM gets the tool itself, because it always needs it.
    direct: bool,
}

/// The tools of one turn. Dropping it ends all connections.
#[derive(Default)]
pub struct Toolbox {
    offers: Vec<Offer>,
}

/// A question that waits for the user.
pub struct Question {
    pub session: String,
    owner: String,
    connector: String,
    tool: String,
    answer: oneshot::Sender<bool>,
}

/// What users have allowed for whole sessions, and what they are asked right now.
#[derive(Default)]
pub struct Permissions {
    pub open: HashMap<String, Question>,
    /// Session, connector and the server's own name of the tool.
    allowed: HashSet<(String, String, String)>,
}

impl Permissions {
    pub fn forget(&mut self, session: &str) {
        self.allowed.retain(|(known, ..)| known != session);
    }

    /// A connector that changed has to be allowed again.
    pub fn forget_connector(&mut self, connector: &str) {
        self.allowed.retain(|(_, known, _)| known != connector);
        // Nobody can answer for something that is no longer the same. This counts as a no.
        self.open.retain(|_, question| question.connector != connector);
    }
}

/// `Name: value`, or only the value of `Authorization: Bearer`.
pub fn header(secret: &str) -> Result<(HeaderName, HeaderValue)> {
    let (name, value) = match secret.split_once(": ") {
        Some((name, value)) if !name.contains(' ') => (name, value.trim().to_owned()),
        _ => ("authorization", format!("Bearer {}", secret.trim())),
    };
    let mut value = HeaderValue::from_str(&value).ok().context("the key contains characters that are not allowed")?;
    value.set_sensitive(true);
    Ok((name.parse().ok().context("the name of the header is not valid")?, value))
}

/// `NAME=value` for the environment of a command.
fn variable(secret: &str) -> Result<(&str, &str)> {
    let (name, value) = secret.split_once('=').context("write the key as NAME=value")?;
    let fine = !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if !fine || value.contains('\n') || name.starts_with(|c: char| c.is_ascii_digit()) {
        bail!("write the key as NAME=value");
    }
    Ok((name, value))
}

fn check(connector: &Connector, secret: Option<&str>) -> Result<(), ApiError> {
    check_name(&connector.name)?;
    let result = match &connector.target {
        ConnectorTarget::Http(address) => match address.parse::<reqwest::Url>() {
            Ok(url) if matches!(url.scheme(), "http" | "https") && url.has_host() => secret.map(|s| header(s).map(drop)),
            _ => return Err(bad_request("the address must start with https:// or http://")),
        },
        ConnectorTarget::Command(line) if line.trim().is_empty() => return Err(bad_request("the command is empty")),
        ConnectorTarget::Hub => None,
        ConnectorTarget::Server(server) => Some(servers::check(server)),
        ConnectorTarget::Plugin(source) => Some(plugins::check(source)),
        ConnectorTarget::Command(_) => secret.map(|s| variable(s).map(drop)),
    };
    result.unwrap_or(Ok(())).map_err(|error| bad_request(&format!("{error:#}")))
}

pub fn cut(text: &str, limit: usize) -> String {
    let mut chars = text.chars();
    let mut short: String = chars.by_ref().take(limit).collect();
    let rest = chars.count();
    if rest > 0 {
        short.push_str(&format!("\n[... {rest} more characters]"));
    }
    short
}

/// A name that every model accepts and that no other tool has.
fn tool_name(connector: &str, tool: &str, used: &HashSet<String>) -> String {
    let clean = |text: &str| -> String {
        text.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '_' | '-') { c } else { '_' }).collect()
    };
    let full = format!("{}__{}", clean(connector).chars().take(20).collect::<String>().to_lowercase(), clean(tool));
    let name = full[..full.len().min(NAME)].to_owned();
    let mut tries = (2..).map(|n| {
        let end = format!("_{n}");
        format!("{}{end}", &full[..full.len().min(NAME - end.len())])
    });
    if used.contains(&name) { tries.find(|name| !used.contains(name)).expect("endless") } else { name }
}

fn asks(when: AskWhen, tool: &Tool) -> bool {
    let reads = tool.annotations.as_ref().and_then(|a| a.read_only_hint) == Some(true);
    match when {
        AskWhen::Always => true,
        AskWhen::Changes => !reads,
        AskWhen::Never => false,
    }
}

/// Keeps results at a size that a model can still work with.
fn bounded(content: &[Value], structured: Option<&Value>) -> Vec<Value> {
    let (mut text, mut pictures) = (RESULT, PICTURES);
    let mut kept: Vec<Value> = Vec::new();
    for block in content {
        if block["type"] == "text" {
            let part = block["text"].as_str().unwrap_or_default();
            kept.push(json!({"type": "text", "text": cut(part, text)}));
            text = text.saturating_sub(part.chars().count());
        } else {
            let size = block.to_string().len();
            if size <= pictures {
                pictures -= size;
                kept.push(block.clone());
            } else {
                kept.push(json!({"type": "text", "text": "[left out because it is too large]"}));
            }
        }
    }
    if kept.is_empty() {
        let text = structured.map_or("(no output)".into(), |value| cut(&value.to_string(), RESULT));
        kept.push(json!({"type": "text", "text": text}));
    }
    kept
}

pub fn failure(text: &str) -> ToolResult {
    ToolResult { content: json!([{"type": "text", "text": text}]).to_string(), failed: true }
}

fn refused(error: &anyhow::Error) -> bool {
    let text = format!("{error:#}");
    let signs = ["401", "403", "Unauthorized", "Auth required", "Forbidden", "authorization required"];
    signs.iter().any(|sign| text.contains(sign))
}

/// The library describes its insides first; people only need the reason.
fn reason(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    if text.contains("error sending request") {
        "the server is not reachable".into()
    } else if refused(error) {
        "the server refuses the key".into()
    } else if text.contains('\n') {
        // The report of a compiler.
        cut(&text, 3000)
    } else {
        cut(text.rsplit("Client error: ").next().unwrap_or(&text), 300)
    }
}

async fn connect_http(hub: &Arc<Hub>, stored: &Stored, address: &str) -> Result<Client> {
    // A redirect could carry the key to somebody else.
    let http = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .build()?;
    let mut config = StreamableHttpClientTransportConfig::with_uri(address).reinit_on_expired_session(true);
    (config.max_json_response_size, config.max_sse_event_size) = (MESSAGE, MESSAGE);
    if stored.connector.login {
        let http = oauth::client(hub, &stored.connector.id, address, http).await?;
        return Ok(client().serve(StreamableHttpClientTransport::with_client(http, config)).await?);
    }
    if let Some(secret) = &stored.secret {
        config = config.custom_headers([header(secret)?].into());
    }
    Ok(client().serve(StreamableHttpClientTransport::with_client(http, config)).await?)
}

fn client() -> ClientConfig {
    ClientConfig::new(ClientCapabilities::default(), Implementation::new("maisbot", env!("CARGO_PKG_VERSION")))
}

/// Starts the server in the VM. The command ends with the connection.
async fn connect_command(link: &Arc<Link>, session: &str, line: &str, secret: Option<&str>) -> Result<Client> {
    // The key comes as the first line of the input, because everybody on the device can see arguments.
    let (spec, first) = match secret.map(variable).transpose()? {
        Some((name, value)) => {
            let script = r#"IFS= read -r key; export "$2=$key"; unset key; exec bash -c "$1""#;
            (ExecSpec::sh(script, [line, name]), Some(format!("{value}\n")))
        }
        None => (ExecSpec::sh(r#"exec bash -c "$1""#, [line]), None),
    };
    let mut exec = link.open(session, spec).await?;
    let (ours, theirs) = tokio::io::duplex(64 * 1024);
    let (reader, mut writer): (_, tokio::io::WriteHalf<DuplexStream>) = tokio::io::split(theirs);
    let input = exec.input();
    if let Some(first) = first {
        input.send(ExecInput::Data(serde_bytes::ByteBuf::from(first))).await?;
    }
    let last_words = Arc::new(std::sync::Mutex::new(String::new()));
    tokio::spawn({
        let words = last_words.clone();
        async move {
            let feed = async {
                let mut reader = reader;
                let mut buffer = vec![0; maisbot_protocol::CHUNK];
                while let Ok(count @ 1..) = tokio::io::AsyncReadExt::read(&mut reader, &mut buffer).await {
                    if input.send(ExecInput::Data(serde_bytes::ByteBuf::from(&buffer[..count]))).await.is_err() {
                        break;
                    }
                }
            };
            let read = async {
                loop {
                    match exec.next().await {
                        ExecOutput::Stdout(data) => {
                            if writer.write_all(&data).await.is_err() {
                                break;
                            }
                        }
                        ExecOutput::Stderr(data) => {
                            let mut words = words.lock().unwrap();
                            *words = String::from_utf8_lossy(&data).trim().chars().take(300).collect();
                        }
                        ExecOutput::Exit(_) => break,
                        ExecOutput::Failed(error) => {
                            *words.lock().unwrap() = error;
                            break;
                        }
                    }
                }
                writer.shutdown().await.ok();
            };
            tokio::select! { () = feed => {}, () = read => {} }
        }
    });
    let (from, to) = tokio::io::split(ours);
    client().serve(AsyncRwTransport::new(from, to).with_max_line_length(MESSAGE)).await.map_err(|error| {
        let words = last_words.lock().unwrap();
        if words.is_empty() { error.into() } else { anyhow::anyhow!("{words}") }
    })
}

fn own_tool(tool: own::OwnTool) -> Tool {
    let Value::Object(schema) = tool.schema else { unreachable!("schemas are objects") };
    Tool::new(tool.name, tool.description, schema).with_annotations(ToolAnnotations::new().read_only(tool.reads))
}

async fn connect(hub: &Arc<Hub>, stored: &Stored, vm: Option<(&Arc<Link>, &str)>) -> Result<(Arc<Source>, Vec<Tool>)> {
    let secret = stored.secret.as_deref();
    let open = async {
        let client = match (&stored.connector.target, vm) {
            (ConnectorTarget::Http(address), _) => connect_http(hub, stored, address).await?,
            (ConnectorTarget::Command(line), Some((link, session))) => connect_command(link, session, line, secret).await?,
            (ConnectorTarget::Hub, _) => {
                let who = Caller { key: String::new(), user: stored.user.clone(), kind: AccessKind::Mcp, device: None };
                return Ok((
                    Arc::new(Source::Hub(who, stored.connector.project.clone())),
                    own::tools().into_iter().map(own_tool).collect(),
                ));
            }
            (ConnectorTarget::Plugin(_), _) => {
                let plugin = hub.plugins.load(stored).await?;
                let tools = plugin.manifest.tools.iter().map(|tool| {
                    Tool::new(tool.name.clone(), tool.description.clone(), tool.schema())
                        .with_annotations(ToolAnnotations::new().read_only(tool.reads))
                });
                let tools = tools.collect();
                return Ok((Arc::new(Source::Plugin(stored.clone(), plugin)), tools));
            }
            (ConnectorTarget::Server(server), _) => {
                let tools = servers::tools(&stored.connector.name, server)?;
                return Ok((Arc::new(Source::Server(stored.clone())), tools));
            }
            (ConnectorTarget::Command(_), None) => bail!("this server starts in the VM of a session; send a message there"),
        };
        let tools = client.list_all_tools_with_max_pages(PAGES).await?.items;
        Ok((Arc::new(Source::Mcp(stored.clone(), tokio::sync::Mutex::new(Arc::new(client)))), tools))
    };
    let result = timeout(CONNECT, open).await.context("no answer in time")?;
    let wants_login =
        |error: &anyhow::Error| secret.is_none() && matches!(stored.connector.target, ConnectorTarget::Http(_)) && refused(error);
    result.map_err(|error| if wants_login(&error) { anyhow::anyhow!(oauth::NEEDED) } else { error })
}

impl Toolbox {
    pub fn has(&self, name: &str) -> bool {
        self.offers.iter().any(|offer| offer.spec.name == name)
    }

    /// Connects to all servers of the session. One that fails is only missing; the text says why.
    pub async fn open(hub: &Arc<Hub>, link: Option<&Arc<Link>>, session: &str) -> Result<(Self, Vec<String>)> {
        let mut connectors = hub.db.connectors_for(session)?;
        // Without a VM there is no place for servers that start in it.
        connectors.retain(|stored| link.is_some() || !matches!(stored.connector.target, ConnectorTarget::Command(_)));
        let vm = link.map(|link| (link, session));
        let results = join_all(connectors.iter().map(|stored| connect(hub, stored, vm))).await;
        let (mut toolbox, mut problems, mut used, mut size) = (Self::default(), Vec::new(), HashSet::new(), 0);
        let planner = hub.db.is_planner(session)?;
        let owner = hub.db.owner_of(&hub.db.project_of(session)?)?;
        let own = match (link, planner) {
            (Some(_), _) => {
                let mut tools = services::tools();
                if hub.can_publish(&owner, &hub.db.project_of(session)?) {
                    tools.push(git::tool());
                }
                (Source::Machine, tools)
            }
            (None, true) => (Source::Planner, tasks::tools()),
            (None, false) => (Source::Machine, Vec::new()),
        };
        let talk = Arc::new(Source::Talk);
        let talk = talk::tools(planner).into_iter().map(|tool| (tool, talk.clone(), true));
        let memory = Arc::new(Source::Memory);
        let notes = hub.memory_places(session)?.map(|places| memory::tools(&places)).unwrap_or_default();
        let talk = talk.chain(notes.into_iter().map(|tool| (tool, memory.clone(), true)));
        let documents = hub.offers_reading(session)?.then(documents::tool);
        let talk = talk.chain(documents.map(|tool| (tool, Arc::new(Source::Documents), true)));
        let source = Arc::new(own.0);
        for (tool, source, direct) in talk.chain(own.1.into_iter().map(|tool| (tool, source.clone(), planner))) {
            used.insert(tool.name.into());
            toolbox.offers.push(Offer {
                ask: AskWhen::Never,
                // The user decides when work begins.
                asks: tool.name == "start_tasks",
                connector: String::new(),
                label: String::new(),
                owner: owner.clone(),
                spec: ToolSpec { name: tool.name.into(), description: tool.description.into(), schema: tool.schema.to_string() },
                name: tool.name.into(),
                source,
                direct,
            });
        }
        // Chats manage projects and sessions, a planner those of its project. An own connector for this comes with own settings.
        let has_own = connectors.iter().any(|stored| stored.connector.target == ConnectorTarget::Hub);
        if link.is_none() && !has_own && (planner || hub.db.is_chat(session)?) {
            let who = Caller { key: String::new(), user: owner.clone(), kind: AccessKind::Mcp, device: None };
            let limit = if planner { Some(hub.db.project_of(session)?) } else { None };
            let source = Arc::new(Source::Hub(who, limit));
            for tool in own::tools().into_iter().filter(|tool| !planner || !matches!(tool.name, "create_project" | "add_tasks")) {
                toolbox.offers.push(Offer {
                    ask: AskWhen::Changes,
                    asks: !tool.reads,
                    connector: MAISBOT.into(),
                    label: "Maisbot".into(),
                    owner: owner.clone(),
                    spec: ToolSpec {
                        name: tool_name(MAISBOT, tool.name, &used),
                        description: tool.description.into(),
                        schema: tool.schema.to_string(),
                    },
                    name: tool.name.into(),
                    source: source.clone(),
                    direct: false,
                });
            }
        }
        for (stored, result) in connectors.iter().zip(results) {
            let connector = &stored.connector;
            let (source, tools) = match result {
                Ok(found) => found,
                Err(error) => {
                    problems.push(format!("the tools of {} are missing: {}", connector.name, reason(&error)));
                    continue;
                }
            };
            let mut left_out = 0;
            for tool in tools {
                let schema = Value::Object((*tool.input_schema).clone()).to_string();
                let description = cut(tool.description.as_deref().unwrap_or_default(), DESCRIPTION);
                let more = schema.len() + description.len();
                if toolbox.offers.len() == TOOLS || schema.len() > SCHEMA || size + more > SPECS {
                    left_out += 1;
                    continue;
                }
                size += more;
                let name = tool_name(&connector.name, &tool.name, &used);
                used.insert(name.clone());
                toolbox.offers.push(Offer {
                    ask: connector.ask,
                    asks: asks(connector.ask, &tool),
                    connector: connector.id.clone(),
                    label: connector.name.clone(),
                    owner: stored.user.clone(),
                    spec: ToolSpec { name, description, schema },
                    name: tool.name.into_owned(),
                    source: source.clone(),
                    direct: false,
                });
            }
            if left_out > 0 {
                problems
                    .push(format!("{left_out} tools of {} were left out because they are too many or too large", connector.name));
            }
        }
        Ok((toolbox, problems))
    }

    pub fn spec(&self, name: &str) -> Option<&ToolSpec> {
        self.offers.iter().find(|offer| offer.spec.name == name).map(|offer| &offer.spec)
    }

    /// Names of what the user connected.
    pub fn connectors(&self) -> Vec<&str> {
        let mut names: Vec<_> = self.offers.iter().map(|offer| offer.label.as_str()).collect();
        names.retain(|name| !name.is_empty());
        names.dedup();
        names
    }

    /// Tools that fit the words best, one per line. Without words these are all.
    pub fn find(&self, words: &str) -> String {
        let words = words.to_lowercase();
        let words: Vec<_> = words.split(|c: char| !c.is_alphanumeric()).filter(|word| word.len() > 1).collect();
        let score = |offer: &Offer| {
            let (name, about) = (offer.spec.name.to_lowercase(), offer.spec.description.to_lowercase());
            let points = |word: &&str| 3 * usize::from(name.contains(*word)) + usize::from(about.contains(*word));
            words.iter().map(points).sum::<usize>()
        };
        let mut found: Vec<_> = self.offers.iter().filter(|offer| !offer.direct).map(|offer| (score(offer), offer)).collect();
        if found.iter().any(|(score, _)| *score > 0) {
            found.retain(|(score, _)| *score > 0);
            found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        }
        let line = |(_, offer): &(usize, &Offer)| {
            let about = offer.spec.description.lines().next().unwrap_or_default();
            let about: String = about.chars().take(ABOUT).collect();
            format!("{}: {about}", offer.spec.name)
        };
        let mut lines: Vec<_> = found.iter().take(FOUND).map(line).collect();
        match found.len() {
            0 => lines.push("There are no tools.".into()),
            count if count > FOUND => lines.push(format!("[{} more; search with other words]", count - FOUND)),
            _ => {}
        }
        lines.join("\n")
    }

    /// The tools that an agent gets directly. Those without a VM have no command, so they get these two instead of all tools, which would fill their memory.
    pub fn chat_tools(&self, machine: bool) -> Vec<ToolSpec> {
        let direct: Vec<_> = self.offers.iter().filter(|offer| offer.direct).map(|offer| offer.spec.clone()).collect();
        if machine || direct.len() == self.offers.len() {
            return direct;
        }
        let tool = |name: &str, description: String, schema: Value| ToolSpec {
            name: name.into(),
            description,
            schema: schema.to_string(),
        };
        let names = self.connectors().join(", ");
        let search = vec![
            tool(
                FIND,
                format!("Finds tools for a task and says what they need. There are tools from: {names}."),
                json!({"type": "object", "required": ["query"], "properties": {
                    "query": {"type": "string", "description": "A few words, or the exact name of a tool to see its arguments"}}}),
            ),
            tool(
                RUN,
                format!("Runs a tool that {FIND} found."),
                json!({"type": "object", "required": ["name", "arguments"], "properties": {
                    "name": {"type": "string"}, "arguments": {"type": "object"}}}),
            ),
        ];
        direct.into_iter().chain(search).collect()
    }

    /// Changes with the list of `chat_tools`; nothing if there are none.
    pub fn version(&self) -> Option<String> {
        let mut hasher = DefaultHasher::new();
        self.connectors().hash(&mut hasher);
        self.offers.iter().filter(|offer| offer.direct).for_each(|offer| offer.spec.name.hash(&mut hasher));
        (!self.offers.is_empty()).then(|| format!("{:016x}", hasher.finish()))
    }
}

/// Removes the question however the wait ends.
struct Asked<'a>(&'a Hub, String);

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().permissions.open.remove(&self.1);
        self.0.db.changed.send_modify(|count| *count += 1);
    }
}

impl Hub {
    /// Fails if it is neither the web nor a connector of the user.
    pub fn known_tool(&self, who: &Caller, tool: &str) -> Result<(), ApiError> {
        let known = tool == WEB || tool == MEMORY || self.db.connector(&who.user, tool)?.is_some();
        if known { Ok(()) } else { Err(bad_request("this connection no longer exists")) }
    }

    /// A call of one of the `chat_tools`.
    pub async fn call_from_chat(
        self: &Arc<Self>,
        toolbox: &Toolbox,
        turn: (&str, i64),
        name: &str,
        arguments: &str,
        over: watch::Receiver<()>,
    ) -> ToolResult {
        let input: Value = serde_json::from_str(arguments).unwrap_or_default();
        match name {
            FIND => {
                let query = input["query"].as_str().unwrap_or_default();
                let text = command::describe(toolbox, query.trim()).unwrap_or_else(|_| {
                    let found = toolbox.find(query);
                    let names: Vec<_> = found.lines().filter_map(|line| line.split_once(':')).map(|(name, _)| name).collect();
                    // Few enough to say everything at once.
                    let all: Result<Vec<_>> = names.iter().take(6).map(|name| command::describe(toolbox, name)).collect();
                    if names.len() <= 5 { all.map_or(found, |all| all.join("\n\n")) } else { found }
                });
                ToolResult { content: json!([{"type": "text", "text": text}]).to_string(), failed: false }
            }
            RUN => {
                // Models sometimes write the arguments as text.
                let arguments = input["arguments"].as_str().map_or_else(|| input["arguments"].to_string(), Into::into);
                let arguments = if arguments == "null" { "{}" } else { &arguments };
                self.call_tool(toolbox, turn, input["name"].as_str().unwrap_or_default(), arguments, over).await
            }
            name if toolbox.offers.iter().any(|offer| offer.direct && offer.spec.name == name) => {
                self.call_tool(toolbox, turn, name, arguments, over).await
            }
            _ => failure("there is no such tool"),
        }
    }

    /// Runs a tool for an agent, after the user has allowed it where that is needed.
    pub async fn call_tool(
        self: &Arc<Self>,
        toolbox: &Toolbox,
        (session, turn): (&str, i64),
        name: &str,
        arguments: &str,
        mut over: watch::Receiver<()>,
    ) -> ToolResult {
        let Some(offer) = toolbox.offers.iter().find(|offer| offer.spec.name == name) else {
            return failure("there is no such tool");
        };
        let Ok(Value::Object(arguments)) = serde_json::from_str(arguments) else {
            return failure("the arguments must be an object");
        };
        let work = async {
            if matches!(&*offer.source, Source::Machine) && offer.name == git::PUBLISH {
                let who = Caller { key: String::new(), user: offer.owner.clone(), kind: AccessKind::Mcp, device: None };
                // Asked every time, because each push brings something else.
                let ask = async |detail: String| self.question(session, turn, offer, &detail, false).await;
                return match self.publish_for_agent(&who, session, &Value::Object(arguments), ask).await {
                    Ok(text) => ToolResult { content: json!([{"type": "text", "text": text}]).to_string(), failed: false },
                    Err(error) => failure(&format!("{error:#}")),
                };
            }
            if matches!(&*offer.source, Source::Memory) {
                let asks = memory::question(self, session, &offer.name, &Value::Object(arguments.clone()));
                let allowed = match asks {
                    // Each time, because the next note says something else.
                    Ok(Some(text)) => self.question(session, turn, offer, &text, false).await,
                    asks => asks.map(|_| true),
                };
                match allowed {
                    Ok(true) => {}
                    Ok(false) => return failure("the user does not want you to keep this"),
                    Err(error) => return failure(&format!("{error:#}")),
                }
            }
            if matches!(&*offer.source, Source::Server(_))
                && let Err(error) = servers::command(&arguments)
            {
                return failure(&format!("{error:#}"));
            }
            if offer.asks || self.reads_elsewhere(offer, session, &arguments) {
                match self.ask(session, turn, offer, &arguments).await {
                    Ok(true) => {}
                    Ok(false) => return failure("the user did not allow this call"),
                    Err(error) => return failure(&format!("{error:#}")),
                }
            }
            if matches!(&*offer.source, Source::Documents) {
                return match documents::call(self, session, &Value::Object(arguments)) {
                    Ok(blocks) => ToolResult { content: Value::from(blocks).to_string(), failed: false },
                    Err(error) => failure(&format!("{error:#}")),
                };
            }
            let client = match &*offer.source {
                Source::Mcp(stored, client) => match self.connection(stored, client, session).await {
                    Ok(client) => client,
                    Err(error) => return failure(&reason(&error)),
                },
                Source::Plugin(stored, plugin) => {
                    return plugins::call_tool(self, stored, plugin, session, &offer.name, Value::Object(arguments)).await;
                }
                Source::Server(stored) => return servers::call(self, stored, session, &offer.name, &arguments).await,
                own @ (Source::Machine | Source::Planner | Source::Talk | Source::Memory | Source::Documents) => {
                    let arguments = Value::Object(arguments);
                    let result = match own {
                        Source::Planner => tasks::call(self, session, &offer.name, &arguments).await,
                        Source::Talk => talk::call(self, (session, turn), &offer.name, &arguments),
                        Source::Memory => memory::call(self, (session, turn), &offer.name, &arguments),
                        _ => services::call(self, session, &offer.name, &arguments).await,
                    };
                    return match result {
                        Ok(text) => ToolResult { content: json!([{"type": "text", "text": text}]).to_string(), failed: false },
                        Err(error) => failure(&format!("{error:#}")),
                    };
                }
                Source::Hub(who, project) => {
                    let arguments = Value::Object(arguments);
                    return match own::call(self, who, Some(session), project.as_deref(), &offer.name, &arguments).await {
                        Ok(text) => ToolResult { content: json!([{"type": "text", "text": text}]).to_string(), failed: false },
                        Err(error) => failure(&format!("{error:#}")),
                    };
                }
            };
            let params = CallToolRequestParams::new(offer.name.clone()).with_arguments(arguments);
            match timeout(CALL, client.call_tool(params)).await {
                Ok(Ok(result)) => {
                    let blocks = serde_json::to_value(&result.content).ok();
                    let blocks = blocks.as_ref().and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default();
                    let content = bounded(blocks, result.structured_content.as_ref());
                    ToolResult { content: Value::from(content).to_string(), failed: result.is_error == Some(true) }
                }
                Ok(Err(error)) => failure(&format!("{error}")),
                Err(_) => failure("the tool did not answer in time"),
            }
        };
        tokio::select! { result = work => result, _ = over.changed() => failure("this turn is over") }
    }

    /// The connection to a server, made again if the old one is gone.
    async fn connection(
        self: &Arc<Self>,
        stored: &Stored,
        client: &tokio::sync::Mutex<Arc<Client>>,
        session: &str,
    ) -> Result<Arc<Client>> {
        let mut client = client.lock().await;
        if client.is_transport_closed() {
            let link = if self.db.has_machine(session)? { Some(self.machine_now(session).await?) } else { None };
            let (source, _) = connect(self, stored, link.as_ref().map(|link| (link, session))).await?;
            if let Some(Source::Mcp(_, new)) = Arc::into_inner(source) {
                *client = new.into_inner();
            }
        }
        Ok(client.clone())
    }

    /// Whether the hub's own tool would read a session of another project, which the user should know.
    fn reads_elsewhere(&self, offer: &Offer, session: &str, arguments: &serde_json::Map<String, Value>) -> bool {
        let Source::Hub(..) = &*offer.source else { return false };
        let Some(other) = arguments.get("session").and_then(Value::as_str) else { return false };
        let project = |session: &str| self.db.project_of(session).ok();
        offer.ask == AskWhen::Changes && project(other).is_some_and(|other| Some(other) != project(session))
    }

    async fn ask(&self, session: &str, turn: i64, offer: &Offer, arguments: &serde_json::Map<String, Value>) -> Result<bool> {
        let detail = match &*offer.source {
            Source::Planner => tasks::question(self, session, arguments)?,
            // As it is, so that nothing hides between signs for line breaks and quotes.
            Source::Server(_) => servers::command(arguments)?.0.to_owned(),
            _ => serde_json::to_string_pretty(arguments)?,
        };
        self.question(session, turn, offer, &detail, true).await
    }

    /// With `once_is_enough`, the user can allow the tool for the whole session.
    async fn question(&self, session: &str, turn: i64, offer: &Offer, detail: &str, once_is_enough: bool) -> Result<bool> {
        let tool = &offer.spec.name;
        let allowed = (session.to_owned(), offer.connector.clone(), offer.name.clone());
        let id = new_id();
        let (answer, answered) = oneshot::channel();
        {
            let mut state = self.state.lock().unwrap();
            if once_is_enough && state.permissions.allowed.contains(&allowed) {
                return Ok(true);
            }
            let question =
                Question { session: session.into(), owner: offer.owner.clone(), connector: allowed.1, tool: allowed.2, answer };
            state.permissions.open.insert(id.clone(), question);
        }
        let asked = Asked(self, id.clone());
        let detail = cut(detail, DETAIL);
        self.db.append(session, Some(turn), &Entry::Ask { id: id.clone(), tool: tool.clone(), detail })?;
        let allowed = matches!(timeout(ANSWER, answered).await, Ok(Ok(true)));
        drop(asked);
        self.db.append(session, Some(turn), &Entry::Answered { id, allowed })?;
        Ok(allowed)
    }

    /// Only the owner of the connector answers, because the tool works in this name.
    pub fn permit(&self, who: &Caller, session: &str, id: &str, permission: Permission) -> Result<(), ApiError> {
        let mut state = self.state.lock().unwrap();
        let known = state.permissions.open.get(id).is_some_and(|q| q.session == session && q.owner == who.user);
        if !known {
            return Err(bad_request("this question is no longer open"));
        }
        let Some(question) = state.permissions.open.remove(id) else {
            return Err(bad_request("this question is no longer open"));
        };
        if permission == Permission::Session {
            state.permissions.allowed.insert((session.into(), question.connector, question.tool));
        }
        question.answer.send(permission != Permission::No).ok();
        Ok(())
    }

    /// Stores a connector. The secret only stays if the target is the same as before.
    pub fn save_connector(
        &self,
        who: &Caller,
        mut new: Connector,
        mut secret: Option<String>,
        more: &ServerSecrets,
    ) -> Result<String, ApiError> {
        if let Some(project) = &new.project {
            self.may_project(who, project, maisbot_protocol::Role::Owner)?;
        }
        let old = match new.id.as_str() {
            "" => None,
            id => Some(self.db.connector(&who.user, id)?.ok_or_else(|| bad_request("this connection no longer exists"))?),
        };
        let same = old.as_ref().is_some_and(|old| old.connector.target == new.target);
        if let ConnectorTarget::Server(server) = &mut new.target {
            let old = old.as_ref().and_then(|old| match &old.connector.target {
                ConnectorTarget::Server(server) => Some((server, old.secret.as_deref()?)),
                _ => None,
            });
            let prepared = servers::prepare(server, secret.as_deref(), more, old);
            secret = Some(prepared.map_err(|error| bad_request(&format!("{error:#}")))?);
        }
        // A new key replaces the login, and a login only belongs to one address.
        new.login = same
            && secret.as_ref().is_none_or(|text| text.trim().is_empty())
            && old.as_ref().is_some_and(|old| old.connector.login);
        let secret = match secret {
            Some(text) => Some(text.trim().to_owned()).filter(|text| !text.is_empty()),
            None => match old {
                // Otherwise somebody could have the key sent to another place.
                // Whoever changes a plugin can read its key in any case.
                Some(old)
                    if old.secret.is_some()
                        && old.connector.target != new.target
                        && !matches!(
                            (&old.connector.target, &new.target),
                            (ConnectorTarget::Plugin(_), ConnectorTarget::Plugin(_))
                        ) =>
                {
                    return Err(bad_request("enter the key again, because the address has changed"));
                }
                old => old.and_then(|old| old.secret),
            },
        };
        check(&new, secret.as_deref())?;
        new.name = new.name.trim().into();
        if new.id.is_empty() {
            new.id = new_id();
        }
        let id = new.id.clone();
        self.db.set_connector(&Stored { connector: new, user: who.user.clone(), secret })?;
        self.state.lock().unwrap().permissions.forget_connector(&id);
        self.logins.forget(&id);
        Ok(id)
    }

    pub async fn test_connector(self: &Arc<Self>, who: &Caller, id: &str) -> Result<Vec<ToolInfo>, ApiError> {
        let stored = self.db.connector(&who.user, id)?.ok_or_else(|| bad_request("this connection no longer exists"))?;
        let (_client, tools) = connect(self, &stored, None).await.map_err(|error| bad_request(&reason(&error)))?;
        let info = |tool: Tool| ToolInfo {
            asks: asks(stored.connector.ask, &tool),
            description: tool.description.map(|text| cut(&text, 200)).unwrap_or_default(),
            name: tool.name.into_owned(),
        };
        Ok(tools.into_iter().map(info).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{login, start};

    #[test]
    fn tool_names_are_short_and_unique() {
        let mut used = HashSet::new();
        for (tool, name) in [("create issue", "my_git__create_issue"), ("create.issue", "my_git__create_issue_2")] {
            assert_eq!(tool_name("My Git", tool, &used), name);
            used.insert(name.to_owned());
        }
        let long = "ä".repeat(90);
        let name = tool_name(&long, &long, &used);
        assert_eq!(name.len(), NAME);
        used.insert(name);
        assert_eq!(tool_name(&long, &long, &used).len(), NAME);
    }

    #[test]
    fn secrets_become_headers_or_variables() {
        let (name, value) = header("abc").unwrap();
        assert_eq!((name.as_str(), value.to_str().unwrap()), ("authorization", "Bearer abc"));
        let (name, value) = header("X-Api-Key: a: b").unwrap();
        assert_eq!((name.as_str(), value.to_str().unwrap()), ("x-api-key", "a: b"));
        assert!(header("a\nb").is_err());
        assert_eq!(variable("TOKEN=a=b").unwrap(), ("TOKEN", "a=b"));
        assert!(variable("a b=c").is_err() && variable("abc").is_err() && variable("1A=c").is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn questions_belong_to_the_owner_of_the_connector() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let ask = |id: &str| {
            let (answer, answered) = oneshot::channel();
            let question =
                Question { session: "s".into(), owner: who.user.clone(), connector: "c".into(), tool: "write".into(), answer };
            hub.state.lock().unwrap().permissions.open.insert(id.into(), question);
            answered
        };
        let allowed = || hub.state.lock().unwrap().permissions.allowed.len();

        let answered = ask("1");
        let other = Caller { user: "other".into(), key: String::new(), kind: AccessKind::App, device: None };
        assert!(hub.permit(&other, "s", "1", Permission::Session).is_err());
        assert!(hub.permit(&who, "another session", "1", Permission::Session).is_err());
        assert_eq!(allowed(), 0);
        assert!(hub.permit(&who, "s", "1", Permission::Session).is_ok());
        assert!(answered.await.unwrap());
        assert_eq!(allowed(), 1);

        // After a change everything has to be asked again, also what is open right now.
        let answered = ask("2");
        hub.state.lock().unwrap().permissions.forget_connector("other");
        assert_eq!(allowed(), 1);
        hub.state.lock().unwrap().permissions.forget_connector("c");
        assert_eq!(allowed(), 0);
        assert!(answered.await.is_err());
        assert!(hub.permit(&who, "s", "2", Permission::Session).is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn reading_in_other_projects_is_asked() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let mut sessions = Vec::new();
        for name in ["a", "b"] {
            let project = own::call(&hub, &who, None, None, "create_project", &json!({"name": name})).await.unwrap();
            let project = project.rsplit(' ').next().unwrap();
            for title in ["one", "two"] {
                let args = json!({"project": project, "title": title});
                let session = own::call(&hub, &who, None, None, "create_session", &args).await.unwrap();
                sessions.push(session.rsplit(' ').next().unwrap().to_owned());
            }
        }
        let offer = |ask| Offer {
            direct: false,
            label: String::new(),
            spec: ToolSpec { name: "maisbot__read_history".into(), description: String::new(), schema: "{}".into() },
            name: "read_history".into(),
            ask,
            asks: false,
            connector: "c".into(),
            owner: who.user.clone(),
            source: Arc::new(Source::Hub(who.clone(), None)),
        };
        let asks = |ask, other: &str| {
            let Value::Object(arguments) = json!({"session": other}) else { unreachable!() };
            hub.reads_elsewhere(&offer(ask), &sessions[0], &arguments)
        };
        assert!(!asks(AskWhen::Changes, &sessions[1]));
        assert!(asks(AskWhen::Changes, &sessions[2]));
        assert!(!asks(AskWhen::Never, &sessions[2]));
    }

    #[test]
    fn results_stay_small() {
        let text = |size| json!({"type": "text", "text": "x".repeat(size)});
        let picture = json!({"type": "image", "data": "x".repeat(PICTURES), "mimeType": "image/png"});
        let kept = bounded(&[text(RESULT + 5), text(3), picture], None);
        assert!(kept[0]["text"].as_str().unwrap().ends_with("[... 5 more characters]"));
        assert_eq!(kept[1]["text"], "\n[... 3 more characters]");
        assert_eq!(kept[2]["type"], "text");
        assert_eq!(bounded(&[], Some(&json!({"a": 1})))[0]["text"], "{\"a\":1}");
    }
}
