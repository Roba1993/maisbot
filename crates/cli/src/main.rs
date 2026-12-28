//! Command line for the hub, until the real interface exists.
use std::{
    env,
    io::{BufRead, BufReader, Read, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::{Command, Stdio, exit},
};

use anyhow::{Context, Result, bail};
use robos_protocol::{Agent, AgentEvent, ExecRequest, ExecResult, ExecSpec, TurnRequest, decode, encode};
use serde_bytes::ByteBuf;

const HELP: &str = "robos status
robos import <session> <folder>                       copy a folder into the session's VM
robos turn <session> claude|codex [--model M] <text>  give the agent a task
robos diff <session>                                  show all changes since the import
robos exec <session> <command> [arguments]            run a command in the VM
robos latency <session>                               measure hub to VM and back

Set ROBOS_HUB (for example http://synology:8470) and ROBOS_TOKEN (the device code).";

const IMPORT: &str = r#"set -e
[ -z "$(ls -A)" ] || { echo "the session already holds files" >&2; exit 1; }
tar -xzf - --no-same-owner
git init -q
git add -A
git commit -q --allow-empty -m Import
git tag robos-import"#;

/// `git add -N` lets new files show up without staging their content.
const DIFF: &str = "git add -AN && git diff robos-import";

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

    fn exec(&self, session: &str, spec: ExecSpec, stdin: Vec<u8>) -> Result<ExecResult> {
        let request = ExecRequest { session: session.into(), spec, stdin: ByteBuf::from(stdin) };
        let mut data = Vec::new();
        self.send("/api/exec", Some(("application/msgpack", encode(&request))))?.read_to_end(&mut data)?;
        decode(&data)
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
    for line in BufReader::new(answer).lines() {
        match serde_json::from_str(&line?)? {
            AgentEvent::Thread { .. } => {}
            AgentEvent::Text { text } => println!("{text}\n"),
            AgentEvent::Tool { name, detail } => println!("  > {name} {detail}"),
            AgentEvent::Done { usage } => {
                println!("[done] {usage}");
                return Ok(());
            }
            AgentEvent::Failed { error } => bail!("the agent failed: {error}"),
        }
    }
    bail!("the connection ended before the agent was done")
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
        ["import", session, folder] => show(hub.exec(session, ExecSpec::sh(IMPORT, []), pack(Path::new(folder))?)?),
        ["turn", session, agent, ..] => turn(&hub, session, agent, &args[3..]),
        ["diff", session] => show(hub.exec(session, ExecSpec::sh(DIFF, []), Vec::new())?),
        ["exec", session, _, ..] => show(hub.exec(session, ExecSpec::new(args[2..].to_vec()), Vec::new())?),
        ["latency", session] => {
            let mut times: Vec<f64> = serde_json::from_reader(hub.send(&format!("/api/latency/{session}"), None)?)?;
            times.sort_by(f64::total_cmp);
            println!("{} calls: median {:.0} ms, slowest {:.0} ms", times.len(), times[times.len() / 2], times[times.len() - 1]);
            Ok(())
        }
        _ => bail!("unknown command\n\n{HELP}"),
    }
}
