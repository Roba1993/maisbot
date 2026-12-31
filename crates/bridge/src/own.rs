//! Maisbot's own agent, for model servers of the user. It has four tools for the VM and what the hub offers, keeps the
//! chat itself, and says little to the model, because local models have little room.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use maisbot_protocol::{AgentEvent, Earlier, Effort, Fill, ModelServer, Turn, Usage};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::{
    Events, Settings,
    offers::{Access, Offers},
    show,
    summary::{self, Summary, is_from_user, shorten},
};

const PROMPT: &str = "You are an agent of Maisbot and work on the user's task until it is done. Use your tools instead of \
    guessing, and check your work before you say that it is done. Do what was asked and nothing beyond it. If a tool fails, \
    read the error and try something else. End with a short answer in the language of the user: what you found or changed, \
    and what is still open.";

/// How much a model keeps in mind if the user did not say it.
const CONTEXT: usize = 32_768;
/// Characters per token, rather too few, so that the estimate is rather too high.
pub const CHARS: usize = 3;
/// A picture in tokens, about.
const PICTURE: usize = 1_500;
/// A computer at home may first load the model and read a long chat before it says anything.
const SILENCE: Duration = Duration::from_secs(15 * 60);
/// Requests to the model in one turn.
const ROUNDS: usize = 300;
/// Small models sometimes do the same thing again and again.
const REPEATS: usize = 6;

pub struct Own {
    http: reqwest::Client,
    folder: PathBuf,
    /// Address and name of models that refused pictures.
    blind: Mutex<HashSet<(String, String)>>,
    /// The same for models that do not know how long they should think: how many ways of `think` they refused,
    /// with and without `quick`.
    simple: Mutex<HashMap<(String, String, bool), usize>>,
}

/// Ways to say how long a model should think. Servers know both, only the first, or none.
fn think(body: &mut Value, effort: Effort, quick: bool, refused: usize) {
    if refused < 2 {
        body["reasoning_effort"] = json!(match effort {
            // For Ollama, "low" is thinking like any other. Not every server knows "none".
            Effort::Low if quick && refused < 1 => "none",
            Effort::Low => "low",
            _ => "high",
        });
    }
    if refused < 1 {
        // Local servers hand this to the model, for example Qwen, which can also answer without thinking.
        body["chat_template_kwargs"] = json!({"enable_thinking": effort != Effort::Low});
    }
}

/// What the model said in one request.
#[derive(Debug, Default)]
struct Answer {
    text: String,
    /// Some servers want to get the thoughts back, under the name that they gave them.
    thoughts: Option<(&'static str, String)>,
    calls: Vec<Call>,
    usage: Option<Usage>,
    /// Whether it was cut off because there was no more room.
    cut: bool,
}

#[derive(Debug, Default, Clone, PartialEq)]
struct Call {
    id: String,
    name: String,
    arguments: String,
}

/// Why the model gave no answer.
enum Refused {
    Pictures,
    /// How long it should think.
    Effort,
    TooLong,
    /// It only thought, without an end.
    Circles,
    Other(anyhow::Error),
}

impl From<anyhow::Error> for Refused {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

/// Takes out thoughts that a server leaves in the text as `<think>…</think>`.
#[derive(Default)]
struct Visible {
    held: String,
    thinking: bool,
    started: bool,
}

impl Visible {
    const OPEN: &str = "<think>";
    const CLOSE: &str = "</think>";

    /// What can be shown after this part arrived.
    fn add(&mut self, part: &str) -> String {
        self.held.push_str(part);
        if self.thinking {
            let Some(end) = self.held.find(Self::CLOSE) else { return String::new() };
            self.held.drain(..end + Self::CLOSE.len());
            self.thinking = false;
        }
        if !self.started {
            // Only at the start; later it is a text about such marks.
            let start = self.held.trim_start();
            if let Some(rest) = start.strip_prefix(Self::OPEN) {
                (self.held, self.thinking, self.started) = (rest.into(), true, false);
                return self.add("");
            }
            if start.len() < Self::OPEN.len() && Self::OPEN.starts_with(start) {
                return String::new();
            }
            (self.held, self.started) = (start.into(), true);
        }
        std::mem::take(&mut self.held)
    }

    fn end(&mut self) -> String {
        if self.thinking { String::new() } else { std::mem::take(&mut self.held).trim_start().into() }
    }
}

impl Answer {
    /// Takes in one event of the stream. Returns the part of the text that is new.
    fn add(&mut self, event: &Value, visible: &mut Visible) -> Result<String> {
        if let Some(error) = event.get("error").filter(|error| !error.is_null()) {
            bail!("{}", error["message"].as_str().or(error.as_str()).unwrap_or("the model failed"));
        }
        if let Some(usage) = event["usage"].as_object() {
            let count = |name: &str| usage.get(name).and_then(Value::as_u64).unwrap_or(0);
            self.usage = Some(Usage { input: count("prompt_tokens"), output: count("completion_tokens") });
        }
        let choice = &event["choices"][0];
        self.cut |= choice["finish_reason"] == "length";
        // Servers that do not stream send a whole message.
        let delta = if choice["delta"].is_object() { &choice["delta"] } else { &choice["message"] };
        for name in ["reasoning_content", "reasoning"] {
            if let Some(part) = delta[name].as_str().filter(|part| !part.is_empty()) {
                self.thoughts.get_or_insert((name, String::new())).1.push_str(part);
                break;
            }
        }
        for (place, call) in delta["tool_calls"].as_array().into_iter().flatten().enumerate() {
            let place = call["index"].as_u64().map_or(place, |index| index as usize).min(127);
            let id = call["id"].as_str().unwrap_or_default();
            // Some servers give every call the same number.
            let other = self.calls.get(place).is_some_and(|known| !id.is_empty() && !known.id.is_empty() && known.id != id);
            let place = if other { self.calls.len() } else { place };
            if self.calls.len() <= place {
                self.calls.resize(place + 1, Call::default());
            }
            let known = &mut self.calls[place];
            if known.id.is_empty() {
                known.id = id.into();
            }
            if known.name.is_empty() {
                known.name = call["function"]["name"].as_str().unwrap_or_default().into();
            }
            match &call["function"]["arguments"] {
                Value::String(part) => known.arguments.push_str(part),
                Value::Null => {}
                whole => known.arguments = whole.to_string(),
            }
        }
        let part = visible.add(delta["content"].as_str().unwrap_or_default());
        self.text.push_str(&part);
        Ok(part)
    }

    /// Some servers lose the mark at the start of the thoughts, so only their end tells what they were.
    fn forget_thoughts(&mut self) {
        if let Some((_, rest)) = self.text.rsplit_once(Visible::CLOSE) {
            self.text = rest.trim_start().into();
        }
    }

    fn message(&self) -> Value {
        let mut message = json!({"role": "assistant", "content": self.text});
        if let Some((name, text)) = &self.thoughts {
            message[*name] = json!(text);
        }
        if !self.calls.is_empty() {
            let call = |call: &Call| {
                let function = json!({"name": call.name, "arguments": call.arguments});
                json!({"id": call.id, "type": "function", "function": function})
            };
            message["tool_calls"] = self.calls.iter().map(call).collect();
        }
        message
    }
}

fn user(text: &str, pictures: Vec<Value>) -> Value {
    if pictures.is_empty() {
        return json!({"role": "user", "content": text});
    }
    let parts: Vec<_> = [json!({"type": "text", "text": text})].into_iter().chain(pictures).collect();
    json!({"role": "user", "content": parts})
}

fn picture(kind: &str, data: &str) -> Value {
    json!({"type": "image_url", "image_url": {"url": format!("data:{kind};base64,{data}")}})
}

/// Tokens of a message, about.
pub fn size(message: &Value) -> usize {
    let content = match &message["content"] {
        Value::Array(parts) => parts
            .iter()
            .map(|part| if part["type"] == "image_url" { PICTURE * CHARS } else { part["text"].as_str().map_or(0, str::len) })
            .sum(),
        content => content.as_str().map_or(0, str::len),
    };
    let calls = if message["tool_calls"].is_null() { 0 } else { message["tool_calls"].to_string().len() };
    (content + calls) / CHARS + 8
}

pub fn sizes(chat: &[Value]) -> usize {
    chat.iter().map(size).sum()
}

/// Replaces pictures by a note. Returns whether there were any.
pub fn without_pictures(chat: &mut [Value], note: &str) -> bool {
    let mut any = false;
    for part in chat.iter_mut().filter_map(|message| message["content"].as_array_mut()).flatten() {
        if part["type"] == "image_url" {
            (*part, any) = (json!({"type": "text", "text": note}), true);
        }
    }
    any
}

/// A stopped turn leaves calls without an answer, which servers refuse.
fn repair(chat: &mut Vec<Value>) {
    let Some(last) = chat.iter().rposition(|message| message["role"] == "assistant") else { return };
    let answered: HashSet<String> =
        chat[last + 1..].iter().filter_map(|message| message["tool_call_id"].as_str().map(Into::into)).collect();
    let open: Vec<_> = chat[last]["tool_calls"].as_array().into_iter().flatten().filter_map(|call| call["id"].as_str()).collect();
    let open: Vec<_> = open.into_iter().filter(|id| !answered.contains(*id)).map(str::to_owned).collect();
    let place = last + 1 + answered.len();
    for id in open {
        chat.insert(place, json!({"role": "tool", "tool_call_id": id, "content": "[stopped before it had an answer]"}));
    }
}

/// The name of the file is made here, but it comes back through the hub.
fn is_thread(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The chat, and how many tokens it had for the model.
#[derive(Default, Serialize, Deserialize)]
struct Kept {
    chat: Vec<Value>,
    known: usize,
}

fn load(folder: &Path, thread: &str) -> Option<Kept> {
    let text = is_thread(thread).then(|| std::fs::read(folder.join(thread)).ok())??;
    // Earlier versions stored only the messages.
    let old = || Some(Kept { chat: serde_json::from_slice(&text).ok()?, known: 0 });
    serde_json::from_slice(&text).ok().or_else(old)
}

fn store(folder: &Path, thread: &str, chat: &[Value], known: usize) -> Result<()> {
    let (file, new) = (folder.join(thread), folder.join(format!("{thread}.new")));
    std::fs::write(&new, json!({"chat": chat, "known": known}).to_string())?;
    Ok(std::fs::rename(new, file)?)
}

/// Why the chat should get shorter.
#[derive(Clone, Copy, PartialEq)]
enum Why<'a> {
    /// Only if it has grown close to what the model can keep in mind.
    Grown,
    /// The server refused it.
    TooLong,
    /// The user wants it, and may say what matters.
    Wished(Option<&'a str>),
}

/// Who answers, and what the requests have in common.
struct Talk<'a> {
    server: &'a ModelServer,
    model: &'a str,
    system: String,
    tools: Vec<Value>,
    context: usize,
    effort: Option<Effort>,
    /// With little effort, it should not think at all.
    quick: bool,
}

impl Own {
    pub fn new(settings: &Settings) -> Result<Self> {
        let folder = settings.own_home.clone();
        std::fs::create_dir_all(&folder)?;
        // A redirect could carry the key to somebody else.
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .build()?;
        Ok(Self { http, folder, blind: Default::default(), simple: Default::default() })
    }

    async fn ask(&self, talk: &Talk<'_>, chat: &[Value], tools: bool, mut show: impl FnMut(String)) -> Result<Answer, Refused> {
        let system = json!({"role": "system", "content": talk.system});
        let messages: Vec<_> = [&system].into_iter().chain(chat).collect();
        let mut body =
            json!({"model": talk.model, "messages": messages, "stream": true, "stream_options": {"include_usage": true}});
        if tools && !talk.tools.is_empty() {
            body["tools"] = json!(talk.tools);
        }
        let eyes = (talk.server.address.clone(), talk.model.to_owned());
        let way = (eyes.0.clone(), eyes.1.clone(), talk.quick);
        let refused = self.simple.lock().unwrap().get(&way).copied().unwrap_or(0);
        if let Some(effort) = talk.effort {
            think(&mut body, effort, talk.quick, refused);
        }
        let mut call = self
            .http
            .post(format!("{}/chat/completions", talk.server.address))
            .header("content-type", "application/json")
            .body(body.to_string());
        if let Some(key) = &talk.server.key {
            call = call.bearer_auth(key);
        }
        let name = &talk.server.name;
        let answer = timeout(SILENCE, call.send()).await.ok().and_then(Result::ok);
        let mut response = answer.ok_or_else(|| anyhow!("the server of {name} is not reachable"))?;
        let status = response.status();
        if !status.is_success() {
            let text = response.text().await.unwrap_or_default();
            let error = serde_json::from_str::<Value>(&text).unwrap_or_default();
            let error = error["error"]["message"].as_str().or(error["error"].as_str()).unwrap_or(&text).to_owned();
            let says = |words: &[&str]| words.iter().any(|word| error.to_lowercase().contains(word));
            let pictures = chat.iter().any(|message| message["content"].is_array());
            return Err(match () {
                () if says(&["context length", "context size", "context window", "maximum context", "too long", "n_ctx"]) => {
                    Refused::TooLong
                }
                () if talk.effort.is_some() && refused < 2 && matches!(status.as_u16(), 400 | 422) => {
                    self.simple.lock().unwrap().insert(way, refused + 1);
                    Refused::Effort
                }
                // Servers say this in many ways, so with pictures every refusal of the request counts.
                () if pictures && (status.is_server_error() || matches!(status.as_u16(), 400 | 404 | 415 | 422)) => {
                    Refused::Pictures
                }
                () => anyhow!("{name} answers with {status}: {}", show::short(&error)).into(),
            });
        }
        let (mut answer, mut visible, mut rest) = (Answer::default(), Visible::default(), Vec::new());
        let mut ended = false;
        // About one token each.
        let (mut thoughts, patience) = (0, (talk.context / 4).clamp(6_000, 16_000));
        loop {
            let chunk = timeout(SILENCE, response.chunk()).await.context("the model does not answer")?;
            let Some(chunk) = chunk.context("the answer broke off")? else { break };
            rest.extend_from_slice(&chunk);
            while let Some(end) = rest.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = rest.drain(..=end).collect();
                let Some(data) = line.trim_ascii().strip_prefix(b"data:") else { continue };
                ended |= data.trim_ascii() == b"[DONE]";
                let Ok(event) = serde_json::from_slice::<Value>(data) else { continue };
                ended |= event["choices"][0]["finish_reason"].is_string();
                let part = answer.add(&event, &mut visible)?;
                if !part.is_empty() {
                    show(part);
                }
                if answer.text.trim().is_empty() && answer.calls.is_empty() {
                    thoughts += 1;
                    if thoughts > patience {
                        // Without the connection the server stops too.
                        return Err(Refused::Circles);
                    }
                }
            }
        }
        if !ended {
            // Perhaps the whole answer at once.
            let event = serde_json::from_slice::<Value>(&rest).ok().filter(|event| event["choices"].is_array());
            let part = answer.add(&event.context("the answer of the model broke off")?, &mut visible)?;
            show(part);
        }
        let last = visible.end();
        answer.text.push_str(&last);
        if !last.is_empty() {
            show(last);
        }
        answer.forget_thoughts();
        answer.calls.retain(|call| !call.name.is_empty());
        for call in answer.calls.iter_mut().filter(|call| call.id.is_empty()) {
            call.id = format!("call_{:08x}", rand::random::<u32>());
        }
        Ok(answer)
    }

    /// Carries the summary on with what stands in these lines. False if the model did not manage it; then it stays as it was.
    async fn sum_up(
        &self,
        talk: &Talk<'_>,
        summary: &mut Summary,
        lines: &[String],
        hint: Option<&str>,
        usage: &mut Usage,
        send: &Events,
    ) -> Result<bool> {
        send.send(AgentEvent::SummingUp);
        let quick = Talk { system: summary::SYSTEM.into(), tools: Vec::new(), effort: Some(Effort::Low), quick: true, ..*talk };
        let words = (talk.context / 16).clamp(150, 1_200);
        let most = talk.context * CHARS / 5;
        let mut parts: VecDeque<_> = summary::parts(lines, talk.context * CHARS / 2).into();
        let mut text = summary.text.clone();
        while let Some(part) = parts.pop_front() {
            let (mut tries, mut new) = (0, None);
            while new.is_none() {
                tries += 1;
                // One that got too long is wished shorter.
                let wish = summary::request(&text, &part, hint, words / tries);
                match self.ask(&quick, &[user(&wish, Vec::new())], false, |_| {}).await {
                    Ok(answer) => {
                        let more = answer.usage.unwrap_or_default();
                        (usage.input, usage.output) = (usage.input + more.input, usage.output + more.output);
                        let good = !answer.cut && !answer.text.trim().is_empty() && answer.text.len() <= most;
                        new = good.then(|| answer.text.trim().to_owned());
                    }
                    Err(Refused::TooLong) if part.len() > 2_000 => {
                        let halves = summary::parts(std::slice::from_ref(&part), part.chars().count().div_ceil(2));
                        halves.into_iter().rev().for_each(|half| parts.push_front(half));
                        break;
                    }
                    Err(Refused::Other(error)) => return Err(error),
                    // Asked again in another way.
                    Err(Refused::Effort) => tries -= 1,
                    // This took minutes, so not as often.
                    Err(Refused::Circles) => tries += 1,
                    Err(_) => {}
                }
                if new.is_none() && tries >= 4 {
                    return Ok(false);
                }
            }
            text = new.unwrap_or(text);
        }
        summary.text = text;
        Ok(true)
    }

    /// Makes room in the chat. `known` is how many tokens it has for the model, 0 if nobody has counted yet.
    async fn fit(
        &self,
        talk: &Talk<'_>,
        chat: &mut Vec<Value>,
        known: &mut usize,
        why: Why<'_>,
        usage: &mut Usage,
        send: &Events,
    ) -> Result<()> {
        let fixed = (talk.system.len() + talk.tools.iter().map(|tool| tool.to_string().len()).sum::<usize>()) / CHARS;
        // What the server counted is better than an estimate.
        let estimate = fixed + sizes(chat);
        let before = if *known > 0 { *known } else { estimate };
        let now = |chat: &[Value]| before * (fixed + sizes(chat)) / estimate.max(1);
        if why == Why::Grown && before <= talk.context * 3 / 4 {
            return Ok(());
        }
        let (mut summary, first) = Summary::of(chat);
        let mut lines: Vec<_> = chat.iter().map(summary::line).collect();
        shorten(chat);
        *known = now(chat);
        // Otherwise it would be full again after the next step.
        if why == Why::Grown && *known <= talk.context / 2 {
            return Ok(());
        }
        let keep = talk.context / 4;
        let keep = if let Why::Wished(_) = why { keep.min(sizes(&chat[first..]) / 2) } else { keep };
        let start = summary::cut(chat, first, keep);
        if let Why::Wished(_) = why {
            ensure!(start > first, "there is nothing to sum up yet");
        }
        let mut end = chat.split_off(start);
        summary::squeeze(&mut end, talk.context / 3);
        if start > first {
            let newer = chat[first..].iter().rfind(|message| is_from_user(message));
            let stays = end.iter().any(is_from_user);
            // The task that the summary held is over, so it is only a part of the story now.
            if (stays || newer.is_some())
                && let Some(old) = summary.task.take()
            {
                lines[first].insert_str(0, &format!("[User]: {old}\n\n"));
            }
            if !stays && let Some(task) = newer {
                summary.task = Some(show::middle_cut(&show::text_of(&task["content"]), talk.context / 4));
            }
            summary.add_files(&chat[first..]);
            let hint = if let Why::Wished(hint) = why { hint } else { None };
            if !self.sum_up(talk, &mut summary, &lines[first..start], hint, usage, send).await? {
                ensure!(!matches!(why, Why::Wished(_)), "{} did not manage to sum up the chat", talk.model);
                // The end of it is better than nothing.
                let story = lines[first..start].join("\n\n");
                let skipped = story.chars().count().saturating_sub(talk.context * CHARS / 8);
                let rest: String = story.chars().skip(skipped).collect();
                summary.text = format!("{}\n\nThe end of what happened after that:\n{rest}", summary.text);
                send.send(AgentEvent::Note {
                    text: format!("{} did not manage to sum up the chat, so older parts of it are left out", talk.model),
                });
            }
        }
        let summed = start > first || first > 0;
        *chat = if summed { summary.messages(end.first()) } else { Vec::new() };
        chat.append(&mut end);
        *known = now(chat);
        if start > first {
            send.send(AgentEvent::Summary { text: summary.shown(), before: before as u64, after: *known as u64 });
        }
        Ok(())
    }

    /// Runs one tool. Returns text for the model, and pictures.
    async fn run(&self, offers: &Offers, access: Option<&Access>, call: &Call, send: &Events) -> (String, Vec<Value>) {
        let input = if call.arguments.trim().is_empty() { Ok(json!({})) } else { serde_json::from_str::<Value>(&call.arguments) };
        send.send(show::tool(&call.id, &call.name, input.as_ref().unwrap_or(&json!({"command": call.arguments}))));
        let work = async {
            let input = input.map_err(|error| anyhow!("the arguments are no valid JSON: {error}"))?;
            let access = access.with_context(|| format!("there is no tool {}", call.name))?;
            offers.call(&access.key, &call.name, &input).await
        };
        let (content, failed) = match work.await {
            Ok(done) => done,
            Err(error) => (json!([{"type": "text", "text": format!("{error:#}")}]), true),
        };
        let mut text = show::text_of(&content);
        send.send(show::output(&call.id, &text, failed));
        if failed {
            text = format!("Error: {text}");
        }
        let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default().iter().filter(|block| block["type"] == "image");
        let pictures = blocks.filter_map(|block| Some(picture(block["mimeType"].as_str()?, block["data"].as_str()?)));
        (text, pictures.collect())
    }

    pub async fn turn(&self, turn: &Turn, offers: &Offers, access: Option<&Access>, send: &Events) -> Result<()> {
        let server = turn.server.as_ref().context("this turn has no model server")?;
        let model = turn.model.as_deref().context("choose a model for this AI")?;
        let tools = if let Some(access) = access { offers.list(&access.key).await? } else { Vec::new() };
        let function = |tool: Value| {
            let function = json!({"name": tool["name"], "description": tool["description"], "parameters": tool["inputSchema"]});
            json!({"type": "function", "function": function})
        };
        let system = [PROMPT.into(), crate::hint(turn, access.is_some())].join("\n\n");
        let mut talk = Talk {
            server,
            model,
            system: system.trim_end().into(),
            tools: tools.into_iter().map(function).collect(),
            context: server.context.map_or(CONTEXT, |context| context as usize),
            effort: turn.effort,
            quick: false,
        };

        let (thread, Kept { mut chat, mut known }) = match &turn.thread {
            // The hub then sends what the new chat misses.
            Some(thread) => match load(&self.folder, thread) {
                Some(kept) => (thread.clone(), kept),
                None => {
                    send.fail("no rollout found for thread".into());
                    return Ok(());
                }
            },
            None => (rand::random::<[u8; 16]>().iter().map(|byte| format!("{byte:02x}")).collect(), Kept::default()),
        };
        repair(&mut chat);
        let mut usage = Usage::default();
        let fill = |known: usize, context: usize| AgentEvent::Fill { fill: Fill { used: known as u64, size: context as u64 } };
        if turn.summarize {
            let hint = Some(turn.prompt.trim()).filter(|hint| !hint.is_empty());
            self.fit(&talk, &mut chat, &mut known, Why::Wished(hint), &mut usage, send).await?;
            store(&self.folder, &thread, &chat, known)?;
            send.send(fill(known, talk.context));
            send.send(AgentEvent::Done { usage });
            return Ok(());
        }
        let mut prompt = turn.prompt.clone();
        if let Some(Earlier { summary, lines }) = &turn.earlier {
            let mut summary = Summary::read(summary.as_deref().unwrap_or_default());
            if !self.sum_up(&talk, &mut summary, lines, None, &mut usage, send).await? {
                send.send(AgentEvent::Note { text: format!("{model} did not manage to sum up what came before") });
            } else {
                send.send(AgentEvent::Summary { text: summary.shown(), before: 0, after: 0 });
            }
            if chat.is_empty() {
                chat = summary.messages(None);
            } else if !summary.text.is_empty() {
                prompt = format!("Summary of what happened first while you were away:\n{}\n\n{prompt}", summary.shown());
            }
        }
        let pictures = turn.pictures.iter().map(|one| picture(&one.kind, &one.data)).collect();
        chat.push(user(&prompt, pictures));
        if known > 0 {
            known += size(&chat[chat.len() - 1]);
        }
        store(&self.folder, &thread, &chat, known)?;
        send.send(AgentEvent::Thread { id: thread.clone() });

        let eyes = (server.address.clone(), model.to_owned());
        let (mut last, mut repeats) = (Vec::new(), 0);
        let (mut squeezed, mut circles, mut empty) = (0, 0, false);
        for _ in 0..ROUNDS {
            const DECIDE: &str = "[You thought for very long without doing anything. Decide now: use a tool or answer.]";
            const GO_ON: &str = "[Your answer was empty. Do the next step, or say in a sentence what you did.]";
            const UNSEEN: &str = "[a picture that you cannot see, because this model takes no pictures; tell the user]";
            let blind = self.blind.lock().unwrap().contains(&eyes);
            if blind && without_pictures(&mut chat, UNSEEN) {
                send.send(AgentEvent::Note { text: format!("the model {model} cannot see pictures") });
            }
            self.fit(&talk, &mut chat, &mut known, Why::Grown, &mut usage, send).await?;
            let hint = if circles > 0 { Some(DECIDE) } else { empty.then_some(GO_ON) };
            if let Some(hint) = hint {
                chat.push(user(hint, Vec::new()));
            }
            let answer = self.ask(&talk, &chat, true, |text| send.send(AgentEvent::Delta { text })).await;
            if hint.is_some() {
                chat.pop();
            }
            let answer = match answer {
                Ok(answer) => answer,
                Err(Refused::Circles) if circles < 2 => {
                    circles += 1;
                    send.send(AgentEvent::Note {
                        text: format!("{model} thought too long without a result; asked it to decide"),
                    });
                    continue;
                }
                Err(Refused::Circles) => bail!("{model} only thinks in circles; try a smaller step or another model"),
                // At most twice; then nothing about it is said any more.
                Err(Refused::Effort) => continue,
                Err(Refused::Pictures) if !blind => {
                    self.blind.lock().unwrap().insert(eyes.clone());
                    continue;
                }
                Err(Refused::TooLong) if squeezed < 2 => {
                    squeezed += 1;
                    // It keeps less in mind than the settings say.
                    talk.context = (talk.context / 2).max(4_096);
                    self.fit(&talk, &mut chat, &mut known, Why::TooLong, &mut usage, send).await?;
                    continue;
                }
                Err(Refused::Other(error)) => return Err(error),
                Err(_) => bail!("the chat is too long for {model}; give it more context or start a new session"),
            };
            (squeezed, circles) = (0, 0);
            let new = answer.usage.unwrap_or_default();
            (usage.input, usage.output) = (usage.input + new.input, usage.output + new.output);
            let nothing = answer.calls.is_empty() && answer.text.trim().is_empty() && !answer.cut;
            if nothing && !empty {
                // Small models do that after a step. It stays out of the chat, so that they do not repeat it.
                empty = true;
                continue;
            }
            empty = false;
            if nothing {
                bail!("the model gave an empty answer");
            }
            chat.push(answer.message());
            known = (new.input + new.output) as usize;
            store(&self.folder, &thread, &chat, known)?;
            if !answer.text.trim().is_empty() {
                send.send(AgentEvent::Text { text: answer.text.trim().into() });
            }
            if answer.calls.is_empty() {
                if answer.cut {
                    bail!("the answer broke off, because the model has no more room; give it more context");
                }
                send.send(fill(known, talk.context));
                send.send(AgentEvent::Done { usage });
                return Ok(());
            }
            let same = |a: &[Call], b: &[Call]| {
                a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (&a.name, &a.arguments) == (&b.name, &b.arguments))
            };
            repeats = if same(&last, &answer.calls) { repeats + 1 } else { 0 };
            if repeats >= REPEATS {
                bail!("the model does the same thing again and again: {}", answer.calls[0].name);
            }
            let (mut seen, before, mut asked) = (Vec::new(), chat.len(), false);
            for call in &answer.calls {
                let (mut text, pictures) = self.run(offers, access, call, send).await;
                // The next message is the answer. Small models would go on without it.
                asked |= matches!(&*call.name, "ask_user" | "propose_plan") && !text.starts_with("Error:");
                if repeats >= 2 {
                    text.push_str("\n\n[You did exactly this several times. The result will not change; do something else.]");
                }
                // One output may not fill the whole memory.
                let text = show::middle_cut(&text, (talk.context * CHARS / 4).min(60_000));
                chat.push(json!({"role": "tool", "tool_call_id": call.id, "content": text}));
                seen.extend(pictures);
            }
            if !seen.is_empty() {
                // Answers of tools can only hold text.
                chat.push(user(summary::SEEN, seen));
            }
            if known > 0 {
                known += sizes(&chat[before..]);
            }
            store(&self.folder, &thread, &chat, known)?;
            if asked {
                send.send(fill(known, talk.context));
                send.send(AgentEvent::Done { usage });
                return Ok(());
            }
            last = answer.calls;
        }
        bail!("the task took more than {ROUNDS} steps; write that it should go on if you want that")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_less_about_thinking_after_each_refusal() {
        let said = |effort, quick, refused| {
            let mut body = json!({});
            think(&mut body, effort, quick, refused);
            body
        };
        let all = json!({"reasoning_effort": "low", "chat_template_kwargs": {"enable_thinking": false}});
        assert_eq!(said(Effort::Low, false, 0), all);
        assert_eq!(said(Effort::Max, false, 1), json!({"reasoning_effort": "high"}));
        assert_eq!(said(Effort::High, false, 2), json!({}));
        assert_eq!(said(Effort::Low, true, 0)["reasoning_effort"], "none");
        assert_eq!(said(Effort::Low, true, 1), json!({"reasoning_effort": "low"}));
    }

    fn read(events: &[Value]) -> (Answer, String) {
        let (mut answer, mut visible, mut shown) = (Answer::default(), Visible::default(), String::new());
        for event in events {
            shown.push_str(&answer.add(event, &mut visible).unwrap());
        }
        shown.push_str(&visible.end());
        (answer, shown)
    }

    fn part(delta: Value) -> Value {
        json!({"choices": [{"delta": delta}]})
    }

    #[test]
    fn answers_come_together_from_their_parts() {
        let call = |index: u64, id: Option<&str>, name: Option<&str>, arguments: &str| {
            part(json!({"tool_calls": [{"index": index, "id": id, "function": {"name": name, "arguments": arguments}}]}))
        };
        let (answer, shown) = read(&[
            part(json!({"reasoning": "hm"})),
            part(json!({"content": "Hel"})),
            part(json!({"content": "lo"})),
            call(0, Some("a"), Some("Bash"), "{\"comm"),
            call(0, None, None, "and\": \"ls\"}"),
            call(0, Some("b"), Some("Read"), "{}"),
            json!({"choices": [], "usage": {"prompt_tokens": 5, "completion_tokens": 2}}),
        ]);
        assert_eq!((answer.text.as_str(), shown.as_str()), ("Hello", "Hello"));
        assert_eq!(answer.usage, Some(Usage { input: 5, output: 2 }));
        let calls: Vec<_> = answer.calls.iter().map(|call| (&*call.id, &*call.name, &*call.arguments)).collect();
        assert_eq!(calls, [("a", "Bash", "{\"command\": \"ls\"}"), ("b", "Read", "{}")]);
        assert_eq!(answer.message()["reasoning"], "hm");
        assert!(Answer::default().add(&json!({"error": {"message": "x"}}), &mut Visible::default()).is_err());
    }

    #[test]
    fn thoughts_in_the_text_stay_hidden() {
        let shown = |parts: &[&str]| read(&parts.iter().map(|text| part(json!({"content": text}))).collect::<Vec<_>>()).1;
        assert_eq!(shown(&["<th", "ink>a", "b</thi", "nk>\n\nHi", " there"]), "Hi there");
        assert_eq!(shown(&["<", "b> and <think>"]), "<b> and <think>");
        assert_eq!(shown(&["<think>only"]), "");
        let mut answer = Answer { text: "hm, so\n</think>\n\nHi".into(), ..Default::default() };
        answer.forget_thoughts();
        assert_eq!(answer.text, "Hi");
    }

    #[test]
    fn stopped_calls_get_an_answer() {
        let call = |id: &str| json!({"id": id, "type": "function", "function": {"name": "Bash", "arguments": "{}"}});
        let mut chat = vec![
            json!({"role": "assistant", "content": "", "tool_calls": [call("1"), call("2")]}),
            json!({"role": "tool", "tool_call_id": "1", "content": "x"}),
        ];
        repair(&mut chat);
        assert_eq!((chat.len(), &chat[2]["tool_call_id"]), (3, &json!("2")));
        repair(&mut chat);
        assert_eq!(chat.len(), 3);
    }

    #[test]
    fn chats_of_earlier_versions_can_be_read() {
        let folder = std::env::temp_dir().join(format!("maisbot-own-{:08x}", rand::random::<u32>()));
        std::fs::create_dir(&folder).unwrap();
        let (id, chat) = ("0a".repeat(16), vec![json!({"role": "user", "content": "x"})]);
        std::fs::write(folder.join(&id), json!(chat).to_string()).unwrap();
        let kept = load(&folder, &id).unwrap();
        assert_eq!((&kept.chat, kept.known), (&chat, 0));
        store(&folder, &id, &chat, 7).unwrap();
        let kept = load(&folder, &id).unwrap();
        assert_eq!((kept.chat, kept.known), (chat, 7));
        std::fs::remove_dir_all(&folder).unwrap();
    }

    #[test]
    fn only_own_names_become_files() {
        assert!(is_thread(&"0a".repeat(16)));
        assert!(!is_thread("../../etc/passwd") && !is_thread(""));
    }
}
