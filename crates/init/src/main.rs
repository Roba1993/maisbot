//! Starts hub and agent bridge in the container, each as its own user, and restarts them.
use std::{
    fs,
    os::unix::fs::{PermissionsExt, chown},
    path::Path,
    process::ExitStatus,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use tokio::{
    process::Command,
    signal::unix::{SignalKind, signal},
    sync::watch,
    time::{sleep, timeout},
};

// The Dockerfile creates these users.
const HUB: u32 = 7001;
const AGENTS: u32 = 7002;
const PATH: &str = "/usr/local/bin:/usr/bin:/bin";
const SOCKET: &str = "/run/maisbot/hub.sock";

/// Creates a folder that belongs to one user only, or changes an existing one.
fn folder(path: &str, user: u32, group: u32, mode: u32) -> Result<()> {
    let path = Path::new(path);
    fs::create_dir_all(path).with_context(|| format!("cannot create {}", path.display()))?;
    chown(path, Some(user), Some(group))?;
    fs::set_permissions(path, fs::Permissions::from_mode(mode))?;
    Ok(())
}

fn hub() -> Command {
    let mut command = Command::new("/usr/local/bin/maisbot-hub");
    command.uid(HUB).gid(HUB).env_clear().envs([
        ("PATH", PATH),
        ("HOME", "/data/hub"),
        ("MAISBOT_DATA", "/data/hub"),
        ("MAISBOT_SOCKET", SOCKET),
        ("MAISBOT_LISTEN", "0.0.0.0:8470"),
        ("MAISBOT_PREVIEW_LISTEN", "0.0.0.0:8471"),
        ("MAISBOT_WEB", "/usr/local/share/maisbot/web"),
    ]);
    // What the owner of the container may change.
    for name in ["MAISBOT_URL", "MAISBOT_BEHIND_PROXY", "MAISBOT_PREVIEW_PORT", "MAISBOT_MAX_AGENTS"] {
        if let Some(value) = std::env::var_os(name) {
            command.env(name, value);
        }
    }
    command
}

fn agents() -> Command {
    let mut command = Command::new("/usr/local/bin/maisbot-bridge");
    command.uid(AGENTS).gid(AGENTS).env_clear().envs([
        ("PATH", PATH),
        ("HOME", "/data/agents"),
        ("LANG", "C.UTF-8"),
        ("MAISBOT_AGENT_DATA", "/data/agents"),
        ("MAISBOT_SOCKET", SOCKET),
    ]);
    command
}

async fn supervise(name: &str, command: fn() -> Command, mut stop: watch::Receiver<bool>) {
    let mut wait = 1;
    while !*stop.borrow() {
        let started = Instant::now();
        let result: Result<ExitStatus> = async {
            let mut child = command().spawn()?;
            tokio::select! {
                status = child.wait() => return Ok(status?),
                _ = stop.changed() => {}
            }
            // Ask first, so the hub can finish its writes.
            if let Some(id) = child.id() {
                Command::new("/bin/kill").arg(id.to_string()).status().await?;
            }
            match timeout(Duration::from_secs(8), child.wait()).await {
                Ok(status) => Ok(status?),
                Err(_) => {
                    child.kill().await?;
                    Ok(child.wait().await?)
                }
            }
        }
        .await;
        if *stop.borrow() {
            return;
        }
        wait = if started.elapsed() > Duration::from_secs(60) { 1 } else { (wait * 2).min(30) };
        match result {
            Ok(status) => eprintln!("maisbot: {name} ended ({status}), restart in {wait} s"),
            Err(error) => {
                eprintln!("maisbot: {name} could not run ({error:#}), next attempt in {wait} s")
            }
        }
        tokio::select! { () = sleep(Duration::from_secs(wait)) => {}, _ = stop.changed() => {} }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    folder("/data/hub", HUB, HUB, 0o700)?;
    folder("/data/agents", AGENTS, AGENTS, 0o700)?;
    // Files in this folder get its group, so the agents may open the hub's socket.
    folder("/run/maisbot", HUB, AGENTS, 0o2750)?;
    let (stop, stopped) = watch::channel(false);
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    tokio::spawn(async move {
        tokio::select! { _ = term.recv() => {}, _ = interrupt.recv() => {} }
        stop.send(true).ok();
    });
    tokio::join!(supervise("hub", hub, stopped.clone()), supervise("agents", agents, stopped));
    Ok(())
}
