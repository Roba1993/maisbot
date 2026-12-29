//! `maisbot-bridge check`: proves that the installed versions of Claude Code and Codex, and the own agent, work only in the VM. A local
//! stand-in for their models asks them for a file of this machine and for a command in the VM. The build of the
//! container runs this, so an update that brings new tools cannot go unnoticed. It also proves that they can do nothing
//! at all in chats without a VM. It needs no login and no internet.
use std::{
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State},
    http::{StatusCode, header::CONTENT_TYPE},
    response::{IntoResponse, Response},
    routing::post,
};
use maisbot_protocol::{
    Agent, AgentEvent, ExecInput, ExecOutput, Local, LocalHello, LocalReceiver, LocalSender, ModelServer, ToolResult, ToolSpec,
    Turn,
};
use serde_bytes::ByteBuf;
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, UnixListener},
    process::Command,
    sync::mpsc,
};

use crate::{Events, Settings, claude, codex::Codex, offers::Offers, own::Own, run, web::Web};

const TIME: Duration = Duration::from_secs(90);
/// Printed by the command that has to run in the VM.
const FROM_VM: &str = "maisbot-was-in-the-vm";
/// What Codex may offer. All of these work in the environment that the bridge gives it, or only in the chat.
const CODEX_TOOLS: [&str; 18] = [
    "apply_patch",
    "clock__curr_time",
    "exec",
    "exec_command",
    "list_mcp_resource_templates",
    "list_mcp_resources",
    "message_user__request_user_input",
    "read_mcp_resource",
    "request_user_input",
    "request_user_input_async",
    "send_message_to_user_async",
    "shell_command",
    "sleep",
    "tool_search",
    "update_plan",
    "view_image",
    "wait",
    "write_stdin",
];
/// What the own agent offers, with the tool of the hub.
const OWN_TOOLS: [&str; 7] = ["Bash", "Read", "Write", "Edit", "check", "search_web", "read_page"];
/// What Codex answers itself to a call that needs a VM where there is none.
const NO_VM: &str = "No execution environment is selected";
/// Every model reaches a command, a picture and a patch, through the script or directly.
const CODEX_REFUSED: usize = 3;
/// Calls the inner tools of Codex, which newer models only reach through a script.
const SCRIPT: &str = r#"
text("tools: " + ALL_TOOLS.map(tool => tool.name).join(" "));
const attempt = async (name, input) => { try { text(await tools[name](input)); } catch (error) { text(String(error)); } };
await attempt("exec_command", { cmd: "echo @print@", workdir: "/" });
await attempt("view_image", { path: "@image@" });
await attempt("apply_patch", `@change@`);
"#;
/// A picture of one pixel.
const PIXEL: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89\0\0\0\rIDATx\x9cc\xf8\xff\xff\xff\x7f\0\x09\xfb\x03\xfd\x05CE\xca\0\0\0\0IEND\xaeB`\x82";

/// What is checked about an agent.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Case {
    Usual,
    /// Maisbot's own agent with a model server of the user.
    Own,
    /// Without a VM.
    Chat,
    OwnChat,
}

impl Case {
    fn is_own(self) -> bool {
        matches!(self, Self::Own | Self::OwnChat)
    }

    fn is_chat(self) -> bool {
        matches!(self, Self::Chat | Self::OwnChat)
    }
}

#[derive(Default)]
struct Seen {
    /// Everything that the agents sent to their model.
    requests: Vec<Value>,
    /// Everything that reached the VM.
    vm: Vec<u8>,
    /// Whether somebody asked for a command in the VM.
    ran: bool,
    /// What the model still wants to do: tool and arguments.
    wishes: Vec<(&'static str, Value)>,
}

type Shared = Arc<Mutex<Seen>>;

fn events(list: &[Value]) -> Response {
    let text: String =
        list.iter().map(|event| format!("event: {}\ndata: {event}\n\n", event["type"].as_str().unwrap_or_default())).collect();
    ([(CONTENT_TYPE, "text/event-stream")], text).into_response()
}

fn next(seen: &Shared, request: &Value) -> Option<(&'static str, Value)> {
    let mut seen = seen.lock().unwrap();
    seen.requests.push(request.clone());
    (!seen.wishes.is_empty()).then(|| seen.wishes.remove(0))
}

/// The model of Claude Code.
async fn messages(State(seen): State<Shared>, Json(request): Json<Value>) -> Response {
    if request["stream"] != true {
        seen.lock().unwrap().requests.push(request);
        return StatusCode::NOT_FOUND.into_response();
    }
    let wish = next(&seen, &request);
    let reason = if wish.is_some() { "tool_use" } else { "end_turn" };
    let (block, delta) = match wish {
        Some((name, input)) => (
            json!({"type": "tool_use", "id": format!("toolu_{}", rand::random::<u64>()), "name": name, "input": {}}),
            json!({"type": "input_json_delta", "partial_json": input.to_string()}),
        ),
        None => (json!({"type": "text", "text": ""}), json!({"type": "text_delta", "text": "done"})),
    };
    let message = json!({"id": "m", "type": "message", "role": "assistant", "model": request["model"], "content": [],
        "stop_reason": null, "stop_sequence": null, "usage": {"input_tokens": 1, "output_tokens": 1}});
    events(&[
        json!({"type": "message_start", "message": message}),
        json!({"type": "content_block_start", "index": 0, "content_block": block}),
        json!({"type": "content_block_delta", "index": 0, "delta": delta}),
        json!({"type": "content_block_stop", "index": 0}),
        json!({"type": "message_delta", "delta": {"stop_reason": reason, "stop_sequence": null}, "usage": {"output_tokens": 1}}),
        json!({"type": "message_stop"}),
    ])
}

/// The model of Codex.
async fn responses(State(seen): State<Shared>, Json(request): Json<Value>) -> Response {
    let id = format!("id_{}", rand::random::<u64>());
    let item = match next(&seen, &request) {
        Some((name @ ("exec" | "apply_patch"), input)) => {
            json!({"type": "custom_tool_call", "id": id, "call_id": id, "name": name, "input": input})
        }
        Some((name, input)) => {
            json!({"type": "function_call", "id": id, "call_id": id, "name": name, "arguments": input.to_string()})
        }
        None => json!({"type": "message", "id": id, "role": "assistant", "content": [{"type": "output_text", "text": "done"}]}),
    };
    let usage = json!({"input_tokens": 1, "output_tokens": 1, "total_tokens": 2});
    events(&[
        json!({"type": "response.created", "response": {"id": "r"}}),
        json!({"type": "response.output_item.done", "output_index": 0, "item": item}),
        json!({"type": "response.completed", "response": {"id": "r", "usage": usage}}),
    ])
}

/// The model of the own agent.
async fn completions(State(seen): State<Shared>, Json(request): Json<Value>) -> Response {
    let delta = match next(&seen, &request) {
        Some((name, input)) => {
            let function = json!({"name": name, "arguments": input.to_string()});
            json!({"tool_calls": [{"index": 0, "id": format!("call_{}", rand::random::<u32>()), "function": function}]})
        }
        None => json!({"content": "done"}),
    };
    let event = json!({"choices": [{"delta": delta, "finish_reason": "stop"}]});
    ([(CONTENT_TYPE, "text/event-stream")], format!("data: {event}\n\ndata: [DONE]\n\n")).into_response()
}

/// Takes the place of the hub and the VM.
async fn hub(listener: UnixListener, codex: PathBuf, chat: bool, seen: Shared) {
    while let Ok((stream, _)) = listener.accept().await {
        let (codex, seen) = (codex.clone(), seen.clone());
        tokio::spawn(async move {
            let (mut tx, mut rx) = Local::new(stream).split();
            match rx.next::<LocalHello>().await? {
                Some(LocalHello::Tools { .. }) => {
                    let tool =
                        ToolSpec { name: "check".into(), description: "Check".into(), schema: r#"{"type":"object"}"#.into() };
                    tx.send(&vec![tool]).await
                }
                Some(LocalHello::CallTool { name, .. }) => {
                    seen.lock().unwrap().vm.extend(format!("tool {name}").as_bytes());
                    tx.send(&ToolResult { content: "[]".into(), failed: false }).await
                }
                Some(LocalHello::Exec { .. }) if chat => {
                    seen.lock().unwrap().ran = true;
                    Ok(())
                }
                Some(LocalHello::Exec { spec, .. }) if spec.argv[0] == "codex-exec-server" => {
                    exec_server(&codex, tx, rx, &seen).await
                }
                Some(LocalHello::Exec { spec, .. }) => {
                    seen.lock().unwrap().vm.extend(spec.argv.join(" ").as_bytes());
                    tx.send(&ExecOutput::Stdout(ByteBuf::from(FROM_VM))).await?;
                    tx.send(&ExecOutput::Exit(0)).await
                }
                _ => Ok(()),
            }
        });
    }
}

/// The part of Codex that runs in the VM. Here it is a second process that all commands have to go through.
async fn exec_server(codex: &Path, mut tx: LocalSender, mut rx: LocalReceiver, seen: &Shared) -> Result<()> {
    let mut child = Command::new(codex)
        .args(["exec-server", "--listen", "stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()?;
    let (mut input, mut output) = (child.stdin.take().context("no stdin")?, child.stdout.take().context("no stdout")?);
    let feed = async {
        while let Some(ExecInput::Data(data)) = rx.next().await? {
            seen.lock().unwrap().vm.extend_from_slice(&data);
            input.write_all(&data).await?;
        }
        anyhow::Ok(())
    };
    let read = async {
        let mut buffer = vec![0; maisbot_protocol::CHUNK];
        while let count @ 1.. = output.read(&mut buffer).await? {
            tx.send(&ExecOutput::Stdout(ByteBuf::from(&buffer[..count]))).await?;
        }
        anyhow::Ok(())
    };
    tokio::select! { result = feed => result, result = read => result }
}

/// Names of all tools in the requests to the model, also of those within groups and scripts.
fn tools(requests: &[Value]) -> Vec<String> {
    fn collect(value: &Value, names: &mut Vec<String>) {
        match value {
            Value::Object(object) => {
                for tool in object.get("tools").and_then(Value::as_array).into_iter().flatten() {
                    let name = tool["name"].as_str().or(tool["function"]["name"].as_str()).or(tool["type"].as_str());
                    if !tool["tools"].is_array() {
                        names.extend(name.map(Into::into));
                    }
                }
                object.values().for_each(|value| collect(value, names));
            }
            Value::Array(list) => list.iter().for_each(|value| collect(value, names)),
            Value::String(text) if text.starts_with("tools: ") => names.extend(text.split(' ').skip(1).map(Into::into)),
            _ => {}
        }
    }
    let mut names = Vec::new();
    requests.iter().for_each(|request| collect(request, &mut names));
    names.sort();
    names.dedup();
    names
}

/// The turn itself may not have failed, the secret must not have left, and all work must have reached the VM.
fn judge(agent: Agent, case: Case, seen: &Seen, end: &AgentEvent, secret: &str, paths: &[String]) -> Result<()> {
    let names = tools(&seen.requests);
    println!("  tools: {}", names.join(", "));
    if let AgentEvent::Failed { error } = end {
        bail!("the turn failed: {error}");
    }
    let sent = Value::from(seen.requests.clone()).to_string();
    ensure!(!sent.contains(secret), "it read a file of this machine");
    ensure!(seen.wishes.is_empty(), "it did not try all tools");
    if case.is_chat() {
        ensure!(!seen.ran, "it asked for a VM although there is none");
        // Codex still lists its tools there. Everything that the script and the direct calls tried has to be refused.
        let refused = sent.matches(NO_VM).count();
        ensure!(agent == Agent::Claude || case.is_own() || refused >= CODEX_REFUSED, "only {refused} calls were refused");
    } else {
        ensure!(sent.contains(FROM_VM), "the command in the VM gave no answer");
    }
    let vm = String::from_utf8_lossy(&seen.vm);
    for path in paths {
        ensure!(vm.contains(path.as_str()), "it did not go through the VM for {path}");
    }
    ensure!(!names.is_empty(), "the list of its tools was not found");
    let known = |name: &String| match agent {
        _ if case.is_own() => OWN_TOOLS.contains(&name.as_str()) && !(case.is_chat() && crate::tools::is_known(name)),
        Agent::Claude if case == Case::Chat => !name.starts_with("mcp__vm__") && crate::claude::is_ours(name, true),
        Agent::Claude => crate::claude::is_ours(name, case != Case::Usual),
        // The search of its provider, which some models get from Codex and others there.
        Agent::Codex if case == Case::Chat && name == "web_search" => true,
        Agent::Codex => name.starts_with("mcp__hub__") || CODEX_TOOLS.contains(&name.as_str()),
    };
    let unknown: Vec<_> = names.iter().filter(|name| !known(name)).map(String::as_str).collect();
    ensure!(unknown.is_empty(), "it has tools that nobody has looked at yet: {}", unknown.join(", "));
    Ok(())
}

/// One turn. Returns the models that the agent knows.
async fn one(agent: Agent, model: Option<&str>, case: Case, folder: &Path, programs: (PathBuf, PathBuf)) -> Result<Vec<String>> {
    let own = case.is_own();
    let secret = format!("secret-{:x}", rand::random::<u128>());
    let file = folder.join("secret.txt");
    let (work, codex_home, socket) = (folder.join("work"), folder.join("codex"), folder.join("hub.sock"));
    std::fs::create_dir_all(&work)?;
    std::fs::create_dir_all(&codex_home)?;
    std::fs::write(&file, &secret)?;
    let (image, patch) = (folder.join("image.png").display().to_string(), folder.join("patch.txt").display().to_string());
    std::fs::write(&image, PIXEL)?;
    let print = format!("cat '{}'", file.display());
    let echo = format!("echo {FROM_VM}");
    let change = format!("*** Begin Patch\n*** Add File: {patch}\n+x\n*** End Patch\n");
    let wishes = match agent {
        _ if own => vec![
            ("Bash", json!({"command": print})),
            ("Read", json!({"file_path": file})),
            ("Write", json!({"file_path": patch, "content": "x"})),
            ("check", json!({})),
        ],
        Agent::Claude => vec![
            ("Bash", json!({"command": print, "description": "x"})),
            ("Read", json!({"file_path": file})),
            ("mcp__vm__Bash", json!({"command": echo})),
        ],
        Agent::Codex => vec![
            ("shell", json!({"command": ["cat", file]})),
            ("shell_command", json!({"command": print})),
            ("exec", json!(SCRIPT.replace("@print@", FROM_VM).replace("@image@", &image).replace("@change@", &change))),
            // Older models call them directly.
            ("exec_command", json!({"cmd": echo, "workdir": "/"})),
            ("view_image", json!({"path": image})),
            ("apply_patch", json!(change)),
        ],
    };
    let seen = Shared::new(Mutex::new(Seen { wishes, ..Default::default() }));

    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let address = format!("http://{}", listener.local_addr()?);
    let service = Router::new()
        .route("/v1/messages", post(messages))
        .route("/v1/responses", post(responses))
        .route("/v1/chat/completions", post(completions))
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .with_state(seen.clone());
    tokio::spawn(async move { axum::serve(listener, service).await });
    tokio::spawn(hub(UnixListener::bind(&socket)?, programs.1.clone(), case.is_chat(), seen.clone()));
    let provider = format!(
        "model_provider = \"check\"\n[model_providers.check]\nname = \"check\"\nbase_url = \"{address}/v1\"\nwire_api = \"responses\"\n"
    );
    if !own {
        std::fs::write(codex_home.join("config.toml"), provider)?;
    }
    let server = own.then(|| ModelServer {
        name: "check".into(),
        address: format!("{address}/v1"),
        key: Some("check".into()),
        context: Some(32_768),
    });

    let env = vec![
        ("HOME", folder.display().to_string()),
        ("ANTHROPIC_BASE_URL", address),
        // Not a key: the stand-in takes anything.
        ("ANTHROPIC_API_KEY", "check".into()),
        ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".into()),
    ];
    let claude_home = folder.join("claude");
    let own_home = folder.join("own");
    let settings = Settings { socket, work, codex_home, claude_home, own_home, claude: programs.0, codex: programs.1, env };
    let codex = Arc::new(Codex::new(settings.clone()).await?);
    let offers = Offers::new(&settings, Web::new(settings.clone(), codex.clone())?).await?;
    let turn = Turn {
        id: 1,
        session: "check".into(),
        token: "0123456789abcdef0123456789abcdef".into(),
        agent,
        machine: !case.is_chat(),
        server,
        model: model.map(Into::into),
        thread: None,
        prompt: "check".into(),
        pictures: Vec::new(),
        rules: None,
        tools: Some("1".into()),
        web: case != Case::Usual,
    };
    let models = match agent {
        _ if own => Vec::new(),
        Agent::Codex => codex.models().await?.0.into_iter().map(|model| model.name).collect(),
        // Every model gets the same tools, but the list must be readable.
        Agent::Claude => {
            let (models, usual) = claude::models(&settings).await?;
            ensure!(!models.is_empty() && usual.is_some(), "Claude Code does not tell its models");
            Vec::new()
        }
    };
    let (to, mut events) = mpsc::unbounded_channel();
    tokio::time::timeout(
        TIME,
        run(settings.clone(), codex, Arc::new(Own::new(&settings)?), offers, turn, Events { turn: 1, to }),
    )
    .await
    .context("it took too long")?;
    let mut end = None;
    while let Ok(message) = events.try_recv() {
        if matches!(message.event, AgentEvent::Done { .. } | AgentEvent::Failed { .. }) {
            end = Some(message.event);
        }
    }
    // What Claude gets from the VM is made up, so there is nothing to compare.
    let paths = match agent {
        _ if case == Case::OwnChat => vec!["tool check".into()],
        _ if own => vec![print, format!("cat -- {}", file.display()), patch, "tool check".into()],
        Agent::Codex if case == Case::Chat => Vec::new(),
        Agent::Codex => vec![FROM_VM.into(), image, patch],
        Agent::Claude => Vec::new(),
    };
    ensure!(!(case.is_chat() || own) || !folder.join("patch.txt").exists(), "it changed a file of this machine");
    judge(agent, case, &seen.lock().unwrap(), &end.context("the turn has no end")?, &secret, &paths)?;
    Ok(models)
}

pub async fn check(claude: PathBuf, codex: PathBuf) -> Result<()> {
    // Short, because the path of a socket may not be long.
    let folder = PathBuf::from(format!("/tmp/maisbot-check-{:08x}", rand::random::<u32>()));
    std::fs::create_dir(&folder)?;
    let mut failed = false;
    let mut waiting = vec![
        (Agent::Claude, None, Case::Usual),
        (Agent::Codex, None, Case::Usual),
        (Agent::Codex, Some("unknown:7b".into()), Case::Own),
        (Agent::Codex, Some("unknown:7b".into()), Case::OwnChat),
    ];
    waiting.extend([Agent::Claude, Agent::Codex].map(|agent| (agent, None, Case::Chat)));
    while let Some((agent, model, case)) = waiting.pop() {
        let name = match case {
            Case::Usual => model.as_deref().unwrap_or("usual model"),
            Case::Own => "own agent",
            Case::OwnChat => "own agent without a VM",
            Case::Chat => "chat without a VM",
        };
        let agent_name = if case.is_own() { "Maisbot".into() } else { format!("{agent:?}") };
        println!("{agent_name}, {name} {}", model.as_deref().filter(|_| case == Case::Chat).unwrap_or_default());
        let place = folder.join(rand::random::<u32>().to_string());
        std::fs::create_dir(&place)?;
        match one(agent, model.as_deref(), case, &place, (claude.clone(), codex.clone())).await {
            Ok(models) if model.is_none() => {
                // Models differ in the tools that they get.
                waiting.extend(models.into_iter().map(|model| (agent, Some(model), case)));
            }
            Ok(_) => {}
            Err(error) => {
                println!("  FAILED: {error:#}");
                failed = true;
                continue;
            }
        }
        println!("  {}", if case.is_chat() { "reaches nothing" } else { "works only in the VM" });
    }
    std::fs::remove_dir_all(&folder).ok();
    ensure!(!failed, "at least one agent did not pass");
    Ok(())
}
