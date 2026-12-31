//! The hub as an MCP server: other programs, or an agent of the hub itself, manage sessions with these tools.
use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use axum::{
    Json,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use maisbot_protocol::{AccessKind, Call, Entry, Hit, NewProject, NewSession, Record, Reply, Role, TurnRequest};
use serde_json::{Value, json};
use tokio::time::timeout;

use crate::{ApiError, Hub, auth::Caller, client, connectors::cut, tasks};

/// Longest answer in characters. The rest can be read in further calls.
const ANSWER: usize = 60_000;
/// Agents and their programs give up on calls that take much longer.
const WAIT: Duration = Duration::from_secs(50);

pub struct OwnTool {
    pub name: &'static str,
    pub description: &'static str,
    pub schema: Value,
    pub reads: bool,
}

pub fn tools() -> Vec<OwnTool> {
    let text = |hint: &str| json!({"type": "string", "description": hint});
    let number = |hint: &str| json!({"type": "integer", "description": hint});
    let session = || text("Id of the session");
    let agent = text("claude, codex or the id of another AI from the overview");
    let tool = |name, reads, description, required: &[&str], properties: Value| {
        let schema = json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false});
        OwnTool { name, description, schema, reads }
    };
    vec![
        tool(
            "overview",
            true,
            "Lists projects, sessions with their state, devices and how much of the subscriptions is used.",
            &[],
            json!({}),
        ),
        tool(
            "create_project",
            false,
            "Creates an empty project.",
            &["name"],
            json!({"name": text("Name"), "only_chat": {"type": "boolean",
                "description": "True if its sessions need no files, commands and VMs. They then work without a device."}}),
        ),
        tool(
            "create_session",
            false,
            "Creates a session in a project, which people see as a VM. It has its own chats and, unless the project is only for chats, its own VM with a copy of \
             the project's files.",
            &["project", "title"],
            json!({"project": text("Id of the project"), "title": text("Short title"), "device": text("Id of a device, only if a certain one is wanted")}),
        ),
        tool(
            "send_message",
            false,
            "Gives an agent in a session a task and returns at once. Messages wait in line if the agent is working. \
             Read the answer with read_history, starting after the returned number.",
            &["session", "agent", "text"],
            json!({"session": session(), "agent": agent, "text": text("The task, with everything the agent must know"),
                "model": text("Name of a model from the overview; leave out for the usual one"),
                "new_chat": {"type": "boolean", "description": "Begins a new chat in the same VM, in which the agent knows \
                    nothing of what was said before. Otherwise the last chat goes on"}}),
        ),
        tool(
            "read_history",
            true,
            "Reads the chat of a session after a number. With wait it takes up to 50 seconds until the current task ends; \
             call it again if it has not ended.",
            &["session"],
            json!({"session": session(), "after": number("Number of the last entry that is already known; 0 from the start"),
                "wait": {"type": "boolean"}}),
        ),
        tool(
            "read_changes",
            true,
            "Shows all file changes of a session since its start as a patch.",
            &["session"],
            json!({"session": session(), "from_character": number("Where to go on in a long patch")}),
        ),
        tool(
            "search",
            true,
            "Finds messages and answers of all sessions, also of archived ones, that contain all the words.",
            &["text"],
            json!({"text": text("Words to look for")}),
        ),
        tool(
            "add_tasks",
            false,
            "Adds tasks to the list of a project without starting them. Each runs in a chat of its own once the user starts it, in the VM that you name or else in the one used last.",
            &["project", "tasks"],
            json!({"project": text("Id of the project"), "tasks": {"type": "array", "items": {"type": "object",
                "required": ["title", "text"], "properties": {"title": text("Short title"),
                "text": text("Everything the AI must know"),
                "vm": text("Name of a session of the project, or a new name for a new one")}}}}),
        ),
        tool(
            "stop",
            false,
            "Stops the current task of a session and all that wait.",
            &["session"],
            json!({"session": session()}),
        ),
    ]
}

fn text(args: &Value, name: &str) -> Result<String> {
    Ok(args[name].as_str().with_context(|| format!("{name} is missing"))?.to_owned())
}

fn part(text: &str, from: usize) -> String {
    let mut chars = text.chars().skip(from);
    let shown: String = chars.by_ref().take(ANSWER).collect();
    match chars.count() {
        0 if shown.is_empty() => "(nothing)".into(),
        0 => shown,
        rest => format!("{shown}\n[{rest} more characters; go on with from_character {}]", from + ANSWER),
    }
}

fn line(record: &Record) -> String {
    let text = match &record.entry {
        Entry::User { ai, text, pictures, documents, .. } => {
            let documents: String = documents.iter().map(|document| format!("[{}] ", document.name)).collect();
            format!("user to {ai}: {}{documents}{text}", "[picture] ".repeat(pictures.len()))
        }
        Entry::Text { text } => format!("agent: {text}"),
        Entry::Tool { name, detail, .. } => format!("used {name} {detail}"),
        Entry::Output { text, failed, .. } => format!("{}: {}", if *failed { "failed" } else { "output" }, cut(text, 500)),
        Entry::Waiting { reason } => format!("waiting: {reason}"),
        Entry::Saved { number, files, .. } => format!("{files} files changed, state {number}"),
        Entry::Note { text } => format!("note: {text}"),
        Entry::Ask { tool, .. } => format!("waits for the user's permission to use {tool}"),
        Entry::Answered { allowed, .. } => if *allowed { "the user allowed it" } else { "not allowed" }.into(),
        Entry::Question { text, options, .. } => format!("asks the user: {text} {options:?}"),
        Entry::Steps { steps, current } => format!("is at step {current} of {steps:?}"),
        Entry::Memory { text: Some(text), .. } => format!("keeps in its memory: {text}"),
        Entry::Memory { .. } => "removed a note from its memory".into(),
        Entry::Summary { .. } => "the chat became too long for the AI, so it goes on with a summary of the older part".into(),
        Entry::Back { .. } => "the user went back to an earlier message".into(),
        Entry::Done { .. } => "[task done]".into(),
        Entry::Failed { error } => format!("[task failed] {error}"),
        Entry::Stopped => "[task stopped]".into(),
        Entry::Interrupted => "[task interrupted]".into(),
    };
    format!("{} {text}", record.seq)
}

async fn history(hub: &Hub, session: &str, after: i64, wait: bool) -> Result<String> {
    let mut latest = hub.db.latest.subscribe();
    let ended = async {
        loop {
            latest.borrow_and_update();
            let info = hub.db.is_busy(session)?;
            if !info || latest.changed().await.is_err() {
                return anyhow::Ok(());
            }
        }
    };
    if wait && let Ok(result) = timeout(WAIT, ended).await {
        result?;
    }
    let busy = hub.db.is_busy(session)?;
    let (mut shown, mut size, mut last, mut more) = (Vec::new(), 0, after, false);
    'pages: loop {
        let records = hub.db.events(session, None, last, 200)?;
        if records.is_empty() {
            break;
        }
        for record in &records {
            let line: String = line(record).chars().take(ANSWER).collect();
            size += line.len();
            if size > ANSWER && !shown.is_empty() {
                more = true;
                break 'pages;
            }
            shown.push(line);
            last = record.seq;
        }
    }
    let state = match (more, busy) {
        (true, _) => "there is more",
        (false, true) => "the agent is still working",
        (false, false) => "nothing is running",
    };
    shown.push(format!("[{state}; last number {last}]"));
    Ok(shown.join("\n"))
}

/// Runs one of the tools. `own` is the session of the agent that asks, if it is one of ours.
/// With `limit` everything outside of this project does not exist.
pub async fn call(
    hub: &Arc<Hub>,
    who: &Caller,
    own: Option<&str>,
    limit: Option<&str>,
    name: &str,
    args: &Value,
) -> Result<String> {
    let inside = |project: Option<&str>| match limit {
        Some(limit) if project != Some(limit) => {
            Err(anyhow!("this connection only covers one project, and this is outside of it"))
        }
        _ => Ok(()),
    };
    let session = || {
        let session = text(args, "session")?;
        if limit.is_some() {
            inside(Some(&hub.db.project_of(&session)?))?;
        }
        anyhow::Ok(session)
    };
    let ask = |call| async {
        let answer = client::answer(hub, who, call).await;
        answer.map_err(|ApiError(_, reason)| anyhow!(reason))
    };
    let view = |id: &str| hub.may_session(who, id, Role::Viewer).map_err(|ApiError(_, reason)| anyhow!(reason));
    let reply = match name {
        "overview" => {
            // Never with accounts and addresses, whoever asks.
            let who = Caller { kind: AccessKind::Mcp, ..who.clone() };
            let mut all = client::overview(hub, &who)?;
            all.projects.retain(|project| inside(Some(&project.id)).is_ok());
            all.sessions.retain(|session| !session.archived && inside(Some(&session.project)).is_ok());
            all.tasks.clear();
            all.chats.retain(|chat| all.sessions.iter().any(|session| session.id == chat.session));
            all.automations.clear();
            return Ok(serde_json::to_string(&all)?);
        }
        "create_project" if limit.is_some() => return inside(None).map(|()| String::new()),
        "create_project" => {
            let (name, machine) = (text(args, "name")?, args["only_chat"] != true);
            ask(Call::CreateProject(NewProject { name, folder: None, network: Default::default(), machine })).await?
        }
        "create_session" => {
            let (project, title) = (text(args, "project")?, text(args, "title")?);
            inside(Some(&project))?;
            let device = args["device"].as_str().map(Into::into);
            ask(Call::CreateSession(NewSession { project: Some(project), title, device, tools: Default::default() })).await?
        }
        "send_message" => {
            let session = session()?;
            if own == Some(&session) {
                bail!("this is your own session");
            }
            let ai = text(args, "agent")?;
            let model = args["model"].as_str().map(Into::into);
            let chat = if args["new_chat"] == true {
                hub.may_session(who, &session, Role::Editor).map_err(|ApiError(_, reason)| anyhow!(reason))?;
                Some(hub.db.new_chat(&session, "")?)
            } else {
                None
            };
            ask(Call::Send(TurnRequest { session, chat, ai, model, prompt: text(args, "text")?, ..Default::default() })).await?
        }
        "read_history" => {
            let session = session()?;
            view(&session)?;
            let wait = args["wait"] == true && own != Some(&session);
            return history(hub, &session, args["after"].as_i64().unwrap_or(0), wait).await;
        }
        "read_changes" => ask(Call::Diff { session: session()?, from: None, to: None }).await?,
        "search" => {
            let found = hub.db.search(&who.user, &text(args, "text")?, None, limit)?;
            let line = |hit: &Hit| {
                let (title, _) = hub.db.names_of(&hit.session)?;
                anyhow::Ok(format!("session {} ({title}), {}: {}", hit.session, if hit.mine { "user" } else { "AI" }, hit.text))
            };
            let lines = found.iter().take(20).map(line).collect::<Result<Vec<_>>>()?;
            return Ok(if lines.is_empty() { "nothing found".into() } else { lines.join("\n") });
        }
        "add_tasks" => {
            let project = text(args, "project")?;
            inside(Some(&project))?;
            hub.may_project(who, &project, Role::Editor).map_err(|ApiError(_, reason)| anyhow!(reason))?;
            let ids = tasks::add(hub, &project, tasks::read_new(&args["tasks"])?).await?;
            return Ok(format!("added {} tasks", ids.len()));
        }
        "stop" => ask(Call::Stop { session: session()?, chat: None }).await?,
        _ => bail!("there is no such tool"),
    };
    Ok(match reply {
        Reply::Created(id) => format!("created, id {id}"),
        Reply::Started(started) => format!("sent; the answer follows after number {}", started.seq),
        Reply::Diff(patch) => part(&patch, args["from_character"].as_u64().unwrap_or(0) as usize),
        _ => "done".into(),
    })
}

/// The tools for other programs, as MCP over HTTP. There are no sessions and no messages on our own.
pub async fn serve(State(hub): State<Arc<Hub>>, headers: HeaderMap, Json(message): Json<Value>) -> Response {
    let who = hub.bearer(&headers).filter(|who| matches!(who.kind, AccessKind::Mcp | AccessKind::App));
    let Some(who) = who else { return StatusCode::UNAUTHORIZED.into_response() };
    if message["id"].is_null() {
        return StatusCode::ACCEPTED.into_response();
    }
    let params = &message["params"];
    let result = match message["method"].as_str().unwrap_or_default() {
        "initialize" => json!({"protocolVersion": params["protocolVersion"], "capabilities": {"tools": {}},
            "serverInfo": {"name": "maisbot", "version": env!("CARGO_PKG_VERSION")}}),
        "ping" => json!({}),
        "tools/list" => {
            let tool = |tool: OwnTool| {
                json!({"name": tool.name, "description": tool.description, "inputSchema": tool.schema,
                    "annotations": {"readOnlyHint": tool.reads}})
            };
            json!({"tools": tools().into_iter().map(tool).collect::<Vec<_>>()})
        }
        "tools/call" => {
            hub.db.touch(&who.key).ok();
            let name = params["name"].as_str().unwrap_or_default();
            let result = call(&hub, &who, None, None, name, &params["arguments"]).await;
            let failed = result.is_err();
            let text = result.unwrap_or_else(|error| format!("{error:#}"));
            json!({"content": [{"type": "text", "text": text}], "isError": failed})
        }
        _ => {
            let error = json!({"code": -32601, "message": "unknown method"});
            return Json(json!({"jsonrpc": "2.0", "id": message["id"], "error": error})).into_response();
        }
    };
    Json(json!({"jsonrpc": "2.0", "id": message["id"], "result": result})).into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{login, start};

    #[tokio::test(flavor = "multi_thread")]
    async fn other_programs_only_reach_what_their_user_may() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::Mcp, None);
        let created = call(&hub, &who, None, None, "create_project", &json!({"name": "a"})).await.unwrap();
        let project = created.rsplit(' ').next().unwrap();
        let args = json!({"project": project, "title": "b"});
        let created = call(&hub, &who, None, None, "create_session", &args).await.unwrap();
        let session = created.rsplit(' ').next().unwrap();
        let read = json!({"session": session});
        assert_eq!(call(&hub, &who, None, None, "read_history", &read).await.unwrap(), "[nothing is running; last number 0]");
        let send = json!({"session": session, "agent": "codex", "text": "hi"});
        assert!(call(&hub, &who, Some(session), None, "send_message", &send).await.is_err());
        let sent = call(&hub, &who, None, None, "send_message", &send).await.unwrap();
        assert!(sent.starts_with("sent"), "{sent}");
        assert!(call(&hub, &who, None, None, "read_history", &read).await.unwrap().contains("user to Codex: hi"));
        // A connection for one project reaches nothing else.
        for (tool, args) in [("read_history", &read), ("create_session", &args), ("create_project", &json!({"name": "c"}))] {
            assert!(call(&hub, &who, None, Some("other"), tool, args).await.is_err(), "{tool}");
        }
        assert!(call(&hub, &who, None, Some(project), "read_history", &read).await.is_ok());
        let all = |limit| call(&hub, &who, None, limit, "overview", &Value::Null);
        assert!(all(Some(project)).await.unwrap().contains(session) && !all(Some("other")).await.unwrap().contains(session));
        let stranger = Caller { user: "nobody".into(), ..who };
        for tool in ["read_history", "read_changes", "stop", "send_message"] {
            assert!(call(&hub, &stranger, None, None, tool, &send).await.is_err(), "{tool}");
        }
    }

    #[test]
    fn long_texts_come_in_parts() {
        let long = "ä".repeat(ANSWER + 3);
        assert!(part(&long, 0).ends_with(&format!("[3 more characters; go on with from_character {ANSWER}]")));
        assert_eq!(part(&long, ANSWER), "äää");
    }
}
