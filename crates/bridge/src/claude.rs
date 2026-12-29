//! Runs a turn with Claude Code. Its own tools are off; it only gets the VM tools.
use std::{process::Stdio, time::Duration};

use anyhow::{Context, Result, bail};
use maisbot_protocol::{Account, Agent, AgentEvent, Limit, Model, REPO_DIR, Turn, Usage};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::Command,
    time::timeout,
};

use crate::{Events, MACHINE, ONLY_CHAT, Settings, TOOL_TIMEOUT, show, web};

/// How long the program may take to start and answer.
const START: Duration = Duration::from_secs(30);

/// Claude's own message names a command of its terminal, which nobody sees here.
fn is_no_login(text: &str) -> bool {
    text.len() < 200 && text.contains("Please run /login")
}

/// Claude Code's own search. It runs at the provider.
const SEARCH: &str = "WebSearch";

/// Whether a tool comes from the bridge or works at the provider. Everything else would work on the server.
pub fn is_ours(tool: &str, web: bool) -> bool {
    tool.starts_with("mcp__vm__") || tool.starts_with("mcp__hub__") || (web && tool == SEARCH)
}

/// Events that one line of Claude's output stands for.
fn events(message: &Value) -> Vec<AgentEvent> {
    match message["type"].as_str() {
        Some("system") if message["subtype"] == "init" => {
            message["session_id"].as_str().map(|id| AgentEvent::Thread { id: id.into() }).into_iter().collect()
        }
        // Messages of sub-agents carry a parent id and are not part of the answer.
        Some("assistant") if message["parent_tool_use_id"].is_null() => {
            let blocks = message["message"]["content"].as_array().map(Vec::as_slice).unwrap_or_default();
            blocks
                .iter()
                .filter_map(|block| match block["type"].as_str()? {
                    // The failure that follows says it better.
                    "text" if block["text"].as_str().is_some_and(is_no_login) => None,
                    "text" => Some(AgentEvent::Text { text: block["text"].as_str()?.into() }),
                    "tool_use" => {
                        Some(show::tool(block["id"].as_str().unwrap_or_default(), block["name"].as_str()?, &block["input"]))
                    }
                    _ => None,
                })
                .collect()
        }
        Some("stream_event") if message["parent_tool_use_id"].is_null() => {
            let text = message["event"]["delta"]["text"].as_str().filter(|text| !is_no_login(text));
            text.map(|text| AgentEvent::Delta { text: text.into() }).into_iter().collect()
        }
        Some("user") if message["parent_tool_use_id"].is_null() => {
            let blocks = message["message"]["content"].as_array().map(Vec::as_slice).unwrap_or_default();
            let results = blocks.iter().filter(|block| block["type"] == "tool_result");
            let output = |block: &Value| {
                let id = block["tool_use_id"].as_str().unwrap_or_default();
                show::output(id, &show::text_of(&block["content"]), block["is_error"] == true)
            };
            results.map(output).collect()
        }
        Some("result") => {
            let text = message["result"].as_str().or(message["errors"][0].as_str()).unwrap_or_default();
            vec![if message["is_error"] == true || message["subtype"] != "success" {
                let kind = message["subtype"].as_str().unwrap_or("error");
                AgentEvent::Failed { error: if text.is_empty() { kind.into() } else { text.into() } }
            } else {
                let usage = &message["usage"];
                let count = |name: &str| usage[name].as_u64().unwrap_or(0);
                let input = count("input_tokens") + count("cache_read_input_tokens") + count("cache_creation_input_tokens");
                AgentEvent::Done { usage: Usage { input, output: count("output_tokens") } }
            }]
        }
        Some("rate_limit_event") => {
            let limit = |name: &str, minutes| {
                let window = &message["rate_limit_info"]["unifiedWindows"][name];
                Some(Limit {
                    agent: Agent::Claude,
                    minutes,
                    percent: (window["utilization"].as_f64()? * 100.).round() as u8,
                    resets: window["resetsAt"].as_i64()? * 1000,
                })
            };
            let limits: Vec<_> = [limit("five_hour", 300), limit("seven_day", 10_080)].into_iter().flatten().collect();
            if limits.is_empty() { Vec::new() } else { vec![AgentEvent::Limits { limits }] }
        }
        _ => Vec::new(),
    }
}

/// Claude Code with its own folder, so that it never shares the login of somebody who also uses it on this machine.
pub fn command(settings: &Settings) -> Command {
    let mut command = Command::new(&settings.claude);
    command
        .env("CLAUDE_CONFIG_DIR", &settings.claude_home)
        .env("DISABLE_AUTOUPDATER", "1")
        .envs(settings.env.iter().map(|(name, value)| (name, value)));
    command
}

/// Reads the list for the user's subscription. The usual model stands in it twice, once only as `default`.
fn read_models(list: &[Value]) -> (Vec<Model>, Option<String>) {
    let text = |model: &Value, key: &str| model[key].as_str().unwrap_or_default().to_owned();
    // Older versions of the models are marked as `overflow`.
    let offered = list.iter().filter(|model| model["value"] != "default" && model["overflow"] != true);
    let mut models: Vec<_> = offered
        .map(|model| Model { name: text(model, "value"), label: text(model, "displayName"), shown: true, added: false })
        .filter(|model| !model.name.is_empty())
        .collect();
    for model in models.iter_mut().filter(|model| model.label.is_empty()) {
        model.label = model.name.clone();
    }
    let usual = list.iter().find(|model| model["value"] == "default").map(|usual| text(usual, "resolvedModel"));
    let usual = usual.filter(|name| !name.is_empty()).map(|usual| {
        let same = list.iter().find(|model| model["value"] != "default" && text(model, "resolvedModel") == usual);
        let name = same.map_or(usual, |model| text(model, "value"));
        if !models.iter().any(|model| model.name == name) {
            let label = same.map(|model| text(model, "displayName")).filter(|label| !label.is_empty());
            let label = label.unwrap_or_else(|| name.clone());
            models.insert(0, Model { name: name.clone(), label, shown: true, added: false });
        }
        name
    });
    (models, usual)
}

/// Models that Claude Code offers to the user, and the name of the usual one. This asks no model anything.
pub async fn models(settings: &Settings) -> Result<(Vec<Model>, Option<String>)> {
    let mut command = command(settings);
    command
        .args(["-p", "--tools", "", "--setting-sources", "", "--strict-mcp-config", "--verbose"])
        .args(["--input-format", "stream-json", "--output-format", "stream-json"])
        .current_dir(&settings.work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let mut child = command.spawn().context("Claude Code could not start")?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let ask = json!({"type": "control_request", "request_id": "models", "request": {"subtype": "initialize"}});
    stdin.write_all(format!("{ask}\n").as_bytes()).await?;
    let mut lines = BufReader::new(child.stdout.take().context("no stdout")?).lines();
    let answer = async {
        while let Some(line) = lines.next_line().await? {
            let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
            if message["type"] == "control_response" {
                let list = message["response"]["response"]["models"].as_array().context("no models")?;
                return Ok(read_models(list));
            }
        }
        bail!("Claude Code ended without an answer")
    };
    timeout(START, answer).await.context("Claude Code does not answer")?
}

pub async fn turn(settings: &Settings, turn: &Turn, offered: Option<(&str, &str)>, send: &Events) -> Result<()> {
    let mut mcp = json!({"mcpServers": {}});
    if turn.machine {
        mcp["mcpServers"]["vm"] = json!({"command": std::env::current_exe()?, "args": ["tools"],
            // Claude fills these in from its environment, so the token is not visible in the process list.
            "env": {"MAISBOT_SOCKET": "${MAISBOT_SOCKET}", "MAISBOT_EXEC_TOKEN": "${MAISBOT_EXEC_TOKEN}"}});
    }
    if let Some((address, _)) = offered {
        mcp["mcpServers"]["hub"] =
            json!({"type": "http", "url": address, "headers": {"Authorization": "Bearer ${MAISBOT_OFFERS_KEY}"}});
    }
    let machine = format!(
        "The project is in {REPO_DIR} on a separate machine. You reach it only through the mcp__vm tools; \
         their paths and commands refer to that machine. {MACHINE} Folders of the project may hold their own CLAUDE.md or AGENTS.md with rules \
         for the files in them; read these before you change files there."
    );
    let mut hint = vec![if turn.machine { machine } else { ONLY_CHAT.into() }];
    hint.extend((turn.web && offered.is_some()).then(|| web::HINT.into()));
    hint.extend(turn.rules.clone());
    let (tools, allowed) = if turn.web { (SEARCH, "mcp__vm,mcp__hub,WebSearch") } else { ("", "mcp__vm,mcp__hub") };
    let mut command = command(settings);
    command
        .args(["-p", "--tools", tools, "--allowedTools", allowed, "--setting-sources", "", "--strict-mcp-config"])
        .args(["--mcp-config", &mcp.to_string(), "--append-system-prompt", &hint.join("\n\n")])
        .args(["--input-format", "stream-json", "--output-format", "stream-json", "--include-partial-messages", "--verbose"])
        .env("MAISBOT_SOCKET", &settings.socket)
        .env("MAISBOT_EXEC_TOKEN", &turn.token)
        .env("MAISBOT_OFFERS_KEY", offered.map_or("", |(_, key)| key))
        // A tool of the hub may wait for the user's permission.
        .env("MCP_TOOL_TIMEOUT", TOOL_TIMEOUT.as_millis().to_string())
        .env("ENABLE_TOOL_SEARCH", "false")
        // The project is in the VM; whatever is around this folder has nothing to do with it.
        .env("CLAUDE_CODE_DISABLE_GIT_INSTRUCTIONS", "1")
        .env("GIT_CEILING_DIRECTORIES", settings.work.parent().unwrap_or(&settings.work))
        .current_dir(&settings.work)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(model) = &turn.model {
        command.args(["--model", model]);
    }
    if let Some(thread) = &turn.thread {
        command.args(["--resume", thread]);
    }
    let mut child = command.spawn().context("Claude Code could not start")?;
    let mut stdin = child.stdin.take().context("no stdin")?;
    let mut parts = vec![json!({"type": "text", "text": turn.prompt})];
    parts.extend(
        turn.pictures
            .iter()
            .map(|one| json!({"type": "image", "source": {"type": "base64", "media_type": one.kind, "data": one.data}})),
    );
    let prompt = format!("{}\n", json!({"type": "user", "message": {"role": "user", "content": parts}}));
    // The end of the input tells Claude that nothing else comes.
    tokio::spawn(async move { stdin.write_all(prompt.as_bytes()).await });
    let mut stderr = child.stderr.take().context("no stderr")?.take(16 * 1024);
    let errors = tokio::spawn(async move {
        let mut text = Vec::new();
        stderr.read_to_end(&mut text).await.ok();
        // Keep reading, so a full pipe cannot stop Claude.
        tokio::io::copy(&mut stderr.into_inner(), &mut tokio::io::sink()).await.ok();
        String::from_utf8_lossy(&text).trim().to_string()
    });
    let mut lines = BufReader::new(child.stdout.take().context("no stdout")?).lines();
    while let Some(line) = lines.next_line().await? {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if message["subtype"] == "init" {
            let tools = message["tools"].as_array().map(Vec::as_slice).unwrap_or_default();
            if let Some(foreign) = tools.iter().filter_map(Value::as_str).find(|tool| !is_ours(tool, turn.web)) {
                // Dropping the process ends it before it can use the tool.
                bail!("this version of Claude Code could work on the server itself with its tool {foreign}; Maisbot stopped it");
            }
        }
        for event in events(&message) {
            let last = matches!(event, AgentEvent::Done { .. } | AgentEvent::Failed { .. });
            match event {
                AgentEvent::Failed { error } if is_no_login(&error) => {
                    send.send(AgentEvent::Account { agent: turn.agent, account: Account::LoggedOut });
                    send.fail(crate::no_login(turn.agent));
                }
                AgentEvent::Failed { error } => send.fail(error),
                event => send.send(event),
            }
            if last {
                // Give Claude a moment to store the chat before `child` is dropped.
                tokio::time::timeout(std::time::Duration::from_secs(5), child.wait()).await.ok();
                return Ok(());
            }
        }
    }
    let status = child.wait().await?;
    bail!("Claude Code ended early ({status}): {}", errors.await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_usual_model_is_one_of_the_offered() {
        let model =
            |value: &str, resolved: &str, label: &str| json!({"value": value, "resolvedModel": resolved, "displayName": label});
        let mut list = vec![model("default", "m-5", "Default"), model("opus", "m-5", "Opus 5"), model("haiku", "h-5", "")];
        let names = |list: &[Value]| {
            let (models, usual) = read_models(list);
            (models.into_iter().map(|model| format!("{}={}", model.name, model.label)).collect::<Vec<_>>(), usual)
        };
        assert_eq!(names(&list), (vec!["opus=Opus 5".into(), "haiku=haiku".into()], Some("opus".into())));
        list[0]["resolvedModel"] = json!("x-1");
        assert_eq!(names(&list), (vec!["x-1=x-1".into(), "opus=Opus 5".into(), "haiku=haiku".into()], Some("x-1".into())));
        assert_eq!(read_models(&[]), (Vec::new(), None));
    }

    #[test]
    fn reads_claude_messages() {
        let tool = json!({"type": "assistant", "parent_tool_use_id": null, "message": {"content": [
            {"type": "text", "text": "Hi"}, {"type": "tool_use", "name": "mcp__vm__Bash", "input": {"command": "ls"}}]}});
        assert!(matches!(&events(&tool)[..], [AgentEvent::Text { text }, AgentEvent::Tool { name, detail, .. }]
            if text == "Hi" && name == "Bash" && detail == "ls"));
        let login = json!({"type": "assistant", "message": {"content": [
            {"type": "text", "text": "Not logged in · Please run /login"}]}});
        assert!(events(&login).is_empty());
        let failed = json!({"type": "result", "subtype": "success", "is_error": true, "result": "Not logged in"});
        assert!(matches!(&events(&failed)[..], [AgentEvent::Failed { error }] if error == "Not logged in"));
        let done =
            json!({"type": "result", "subtype": "success", "is_error": false, "usage": {"input_tokens": 2, "output_tokens": 3}});
        assert!(matches!(&events(&done)[..], [AgentEvent::Done { usage: Usage { input: 2, output: 3 } }]));
        let windows =
            json!({"five_hour": {"utilization": 0.04, "resetsAt": 7}, "seven_day": {"utilization": 0.5, "resetsAt": 8}});
        let limits = json!({"type": "rate_limit_event", "rate_limit_info": {"unifiedWindows": windows}});
        assert!(matches!(&events(&limits)[..], [AgentEvent::Limits { limits }]
            if limits.iter().map(|l| (l.minutes, l.percent, l.resets)).eq([(300, 4, 7000), (10_080, 50, 8000)])));
    }
}
