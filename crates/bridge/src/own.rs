//! Maisbot's own agent, for model servers of the user. It has four tools for the VM and what the hub offers, keeps the
//! chat itself, and says little to the model, because local models have little room.
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::Mutex,
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail};
use maisbot_protocol::{AgentEvent, Effort, ModelServer, Turn, Usage};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::{
    Events, Settings,
    offers::{Access, Offers},
    show,
};

const PROMPT: &str = "You are an agent of Maisbot and work on the user's task until it is done. Use your tools instead of \
    guessing, and check your work before you say that it is done. Do what was asked and nothing beyond it. If a tool fails, \
    read the error and try something else. End with a short answer in the language of the user: what you found or changed, \
    and what is still open.";

/// How much a model keeps in mind if the user did not say it.
const CONTEXT: usize = 32_768;
/// Characters per token, rather too few, so that the estimate is rather too high.
const CHARS: usize = 3;
/// A picture in tokens, about.
const PICTURE: usize = 1_500;
/// A computer at home may first load the model and read a long chat before it says anything.
const SILENCE: Duration = Duration::from_secs(15 * 60);
/// Requests to the model in one turn.
const ROUNDS: usize = 300;
/// Small models sometimes do the same thing again and again.
const REPEATS: usize = 6;
/// Messages at the end that stay whole when the chat gets too long.
const FRESH: usize = 6;
const SHORTENED: usize = 300;

pub struct Own {
    http: reqwest::Client,
    folder: PathBuf,
    /// Address and name of models that refused pictures.
    blind: Mutex<HashSet<(String, String)>>,
    /// The same for models that do not know how long they should think: how many ways of `think` they refused.
    simple: Mutex<HashMap<(String, String), usize>>,
}

/// Ways to say how long a model should think. Servers know both, only the first, or none.
fn think(body: &mut Value, effort: Effort, refused: usize) {
    if refused < 2 {
        body["reasoning_effort"] = json!(if effort == Effort::Low { "low" } else { "high" });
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
fn size(message: &Value) -> usize {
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

fn sizes(chat: &[Value]) -> usize {
    chat.iter().map(size).sum()
}

/// Replaces pictures by a note. Returns whether there were any.
fn without_pictures(chat: &mut [Value], note: &str) -> bool {
    let mut any = false;
    for part in chat.iter_mut().filter_map(|message| message["content"].as_array_mut()).flatten() {
        if part["type"] == "image_url" {
            (*part, any) = (json!({"type": "text", "text": note}), true);
        }
    }
    any
}

/// Shortens what tools said some time ago; the model can run them again.
fn shorten(chat: &mut [Value]) {
    let old = chat.len().saturating_sub(FRESH);
    without_pictures(&mut chat[..old], "[an earlier picture]");
    for message in &mut chat[..old] {
        if message["role"] == "tool"
            && let Some(text) = message["content"].as_str().filter(|text| text.len() > SHORTENED * 2)
        {
            message["content"] = json!(format!("[shortened] {}", show::middle_cut(text, SHORTENED)));
        }
        for call in message["tool_calls"].as_array_mut().into_iter().flatten() {
            let arguments = &mut call["function"]["arguments"];
            if arguments.as_str().is_some_and(|text| text.len() > SHORTENED * 4) {
                // It has to stay readable as JSON.
                *arguments =
                    json!(json!({"shortened": show::middle_cut(arguments.as_str().unwrap_or_default(), SHORTENED)}).to_string());
            }
        }
    }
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

/// The chat as a text that the model can sum up.
fn written(chat: &[Value]) -> String {
    let line = |message: &Value| {
        let mut text = show::text_of(&message["content"]);
        for call in message["tool_calls"].as_array().into_iter().flatten() {
            let function = &call["function"];
            let arguments = show::middle_cut(function["arguments"].as_str().unwrap_or_default(), SHORTENED);
            text.push_str(&format!("\n[uses {} {arguments}]", function["name"].as_str().unwrap_or_default()));
        }
        format!("{}: {text}", message["role"].as_str().unwrap_or_default())
    };
    chat.iter().map(line).collect::<Vec<_>>().join("\n\n")
}

/// The name of the file is made here, but it comes back through the hub.
fn is_thread(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit())
}

fn load(folder: &Path, thread: &str) -> Option<Vec<Value>> {
    let text = is_thread(thread).then(|| std::fs::read(folder.join(thread)).ok())??;
    serde_json::from_slice(&text).ok()
}

fn store(folder: &Path, thread: &str, chat: &[Value]) -> Result<()> {
    let (file, new) = (folder.join(thread), folder.join(format!("{thread}.new")));
    std::fs::write(&new, serde_json::to_vec(chat)?)?;
    Ok(std::fs::rename(new, file)?)
}

/// Who answers, and what the requests have in common.
struct Talk<'a> {
    server: &'a ModelServer,
    model: &'a str,
    system: String,
    tools: Vec<Value>,
    context: usize,
    effort: Option<Effort>,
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
        let refused = self.simple.lock().unwrap().get(&eyes).copied().unwrap_or(0);
        if let Some(effort) = talk.effort {
            think(&mut body, effort, refused);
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
                    self.simple.lock().unwrap().insert(eyes, refused + 1);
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

    /// Makes room if the chat has grown close to what the model can keep in mind.
    async fn fit(&self, talk: &Talk<'_>, chat: &mut Vec<Value>, known: usize, force: bool, send: &Events) -> Result<()> {
        let fixed = (talk.system.len() + talk.tools.iter().map(|tool| tool.to_string().len()).sum::<usize>()) / CHARS;
        let most = talk.context * 3 / 4;
        // What the server counted is better than an estimate.
        let full = |chat: &[Value]| fixed + sizes(chat) > most;
        if !force && known <= most && !(known == 0 && full(chat)) {
            return Ok(());
        }
        shorten(chat);
        if !full(chat) && !force {
            return Ok(());
        }
        // The task itself and the last step stay as they are.
        let task = chat.iter().rposition(|message| message["role"] == "user" && message["content"].is_string());
        let task = task.map(|ix| show::middle_cut(chat[ix]["content"].as_str().unwrap_or_default(), talk.context / 4));
        let step = chat.iter().rposition(|message| message["role"] == "assistant" && !message["tool_calls"].is_null());
        let mut end = chat.split_off(step.filter(|step| *step + FRESH >= chat.len()).unwrap_or(chat.len()));
        for message in end.iter_mut().filter(|message| message["role"] == "tool") {
            let text = show::middle_cut(message["content"].as_str().unwrap_or_default(), talk.context / 2);
            message["content"] = json!(text);
        }
        let story = show::middle_cut(&written(chat), talk.context * CHARS / 2);
        let wish = format!(
            "This is the chat of an agent with a user so far. Sum it up so that the agent can go on without the chat: the task and \
             wishes of the user, decisions, which files matter and what was changed, what was learned, and what comes next. Only \
             write the summary.\n\n{story}"
        );
        let talk = Talk { system: "You write exact and short summaries.".into(), tools: Vec::new(), effort: None, ..*talk };
        let summary = match self.ask(&talk, &[user(&wish, Vec::new())], false, |_| {}).await {
            Ok(answer) if !answer.text.trim().is_empty() => answer.text,
            // The end of the story is better than nothing.
            _ => show::middle_cut(&story, talk.context / 2),
        };
        let task = task.map(|task| format!("\n\nThe current task of the user, word for word:\n{task}")).unwrap_or_default();
        *chat =
            vec![user(&format!("Summary of the chat so far, because it became too long:\n{}{task}", summary.trim()), Vec::new())];
        chat.append(&mut end);
        send.send(AgentEvent::Note { text: "the chat became too long for the model and was summed up".into() });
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
        let talk = Talk {
            server,
            model,
            system: system.trim_end().into(),
            tools: tools.into_iter().map(function).collect(),
            context: server.context.map_or(CONTEXT, |context| context as usize),
            effort: turn.effort,
        };

        let (thread, mut chat) = match &turn.thread {
            // The hub then sends what the new chat misses.
            Some(thread) => match load(&self.folder, thread) {
                Some(chat) => (thread.clone(), chat),
                None => {
                    send.fail("no rollout found for thread".into());
                    return Ok(());
                }
            },
            None => (rand::random::<[u8; 16]>().iter().map(|byte| format!("{byte:02x}")).collect(), Vec::new()),
        };
        repair(&mut chat);
        let pictures = turn.pictures.iter().map(|one| picture(&one.kind, &one.data)).collect();
        chat.push(user(&turn.prompt, pictures));
        store(&self.folder, &thread, &chat)?;
        send.send(AgentEvent::Thread { id: thread.clone() });

        let eyes = (server.address.clone(), model.to_owned());
        let (mut usage, mut known, mut last, mut repeats) = (Usage::default(), 0, Vec::new(), 0);
        let (mut squeezed, mut circles, mut empty) = (false, 0, false);
        for _ in 0..ROUNDS {
            const DECIDE: &str = "[You thought for very long without doing anything. Decide now: use a tool or answer.]";
            const GO_ON: &str = "[Your answer was empty. Do the next step, or say in a sentence what you did.]";
            const UNSEEN: &str = "[a picture that you cannot see, because this model takes no pictures; tell the user]";
            let blind = self.blind.lock().unwrap().contains(&eyes);
            if blind && without_pictures(&mut chat, UNSEEN) {
                send.send(AgentEvent::Note { text: format!("the model {model} cannot see pictures") });
            }
            self.fit(&talk, &mut chat, known, false, send).await?;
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
                Err(Refused::TooLong) if !squeezed => {
                    squeezed = true;
                    self.fit(&talk, &mut chat, usize::MAX, true, send).await?;
                    continue;
                }
                Err(Refused::Other(error)) => return Err(error),
                Err(_) => bail!("the chat is too long for {model}; give it more context or start a new session"),
            };
            (squeezed, circles) = (false, 0);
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
            store(&self.folder, &thread, &chat)?;
            if !answer.text.trim().is_empty() {
                send.send(AgentEvent::Text { text: answer.text.trim().into() });
            }
            if answer.calls.is_empty() {
                if answer.cut {
                    bail!("the answer broke off, because the model has no more room; give it more context");
                }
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
                chat.push(user("The picture of the last tool:", seen));
            }
            store(&self.folder, &thread, &chat)?;
            if asked {
                send.send(AgentEvent::Done { usage });
                return Ok(());
            }
            known = if new.input > 0 { (new.input + new.output) as usize + sizes(&chat[before..]) } else { 0 };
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
        let said = |effort, refused| {
            let mut body = json!({});
            think(&mut body, effort, refused);
            body
        };
        let all = json!({"reasoning_effort": "low", "chat_template_kwargs": {"enable_thinking": false}});
        assert_eq!(said(Effort::Low, 0), all);
        assert_eq!(said(Effort::Max, 1), json!({"reasoning_effort": "high"}));
        assert_eq!(said(Effort::High, 2), json!({}));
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
            part(json!({"content": "Hal"})),
            part(json!({"content": "lo"})),
            call(0, Some("a"), Some("Bash"), "{\"comm"),
            call(0, None, None, "and\": \"ls\"}"),
            call(0, Some("b"), Some("Read"), "{}"),
            json!({"choices": [], "usage": {"prompt_tokens": 5, "completion_tokens": 2}}),
        ]);
        assert_eq!((answer.text.as_str(), shown.as_str()), ("Hallo", "Hallo"));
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
    fn old_answers_of_tools_are_shortened_and_stopped_ones_repaired() {
        let long = "x".repeat(5000);
        let step = |id: &str| {
            let call = json!({"id": id, "type": "function", "function": {"name": "Bash", "arguments": "{}"}});
            [
                json!({"role": "assistant", "content": "", "tool_calls": [call]}),
                json!({"role": "tool", "tool_call_id": id, "content": long}),
            ]
        };
        let mut chat: Vec<_> = ["1", "2", "3", "4", "5"].into_iter().flat_map(step).collect();
        let before = sizes(&chat);
        shorten(&mut chat);
        assert!(sizes(&chat) < before * 2 / 3);
        assert_eq!(chat[9]["content"], long);
        chat.pop();
        repair(&mut chat);
        assert_eq!((chat.len(), &chat[9]["tool_call_id"]), (10, &json!("5")));
        repair(&mut chat);
        assert_eq!(chat.len(), 10);
    }

    #[test]
    fn only_own_names_become_files() {
        assert!(is_thread(&"0a".repeat(16)));
        assert!(!is_thread("../../etc/passwd") && !is_thread(""));
    }
}
