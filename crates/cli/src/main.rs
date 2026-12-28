//! Command line for the hub, until the real interface exists.
use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Command, Stdio, exit},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use robos_protocol::{
    Agent, Created, Entry, ExecRequest, ExecResult, ExecSpec, NewProject, NewSession, ProjectInfo, Record, Reply, SessionInfo,
    TurnRequest, TurnStarted, decode, encode,
};
use serde::{Serialize, de::DeserializeOwned};
use serde_bytes::ByteBuf;

const HELP: &str = "robos status
robos sessions                                        list all sessions
robos projects                                        list all projects
robos project <name>                                  create a project
robos new <project> <session> [device]                create a session, if wanted on a certain device
robos import <session> <folder>                       copy a folder into the session's VM
robos turn <session> claude|codex [--model M] <text>  give the agent a task and watch it
robos log <session> [--follow]                        show the stored history
robos stop <session>                                  stop the current and all waiting tasks
robos diff <session>                                  show all changes since the import
robos preview <session> <port>                        open a port of the VM through the hub
robos exec <session> <command> [arguments]            run a command in the VM
robos latency <session>                               measure hub to VM and back

Projects, sessions and devices are named by their id or name. A task goes on if this program ends. Set ROBOS_HUB (for example http://server:8470) and
ROBOS_TOKEN (the device code).";

struct Hub {
    url: String,
    code: String,
}

impl Hub {
    fn send(&self, path: &str, body: Option<(&str, Vec<u8>)>) -> Result<Box<dyn Read>> {
        let url = format!("{}{path}", self.url);
        let auth = format!("Bearer {}", self.code);
        let response = match body {
            Some((kind, data)) => ureq::post(&url)
                .config()
                .http_status_as_error(false)
                .build()
                .header("authorization", &auth)
                .header("content-type", kind)
                .send(&data[..]),
            None => ureq::get(&url).config().http_status_as_error(false).build().header("authorization", &auth).call(),
        }
        .context("the hub does not answer")?;
        let status = response.status();
        let mut reader = response.into_body().into_reader();
        if !status.is_success() {
            let mut text = String::new();
            reader.read_to_string(&mut text).ok();
            bail!("hub: {status} {text}");
        }
        Ok(Box::new(reader))
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        Ok(serde_json::from_reader(self.send(path, None)?)?)
    }

    fn create(&self, path: &str, request: &impl Serialize) -> Result<()> {
        let answer = self.send(path, Some(("application/json", serde_json::to_vec(request)?)))?;
        println!("{}", serde_json::from_reader::<_, Created>(answer)?.id);
        Ok(())
    }

    fn session(&self, name: &str) -> Result<String> {
        let all: Vec<SessionInfo> = self.get("/api/sessions")?;
        find("session", name, all.into_iter().map(|s| (s.id, s.title)))
    }

    fn project(&self, name: &str) -> Result<String> {
        let all: Vec<ProjectInfo> = self.get("/api/projects")?;
        find("project", name, all.into_iter().map(|p| (p.id, p.name)))
    }

    fn device(&self, name: &str) -> Result<String> {
        let status: serde_json::Value = self.get("/api/status")?;
        let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
        let devices = status["devices"].as_array().cloned().unwrap_or_default();
        find("connected device", name, devices.iter().map(|d| (text(&d["id"]), text(&d["name"]))))
    }

    fn exec(&self, session: &str, spec: ExecSpec, stdin: Vec<u8>) -> Result<ExecResult> {
        let request = ExecRequest { session: session.into(), spec, stdin: ByteBuf::from(stdin) };
        let mut data = Vec::new();
        self.send("/api/exec", Some(("application/msgpack", encode(&request))))?.read_to_end(&mut data)?;
        decode(&data)
    }
}

/// The id of the only thing with this id or name.
fn find(kind: &str, wanted: &str, all: impl Iterator<Item = (String, String)>) -> Result<String> {
    let mut found: Vec<String> = all.filter(|(id, name)| id == wanted || name == wanted).map(|(id, _)| id).collect();
    match found.len() {
        0 => bail!("there is no {kind} {wanted}"),
        1 => Ok(found.remove(0)),
        _ => bail!("several have this name, use an id: {}", found.join(" ")),
    }
}

/// Packs a folder. In a Git repository only files that Git would track, so no ignored secrets.
fn pack(folder: &Path) -> Result<Vec<u8>> {
    let git = Command::new("git").args(["ls-files", "-z", "-co", "--exclude-standard"]).current_dir(folder).output()?;
    let mut tar = Command::new("tar");
    tar.current_dir(folder).arg("--no-xattrs").env("COPYFILE_DISABLE", "1").stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut child = if git.status.success() {
        tar.args(["-czf", "-", "--null", "-T", "-"]).spawn()?
    } else {
        tar.args(["--exclude", ".DS_Store", "-czf", "-", "."]).spawn()?
    };
    let mut stdin = child.stdin.take().context("no stdin")?;
    // Deleted files that are still in the index would stop tar.
    let mut names = Vec::new();
    for name in git.stdout.split_inclusive(|b| *b == 0) {
        let path = folder.join(std::ffi::OsStr::from_bytes(name.strip_suffix(&[0]).unwrap_or(name)));
        if path.symlink_metadata().is_ok() {
            names.extend_from_slice(name);
        }
    }
    let feed = std::thread::spawn(move || stdin.write_all(&names));
    let output = child.wait_with_output()?;
    feed.join().ok();
    if !output.status.success() {
        bail!("tar failed");
    }
    Ok(output.stdout)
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
        Entry::User { agent, text } => println!("[{}] to {agent:?}: {text}\n", record.seq),
        Entry::Text { text } => println!("{text}\n"),
        Entry::Tool { name, detail } => println!("  > {name} {detail}"),
        Entry::Waiting { reason } => println!("[waiting] {reason}"),
        Entry::Saved { number, files } => println!("[saved] state {number}, {files} files changed"),
        Entry::Note { text } => println!("[note] {text}"),
        Entry::Done { usage } => println!("[done] {usage}"),
        Entry::Failed { error } => println!("[failed] {error}"),
        Entry::Stopped => println!("[stopped]"),
        Entry::Interrupted => println!("[interrupted] the hub or the agents were restarted; send a message to go on"),
    }
}

/// Prints what comes after `after`, until `done` says so. Finds its place again if the hub restarts.
fn follow(hub: &Hub, session: &str, mut after: i64, done: impl Fn(&Record) -> bool) -> Result<Entry> {
    let mut failures = 0;
    loop {
        if let Ok(answer) = hub.send(&format!("/api/events/{session}?follow=true&after={after}"), None) {
            failures = 0;
            for line in BufReader::new(answer).lines() {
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
            }
        }
        failures += 1;
        if failures > 30 {
            bail!("the hub is gone; the task may still run, see: robos log {session}");
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn turn(hub: &Hub, session: &str, agent: &str, rest: &[String]) -> Result<()> {
    let agent = match agent {
        "claude" => Agent::Claude,
        "codex" => Agent::Codex,
        _ => bail!("the agent is claude or codex"),
    };
    let (model, words) = match rest {
        [flag, model, words @ ..] if flag == "--model" => (Some(model.clone()), words),
        words => (None, words),
    };
    if words.is_empty() {
        bail!("the task is missing");
    }
    let request = TurnRequest { session: session.into(), agent, model, prompt: words.join(" ") };
    let answer = hub.send("/api/turn", Some(("application/json", serde_json::to_vec(&request)?)))?;
    let started: TurnStarted = serde_json::from_reader(answer)?;
    let end = follow(hub, session, started.seq, |record| record.turn == Some(started.turn) && record.entry.is_end())?;
    if !matches!(end, Entry::Done { .. }) {
        exit(1);
    }
    Ok(())
}

fn log(hub: &Hub, session: &str) -> Result<i64> {
    let mut last = 0;
    for line in BufReader::new(hub.send(&format!("/api/events/{session}"), None)?).lines() {
        let record: Record = serde_json::from_str(&line?)?;
        print(&record);
        last = record.seq;
    }
    Ok(last)
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    if matches!(words[..], [] | ["help" | "--help" | "-h"]) {
        println!("{HELP}");
        return Ok(());
    }
    let hub = Hub {
        url: env::var("ROBOS_HUB").unwrap_or_else(|_| "http://127.0.0.1:8470".into()).trim_end_matches('/').into(),
        code: env::var("ROBOS_TOKEN").context("set ROBOS_TOKEN to the hub's device code")?,
    };
    match words[..] {
        ["status"] => {
            std::io::copy(&mut hub.send("/api/status", None)?, &mut std::io::stdout())?;
            println!();
            Ok(())
        }
        ["sessions"] => {
            for info in hub.get::<Vec<SessionInfo>>("/api/sessions")? {
                let state = if info.working { "working" } else { "idle" };
                let saved = info.saved.map_or("no files".into(), |number| format!("state {number}"));
                let device = info.device.as_deref().unwrap_or("no device");
                println!("{}: {state}, {} tasks, {} waiting, {saved}, on {device}", info.title, info.turns, info.waiting);
            }
            Ok(())
        }
        ["projects"] => {
            for project in hub.get::<Vec<ProjectInfo>>("/api/projects")? {
                println!("{} {} ({:?})", project.id, project.name, project.role);
            }
            Ok(())
        }
        ["project", name] => hub.create("/api/projects", &NewProject { name: name.into() }),
        ["new", project, title, ref device @ ..] if device.len() < 2 => {
            let device = device.first().map(|name| hub.device(name)).transpose()?;
            hub.create("/api/sessions", &NewSession { project: hub.project(project)?, title: title.into(), device })
        }
        ["import", session, folder] => {
            hub.send(&format!("/api/import/{}", hub.session(session)?), Some(("application/gzip", pack(Path::new(folder))?)))?;
            Ok(())
        }
        ["log", session] => log(&hub, &hub.session(session)?).map(drop),
        ["log", session, "--follow"] => {
            let last = log(&hub, &hub.session(session)?)?;
            follow(&hub, &hub.session(session)?, last, |_| false).map(drop)
        }
        ["stop", session] => {
            hub.send(&format!("/api/stop/{}", hub.session(session)?), Some(("application/json", Vec::new()))).map(drop)
        }
        ["turn", session, agent, ..] => turn(&hub, &hub.session(session)?, agent, &args[3..]),
        ["diff", session] => {
            std::io::copy(&mut hub.send(&format!("/api/diff/{}", hub.session(session)?), None)?, &mut std::io::stdout())?;
            Ok(())
        }
        ["preview", session, port] => {
            let port: u16 = port.parse().context("the port is a number")?;
            let answer =
                hub.send(&format!("/api/preview/{}/{port}", hub.session(session)?), Some(("application/json", Vec::new())))?;
            let Reply::Preview { port, path } = serde_json::from_reader(answer)? else { bail!("unexpected answer") };
            println!("port {port} of the hub: {path}");
            Ok(())
        }
        ["exec", session, _, ..] => show(hub.exec(&hub.session(session)?, ExecSpec::new(args[2..].to_vec()), Vec::new())?),
        ["latency", session] => {
            let mut times: Vec<f64> =
                serde_json::from_reader(hub.send(&format!("/api/latency/{}", hub.session(session)?), None)?)?;
            times.sort_by(f64::total_cmp);
            println!("{} calls: median {:.0} ms, slowest {:.0} ms", times.len(), times[times.len() / 2], times[times.len() - 1]);
            Ok(())
        }
        _ => bail!("unknown command\n\n{HELP}"),
    }
}
