//! Runs Claude Code and Codex for the hub. All their commands go to the session's VM.
mod claude;
mod codex;
mod exec;
mod tools;

use std::{collections::HashMap, env, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use robos_protocol::{Agent, AgentEvent, FromBridge, Local, LocalHello, ToBridge, Turn, VERSION};
use tokio::{net::UnixStream, sync::mpsc, task::JoinSet};

#[derive(Clone)]
pub struct Settings {
    socket: PathBuf,
    /// Empty folder in which the agents run.
    work: PathBuf,
    codex_home: PathBuf,
    claude: PathBuf,
    codex: PathBuf,
}

pub struct Events {
    session: String,
    to: mpsc::UnboundedSender<FromBridge>,
}

impl Events {
    fn send(&self, event: AgentEvent) {
        self.to.send(FromBridge { session: self.session.clone(), event }).ok();
    }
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

async fn run(settings: Settings, codex: Arc<codex::Codex>, turn: Turn, events: Events) {
    let result = match turn.agent {
        Agent::Claude => claude::turn(&settings, &turn, &events).await,
        Agent::Codex => codex.turn(&turn, &events).await,
    };
    if let Err(error) = result {
        events.send(AgentEvent::Failed { error: format!("{error:#}") });
    }
}

async fn serve(settings: &Settings, codex: &Arc<codex::Codex>) -> Result<()> {
    let stream = UnixStream::connect(&settings.socket).await.context("the hub is not reachable")?;
    let (mut tx, mut rx) = Local::new(stream).split();
    tx.send(&LocalHello::Bridge { version: VERSION }).await?;
    tracing::info!("connected to the hub");
    let (to, mut outgoing) = mpsc::unbounded_channel();
    let mut running = HashMap::new();
    // Dropping the set at the end stops all turns.
    let mut tasks = JoinSet::new();
    loop {
        tokio::select! {
            Some(message) = outgoing.recv() => tx.send(&message).await?,
            Some(_) = tasks.join_next() => {}
            message = rx.next::<ToBridge>() => match message?.context("the hub closed the connection")? {
                ToBridge::Turn(turn) => {
                    let events = Events { session: turn.session.clone(), to: to.clone() };
                    let session = turn.session.clone();
                    let task = tasks.spawn(run(settings.clone(), codex.clone(), turn, events));
                    running.insert(session, task);
                }
                ToBridge::Cancel { session } => {
                    if let Some(task) = running.remove(&session) {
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
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let home = PathBuf::from(env::var_os("ROBOS_AGENT_DATA").context("set ROBOS_AGENT_DATA to the agents' data folder")?);
    let settings = Settings {
        socket: env::var_os("ROBOS_SOCKET").context("set ROBOS_SOCKET to the hub's local socket")?.into(),
        work: home.join("work"),
        codex_home: home.join("codex"),
        claude: path("ROBOS_CLAUDE", "claude"),
        codex: path("ROBOS_CODEX", "codex"),
    };
    std::fs::create_dir_all(&settings.work)?;
    let codex = Arc::new(codex::Codex::new(settings.clone()).await?);
    loop {
        if let Err(error) = serve(&settings, &codex).await {
            tracing::warn!("{error:#}");
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}
