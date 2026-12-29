//! Runs Claude Code, Codex and Maisbot's own agent for the hub. All their commands go to the session's VM.
mod check;
mod claude;
mod codex;
mod exec;
mod login;
mod offers;
mod own;
mod picture;
mod show;
mod tools;
mod web;

use std::{collections::HashMap, env, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use maisbot_protocol::{Agent, AgentEvent, FromBridge, Local, LocalHello, Model, ToBridge, Turn, VERSION};
use tokio::{net::UnixStream, sync::mpsc, task::JoinSet};

use login::Logins;
use offers::Offers;
use web::Web;

/// Names that Claude Code resolves to the newest model of each kind.
const CLAUDE_MODELS: [&str; 4] = ["opus", "sonnet", "haiku", "fable"];

/// The hub may first ask the user, and then the tool may take long.
pub const TOOL_TIMEOUT: Duration = Duration::from_secs(75 * 60);

#[derive(Clone)]
pub struct Settings {
    socket: PathBuf,
    /// Empty folder in which the agents run.
    work: PathBuf,
    codex_home: PathBuf,
    claude_home: PathBuf,
    /// Chats of the own agent.
    own_home: PathBuf,
    claude: PathBuf,
    codex: PathBuf,
    /// Further variables for the agents, only for the check.
    env: Vec<(&'static str, String)>,
}

pub struct Events {
    turn: i64,
    to: mpsc::UnboundedSender<FromBridge>,
}

impl Events {
    fn send(&self, event: AgentEvent) {
        self.to.send(FromBridge { turn: self.turn, event }).ok();
    }

    fn fail(&self, error: String) {
        if is_thread_lost(&error) {
            self.send(AgentEvent::ThreadLost);
            let error = "the agent no longer has this chat; the next message starts a new one, the files are unchanged";
            self.send(AgentEvent::Failed { error: error.into() });
        } else {
            self.send(AgentEvent::Failed { error });
        }
    }
}

/// Tells an agent without a VM what it is there for.
const ONLY_CHAT: &str = "This is only a chat: there is no machine, so you have no files and cannot run commands. Answer in \
    the chat itself. If a task needs files or commands, say that the user can turn them on in the settings of the project.";

/// What every agent should know about the machine of the project.
const MACHINE: &str = "Its command `browser` controls a browser there (run `browser help`); the user watches the same browser \
    live. Use it to check web pages that you build.";

/// What the agents say when they no longer have a chat.
fn is_thread_lost(error: &str) -> bool {
    error.contains("No conversation found with session ID") || error.contains("no rollout found for thread")
}

fn no_login(agent: Agent) -> String {
    format!("{agent:?} is not logged in; log in under Settings, AIs")
}

async fn run(settings: Settings, codex: Arc<codex::Codex>, own: Arc<own::Own>, offers: Offers, turn: Turn, events: Events) {
    let access = offers.open(&turn);
    let offered = access.as_ref().map(|access| (offers.address.as_str(), access.key.as_str()));
    let result = match turn.agent {
        _ if turn.server.is_some() => own.turn(&turn, &offers, access.as_ref(), &events).await,
        Agent::Claude => claude::turn(&settings, &turn, offered, &events).await,
        Agent::Codex => codex.turn(&turn, offered, &events).await,
    };
    if let Err(error) = result {
        events.fail(format!("{error:#}"));
    }
}

async fn serve(settings: &Settings, codex: &Arc<codex::Codex>, own: &Arc<own::Own>, offers: &Offers) -> Result<()> {
    let stream = UnixStream::connect(&settings.socket).await.context("the hub is not reachable")?;
    let (mut tx, mut rx) = Local::new(stream).split();
    tx.send(&LocalHello::Bridge { version: VERSION }).await?;
    tracing::info!("connected to the hub");
    let (to, mut outgoing) = mpsc::unbounded_channel();
    // Claude Code needs a moment to tell which ones there really are.
    let model = |name: &str| Model { name: name.into(), label: name.into(), shown: true, added: false };
    let claude = CLAUDE_MODELS.map(model).to_vec();
    to.send(FromBridge { turn: 0, event: AgentEvent::Models { agent: Agent::Claude, models: claude, usual: None } }).ok();
    let mut running = HashMap::new();
    // Dropping these at the end stops all turns and logins.
    let mut tasks = JoinSet::new();
    let mut logins = Logins::new(settings.clone(), codex.clone(), to.clone());
    loop {
        tokio::select! {
            Some(message) = outgoing.recv() => tx.send(&message).await?,
            Some(_) = tasks.join_next() => {}
            message = rx.next::<ToBridge>() => match message?.context("the hub closed the connection")? {
                ToBridge::Turn(turn) => {
                    let (id, events) = (turn.id, Events { turn: turn.id, to: to.clone() });
                    let run = run(settings.clone(), codex.clone(), own.clone(), offers.clone(), *turn, events);
                    running.insert(id, tasks.spawn(run));
                    running.retain(|_, task| !task.is_finished());
                }
                ToBridge::Cancel { turn } => {
                    if let Some(task) = running.remove(&turn) {
                        task.abort();
                    }
                }
                ToBridge::LogIn { agent, way } => logins.start(agent, way),
                ToBridge::LoginInput { agent, text } => logins.input(agent, text),
                ToBridge::CancelLogin { agent } => logins.cancel(agent),
                ToBridge::LogOut { agent } => logins.log_out(agent),
            }
        }
    }
}

fn path(name: &str, default: &str) -> PathBuf {
    env::var_os(name).map_or_else(|| default.into(), Into::into)
}

#[tokio::main]
async fn main() -> Result<()> {
    if env::args().nth(1).as_deref() == Some("tools") {
        let result = tools::serve().await;
        // Do not wait for the blocking read of the standard input.
        std::process::exit(result.is_err().into());
    }
    let (claude, codex) = (path("MAISBOT_CLAUDE", "claude"), path("MAISBOT_CODEX", "codex"));
    if env::args().nth(1).as_deref() == Some("check") {
        return check::check(claude, codex).await;
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let home = PathBuf::from(env::var_os("MAISBOT_AGENT_DATA").context("set MAISBOT_AGENT_DATA to the agents' data folder")?);
    let settings = Settings {
        socket: env::var_os("MAISBOT_SOCKET").context("set MAISBOT_SOCKET to the hub's local socket")?.into(),
        work: home.join("work"),
        codex_home: home.join("codex"),
        claude_home: home.join("claude"),
        own_home: home.join("own"),
        claude,
        codex,
        env: Vec::new(),
    };
    std::fs::create_dir_all(&settings.work)?;
    let codex = Arc::new(codex::Codex::new(settings.clone()).await?);
    let offers = Offers::new(&settings, Web::new(settings.clone(), codex.clone())?).await?;
    let own = Arc::new(own::Own::new(&settings)?);
    loop {
        if let Err(error) = serve(&settings, &codex, &own, &offers).await {
            tracing::warn!("{error:#}");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
