//! Programs in a VM that go on running, for example servers. `maisbot-service` in the VM looks after them; the hub only
//! remembers which are wanted, so they come back with the VM.
use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use maisbot_protocol::{ExecSpec, REPO_DIR, Service, Services};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::{Hub, own::OwnTool, runner_link::Link};

const PROGRAM: &str = "maisbot-service";
/// Stopping takes up to seven seconds, and a start stops first.
const ANSWER: Duration = Duration::from_secs(20);
const SIZE: usize = 4 * 1024 * 1024;
/// Characters of the output that are shown.
const LOG: usize = 60_000;
/// The same for agents, which pay for every word.
const SHORT_LOG: usize = 6_000;
const COMMAND: usize = 10_000;
/// How long a VM may take to start when a device is back.
const START: Duration = Duration::from_secs(120);

/// A service as the hub remembers it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Known {
    pub name: String,
    pub folder: String,
    pub command: String,
    pub wanted: bool,
}

async fn run<T: DeserializeOwned>(link: &Arc<Link>, session: &str, args: &[&str], input: &[u8]) -> Result<T> {
    let spec = ExecSpec::new([PROGRAM].iter().chain(args).copied());
    let work = async { link.open(session, spec).await?.collect(input, SIZE).await };
    let result = timeout(ANSWER, work).await.context("the VM does not answer")??;
    if result.code != 0 {
        bail!("{}", String::from_utf8_lossy(&result.stderr).trim());
    }
    serde_json::from_slice(&result.stdout).context("unreadable answer of the VM")
}

/// Starts what ran before the VM stopped. Nobody waits for it.
pub fn wake(link: &Arc<Link>, session: &str, known: Vec<Known>) {
    let wanted: Vec<_> = known.iter().filter(|one| one.wanted).map(|one| (&one.name, &one.folder, &one.command)).collect();
    if wanted.is_empty() {
        return;
    }
    let (line, count) = (format!("{}\n", json!(wanted)), wanted.len() as u32);
    let (link, session) = (link.clone(), session.to_owned());
    tokio::spawn(async move {
        let spec = ExecSpec::new([PROGRAM, "wake"]);
        let work = async { link.open(&session, spec).await?.collect(line.as_bytes(), SIZE).await };
        match timeout(ANSWER * count, work).await {
            Ok(Ok(result)) if result.code == 0 => {}
            Ok(Ok(result)) => tracing::warn!(session, "services: {}", String::from_utf8_lossy(&result.stderr).trim()),
            Ok(Err(error)) => tracing::warn!(session, "services: {error:#}"),
            Err(_) => tracing::warn!(session, "the services did not start in time"),
        }
    });
}

/// Starts the VMs with services of a device that is back.
pub async fn return_all(hub: &Hub, link: &Link) -> Result<()> {
    // More would only push each other out.
    for session in hub.db.with_services(&link.id)?.iter().take(link.max_vms as usize) {
        if !matches!(timeout(START, hub.machine(session, false)).await, Ok(Ok(_))) {
            tracing::warn!(session, "the VM with services did not start");
        }
    }
    Ok(())
}

/// All services of the session. Does not start the VM.
pub async fn list(hub: &Hub, session: &str) -> Result<Services> {
    let known = hub.db.services(session)?;
    let found = match hub.running_machine(session)? {
        // It fails if the VM has just made room for another one.
        Some(link) => run(&link, session, &["list"], &[]).await.inspect_err(|error| tracing::debug!(session, "{error:#}")).ok(),
        None => None,
    };
    let machine = found.is_some();
    let mut all: Vec<Service> = found.unwrap_or_default();
    for one in known {
        if !all.iter().any(|service| service.name == one.name) {
            all.push(Service { name: one.name, command: one.command, folder: one.folder, stopped: true, ..Default::default() });
        }
    }
    all.sort_by_key(|service| (service.name.starts_with('#'), service.name.to_lowercase()));
    Ok(Services { machine, all })
}

pub async fn start(hub: &Hub, session: &str, name: &str, command: &str, folder: Option<&str>) -> Result<()> {
    let (name, command) = (name.trim(), command.trim());
    let fine = |c: char| c.is_alphanumeric() || matches!(c, '_' | ' ' | '.' | '-');
    if !name.starts_with(char::is_alphanumeric) || name.chars().count() > 40 || !name.chars().all(fine) {
        bail!("the name of a service has up to 40 letters, digits, spaces, dots and dashes");
    }
    if command.is_empty() || command.len() > COMMAND {
        bail!("the command is empty or too long");
    }
    let folder = match folder.map(str::trim).filter(|folder| !folder.is_empty()) {
        None => REPO_DIR.into(),
        Some(folder) if folder.starts_with('/') => folder.into(),
        Some(folder) => format!("{REPO_DIR}/{folder}"),
    };
    let link = hub.machine_now(session).await?;
    let known = Known { name: name.into(), folder, command: command.into(), wanted: true };
    run::<Value>(&link, session, &["start", name, &known.folder, command], &[]).await?;
    hub.db.set_service(session, &known)
}

/// `name` can also be `#` with the number of a process that is no service. With `forget` it leaves the list too.
pub async fn stop(hub: &Hub, session: &str, name: &str, forget: bool) -> Result<()> {
    // First, so it does not come back whatever happens next.
    hub.db.end_service(session, name, forget)?;
    if let Some(link) = hub.running_machine(session)? {
        run::<Value>(&link, session, &[if forget { "forget" } else { "stop" }, name], &[]).await?;
    }
    Ok(())
}

pub async fn log(hub: &Hub, session: &str, name: &str) -> Result<String> {
    read_log(hub, session, name, LOG).await
}

async fn read_log(hub: &Hub, session: &str, name: &str, size: usize) -> Result<String> {
    let Some(link) = hub.running_machine(session)? else { return Ok(String::new()) };
    run(&link, session, &["log", name, &size.to_string()], &[]).await
}

pub fn tools() -> Vec<OwnTool> {
    let text = |hint: &str| json!({"type": "string", "description": hint});
    let tool = |name, reads, description, required: &[&str], properties: Value| {
        let schema = json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false});
        OwnTool { name, description, schema, reads }
    };
    vec![
        tool(
            "start_service",
            false,
            "Starts a program that goes on running after your turn, for example a server. The user sees it, and it comes back \
             with the machine. A service with the same name is replaced.",
            &["name", "command"],
            json!({"name": text("Short name"), "command": text("Command for bash that stays in the foreground"),
                "folder": text("Where it starts; otherwise the project's folder")}),
        ),
        tool("services", true, "Lists services and other servers on the machine with their state and ports.", &[], json!({})),
        tool(
            "service_output",
            true,
            "Shows the end of what a service printed.",
            &["name"],
            json!({"name": text("Name of the service")}),
        ),
        tool("stop_service", false, "Stops a service.", &["name"], json!({"name": text("Name from the list")})),
    ]
}

fn line(service: &Service) -> String {
    let ports: Vec<_> = service.ports.iter().map(u16::to_string).collect();
    let state = match service {
        Service { runs: true, .. } if ports.is_empty() => "runs, no port".into(),
        Service { runs: true, .. } => format!("runs on port {}", ports.join(", ")),
        Service { stopped: true, .. } => "stopped".into(),
        Service { code: Some(code), .. } => format!("ended by itself with code {code}"),
        _ => "ended".into(),
    };
    format!("{}: {state}; {}", service.name, service.command)
}

/// Runs one of the `tools` for the agent of the session.
pub async fn call(hub: &Hub, session: &str, tool: &str, args: &Value) -> Result<String> {
    let name = || args["name"].as_str().context("name is missing");
    match tool {
        "services" => {
            let lines: Vec<_> = list(hub, session).await?.all.iter().map(line).collect();
            Ok(if lines.is_empty() { "nothing runs".into() } else { lines.join("\n") })
        }
        "start_service" => {
            let (name, command) = (name()?, args["command"].as_str().context("command is missing")?);
            start(hub, session, name, command, args["folder"].as_str()).await?;
            let all = list(hub, session).await?.all;
            let state = all.iter().find(|service| service.name == name.trim()).map(line).unwrap_or_default();
            let output = read_log(hub, session, name.trim(), 2_000).await?;
            Ok(format!("{state}\n{output}").trim().into())
        }
        "service_output" => {
            let output = read_log(hub, session, name()?, SHORT_LOG).await?;
            Ok(if output.is_empty() { "(nothing)".into() } else { output })
        }
        "stop_service" => stop(hub, session, name()?, false).await.map(|()| "stopped".into()),
        _ => bail!("there is no such tool"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_read_the_state() {
        let service = Service { name: "Web".into(), command: "serve".into(), ..Default::default() };
        assert_eq!(line(&Service { runs: true, ports: vec![80, 81], ..service.clone() }), "Web: runs on port 80, 81; serve");
        assert_eq!(line(&Service { code: Some(1), ..service.clone() }), "Web: ended by itself with code 1; serve");
        assert_eq!(line(&Service { stopped: true, ..service }), "Web: stopped; serve");
    }
}
