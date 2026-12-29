//! The command `maisbot` in the VM. It has no login: a program that the hub starts there for a turn passes on what was
//! typed, and everything is decided here. So an agent can do no more with it than its session may.
use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use maisbot_protocol::{ExecInput, ExecOutput, ExecSpec, ToolResult};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::{
    sync::{Mutex, mpsc, watch},
    task::{JoinHandle, JoinSet},
    time::timeout,
};

use crate::{
    Hub,
    connectors::{Toolbox, failure},
    git,
};

const RELAY: &str = include_str!("relay.py");
/// Agents stop commands that take longer, for example while the user is asked.
const PATIENCE: Duration = Duration::from_secs(20);
const AGAIN: Duration = Duration::from_secs(1);
/// Of one wish.
const LINE: usize = 5 * 1024 * 1024;

const HELP: &str = "maisbot NAME key=value …   use a tool; also maisbot NAME '{\"key\": …}', or - to read that from the input
maisbot help NAME          what a tool does and what it needs
maisbot tools TEXT         find tools
maisbot wait NUMBER        go on waiting for a tool that takes long
Some tools ask the user first.";

#[derive(Deserialize)]
struct Wish {
    number: u64,
    words: Vec<String>,
}

#[derive(Debug, Default, Serialize)]
struct Answer {
    number: u64,
    text: String,
    code: u8,
    /// Ending of the name, and the data in Base64.
    pictures: Vec<(String, String)>,
}

/// What belongs to one turn.
#[derive(Clone)]
struct Work {
    hub: Arc<Hub>,
    session: String,
    turn: i64,
    toolbox: Arc<Toolbox>,
    over: watch::Receiver<()>,
    /// Tools that took too long for one call.
    late: Arc<Mutex<HashMap<u64, JoinHandle<ToolResult>>>>,
}

/// One line for every agent that has this command.
pub fn hint(toolbox: &Toolbox) -> String {
    let names = toolbox.connectors();
    let connected = if names.is_empty() { String::new() } else { format!(" The user connected: {}.", names.join(", ")) };
    let publish = if toolbox.has(git::PUBLISH) { " Push with `maisbot publish`, never with git push." } else { "" };
    format!(
        "The command `maisbot` on the machine lets you use what Maisbot offers beyond the machine; `maisbot help` lists \
         it. Start servers and other programs that should go on running with `maisbot start_service`, never with &.{publish}{connected}"
    )
}

/// Reads `key=value`, `--key value` or a JSON object. The schema tells what is a text.
fn arguments(words: &[String], schema: &Value) -> Result<Map<String, Value>> {
    if let [one] = words
        && one.trim_start().starts_with('{')
    {
        return serde_json::from_str(one).context("the arguments are no valid JSON");
    }
    let mut all = Map::new();
    let mut words = words.iter().map(String::as_str).peekable();
    while let Some(word) = words.next() {
        let kind = |key: &str| schema["properties"][key]["type"].as_str().unwrap_or_default().to_owned();
        let (key, value) = match (word.split_once('='), word.strip_prefix("--")) {
            (Some((key, value)), _) => (key.trim_start_matches("--"), value),
            (None, Some(key)) if kind(key) == "boolean" => {
                (key, words.next_if(|next| matches!(*next, "true" | "false")).unwrap_or("true"))
            }
            (None, Some(key)) => (key, words.next().with_context(|| format!("the value of {key} is missing"))?),
            (None, None) => bail!("write key=value instead of {word}"),
        };
        let is_text = kind(key) == "string";
        let value = if is_text { value.into() } else { serde_json::from_str(value).unwrap_or_else(|_| value.into()) };
        all.insert(key.into(), value);
    }
    Ok(all)
}

/// The arguments of a tool, one per line.
fn explain(schema: &Value) -> String {
    let required = schema["required"].as_array().map(Vec::as_slice).unwrap_or_default();
    let Some(properties) = schema["properties"].as_object() else { return "no arguments".into() };
    let line = |(name, about): (&String, &Value)| {
        let kind = about["type"].as_str().unwrap_or("any");
        // Only the schema itself says what stands in these.
        let inner = if matches!(kind, "object" | "array" | "any") { format!(" {about}") } else { String::new() };
        let choice = about["enum"].as_array().map(|all| format!(" one of {}", Value::from(all.clone()))).unwrap_or_default();
        let needed = if required.iter().any(|one| one == name) { ", needed" } else { "" };
        let text = if inner.is_empty() { about["description"].as_str().unwrap_or_default() } else { "" };
        format!("  {name} ({kind}{needed}){choice}{inner} {text}").trim_end().to_owned()
    };
    let lines: Vec<_> = properties.iter().map(line).collect();
    if lines.is_empty() { "no arguments".into() } else { lines.join("\n") }
}

/// What a tool does, for agents that found it.
pub fn describe(toolbox: &Toolbox, name: &str) -> Result<String> {
    let spec = toolbox.spec(name).with_context(|| format!("there is no {name}; see maisbot tools"))?;
    let schema = serde_json::from_str(&spec.schema).unwrap_or_default();
    Ok(format!("{}: {}\n{}", spec.name, spec.description, explain(&schema)))
}

fn answer(result: &ToolResult) -> Answer {
    let blocks: Vec<Value> = serde_json::from_str(&result.content).unwrap_or_default();
    let (mut texts, mut pictures) = (Vec::new(), Vec::new());
    for block in &blocks {
        match (block["type"].as_str(), block["data"].as_str(), block["mimeType"].as_str()) {
            (Some("text"), ..) => texts.push(block["text"].as_str().unwrap_or_default().to_owned()),
            (Some("image"), Some(data), Some(kind)) => {
                let ending = kind.rsplit('/').next().unwrap_or_default().chars().filter(char::is_ascii_alphanumeric).collect();
                pictures.push((ending, data.to_owned()));
            }
            _ => texts.push(block.to_string()),
        }
    }
    Answer { text: texts.join("\n"), code: result.failed.into(), pictures, ..Default::default() }
}

impl Work {
    async fn finish(&self, number: u64, mut job: JoinHandle<ToolResult>) -> Answer {
        match timeout(PATIENCE, &mut job).await {
            Ok(result) => answer(&result.unwrap_or_else(|_| failure("the tool broke off"))),
            Err(_) => {
                self.late.lock().await.insert(number, job);
                let text = format!("Not finished yet; perhaps the user has to allow it first. Go on with: maisbot wait {number}");
                Answer { text, ..Default::default() }
            }
        }
    }

    async fn run(&self, wish: Wish) -> Result<Answer> {
        let words: Vec<_> = wish.words.iter().map(String::as_str).collect();
        let text = |text| Ok(Answer { text, ..Default::default() });
        match words[..] {
            [] | ["help" | "--help" | "-h"] => text(format!("{HELP}\n\n{}", self.toolbox.find(""))),
            ["help", name] | [name, "help" | "--help" | "-h"] => text(describe(&self.toolbox, name)?),
            ["tools", ..] => text(self.toolbox.find(&words[1..].join(" "))),
            ["wait", number] => {
                let number = number.parse().context("write the number that you got")?;
                let Some(job) = self.late.lock().await.remove(&number) else { bail!("nothing waits under this number") };
                Ok(self.finish(number, job).await)
            }
            [name, ..] => {
                let spec = self.toolbox.spec(name).with_context(|| format!("there is no {name}; see maisbot help"))?;
                let schema = serde_json::from_str(&spec.schema).unwrap_or_default();
                let arguments = arguments(&wish.words[1..], &schema)?;
                let (work, name) = (self.clone(), name.to_owned());
                let job = tokio::spawn(async move {
                    let arguments = Value::from(arguments).to_string();
                    work.hub.call_tool(&work.toolbox, (&work.session, work.turn), &name, &arguments, work.over).await
                });
                Ok(self.finish(wish.number, job).await)
            }
        }
    }

    /// Listens until the connection to the VM ends.
    async fn listen(&self) -> Result<()> {
        let link = self.hub.machine(&self.session, false).await?;
        let mut exec = link.open(&self.session, ExecSpec::new(["python3", "-c", RELAY])).await?;
        let input = exec.input();
        let (to, mut answers) = mpsc::unbounded_channel::<Answer>();
        let (mut line, mut running) = (Vec::new(), JoinSet::new());
        loop {
            let output = tokio::select! {
                output = exec.next() => output,
                Some(answer) = answers.recv() => {
                    let mut line = serde_json::to_vec(&answer)?;
                    line.push(b'\n');
                    for part in line.chunks(maisbot_protocol::CHUNK) {
                        input.send(ExecInput::Data(serde_bytes::ByteBuf::from(part))).await?;
                    }
                    continue;
                }
                Some(_) = running.join_next() => continue,
            };
            let data = match output {
                ExecOutput::Stdout(data) => data,
                ExecOutput::Stderr(text) => {
                    tracing::debug!("relay: {}", String::from_utf8_lossy(&text));
                    continue;
                }
                ExecOutput::Exit(code) => bail!("it ended with code {code}"),
                ExecOutput::Failed(error) => bail!(error),
            };
            line.extend_from_slice(&data);
            if line.len() > LINE {
                bail!("a wish is too long");
            }
            while let Some(end) = line.iter().position(|byte| *byte == b'\n') {
                let wish: Vec<u8> = line.drain(..=end).collect();
                let Ok(wish) = serde_json::from_slice::<Wish>(&wish) else { continue };
                let (work, to) = (self.clone(), to.clone());
                running.spawn(async move {
                    let number = wish.number;
                    let answer = work.run(wish).await;
                    let answer =
                        answer.unwrap_or_else(|error| Answer { text: format!("{error:#}"), code: 1, ..Default::default() });
                    to.send(Answer { number, ..answer }).ok();
                });
            }
        }
    }
}

/// Answers the command for as long as it is polled.
pub async fn serve(hub: Arc<Hub>, session: String, turn: i64, toolbox: Arc<Toolbox>, over: watch::Receiver<()>) {
    let work = Work { hub, session, turn, toolbox, over, late: Default::default() };
    loop {
        if let Err(error) = work.listen().await {
            tracing::debug!(session = work.session, "the command maisbot does not listen: {error:#}");
        }
        tokio::time::sleep(AGAIN).await;
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn arguments_are_read_as_the_tool_wants_them() {
        let schema = json!({"properties": {"title": {"type": "string"}, "count": {"type": "integer"},
            "on": {"type": "boolean"}}});
        let read = |words: &[&str]| arguments(&words.iter().map(|word| (*word).into()).collect::<Vec<_>>(), &schema);
        assert_eq!(
            Value::from(read(&["title=12", "--count=3", "x=a=b"]).unwrap()),
            json!({"title": "12", "count": 3, "x": "a=b"})
        );
        assert_eq!(
            Value::from(read(&["--title", "a = b", "--on", "--count", "3"]).unwrap()),
            json!({"title": "a = b", "on": true, "count": 3})
        );
        assert_eq!(Value::from(read(&[r#"{"count": 3}"#]).unwrap()), json!({"count": 3}));
        assert!(read(&["title"]).is_err() && read(&["--title"]).is_err() && read(&["{"]).is_err());
        assert!(read(&[]).unwrap().is_empty());
    }

    #[test]
    fn answers_keep_text_and_pictures() {
        let content = json!([{"type": "text", "text": "a"}, {"type": "image", "mimeType": "image/png", "data": "eA=="}]);
        let answer = answer(&ToolResult { content: content.to_string(), failed: true });
        assert_eq!((answer.text.as_str(), answer.code, answer.pictures), ("a", 1, vec![("png".into(), "eA==".into())]));
    }

    #[test]
    fn a_tool_is_explained_in_a_few_lines() {
        let schema =
            json!({"required": ["a"], "properties": {"a": {"type": "string", "description": "Name"}, "b": {"type": "integer"}}});
        assert_eq!(explain(&schema), "  a (string, needed) Name\n  b (integer)");
        assert_eq!(explain(&json!({})), "no arguments");
    }
}
