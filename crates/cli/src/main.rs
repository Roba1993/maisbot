//! Command line for the hub. It can do what the interface can do, except for speaking and listening.
use std::{
    env,
    io::{BufRead, BufReader, IsTerminal, Read, Write, stdin, stdout},
    process::exit,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use maisbot_pair::{Login, pair};
use maisbot_protocol::{
    AccessKind, Call, DeviceLoad, Entry, ExecResult, ExecSpec, FolderPlace, FolderPlan, InVm, Internet, Load, NewProject,
    NewSession, Overview, PairRequest, Permission, ProjectInfo, Record, Reply, Size, TurnRequest, TurnStarted, title_of,
};

use crate::{
    hub::{Hub, unexpected},
    words::{ask, confirm, flag, length, line, now, plain, size},
};

mod access;
mod ais;
mod hub;
mod live;
mod tools;
mod words;

const HELP: &str = "maisbot login <address>                             connect this program to a hub
maisbot logout                                      give the key back
maisbot status                                      devices, AIs, limits and what is going on
maisbot load                                        what devices and VMs use
maisbot usage [days]                                tokens by project and AI, usually of 30 days

Projects
maisbot projects                                    list them
maisbot project new <name> [<device> <folder>]      create one, if wanted from a folder of a device
maisbot project new <name> --chat                   create one without files and VMs, which needs no device
maisbot project rename <project> <name>
maisbot project internet <project> all|none|<names> where its new VMs may connect to, such as example.com
maisbot project local <project> on|off              whether its new VMs reach the network of their device
maisbot project files <project> on|off              whether it has VMs with files, or only chats
maisbot project size <project> <size>               what its VMs may use: default, or for example cpus=4 memory=8 disk=30,
                                                  the last two in GB; the device chooses what is missing
maisbot project delete <project>                    with all its VMs and chats
maisbot folders <device> [folder]                   list folders that the device allows
maisbot scan <device> <folder>                      show what a project from this folder would copy

VMs and their chats
maisbot vms                                         list them
maisbot new <project> <vm> [device]                 create one, if wanted on a certain device
maisbot chat <AI> [--model M] <text>                start a chat that belongs to no project
maisbot rename <vm> <name>
maisbot start <vm>                                  start it without a task
maisbot halt <vm>                                   stop it with everything in it. Its files stay
maisbot size <vm> <size>|project                    like that of a project, or the same as in the project
maisbot internet <vm> all|none|<names>|project      where it may connect to, or the same as in the project
maisbot move <vm> <device>                          give it a VM on another device. Its files come along, except for
                                                  ignored ones
maisbot delete <vm>                                 delete its history, files and VM for good
maisbot turn <vm> <AI> [--model M] <text>           give an AI a task and watch it
maisbot log <vm> [--follow]                         show the history, and what else happens
maisbot answer <vm> once|session|no                 answer the agent's question whether it may use a tool
maisbot stop <vm>                                   stop the current and all waiting tasks
maisbot diff <vm> [from] [to]                       show changes, if wanted between two numbered states
maisbot files <vm>                                  list the files
maisbot file <vm> <path>                            show a file
maisbot apply <vm> [--write]                        show what would change in the project's folder, or change it
maisbot undo <vm>                                   take back the last change of the folder

Inside a VM
maisbot console <vm>                                open a shell
maisbot exec <vm> <command> [arguments]             run a single command
maisbot preview <vm> [<port>]                       open the web server of the VM through the hub; a port if there are several
maisbot ports <vm>                                  ports of the VM with a web server
maisbot screen <vm> [steps]                         use its screen for programs with windows. Steps: open <command>, stop,
                                                  click <x> <y>, type <text>, key <name>, scroll <pixels>,
                                                  picture <file>; the screen has 1000 x 1000 pixels
maisbot latency <vm>                                measure hub to VM and back

AIs
maisbot ais                                         list them with logins, limits and models
maisbot ai login <AI> [--console|--key]             log in with a subscription, or to pay by use
maisbot ai logout|cancel <AI>                       log out, or give up a login that has started
maisbot ai add <name> <address> [--context N|auto] [--key]
                                                  add a server with an OpenAI interface, such as Ollama
maisbot ai change <AI> [--name N] [--address A] [--context N|auto] [--key|--no-key]
maisbot ai models <AI>                              ask an own server for its models again
maisbot ai show|hide <AI> <model>                   whether a model is offered for tasks
maisbot ai standard <AI> [model]                    the model for tasks without one
maisbot ai on|off|delete <AI>

Tools for the agents
maisbot tools [<vm>]                                list them, or what the agents of a VM may use
maisbot tool add <name> http <address>|vm <command>|ssh <user@host[:port]>|plugin <file>|maisbot [options]
maisbot tool change <tool> [http <address>|vm <command>|ssh <user@host[:port]>|plugin <file>] [options]
                                                  options: --name N, --project P|all, --ask always|changes|never,
                                                  --key, --no-key
                                                  of a server: --password, --key-file F or --new-key to log in,
                                                  --sudo (a password of its own for root), --no-sudo
maisbot tool login <tool>                           log in at an MCP server
maisbot tool on|off|usual <tool>|web [--project P|--session S]
                                                  switch it everywhere, or only there; usual: no difference there
maisbot tool test|log|source|delete <tool>
maisbot tool search [searxng [<address>]|claude|codex] [--key|--no-key]
                                                  who searches the web for all AIs; the key is a token, name:password
                                                  or a header as Name: value

Access
maisbot access                                      who is logged in, passkeys and last events
maisbot allow <code>                                connect the device or program that shows this code
maisbot block <login>                               take the key of a device, browser or program away
maisbot new-key <name>                              create a key for a program that uses Maisbot as a tool
maisbot remove-passkey <passkey>
maisbot new-recovery                                replace the recovery codes

Things are named by their id or name, VMs also as project/vm. A task goes on if this program ends.
--yes answers questions before something is deleted. --key asks for a key, or reads it from the input.
Changes that need your passkey show a page to open in a browser. The key of this program is kept in
~/.maisbot/cli.json; MAISBOT_LOGIN names another file.";

fn show_plan(plan: &FolderPlan) {
    for file in &plan.files {
        println!("{:9} {}", format!("{:?}", file.state).to_lowercase(), file.path);
    }
    println!("{}", if plan.written { "written" } else { "nothing was written" });
}

/// Files go to other programs as they are, but cannot control the terminal.
fn write_out(data: &[u8]) -> Result<()> {
    let mut out = stdout().lock();
    if out.is_terminal() {
        return Ok(out.write_all(plain(&String::from_utf8_lossy(data)).as_bytes())?);
    }
    Ok(out.write_all(data)?)
}

fn show(result: ExecResult) -> Result<()> {
    std::io::stdout().write_all(&result.stdout)?;
    std::io::stderr().write_all(&result.stderr)?;
    if result.code != 0 {
        exit(result.code);
    }
    Ok(())
}

fn print(record: &Record) {
    match &record.entry {
        Entry::User { ai, text, pictures, documents, .. } => {
            let pictures = "[picture] ".repeat(pictures.len());
            let documents: String = documents.iter().map(|document| format!("[{}] ", plain(&document.name))).collect();
            println!("[{}] to {}: {pictures}{documents}{}\n", record.seq, plain(ai), plain(text))
        }
        Entry::Text { text } => println!("{}\n", plain(text)),
        Entry::Tool { name, detail, .. } => println!("  > {} {}", plain(name), plain(detail)),
        Entry::Output { text, failed: true, .. } => println!("  ! {}", plain(text)),
        Entry::Output { .. } => {}
        Entry::Waiting { reason } => println!("[waiting] {}", plain(reason)),
        Entry::Saved { number, files, .. } => println!("[saved] state {number}, {files} files changed"),
        Entry::Ask { tool, detail, .. } => {
            println!("[question] may the agent use {}?\n{}", plain(tool), plain(detail));
        }
        Entry::Answered { allowed, .. } => println!("[{}]", if *allowed { "allowed" } else { "not allowed" }),
        Entry::Question { text, options, plan } => {
            println!("[{}] {}", if *plan { "plan" } else { "question" }, plain(text));
            options.iter().for_each(|option| println!("  - {}", plain(option)));
            println!("Answer with a message.\n");
        }
        Entry::Steps { steps, current } => match steps.get(current - 1) {
            Some(step) => println!("[step {current} of {}] {}", steps.len(), plain(step)),
            None => println!("[all {} steps done]", steps.len()),
        },
        Entry::Memory { text: Some(text), .. } => println!("[remembers: {text}]"),
        Entry::Memory { old, .. } => println!("[forgets: {}]", old.as_deref().unwrap_or_default()),
        Entry::Summary { text, .. } => println!("[summary of the older part, for the AI]\n{}\n", plain(text)),
        Entry::Back { .. } => println!("[went back to an earlier message]"),
        Entry::Note { text } => println!("[note] {}", plain(text)),
        Entry::Done { usage, .. } => println!("[done] {} tokens in, {} out", usage.input, usage.output),
        Entry::Failed { error } => println!("[failed] {}", plain(error)),
        Entry::Stopped => println!("[stopped]"),
        Entry::Interrupted => println!("[interrupted] the hub or the agents were restarted; send a message to go on"),
    }
}

/// The question that still waits for an answer.
fn open_question(records: &[Record]) -> Option<&str> {
    records.iter().fold(None, |open, record| match &record.entry {
        Entry::Ask { id, .. } => Some(id.as_str()),
        Entry::Answered { .. } => None,
        end if end.is_end() => None,
        _ => open,
    })
}

fn permission(word: &str) -> Result<Permission> {
    Ok(match word {
        "o" | "once" | "y" | "yes" => Permission::Once,
        "s" | "session" => Permission::Session,
        "n" | "no" => Permission::No,
        _ => bail!("the answer is once, session or no"),
    })
}

/// Lets the user answer right here, if there is one.
fn answer(hub: &Hub, session: &str, id: &str) -> Result<()> {
    if !stdin().is_terminal() {
        println!("Answer with: maisbot answer {session} once|session|no");
        return Ok(());
    }
    let permission = loop {
        match permission(&ask("Allow it once, for the whole session, or not? [o/s/n] ")?.to_lowercase()) {
            Ok(permission) => break permission,
            Err(error) => eprintln!("{error}"),
        }
    };
    // Somebody may have answered elsewhere meanwhile, or the task has ended.
    if let Err(error) = hub.call(&Call::Permit { session: session.into(), id: id.into(), permission }) {
        eprintln!("{error}");
    }
    Ok(())
}

/// Prints what comes after `after`, until `done` says so. Finds its place again if the hub restarts.
fn follow(hub: &Hub, session: &str, mut after: i64, done: impl Fn(&Record) -> bool) -> Result<Entry> {
    let mut failures = 0;
    loop {
        if let Ok(events) = hub.send(&format!("/api/events/{session}?follow=true&after={after}"), None) {
            failures = 0;
            for line in BufReader::new(events).lines() {
                let Ok(line) = line else { break };
                if line.is_empty() {
                    continue;
                }
                let Ok(record) = serde_json::from_str::<Record>(&line) else { break };
                after = record.seq;
                print(&record);
                if done(&record) {
                    return Ok(record.entry);
                }
                if let Entry::Ask { id, .. } = &record.entry {
                    answer(hub, session, id)?;
                }
            }
        }
        failures += 1;
        if failures > 30 {
            bail!("the hub is gone; the task may still run, see: maisbot log {session}");
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// The model, if one is given, and the text.
fn task(rest: &[String]) -> Result<(Option<String>, String)> {
    let (model, words) = match rest {
        [flag, model, words @ ..] if flag == "--model" => (Some(model.clone()), words),
        words => (None, words),
    };
    if words.is_empty() {
        bail!("the task is missing");
    }
    Ok((model, words.join(" ")))
}

fn chat(hub: &Hub, ai: &str, rest: &[String]) -> Result<()> {
    let title = title_of(&task(rest)?.1);
    let new = NewSession { project: None, title: title.clone(), device: None, tools: Default::default() };
    let Reply::Created(session) = hub.call(&Call::CreateSession(new))? else { return unexpected() };
    println!("{}\n  id {session}\n", plain(&title));
    turn(hub, &session, ai, rest)
}

fn turn(hub: &Hub, session: &str, ai: &str, rest: &[String]) -> Result<()> {
    let (model, prompt) = task(rest)?;
    let request = TurnRequest { session: session.into(), ai: ai.into(), model, prompt, ..Default::default() };
    let answer = hub.send("/api/turn", Some(("application/json", serde_json::to_vec(&request)?)))?;
    let started: TurnStarted = serde_json::from_reader(answer)?;
    let end = follow(hub, session, started.seq, |record| record.turn == Some(started.turn) && record.entry.is_end())?;
    if !matches!(end, Entry::Done { .. }) {
        exit(1);
    }
    Ok(())
}

fn history(hub: &Hub, session: &str) -> Result<Vec<Record>> {
    let lines = BufReader::new(hub.send(&format!("/api/events/{session}"), None)?).lines();
    lines.map(|line| Ok(serde_json::from_str(&line?)?)).collect()
}

fn status(hub: &Hub) -> Result<()> {
    let Overview { projects, sessions, devices, agents, ais, limits, .. } = hub.overview()?;
    println!("Devices");
    for device in &devices {
        let state = match device.max_vms.filter(|_| device.online) {
            Some(count) => format!("connected, up to {count} VMs"),
            None => "not connected".into(),
        };
        println!("  {}: {state}", plain(&device.name));
    }
    println!("AIs{}", if agents { "" } else { " (the agents are not ready)" });
    for ai in &ais {
        println!("  {}: {}", plain(&ai.name), ais::state(ai));
        ais::limits(&limits, &ai.id).iter().for_each(|limit| println!("    {limit}"));
    }
    println!("VMs and chats: {} in {} projects", sessions.len(), projects.len());
    for session in sessions.iter().filter(|session| session.working || session.asks || session.waiting > 0) {
        println!("  {}: {}", plain(&session.title), doing(session.asks, session.working, session.waiting));
    }
    Ok(())
}

fn doing(asks: bool, working: bool, waiting: i64) -> String {
    let now = match (asks, working) {
        (true, _) => "waits for your answer",
        (_, true) => "working",
        _ => "idle",
    };
    if waiting > 0 { format!("{now}, {waiting} tasks wait") } else { now.into() }
}

fn sessions(hub: &Hub) -> Result<()> {
    let Overview { projects, sessions, .. } = hub.overview()?;
    for project in &projects {
        for session in sessions.iter().filter(|session| session.project == project.id) {
            let state = doing(session.asks, session.working, session.waiting);
            let saved = session.saved.map_or("no files".into(), |number| format!("state {number}"));
            let device = session.device.as_deref().unwrap_or("no device");
            let failed = if session.failed { "last task failed" } else { "" };
            println!("{}/{}: {}", plain(&project.name), plain(&session.title), line([&state, failed, &saved, device]));
            println!("  id {}", session.id);
        }
    }
    Ok(())
}

fn projects(hub: &Hub) -> Result<()> {
    for project in hub.overview()?.projects {
        let folder = project.folder.map_or(String::new(), |folder| format!("folder {}", folder.path));
        let internet = match &project.network.internet {
            Internet::All => "internet".into(),
            Internet::None => "no internet".into(),
            Internet::Only(hosts) => format!("only {}", hosts.join(" ")),
        };
        let role = format!("{:?}", project.role).to_lowercase();
        let local = if project.network.local { "local network" } else { "" };
        let parts = if project.machine { [&*role, &folder, &internet, local] } else { [&*role, "only chats", "", ""] };
        println!("{}: {}\n  id {}", plain(&project.name), line(parts), project.id);
    }
    Ok(())
}

fn internet_of(hosts: &[&str]) -> Internet {
    match hosts {
        ["all"] => Internet::All,
        ["none"] => Internet::None,
        hosts => Internet::only(&hosts.join(" ")),
    }
}

/// Reads `default` or for example `cpus=4 memory=8`.
fn size_of(words: &[&str]) -> Result<Size> {
    let mut size = Size::default();
    for word in words.iter().filter(|word| !matches!(**word, "default" | "auto")) {
        let (name, value) = word.split_once('=').context("write default, or for example cpus=4 memory=8 disk=30")?;
        let value = Some(value.parse().context("write whole numbers")?);
        match name {
            "cpus" => size.cpus = value,
            "memory" => size.memory = value,
            "disk" => size.disk = value,
            _ => bail!("there are cpus, memory and disk"),
        }
    }
    Ok(size)
}

fn change_project(hub: &Hub, words: &[&str], yes: bool) -> Result<bool> {
    let save = |project: ProjectInfo| {
        let ProjectInfo { id, name, network, machine, size, .. } = project;
        hub.call(&Call::ChangeProject { project: id, name, network, machine, size })
    };
    let on = |word: &str| match word {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => bail!("write on or off"),
    };
    match words {
        ["new", name, "--chat"] | ["new", "--chat", name] => {
            hub.create(&Call::CreateProject(NewProject { machine: false, ..NewProject::named(*name) }))?;
        }
        ["new", name] => hub.create(&Call::CreateProject(NewProject::named(*name)))?,
        ["new", name, device, path] => {
            let folder = Some(FolderPlace { device: hub.device(device)?, path: (*path).into() });
            hub.create(&Call::CreateProject(NewProject { folder, ..NewProject::named(*name) }))?;
        }
        ["rename", project, name] => {
            save(ProjectInfo { name: (*name).into(), ..hub.project(project)? })?;
        }
        ["internet", project, hosts @ ..] if !hosts.is_empty() => {
            let mut project = hub.project(project)?;
            project.network.internet = internet_of(hosts);
            save(project)?;
        }
        ["local", project, word] => {
            let mut project = hub.project(project)?;
            project.network.local = on(word)?;
            save(project)?;
        }
        ["files", project, word] => {
            save(ProjectInfo { machine: on(word)?, ..hub.project(project)? })?;
        }
        ["size", project, words @ ..] if !words.is_empty() => {
            save(ProjectInfo { size: size_of(words)?, ..hub.project(project)? })?;
        }
        ["delete", project] => {
            let project = hub.project(project)?;
            let question = "with the history, files and VMs of all its VMs? A folder on a device stays as it is.";
            confirm(&format!("Delete the project {} {question}", plain(&project.name)), yes)?;
            hub.call(&Call::DeleteProject { project: project.id })?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn show_load(name: &str, load: &Load) {
    let memory = format!("memory {} of {}", size(load.memory), size(load.memory_total));
    let disk = format!("disk {} of {}", size(load.disk), size(load.disk_total));
    let network = format!("network {}/s in, {}/s out", size(load.received), size(load.sent));
    let up = format!("up {}", length(load.uptime as i64 * 1000));
    println!("{}: {}", plain(name), line([&format!("CPU {}%", load.cpu), &memory, &disk, &network, &up]));
}

fn load(hub: &Hub) -> Result<()> {
    let Reply::Load(devices) = hub.call(&Call::Load { after: now() })? else { return unexpected() };
    let sessions = hub.overview()?.sessions;
    for DeviceLoad { name, max_vms, load, vms, .. } in devices {
        match load {
            Some(load) => show_load(&name, &load.now),
            None => println!("{}", plain(&name)),
        }
        println!("  {} of {max_vms} VMs", vms.len());
        for (id, load) in vms {
            let title = sessions.iter().find(|session| session.id == id).map_or(&*id, |session| &session.title);
            show_load(&format!("  {title}"), &load.now);
        }
    }
    Ok(())
}

fn usage(hub: &Hub, days: i64) -> Result<()> {
    let since = now().saturating_sub(days.saturating_mul(24 * 3600 * 1000));
    let Reply::Usage(rows) = hub.call(&Call::Usage { since })? else { return unexpected() };
    let projects = hub.overview()?.projects;
    for row in rows {
        let project = projects.iter().find(|project| project.id == row.project).map_or("?", |project| &project.name);
        let ai = if row.ai.is_empty() { "deleted AI" } else { &row.ai };
        let (tokens, turns) =
            (format!("{} tokens in, {} out", row.usage.input, row.usage.output), format!("{} tasks", row.turns));
        println!("{}", line([project, ai, &turns, &tokens]));
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut args: Vec<String> = env::args().skip(1).collect();
    // Tasks and commands for the VM may contain the same word.
    let own = !matches!(args.first().map(String::as_str), Some("turn" | "chat" | "exec" | "screen"));
    let yes = own && flag(&mut args, "--yes");
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if matches!(words[..], [] | ["help" | "--help" | "-h"]) {
        println!("{HELP}");
        return Ok(());
    }
    let file = match maisbot_pair::setting("LOGIN") {
        Some(file) => file.into(),
        None => maisbot_pair::data_folder()?.join("cli.json"),
    };
    if let ["login", hub] = words[..] {
        let name = format!("Maisbot, {}", gethostname::gethostname().to_string_lossy());
        let request = PairRequest { kind: AccessKind::App, name, device: None };
        pair(hub, &request, maisbot_pair::show)?.save(&file)?;
        println!("Connected");
        return Ok(());
    }
    let Login { hub: url, key } = Login::load(&file).context("not connected yet; run: maisbot login <address>")?;
    let hub = Hub { url, key };
    let known = match words[..] {
        ["logout"] => {
            hub.call(&Call::LogOut)?;
            std::fs::remove_file(&file)?;
            true
        }
        ["ai", ..] => ais::run(&hub, rest(&args, yes))?,
        ["tool", ..] => tools::run(&hub, rest(&args, yes))?,
        ["project", ref words @ ..] => change_project(&hub, words, yes)?,
        ["allow" | "block" | "remove-passkey" | "new-key" | "new-recovery", ..] => {
            let mut words = args.clone();
            words.extend(yes.then(|| "--yes".into()));
            access::run(&hub, words)?
        }
        ["chat", ai, ..] => chat(&hub, ai, &args[2..]).map(|()| true)?,
        ["turn", session, ai, ..] => turn(&hub, &hub.session(session)?, ai, &args[3..]).map(|()| true)?,
        ["exec", session, _, ..] => {
            show(hub.exec(&hub.session(session)?, ExecSpec::new(args[2..].to_vec()), Vec::new())?).map(|()| true)?
        }
        ["screen", session, ..] => {
            let steps = live::steps(&args[2..])?;
            live::screen(&hub, hub.session(session)?, steps).map(|()| true)?
        }
        _ => general(&hub, &words)? || session(&hub, &words, yes)?,
    };
    if !known {
        bail!("unknown command, or something is missing or too much; see: maisbot help");
    }
    Ok(())
}

/// The words after the first, with `--yes` back at the end.
fn rest(args: &[String], yes: bool) -> Vec<String> {
    args[1..].iter().cloned().chain(yes.then(|| "--yes".into())).collect()
}

/// Commands for no certain session. Tells whether it was one.
fn general(hub: &Hub, words: &[&str]) -> Result<bool> {
    match *words {
        ["status"] => status(hub)?,
        ["load"] => load(hub)?,
        ["usage"] => usage(hub, 30)?,
        ["usage", days] => usage(hub, days.parse().context("the days are a number")?)?,
        ["vms" | "sessions"] => sessions(hub)?,
        ["projects"] => projects(hub)?,
        ["ais"] => ais::list(hub)?,
        ["tools"] => tools::list(hub)?,
        ["tools", session] => tools::list_for(hub, session)?,
        ["access"] => access::list(hub)?,
        ["new", project, title, ref device @ ..] if device.len() < 2 => {
            let device = device.first().map(|name| hub.device(name)).transpose()?;
            hub.create(&Call::CreateSession(NewSession {
                project: Some(hub.project(project)?.id),
                title: title.into(),
                device,
                tools: Default::default(),
            }))?;
        }
        ["folders", device] | ["folders", device, _] => {
            let call = Call::Folders { device: hub.device(device)?, path: words.get(2).map(|path| path.to_string()) };
            let Reply::Folders(list) = hub.call(&call)? else { return unexpected() };
            for folder in list.folders {
                println!("{}{}", plain(&folder.path), if folder.git { "  (Git)" } else { "" });
            }
        }
        ["scan", device, path] => {
            let place = FolderPlace { device: hub.device(device)?, path: path.into() };
            let Reply::Folder(info) = hub.call(&Call::ScanFolder(place))? else { return unexpected() };
            println!("{} files, {}{}", info.files, size(info.bytes), if info.git { ", with Git history" } else { "" });
            for (text, paths) in [
                ("left out, looks secret", info.secrets),
                ("looks secret, but is in the Git history", info.known_secrets),
                ("left out, own repository or not readable", info.skipped),
            ] {
                paths.iter().for_each(|path| println!("{text}: {}", plain(path)));
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// Commands for a session. Tells whether it was one.
fn session(hub: &Hub, words: &[&str], yes: bool) -> Result<bool> {
    let [command, name, rest @ ..] = words else { return Ok(false) };
    let number = |text: &str| text.parse::<i64>().context("states are numbers");
    let id = || hub.session(name);
    match (*command, rest) {
        ("log", []) => history(hub, &id()?)?.iter().for_each(print),
        ("log", ["--follow"]) => {
            let id = id()?;
            let records = history(hub, &id)?;
            records.iter().for_each(print);
            if let Some(question) = open_question(&records) {
                answer(hub, &id, question)?;
            }
            follow(hub, &id, records.last().map_or(0, |record| record.seq), |_| false)?;
        }
        ("answer", [word]) => {
            let (permission, session) = (permission(word)?, id()?);
            let records = history(hub, &session)?;
            let question = open_question(&records).context("the agent has no question")?;
            hub.call(&Call::Permit { session, id: question.into(), permission })?;
        }
        ("stop", []) => drop(hub.call(&Call::Stop { session: id()?, chat: None })?),
        ("start", []) => drop(hub.call(&Call::StartSession { session: id()? })?),
        ("halt", []) => drop(hub.call(&Call::StopSession { session: id()? })?),
        ("size", words @ [_, ..]) => {
            let info = hub.session_info(name)?;
            let size = if *words == ["project"] { None } else { Some(size_of(words)?) };
            hub.call(&Call::ChangeVm { session: info.id, network: info.network, size })?;
        }
        ("internet", hosts @ [_, ..]) => {
            let info = hub.session_info(name)?;
            let project = hub.overview()?.projects.into_iter().find(|project| project.id == info.project);
            let mut network = info.network.or(project.map(|project| project.network)).context("the project is gone")?;
            network.internet = internet_of(hosts);
            let network = (*hosts != ["project"]).then_some(network);
            hub.call(&Call::ChangeVm { session: info.id, network, size: info.size })?;
        }
        ("rename", [title]) => drop(hub.call(&Call::RenameSession { session: id()?, title: (*title).into() })?),
        ("move", [device]) => drop(hub.call(&Call::MoveSession { session: id()?, device: hub.device(device)? })?),
        ("delete", []) => {
            let info = hub.session_info(name)?;
            confirm(&format!("Delete {} with its chats, files and VM?", plain(&info.title)), yes)?;
            hub.call(&Call::DeleteSession { session: info.id })?;
        }
        ("diff", []) => {
            let mut patch = Vec::new();
            hub.send(&format!("/api/diff/{}", id()?), None)?.read_to_end(&mut patch)?;
            write_out(&patch)?;
        }
        ("diff", [from, to @ ..]) if to.len() < 2 => {
            let to = to.first().map(|to| number(to)).transpose()?;
            let call = Call::Diff { session: id()?, from: Some(number(from)?), to };
            let Reply::Diff(patch) = hub.call(&call)? else { return unexpected() };
            write_out(patch.as_bytes())?;
        }
        ("files", []) => {
            let Reply::Files(paths) = hub.call(&Call::Files { session: id()?, at: Default::default() })? else {
                return unexpected();
            };
            paths.iter().for_each(|path| println!("{}", plain(path)));
        }
        ("file", [path]) => {
            let call = Call::File { session: id()?, path: (*path).into(), at: Default::default() };
            let Reply::File(text) = hub.call(&call)? else { return unexpected() };
            write_out(text.context("the file does not exist, is no text or is too large to show")?.as_bytes())?;
        }
        ("apply", [] | ["--write"]) => {
            let session = id()?;
            let Reply::Plan { mut plan, commit } = hub.call(&Call::Apply { session: session.clone(), commit: None })? else {
                return unexpected();
            };
            if !rest.is_empty() {
                let Reply::Plan { plan: done, .. } = hub.call(&Call::Apply { session, commit: Some(commit) })? else {
                    return unexpected();
                };
                plan = done;
            }
            show_plan(&plan);
        }
        ("undo", []) => {
            let Reply::Undone(plan) = hub.call(&Call::Undo { session: id()? })? else { return unexpected() };
            show_plan(&plan);
        }
        ("console", []) => live::console(hub, id()?)?,
        ("ports", []) => {
            let Reply::InVm(InVm { ports, .. }) = hub.call(&Call::InVm { session: id()? })? else { return unexpected() };
            ports.iter().for_each(|port| println!("{port}"));
        }
        ("preview", port @ ([] | [_])) => {
            let session = id()?;
            let port = match port {
                [port] => port.parse().context("the port is a number")?,
                _ => match hub.call(&Call::InVm { session: session.clone() })? {
                    Reply::InVm(InVm { ports, .. }) if ports.is_empty() => bail!("no web server is running in the VM"),
                    Reply::InVm(InVm { ports, .. }) if ports.len() == 1 => ports[0],
                    Reply::InVm(InVm { ports, .. }) => bail!("name one of these ports: {ports:?}"),
                    _ => return unexpected(),
                },
            };
            let Reply::Preview(url) = hub.call(&Call::Preview { session, port })? else {
                return unexpected();
            };
            println!("{url}/");
        }
        ("latency", []) => {
            let mut times: Vec<f64> = hub.get(&format!("/api/latency/{}", id()?))?;
            times.sort_by(f64::total_cmp);
            let (Some(middle), Some(last)) = (times.get(times.len() / 2), times.last()) else { return unexpected() };
            println!("{} calls: median {middle:.0} ms, slowest {last:.0} ms", times.len());
        }
        _ => return Ok(false),
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_question_is_open_until_the_task_ends() {
        let ask = |id: &str| Entry::Ask { id: id.into(), tool: "t".into(), detail: String::new() };
        let answered = |id: &str| Entry::Answered { id: id.into(), allowed: true };
        let open = |entries: Vec<Entry>| {
            let records: Vec<_> = entries.into_iter().map(|entry| Record { seq: 1, turn: None, at: 0, entry }).collect();
            open_question(&records).map(str::to_owned)
        };
        assert_eq!(open(vec![ask("a"), answered("a"), ask("b"), Entry::Note { text: "x".into() }]).as_deref(), Some("b"));
        assert_eq!(open(vec![ask("a"), answered("a")]), None);
        assert_eq!(open(vec![ask("a"), Entry::Stopped]), None);
    }
}
