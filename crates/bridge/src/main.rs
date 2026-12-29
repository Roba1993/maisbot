//! Runs Claude Code and Codex for the hub. All their commands go to the session's VM.
mod check;
mod claude;
mod codex;
mod exec;
mod offers;
mod tools;

use std::{collections::HashMap, env, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use robos_protocol::{Agent, AgentEvent, FromBridge, Local, LocalHello, ToBridge, Turn, VERSION};
use tokio::{net::UnixStream, sync::mpsc, task::JoinSet};

use offers::Offers;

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

/// What Claude Code and Codex say when they no longer have a chat.
fn is_thread_lost(error: &str) -> bool {
    error.contains("No conversation found with session ID") || error.contains("no rollout found for thread")
}

fn no_login(agent: Agent) -> String {
    let name = format!("{agent:?}");
    format!("{name} is not logged in on the server; run there: docker compose exec robos robos-login {}", name.to_lowercase())
}

/// First line, at most 160 characters.
fn short(text: &str) -> String {
    let mut lines = text.lines();
    let mut line: String = lines.next().unwrap_or_default().chars().take(160).collect();
    if line.len() < text.trim_end().len() {
        line.push('…');
    }
    line
}

async fn run(settings: Settings, codex: Arc<codex::Codex>, offers: Offers, turn: Turn, events: Events) {
    let access = offers.open(&turn);
    let offered = access.as_ref().map(|access| (offers.address.as_str(), access.key.as_str()));
    let result = match turn.agent {
        Agent::Claude => claude::turn(&settings, &turn, offered, &events).await,
        Agent::Codex => codex.turn(&turn, offered, &events).await,
    };
    if let Err(error) = result {
        events.fail(format!("{error:#}"));
    }
}

async fn serve(settings: &Settings, codex: &Arc<codex::Codex>, offers: &Offers) -> Result<()> {
    let stream = UnixStream::connect(&settings.socket).await.context("the hub is not reachable")?;
    let (mut tx, mut rx) = Local::new(stream).split();
    tx.send(&LocalHello::Bridge { version: VERSION }).await?;
    tracing::info!("connected to the hub");
    let (to, mut outgoing) = mpsc::unbounded_channel();
    let claude = CLAUDE_MODELS.map(Into::into).to_vec();
    to.send(FromBridge { turn: 0, event: AgentEvent::Models { agent: Agent::Claude, models: claude } }).ok();
    let mut running = HashMap::new();
    // Dropping the set at the end stops all turns.
    let mut tasks = JoinSet::new();
    tasks.spawn({
        let (codex, to) = (codex.clone(), to.clone());
        async move {
            match codex.models().await {
                Ok(models) => {
                    to.send(FromBridge { turn: 0, event: AgentEvent::Models { agent: Agent::Codex, models } }).ok();
                }
                Err(error) => tracing::warn!("models of Codex: {error:#}"),
            }
        }
    });
    loop {
        tokio::select! {
            Some(message) = outgoing.recv() => tx.send(&message).await?,
            Some(_) = tasks.join_next() => {}
            message = rx.next::<ToBridge>() => match message?.context("the hub closed the connection")? {
                ToBridge::Turn(turn) => {
                    let (id, events) = (turn.id, Events { turn: turn.id, to: to.clone() });
                    running.insert(id, tasks.spawn(run(settings.clone(), codex.clone(), offers.clone(), turn, events)));
                    running.retain(|_, task| !task.is_finished());
                }
                ToBridge::Cancel { turn } => {
                    if let Some(task) = running.remove(&turn) {
                        task.abort();
                    }
                }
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
    let (claude, codex) = (path("ROBOS_CLAUDE", "claude"), path("ROBOS_CODEX", "codex"));
    if env::args().nth(1).as_deref() == Some("check") {
        return check::check(claude, codex).await;
    }
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let home = PathBuf::from(env::var_os("ROBOS_AGENT_DATA").context("set ROBOS_AGENT_DATA to the agents' data folder")?);
    let settings = Settings {
        socket: env::var_os("ROBOS_SOCKET").context("set ROBOS_SOCKET to the hub's local socket")?.into(),
        work: home.join("work"),
        codex_home: home.join("codex"),
        claude,
        codex,
        env: Vec::new(),
    };
    std::fs::create_dir_all(&settings.work)?;
    let codex = Arc::new(codex::Codex::new(settings.clone()).await?);
    let offers = Offers::new(&settings).await?;
    loop {
        if let Err(error) = serve(&settings, &codex, &offers).await {
            tracing::warn!("{error:#}");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
