//! Runs Claude Code, Codex and Maisbot's own agent for the hub. All their commands go to the session's VM.
mod check;
mod claude;
mod codex;
mod exec;
mod login;
mod offers;
mod own;
mod show;
mod summary;
mod tools;
mod web;

use std::{collections::HashMap, env, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use maisbot_protocol::{Agent, AgentEvent, FromBridge, Local, LocalHello, Model, REPO_DIR, ToBridge, Turn, VERSION};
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

/// What every agent should know about the machine of the project.
const MACHINE: &str = "Two commands there show you what you build; call them in the shell. `browser` controls a browser for web pages (run \
    `browser help`). The user does not see it, but can open every web server of the machine in a view of their own. \
    `screen run COMMAND` starts a program with windows on a virtual screen, where you look, click and type (run `screen help`).";

/// What every agent is told before its first message.
fn hint(turn: &Turn, offered: bool) -> String {
    let machine = format!(
        "The project is in {REPO_DIR} on a machine of its own. You reach it only through the tools Bash, Read, Write and Edit; \
         their paths and commands refer to that machine. {MACHINE} Folders of the project may hold their own AGENTS.md or CLAUDE.md \
         with rules for the files in them; read these before you change files there."
    );
    let web = (turn.web && offered).then(|| web::HINT.to_owned());
    turn.machine.then_some(machine).into_iter().chain(web).chain(turn.rules.clone()).collect::<Vec<_>>().join("\n\n")
}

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
    let codex = Arc::new(codex::Codex::new(settings.clone()));
    let offers = Offers::new(&settings, Web::new(settings.clone(), codex.clone())?).await?;
    let own = Arc::new(own::Own::new(&settings)?);
    loop {
        if let Err(error) = serve(&settings, &codex, &own, &offers).await {
            tracing::warn!("{error:#}");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
