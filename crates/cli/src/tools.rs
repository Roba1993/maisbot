//! Tools for the agents: MCP servers, plugins and the hub itself.
use anyhow::{Context, Result, bail};
use maisbot_protocol::{AskWhen, Call, Connector, ConnectorTarget, Overview, Reply, Scope, WEB};

use crate::{
    hub::{Hub, find, unexpected},
    live,
    words::{confirm, flag, length, now, option, plain, secret},
};

fn all(hub: &Hub) -> Result<Vec<Connector>> {
    let Reply::Connectors(list) = hub.call(&Call::Connectors)? else { return unexpected() };
    Ok(list)
}

fn get(hub: &Hub, name: &str) -> Result<Connector> {
    find("tool", name, all(hub)?, |tool| vec![tool.id.clone(), tool.name.clone()])
}

/// Switches a tool for everything, or with `--project` or `--session` only there.
fn switch(hub: &Hub, args: &mut Vec<String>, name: &str) -> Result<()> {
    let on = match args[0].as_str() {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    };
    let (project, session) = (option(args, "--project")?, option(args, "--session")?);
    let scope = match (project, session) {
        (None, None) => Scope::Usual,
        (Some(project), None) => Scope::Project(hub.project(&project)?.id),
        (None, Some(session)) => Scope::Session(hub.session(&session)?),
        _ => bail!("either --project or --session"),
    };
    let tool = if name == WEB { WEB.into() } else { get(hub, name)?.id };
    hub.call(&Call::Switch { scope, tool, on }).map(drop)
}

/// What the agents of a session may use.
pub fn list_for(hub: &Hub, session: &str) -> Result<()> {
    let (session, overview) = (hub.session_info(session)?, hub.overview()?);
    let project = overview.projects.iter().find(|project| project.id == session.project).context("the project is gone")?;
    let network = session.network.as_ref();
    for tool in overview.tools.iter().filter(|tool| tool.id == WEB || tool.fits(project, network)) {
        let state = if tool.is_on(project, network, Some(&session.tools)) { "on" } else { "off" };
        let own = if session.tools.contains_key(&tool.id) {
            "  (chosen for the session)"
        } else if project.tools.contains_key(&tool.id) {
            "  (chosen for the project)"
        } else {
            ""
        };
        println!(
            "{:3} {}{}",
            state,
            plain(&tool.name),
            if tool.fits(project, network) { own } else { "  (the internet is restricted)" }
        );
    }
    Ok(())
}

pub fn list(hub: &Hub) -> Result<()> {
    let Overview { projects, tools, .. } = hub.overview()?;
    let web = tools.iter().find(|tool| tool.id == WEB).is_some_and(|tool| tool.on);
    println!("web: searches the web and reads pages{}", if web { "" } else { "  (off)" });
    for tool in all(hub)? {
        let target = match &tool.target {
            ConnectorTarget::Http(address) => format!("http {address}"),
            ConnectorTarget::Command(command) => format!("vm {command}"),
            ConnectorTarget::Hub => "maisbot".into(),
            ConnectorTarget::Plugin(_) => "plugin".into(),
        };
        let place = match &tool.project {
            Some(id) => projects.iter().find(|project| project.id == *id).map_or("?", |project| &project.name),
            None => "all projects",
        };
        let asks = match tool.ask {
            AskWhen::Always => "asks always",
            AskWhen::Changes => "asks before changes",
            AskWhen::Never => "never asks",
        };
        let access = match (tool.login, tool.secret) {
            (true, _) => ", logged in",
            (_, true) => ", with key",
            _ => "",
        };
        println!("{}: {}{}", plain(&tool.name), plain(&target), if tool.enabled { "" } else { "  (off)" });
        println!("  id {}\n  {}, {asks}{access}", tool.id, plain(place));
    }
    Ok(())
}

fn target(kind: &str, value: Option<&str>) -> Result<ConnectorTarget> {
    let value = || value.map(str::to_owned).with_context(|| format!("something is missing after {kind}"));
    Ok(match kind {
        "http" => ConnectorTarget::Http(value()?),
        "vm" => ConnectorTarget::Command(value()?),
        "maisbot" => ConnectorTarget::Hub,
        "plugin" => {
            let file = value()?;
            ConnectorTarget::Plugin(std::fs::read_to_string(&file).with_context(|| format!("cannot read {file}"))?)
        }
        _ => bail!("a tool is one of: http <address>, vm <command>, plugin <file>, maisbot"),
    })
}

/// Applies `--name`, `--project`, `--ask` and the key.
fn options(hub: &Hub, args: &mut Vec<String>, tool: &mut Connector) -> Result<Option<String>> {
    if let Some(name) = option(args, "--name")? {
        tool.name = name;
    }
    if let Some(project) = option(args, "--project")? {
        tool.project = if project == "all" { None } else { Some(hub.project(&project)?.id) };
    }
    if let Some(ask) = option(args, "--ask")? {
        tool.ask = match ask.as_str() {
            "always" => AskWhen::Always,
            "changes" => AskWhen::Changes,
            "never" => AskWhen::Never,
            _ => bail!("--ask is always, changes or never"),
        };
    }
    if flag(args, "--no-key") {
        return Ok(Some(String::new()));
    }
    Ok(if flag(args, "--key") { Some(secret("Key for the tool: ")?) } else { None })
}

fn save(hub: &Hub, connector: Connector, secret: Option<String>) -> Result<String> {
    let Reply::Created(id) = hub.call(&Call::SaveConnector { connector, secret })? else { return unexpected() };
    Ok(id)
}

fn test(hub: &Hub, id: String) -> Result<()> {
    let Reply::Tools(tools) = live::call(hub, Call::TestConnector { id })? else { return unexpected() };
    println!("{} tools", tools.len());
    for tool in tools {
        println!("  {}{}  {}", plain(&tool.name), if tool.asks { " (asks)" } else { "" }, plain(&tool.description));
    }
    Ok(())
}

pub fn run(hub: &Hub, mut args: Vec<String>) -> Result<bool> {
    let yes = flag(&mut args, "--yes");
    let word = args.first().cloned().unwrap_or_default();
    if word == "add" {
        let mut tool = Connector {
            id: String::new(),
            name: String::new(),
            project: None,
            target: ConnectorTarget::Hub,
            ask: AskWhen::Changes,
            enabled: true,
            secret: false,
            login: false,
        };
        let secret = options(hub, &mut args, &mut tool)?;
        let ([_, name, kind] | [_, name, kind, _]) = &args[..] else { return Ok(false) };
        (tool.name, tool.target) = (name.clone(), target(kind, args.get(3).map(String::as_str))?);
        let in_vm = matches!(tool.target, ConnectorTarget::Command(_));
        let id = save(hub, tool, secret)?;
        println!("{id}");
        // Servers in the VM only start with a task.
        return if in_vm { Ok(true) } else { test(hub, id).map(|()| true) };
    }
    if word == "change" {
        let Some(name) = args.get(1).cloned() else { return Ok(false) };
        let mut tool = get(hub, &name)?;
        let secret = options(hub, &mut args, &mut tool)?;
        match &args[2..] {
            [] => {}
            [kind] => tool.target = target(kind, None)?,
            [kind, value] => tool.target = target(kind, Some(value))?,
            _ => return Ok(false),
        }
        return save(hub, tool, secret).map(|_| true);
    }
    if let ("on" | "off" | "usual", Some(name)) = (word.as_str(), args.get(1).cloned()) {
        switch(hub, &mut args, &name)?;
        return Ok(args.len() == 2);
    }
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words[..] {
        ["test", name] => test(hub, get(hub, name)?.id)?,
        ["delete", name] => {
            let tool = get(hub, name)?;
            confirm(&format!("Delete the tool {}?", plain(&tool.name)), yes)?;
            hub.call(&Call::DeleteConnector { id: tool.id })?;
        }
        ["login", name] => {
            let id = get(hub, name)?.id;
            let Reply::Link(link) = live::call(hub, Call::LogInConnector { id: id.clone() })? else { return unexpected() };
            println!("Open this page in a browser and log in there:\n\n  {}\n\nWaiting …", plain(&link));
            live::call(hub, Call::AwaitLogin { id: id.clone() })?;
            test(hub, id)?;
        }
        ["log", name] => {
            let Reply::PluginLog(lines) = hub.call(&Call::PluginLog { id: get(hub, name)?.id })? else { return unexpected() };
            lines.iter().for_each(|line| println!("{} ago: {}", length(now() - line.at), plain(&line.text)));
        }
        ["source", name] => {
            let ConnectorTarget::Plugin(source) = get(hub, name)?.target else { bail!("only plugins have a source") };
            print!("{source}");
        }
        _ => return Ok(false),
    }
    Ok(true)
}
