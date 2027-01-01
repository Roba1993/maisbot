//! Tools for the agents: MCP servers, plugins and the hub itself.
use anyhow::{Context, Result, bail};
use maisbot_protocol::{
    AskWhen, Call, Connector, ConnectorTarget, Overview, Reply, Scope, SearchWith, Server, ServerCheck, ServerSecrets,
    ServerState, Sudo, WEB, WebSearch,
};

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

fn searcher(search: &WebSearch) -> String {
    match search.with {
        SearchWith::Searxng => {
            let address = search.address.as_deref().map_or("no address yet".into(), plain);
            format!("with SearXNG, {address}{}", if search.secret { ", with key" } else { "" })
        }
        SearchWith::Claude => "with Claude".into(),
        SearchWith::Codex => "with Codex".into(),
    }
}

/// Shows or chooses who searches the web for all AIs.
fn search(hub: &Hub, args: &mut Vec<String>) -> Result<bool> {
    let secret = match (flag(args, "--no-key"), flag(args, "--key")) {
        (true, _) => Some(String::new()),
        (_, true) => Some(secret("Key for SearXNG: ")?),
        _ => None,
    };
    let mut search = hub.overview()?.search.context("only the owner of the server may change this")?;
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    let (with, address) = match words[1..] {
        [] => {
            println!("{}", searcher(&search));
            return Ok(true);
        }
        ["searxng"] => (SearchWith::Searxng, None),
        ["searxng", address] => (SearchWith::Searxng, Some(address.to_owned())),
        ["claude"] => (SearchWith::Claude, None),
        ["codex"] => (SearchWith::Codex, None),
        _ => return Ok(false),
    };
    search.with = with;
    search.address = address.or(search.address);
    if with == SearchWith::Searxng {
        // Nothing is stored before it works.
        let test = Call::TestSearch { search: search.clone(), secret: secret.clone() };
        let Reply::Searched(count) = live::call(hub, test)? else { return unexpected() };
        println!("connected, {count} {} found", if count == 1 { "page" } else { "pages" });
    }
    hub.call(&Call::SaveSearch { search, secret })?;
    Ok(true)
}

pub fn list(hub: &Hub) -> Result<()> {
    let Overview { projects, tools, search, .. } = hub.overview()?;
    let web = tools.iter().find(|tool| tool.id == WEB).is_some_and(|tool| tool.on);
    println!("web: searches the web and reads pages{}", if web { "" } else { "  (off)" });
    if let Some(search) = search {
        println!("  {}", searcher(&search));
    }
    for tool in all(hub)? {
        let target = match &tool.target {
            ConnectorTarget::Http(address) => format!("http {address}"),
            ConnectorTarget::Command(command) => format!("vm {command}"),
            ConnectorTarget::Hub => "maisbot".into(),
            ConnectorTarget::Plugin(_) => "plugin".into(),
            ConnectorTarget::Server(server) => format!("ssh {}", server.address),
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
        "ssh" => ConnectorTarget::Server(Server { address: value()?, ..Default::default() }),
        "maisbot" => ConnectorTarget::Hub,
        "plugin" => {
            let file = value()?;
            ConnectorTarget::Plugin(std::fs::read_to_string(&file).with_context(|| format!("cannot read {file}"))?)
        }
        _ => bail!("a tool is one of: http <address>, vm <command>, ssh <user@host[:port]>, plugin <file>, maisbot"),
    })
}

/// Applies `--name`, `--project`, `--ask` and the key.
fn options(hub: &Hub, args: &mut Vec<String>, tool: &mut Connector, more: &mut ServerSecrets) -> Result<Option<String>> {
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
    if let ConnectorTarget::Server(server) = &mut tool.target {
        return login(args, server, more);
    }
    if flag(args, "--no-key") {
        return Ok(Some(String::new()));
    }
    Ok(if flag(args, "--key") { Some(secret("Key for the tool: ")?) } else { None })
}

/// How the hub logs in to a server, and what it gives to `sudo` there.
fn login(args: &mut Vec<String>, server: &mut Server, more: &mut ServerSecrets) -> Result<Option<String>> {
    let (password, file) = (flag(args, "--password"), option(args, "--key-file")?);
    more.new_key = flag(args, "--new-key");
    if usize::from(password) + usize::from(file.is_some()) + usize::from(more.new_key) > 1 {
        bail!("choose one of --password, --key-file and --new-key");
    }
    let (own, none) = (flag(args, "--sudo"), flag(args, "--no-sudo"));
    if own && none {
        bail!("choose one of --sudo and --no-sudo");
    }
    if password && !server.password && server.sudo == Sudo::None {
        server.sudo = Sudo::Login;
    }
    if password || file.is_some() || more.new_key {
        server.password = password;
    }
    let given = match file {
        Some(file) => Some(std::fs::read_to_string(&file).with_context(|| format!("cannot read {file}"))?),
        None if password => Some(secret("Password on the server: ")?),
        None => None,
    };
    if own {
        (server.sudo, more.sudo) = (Sudo::Own, Some(secret("Password for sudo: ")?));
    } else if none {
        server.sudo = Sudo::None;
    }
    Ok(given)
}

/// A server keeps how the hub logs in and its confirmed key. The hub forgets the key if the address is another one.
fn keep_login(old: &ConnectorTarget, new: &mut ConnectorTarget) {
    if let (ConnectorTarget::Server(old), ConnectorTarget::Server(new)) = (old, new) {
        (new.known, new.password, new.sudo) = (old.known.clone(), old.password, old.sudo);
    }
}

fn save(hub: &Hub, connector: Connector, secret: Option<String>, server: ServerSecrets) -> Result<String> {
    let Reply::Created(id) = hub.call(&Call::SaveConnector { connector, secret, server })? else { return unexpected() };
    Ok(id)
}

/// Asks for the passphrase of a key if it has one.
fn save_open(hub: &Hub, connector: Connector, key: Option<String>, mut more: ServerSecrets) -> Result<String> {
    match save(hub, connector.clone(), key.clone(), more.clone()) {
        Err(error) if error.to_string().contains("the key has a passphrase") => {
            more.passphrase = Some(secret("Passphrase of the key: ")?);
            save(hub, connector, key, more)
        }
        result => result,
    }
}

/// Connects to a server, and lets the user confirm its key the first time.
fn test_server(hub: &Hub, mut connector: Connector, yes: bool) -> Result<()> {
    let check = |id: &str| -> Result<ServerCheck> {
        let Reply::Server(check) = live::call(hub, Call::CheckServer { id: id.into() })? else { return unexpected() };
        Ok(check)
    };
    let ConnectorTarget::Server(server) = &mut connector.target else { bail!("this is no server") };
    let (invitation, user) = (server.invitation(), server.parts().map_or("", |(user, ..)| user).to_owned());
    let password = server.password;
    let mut found = check(&connector.id)?;
    if matches!(found.state, ServerState::New | ServerState::Changed) {
        if found.state == ServerState::Changed {
            println!("The server has another key than before. Either it was set up anew, or this is another computer.");
        }
        println!("The fingerprint of the server is {}", plain(&found.print));
        // A key that has changed is never accepted without looking.
        confirm("Is this your server?", yes && found.state == ServerState::New)?;
        server.known = Some(found.shown);
        let id = save(hub, connector, None, ServerSecrets::default())?;
        found = check(&id)?;
    }
    match found.state {
        ServerState::Ready => println!("connected"),
        _ if password => println!("The server does not accept the user or the password."),
        _ => println!(
            "The server does not accept Maisbot yet. Run this there as {}, then test again:\n\n  {invitation}",
            plain(&user)
        ),
    }
    Ok(())
}

fn test(hub: &Hub, id: String, yes: bool) -> Result<()> {
    if let Some(connector) = all(hub)?.into_iter().find(|tool| tool.id == id && matches!(tool.target, ConnectorTarget::Server(_)))
    {
        return test_server(hub, connector, yes);
    }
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
        // The options of a server depend on what it is.
        if args.get(2).is_some_and(|kind| kind == "ssh") {
            tool.target = ConnectorTarget::Server(Server::default());
        }
        let mut more = ServerSecrets::default();
        let secret = options(hub, &mut args, &mut tool, &mut more)?;
        let ([_, name, kind] | [_, name, kind, _]) = &args[..] else { return Ok(false) };
        let old = std::mem::replace(&mut tool.target, target(kind, args.get(3).map(String::as_str))?);
        tool.name.clone_from(name);
        keep_login(&old, &mut tool.target);
        if matches!(tool.target, ConnectorTarget::Server(_)) && tool.ask == AskWhen::Changes {
            tool.ask = AskWhen::Always;
        }
        if matches!(&tool.target, ConnectorTarget::Server(server) if !server.password) && secret.is_none() {
            more.new_key = true;
        }
        let in_vm = matches!(tool.target, ConnectorTarget::Command(_));
        let id = save_open(hub, tool, secret, more)?;
        println!("{id}");
        // Servers in the VM only start with a task.
        return if in_vm { Ok(true) } else { test(hub, id, yes).map(|()| true) };
    }
    if word == "search" {
        return search(hub, &mut args);
    }
    if word == "change" {
        let Some(name) = args.get(1).cloned() else { return Ok(false) };
        let mut tool = get(hub, &name)?;
        let mut more = ServerSecrets::default();
        let secret = options(hub, &mut args, &mut tool, &mut more)?;
        match &args[2..] {
            [] => {}
            [kind] => tool.target = target(kind, None)?,
            [kind, value] => {
                let old = std::mem::replace(&mut tool.target, target(kind, Some(value))?);
                keep_login(&old, &mut tool.target);
            }
            _ => return Ok(false),
        }
        return save_open(hub, tool, secret, more).map(|_| true);
    }
    if let ("on" | "off" | "usual", Some(name)) = (word.as_str(), args.get(1).cloned()) {
        switch(hub, &mut args, &name)?;
        return Ok(args.len() == 2);
    }
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words[..] {
        ["test", name] => test(hub, get(hub, name)?.id, yes)?,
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
            test(hub, id, yes)?;
        }
        ["log", name] => {
            let tool = get(hub, name)?;
            if matches!(tool.target, ConnectorTarget::Server(_)) {
                let Reply::ServerLog(runs) = hub.call(&Call::ServerLog { id: tool.id })? else { return unexpected() };
                for run in runs {
                    let code = run.code.map_or("end unknown".into(), |code| format!("exit code {code}"));
                    let session = run.session.unwrap_or_else(|| "deleted".into());
                    println!("{} ago, {code}, {}: {}", length(now() - run.at), plain(&session), plain(&run.command));
                }
                return Ok(true);
            }
            let Reply::PluginLog(lines) = hub.call(&Call::PluginLog { id: tool.id })? else { return unexpected() };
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
