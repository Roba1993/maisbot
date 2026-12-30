//! The task list of a project. The planner writes it together with the user; each task then runs as a session of its own
//! that everybody can watch. Usually a task goes on with the files of the one before.
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use maisbot_protocol::{AccessKind, Entry, NewSession, Task, TaskState, TurnRequest};
use rusqlite::{OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::{
    ApiError, Hub,
    auth::Caller,
    automations,
    connectors::cut,
    db::{Db, Snapshot},
    files::Place,
    own::OwnTool,
    turns,
};

const TITLE: usize = 100;
const TEXT: usize = 8_000;
const TASKS: usize = 200;
/// Of files and answers for the planner.
const LINES: usize = 400;
const PATCH: usize = 20_000;
const FILE: usize = 1024 * 1024;
/// More files are shown as folders.
const NAMES: usize = 300;
/// What wrote messages that nobody typed: the plan itself, or the wish to look at what came out.
const PLAN: &str = "plan";
const CHECK: &str = "check";

const COLUMNS: &str = "id, project, title, text, after, ai, model, state, session";

/// A task that somebody wants to add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTask {
    pub title: String,
    pub text: String,
    /// It needs nothing of the tasks before and may run beside them.
    pub independent: bool,
}

fn state(name: &str) -> TaskState {
    match name {
        "queued" => TaskState::Queued,
        "running" => TaskState::Running,
        "done" => TaskState::Done,
        "failed" => TaskState::Failed,
        _ => TaskState::Open,
    }
}

fn name(state: TaskState) -> &'static str {
    match state {
        TaskState::Open => "open",
        TaskState::Queued => "queued",
        TaskState::Running => "running",
        TaskState::Done => "done",
        TaskState::Failed => "failed",
    }
}

fn read(row: &Row) -> rusqlite::Result<Task> {
    Ok(Task {
        id: row.get(0)?,
        project: row.get(1)?,
        title: row.get(2)?,
        text: row.get(3)?,
        after: row.get(4)?,
        ai: row.get(5)?,
        model: row.get(6)?,
        state: state(&row.get::<_, String>(7)?),
        session: row.get(8)?,
    })
}

fn check(title: &str, text: &str) -> Result<()> {
    if title.trim().is_empty() || title.chars().count() > TITLE {
        bail!("the title of a task has 1 to {TITLE} characters");
    }
    if text.chars().count() > TEXT {
        bail!("the text of a task has at most {TEXT} characters");
    }
    Ok(())
}

impl Db {
    pub fn tasks(&self, project: &str) -> Result<Vec<Task>> {
        self.read(|connection| {
            let mut statement =
                connection.prepare_cached(&format!("SELECT {COLUMNS} FROM tasks WHERE project = ?1 ORDER BY id"))?;
            Ok(statement.query_map([project], read)?.collect::<Result<_, _>>()?)
        })
    }

    /// The tasks of all projects of the user.
    pub fn all_tasks(&self, user: &str) -> Result<Vec<Task>> {
        self.read(|connection| {
            let sql =
                format!("SELECT {COLUMNS} FROM tasks WHERE project IN (SELECT project FROM members WHERE user = ?1) ORDER BY id");
            let mut statement = connection.prepare_cached(&sql)?;
            Ok(statement.query_map([user], read)?.collect::<Result<_, _>>()?)
        })
    }

    pub fn task(&self, project: &str, id: i64) -> Result<Task> {
        self.read(|connection| {
            let sql = format!("SELECT {COLUMNS} FROM tasks WHERE project = ?1 AND id = ?2");
            connection.query_row(&sql, params![project, id], read).optional()?.context("there is no such task")
        })
    }

    pub fn task_of(&self, session: &str) -> Result<Option<Task>> {
        self.read(|connection| {
            let sql = format!("SELECT {COLUMNS} FROM tasks WHERE session = ?1");
            Ok(connection.query_row(&sql, [session], read).optional()?)
        })
    }

    pub fn add_tasks(&self, project: &str, new: &[NewTask]) -> Result<Vec<i64>> {
        new.iter().try_for_each(|task| check(&task.title, &task.text))?;
        self.write(|tx| {
            let count: i64 = tx.query_row("SELECT count(*) FROM tasks WHERE project = ?1", [project], |row| row.get(0))?;
            if count as usize + new.len() > TASKS {
                bail!("a project has at most {TASKS} tasks; remove some first");
            }
            let mut last: Option<i64> =
                tx.query_row("SELECT max(id) FROM tasks WHERE project = ?1", [project], |row| row.get(0))?;
            let mut ids = Vec::new();
            for task in new {
                let after = last.filter(|_| !task.independent);
                tx.execute(
                    "INSERT INTO tasks (project, title, text, after, state) VALUES (?1, ?2, ?3, ?4, 'open')",
                    params![project, task.title.trim(), task.text.trim(), after],
                )?;
                ids.push(tx.last_insert_rowid());
                last = ids.last().copied();
            }
            Ok(ids)
        })
    }

    pub fn change_task(&self, project: &str, id: i64, title: &str, text: &str, independent: bool) -> Result<()> {
        check(title, text)?;
        self.write(|tx| {
            // The one before it in the list, unless it already follows another one.
            let changed = tx.execute(
                "UPDATE tasks SET title = ?3, text = ?4, after = CASE WHEN ?5 THEN NULL ELSE
                    coalesce(after, (SELECT max(id) FROM tasks WHERE project = ?1 AND id < ?2)) END
                 WHERE project = ?1 AND id = ?2 AND state IN ('open', 'queued', 'failed')",
                params![project, id, title.trim(), text.trim(), independent],
            )?;
            if changed == 0 {
                bail!("only tasks that have not run yet can change");
            }
            Ok(())
        })
    }

    /// Tasks after it follow the one before it.
    pub fn delete_task(&self, project: &str, id: i64) -> Result<()> {
        self.write(|tx| {
            let sql = "UPDATE tasks SET after = (SELECT after FROM tasks WHERE id = ?1) WHERE after = ?1 AND project = ?2";
            tx.execute(sql, params![id, project])?;
            let sql = "DELETE FROM tasks WHERE id = ?1 AND project = ?2 AND state != 'running'";
            if tx.execute(sql, params![id, project])? == 0 {
                bail!("there is no such task, or it is running");
            }
            Ok(())
        })
    }

    pub fn forget_tasks(&self, project: &str) -> Result<()> {
        self.write(|tx| Ok(tx.execute("DELETE FROM tasks WHERE project = ?1", [project]).map(drop)?))
    }

    /// Changes the state if it is one of `from`. What has ended waits for the planner to look at it.
    fn set_task(&self, id: i64, from: &[TaskState], to: TaskState) -> Result<bool> {
        let from = Value::from(from.iter().map(|state| name(*state)).collect::<Vec<_>>()).to_string();
        self.write(|tx| {
            let sql = "UPDATE tasks SET state = ?2, checked = 0 WHERE id = ?1 AND state IN (SELECT value FROM json_each(?3))";
            Ok(tx.execute(sql, params![id, name(to), from])? == 1)
        })
    }

    fn set_task_ai(&self, id: i64, ai: &str, model: Option<&str>) -> Result<()> {
        self.write(|tx| Ok(tx.execute("UPDATE tasks SET ai = ?2, model = ?3 WHERE id = ?1", params![id, ai, model]).map(drop)?))
    }

    fn set_task_session(&self, id: i64, session: &str) -> Result<()> {
        self.write(|tx| Ok(tx.execute("UPDATE tasks SET session = ?2 WHERE id = ?1", params![id, session]).map(drop)?))
    }

    /// Tasks that have ended since the planner looked last. They are only named once.
    fn unchecked(&self, project: &str) -> Result<Vec<Task>> {
        self.write(|tx| {
            let ended = "project = ?1 AND state IN ('done', 'failed') AND NOT checked";
            let mut statement = tx.prepare(&format!("SELECT {COLUMNS} FROM tasks WHERE {ended} ORDER BY id"))?;
            let all = statement.query_map([project], read)?.collect::<Result<_, _>>()?;
            tx.execute(&format!("UPDATE tasks SET checked = 1 WHERE {ended}"), [project])?;
            Ok(all)
        })
    }

    fn projects_with_tasks(&self) -> Result<Vec<String>> {
        self.read(|connection| {
            let mut statement = connection.prepare("SELECT DISTINCT project FROM tasks WHERE state IN ('queued', 'running')")?;
            Ok(statement.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?)
        })
    }

    /// The newest session of the project that has files and is not at work.
    fn newest_files(&self, project: &str) -> Result<Option<String>> {
        self.read(|connection| {
            let sql = "SELECT s.id FROM sessions s JOIN live l ON l.session = s.id WHERE s.project = ?1
                AND NOT EXISTS (SELECT 1 FROM turns WHERE session = s.id AND state != 'ended') ORDER BY s.created DESC LIMIT 1";
            Ok(connection.query_row(sql, [project], |row| row.get(0)).optional()?)
        })
    }

    pub fn planner_of(&self, project: &str) -> Result<Option<String>> {
        self.read(|connection| {
            let sql = "SELECT id FROM sessions WHERE project = ?1 AND planner";
            Ok(connection.query_row(sql, [project], |row| row.get(0)).optional()?)
        })
    }

    /// Whether the session is a chat that belongs to no project.
    pub fn is_chat(&self, session: &str) -> Result<bool> {
        self.read(|connection| {
            let sql = "SELECT p.chats FROM projects p JOIN sessions s ON s.project = p.id WHERE s.id = ?1";
            Ok(connection.query_row(sql, [session], |row| row.get(0))?)
        })
    }

    pub fn is_planner(&self, session: &str) -> Result<bool> {
        self.read(|connection| {
            Ok(connection.query_row("SELECT planner FROM sessions WHERE id = ?1", [session], |row| row.get(0))?)
        })
    }

    pub fn owner_of(&self, project: &str) -> Result<String> {
        self.read(|connection| {
            let sql = "SELECT user FROM members WHERE project = ?1 AND role = 'owner' LIMIT 1";
            Ok(connection.query_row(sql, [project], |row| row.get(0))?)
        })
    }

    /// The AI and the model of the last message in a session.
    pub fn last_ai(&self, session: &str) -> Result<Option<(String, Option<String>)>> {
        self.read(|connection| {
            let sql = "SELECT agent, model FROM turns WHERE session = ?1 ORDER BY id DESC LIMIT 1";
            Ok(connection.query_row(sql, [session], |row| Ok((row.get(0)?, row.get(1)?))).optional()?)
        })
    }
}

/// The hub works in the name of the project's owner when nobody is there.
pub fn owner(hub: &Hub, project: &str) -> Result<Caller> {
    Ok(Caller { key: String::new(), user: hub.db.owner_of(project)?, kind: AccessKind::Mcp, device: None })
}

fn plain(ApiError(_, reason): ApiError) -> anyhow::Error {
    anyhow::anyhow!(reason)
}

/// Starts these tasks, or all that wait if there are none, with those that they build on.
pub async fn start(hub: &Arc<Hub>, project: &str, ids: &[i64], ai: &str, model: Option<&str>) -> Result<usize> {
    let all = hub.db.tasks(project)?;
    let waits = |task: &&Task| matches!(task.state, TaskState::Open | TaskState::Failed);
    let mut wanted: Vec<i64> = if ids.is_empty() {
        all.iter().filter(waits).map(|task| task.id).collect()
    } else {
        ids.iter().copied().filter(|id| all.iter().any(|task| task.id == *id)).collect()
    };
    // Grows while it is read.
    let mut ix = 0;
    while let Some(id) = wanted.get(ix).copied() {
        let before = all.iter().find(|task| task.id == id).and_then(|task| task.after);
        wanted.extend(before.filter(|id| !wanted.contains(id)));
        ix += 1;
    }
    let mut count = 0;
    for task in all.iter().filter(|task| wanted.contains(&task.id)) {
        if hub.db.set_task(task.id, &[TaskState::Open, TaskState::Failed], TaskState::Queued)? {
            count += 1;
            if task.ai.is_none() || task.state == TaskState::Failed {
                hub.db.set_task_ai(task.id, ai, model)?;
            }
        }
    }
    if count == 0 {
        bail!("there is no task to start");
    }
    advance(hub, project).await?;
    Ok(count)
}

/// The titles of the tasks that the planner wants to start, because the user sees no numbers.
pub fn question(hub: &Hub, session: &str, args: &serde_json::Map<String, Value>) -> Result<String> {
    let numbers = numbers(args.get("numbers"));
    let all = hub.db.tasks(&hub.db.project_of(session)?)?;
    let wanted = |task: &&Task| {
        let waits = matches!(task.state, TaskState::Open | TaskState::Failed);
        if numbers.is_empty() { waits } else { numbers.contains(&task.id) }
    };
    Ok(all.iter().filter(wanted).map(|task| format!("- {}", task.title)).collect::<Vec<_>>().join("\n"))
}

fn numbers(value: Option<&Value>) -> Vec<i64> {
    value.and_then(Value::as_array).into_iter().flatten().filter_map(Value::as_i64).collect()
}

/// Stops what runs; what waits is only planned again.
pub fn stop(hub: &Hub, project: &str) -> Result<()> {
    for task in hub.db.tasks(project)? {
        hub.db.set_task(task.id, &[TaskState::Queued], TaskState::Open)?;
        if let (TaskState::Running, Some(session)) = (task.state, &task.session) {
            hub.db.stop_waiting(session)?;
            turns::stop(hub, session);
        }
    }
    Ok(())
}

/// Begins every task whose turn it is.
async fn advance(hub: &Arc<Hub>, project: &str) -> Result<()> {
    let all = hub.db.tasks(project)?;
    let free = |task: &&Task| {
        let before = task.after.and_then(|id| all.iter().find(|task| task.id == id));
        task.state == TaskState::Queued && before.is_none_or(|before| before.state == TaskState::Done)
    };
    for task in all.iter().filter(free) {
        // Somebody else may have been faster.
        if !hub.db.set_task(task.id, &[TaskState::Queued], TaskState::Running)? {
            continue;
        }
        if let Err(error) = begin(hub, task, &all).await {
            hub.db.set_task(task.id, &[TaskState::Running], TaskState::Failed)?;
            if let Some(planner) = hub.db.planner_of(project)? {
                let text = format!("the task {} could not start: {error:#}", task.title);
                hub.db.append(&planner, None, &Entry::Note { text })?;
            }
        }
    }
    Ok(())
}

async fn begin(hub: &Arc<Hub>, task: &Task, all: &[Task]) -> Result<()> {
    let ai = task.ai.clone().context("no AI was chosen")?;
    let (session, prompt) = match &task.session {
        Some(session) => (session.clone(), "This task did not finish. Look at what is there and go on with it.".to_owned()),
        None => {
            let before = task.after.and_then(|id| all.iter().find(|task| task.id == id)?.session.clone());
            let session = fresh_session(hub, &task.project, &task.title, before.as_deref()).await?;
            let text = if task.text.is_empty() { task.title.clone() } else { format!("**{}**\n\n{}", task.title, task.text) };
            (session, text)
        }
    };
    hub.db.set_task_session(task.id, &session)?;
    let request = TurnRequest { session: session.clone(), ai, model: task.model.clone(), prompt, ..Default::default() };
    hub.queue(&request, Some(PLAN)).map_err(plain)?;
    turns::start(hub, &session)
}

/// A session that goes on with the files of `before`, or else with the newest of the project.
pub async fn fresh_session(hub: &Arc<Hub>, project: &str, title: &str, before: Option<&str>) -> Result<String> {
    let who = owner(hub, project)?;
    let before = before.map_or_else(|| hub.origin(project), |before| Ok(Some(before.into())))?;
    let session = match before {
        Some(before) => hub.follow_session(&who, project, title, &before).await,
        None => {
            let new = NewSession { project: Some(project.into()), title: title.into(), device: None, tools: Default::default() };
            hub.create_session(&who, &new).await
        }
    };
    session.map_err(plain)
}

/// Goes on with the plan after a turn of a session.
pub fn turn_ended(hub: &Arc<Hub>, session: &str, end: &Entry) {
    let (hub, session, end) = (hub.clone(), session.to_owned(), end.clone());
    tokio::spawn(async move {
        let work = async {
            let Some(task) = hub.db.task_of(&session)? else { return Ok(()) };
            let done = matches!(end, Entry::Done { .. });
            // With a question it is not done yet; the answer lets it go on.
            if done && (hub.db.is_busy(&session)? || hub.db.has_question(&session)?) {
                return Ok(());
            }
            let to = if done { TaskState::Done } else { TaskState::Failed };
            // The user may also have helped a failed one to its end.
            if !hub.db.set_task(task.id, &[TaskState::Running, TaskState::Failed], to)? {
                return Ok(());
            }
            if done {
                automations::task_done(&hub, &task).await?;
            }
            go_on(&hub, &task.project, !matches!(end, Entry::Stopped)).await
        };
        if let Err::<(), anyhow::Error>(error) = work.await {
            tracing::warn!(session, "the plan does not go on: {error:#}");
        }
    });
}

async fn go_on(hub: &Arc<Hub>, project: &str, review: bool) -> Result<()> {
    advance(hub, project).await?;
    let runs = hub.db.tasks(project)?.iter().any(|task| task.state == TaskState::Running);
    if runs || !review {
        return Ok(());
    }
    // Without a planner that the user has talked to, nobody asked for a check.
    let Some(planner) = hub.db.planner_of(project)? else { return Ok(()) };
    let Some((ai, model)) = hub.db.last_ai(&planner)? else { return Ok(()) };
    let ended = hub.db.unchecked(project)?;
    if ended.is_empty() {
        return Ok(());
    }
    let line = |task: &Task| format!("- {} (number {}): {}", task.title, task.id, name(task.state));
    let prompt = format!(
        "These tasks have ended:\n{}\n\nCheck each with task_result against what it should do, and read files where you are \
         not sure. Then tell the user in a few sentences, in the language of the user's messages, what is there now and what is \
         missing. Add tasks only for what is missing.",
        ended.iter().map(line).collect::<Vec<_>>().join("\n")
    );
    let request = TurnRequest { session: planner.clone(), ai, model, prompt, ..Default::default() };
    hub.queue(&request, Some(CHECK)).map_err(plain)?;
    turns::start(hub, &planner)
}

/// After a start of the hub.
pub async fn recover(hub: &Arc<Hub>) -> Result<()> {
    for project in hub.db.projects_with_tasks()? {
        for task in hub.db.tasks(&project)?.iter().filter(|task| task.state == TaskState::Running) {
            let busy = task.session.as_ref().map_or(Ok(false), |session| hub.db.is_busy(session))?;
            let asks = task.session.as_ref().map_or(Ok(false), |session| hub.db.has_question(session))?;
            if !busy && !asks {
                hub.db.set_task(task.id, &[TaskState::Running], TaskState::Failed)?;
            }
        }
        advance(hub, &project).await?;
    }
    Ok(())
}

impl Hub {
    /// The session whose files a task without a predecessor starts with. A project with a folder has them there.
    fn origin(&self, project: &str) -> Result<Option<String>> {
        if self.db.folder(project)?.is_some() { Ok(None) } else { self.db.newest_files(project) }
    }

    /// The files as the next task would find them, or those after a certain task.
    pub async fn planned_files(&self, project: &str, task: Option<i64>) -> Result<Option<(Place, Snapshot)>> {
        let session = match task {
            Some(id) => Some(self.db.task(project, id)?.session.context("this task has not run yet")?),
            None => {
                let tasks = self.db.tasks(project)?;
                let last = tasks.iter().rev().find(|task| task.state == TaskState::Done).and_then(|task| task.session.clone());
                match last {
                    Some(last) if !self.is_in_folder(&last)? => Some(last),
                    _ => self.origin(project)?,
                }
            }
        };
        let Some(session) = session else {
            return Ok(self.folder_files(project).await?.map(|(place, files, _)| (place, files)));
        };
        Ok(self.db.live(&session)?.map(|files| (Place { project: project.into(), session }, files)))
    }
}

/// What the planner must know about its work.
pub fn planner_rules(hub: &Hub, session: &str) -> Result<String> {
    let (_, project) = hub.db.names_of(session)?;
    Ok(format!(
        "You are the planner of the project \"{project}\". You talk with the user about it, plan the work, keep the list of tasks \
         and check results. You have no machine and never write code yourself; other AIs do the tasks. Look at the project with \
         list_files, search_files and read_file before you say how something is done there.\n\
         When the user wants something built or changed, ask only what you must know. Then write the plan with add_tasks. The AI \
         of a task knows nothing but its text and the files, so the text says what to do, where, and how to check it. Prefer \
         few tasks that each end with something that works; a small wish is one task. Tasks run one after another and each goes \
         on with the files of the one before. Mark as independent only what needs nothing of the others.\n\
         The user sees the list and starts it with a button. Use start_tasks only if the user tells you to start. Do not repeat \
         the whole list in your answer, and call tasks by their title, because the user sees no numbers. Simple questions need no task."
    ))
}

/// What the AI of a task must know.
pub fn task_rules(hub: &Hub, session: &str) -> Result<Option<String>> {
    let alone = hub.db.task_of(session)?.is_some() || hub.db.is_automation(session)?;
    Ok(alone.then(|| {
        "This session began by itself with one task. Nobody watches, so decide small things yourself instead of asking, finish the task \
         and check that it works. End with a short summary: what you did, how you checked it, and what is still open."
            .into()
    }))
}

pub fn tools() -> Vec<OwnTool> {
    let text = |hint: &str| json!({"type": "string", "description": hint});
    let number = |hint: &str| json!({"type": "integer", "description": hint});
    let independent = json!({"type": "boolean", "description": "It needs nothing of the tasks before and may run beside them"});
    let task = json!({"type": "object", "required": ["title", "text"], "properties": {
        "title": text("Short title"), "text": text("Everything the AI must know to do and check it"), "independent": independent}});
    let state = number("Number of a task, to see the files as it left them; otherwise the newest");
    let tool = |name, reads, description, required: &[&str], properties: Value| {
        let schema = json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false});
        OwnTool { name, description, schema, reads }
    };
    vec![
        tool("tasks", true, "Shows the list of tasks with their state.", &[], json!({})),
        tool(
            "add_tasks",
            false,
            "Adds tasks at the end of the list, in the order in which they are done.",
            &["tasks"],
            json!({"tasks": {"type": "array", "items": task}}),
        ),
        tool(
            "change_task",
            false,
            "Changes a task that has not run yet.",
            &["number"],
            json!({"number": number("Number of the task"), "title": text("New title"), "text": text("New text, whole"),
                "independent": independent}),
        ),
        tool("remove_task", false, "Removes a task from the list.", &["number"], json!({"number": number("Number of the task")})),
        tool(
            "start_tasks",
            false,
            "Starts tasks after the user has agreed; without numbers all that wait.",
            &[],
            json!({"numbers": {"type": "array", "items": {"type": "integer"}}}),
        ),
        tool(
            "task_result",
            true,
            "Shows the last answer of a task and what it changed in the files.",
            &["number"],
            json!({"number": number("Number of the task")}),
        ),
        tool(
            "list_files",
            true,
            "Lists the files of the project.",
            &[],
            json!({"folder": text("Only in this folder"), "task": state}),
        ),
        tool(
            "read_file",
            true,
            "Reads a text file of the project.",
            &["path"],
            json!({"path": text("Path in the project"), "from_line": number("Where to go on in a long file"), "task": state}),
        ),
        tool(
            "search_files",
            true,
            "Finds lines with a text in the files of the project.",
            &["text"],
            json!({"text": text("Exact text, upper and lower case alike"), "task": state}),
        ),
    ]
}

fn list(tasks: &[Task]) -> String {
    let line = |task: &Task| {
        let after = task.after.map_or("independent".into(), |id| format!("after {id}"));
        format!("{}. {} [{}, {after}]\n{}", task.id, task.title, name(task.state), cut(&task.text, 300))
    };
    if tasks.is_empty() { "there are no tasks".into() } else { tasks.iter().map(line).collect::<Vec<_>>().join("\n\n") }
}

/// Models write one task instead of a list, or the list as text.
pub fn read_new(value: &Value) -> Result<Vec<NewTask>> {
    let parsed;
    let value = match value.as_str() {
        Some(text) => {
            parsed = serde_json::from_str(text).context("tasks is no valid JSON")?;
            &parsed
        }
        None => value,
    };
    let one = std::slice::from_ref(value);
    let all = value.as_array().map_or(one, Vec::as_slice);
    let read = |task: &Value| {
        let title = task["title"].as_str().context("every task needs a title")?;
        Ok(NewTask {
            // Some write a whole sentence.
            title: title.trim().chars().take(TITLE).collect(),
            text: task["text"].as_str().unwrap_or_default().into(),
            independent: task["independent"] == true,
        })
    };
    let all = all.iter().map(read).collect::<Result<Vec<_>>>()?;
    if all.is_empty() { bail!("tasks is empty") } else { Ok(all) }
}

/// Many files are shown as folders with their number.
fn show_names(names: &[String], folder: &str) -> String {
    let folder = folder.trim_matches(['/', '.']);
    let start = if folder.is_empty() { String::new() } else { format!("{folder}/") };
    let inside: Vec<&str> = names.iter().filter(|name| name.starts_with(&start)).map(String::as_str).collect();
    if inside.is_empty() {
        return "there are no files".into();
    }
    if inside.len() <= NAMES {
        return inside.join("\n");
    }
    let mut lines: Vec<(String, usize)> = Vec::new();
    for name in inside {
        let rest = &name[start.len()..];
        let line = rest.split_once('/').map_or(name.to_owned(), |(folder, _)| format!("{start}{folder}/"));
        match lines.last_mut() {
            Some((known, count)) if *known == line => *count += 1,
            _ => lines.push((line, 1)),
        }
    }
    let show =
        |(name, count): &(String, usize)| if name.ends_with('/') { format!("{name} ({count} files)") } else { name.clone() };
    lines.iter().take(NAMES).map(show).collect::<Vec<_>>().join("\n")
}

fn show_lines(text: &str, from: usize) -> String {
    let from = from.max(1);
    let all: Vec<_> = text.lines().collect();
    let shown = all.iter().enumerate().skip(from - 1).take(LINES).map(|(ix, line)| format!("{}\t{}", ix + 1, cut(line, 500)));
    let mut shown: Vec<_> = shown.collect();
    let end = from - 1 + shown.len();
    if end < all.len() {
        shown.push(format!("[{} more lines; go on with from_line {}]", all.len() - end, end + 1));
    }
    if shown.is_empty() { "(nothing)".into() } else { shown.join("\n") }
}

/// Runs one of the `tools` for the planner.
pub async fn call(hub: &Arc<Hub>, session: &str, tool: &str, args: &Value) -> Result<String> {
    let project = hub.db.project_of(session)?;
    let number = || args["number"].as_i64().or_else(|| args["number"].as_str()?.parse().ok()).context("number is missing");
    let files = async || {
        let files = hub.planned_files(&project, args["task"].as_i64()).await?;
        files.context("the project has no files yet")
    };
    match tool {
        "tasks" => Ok(list(&hub.db.tasks(&project)?)),
        "add_tasks" => {
            let ids = hub.db.add_tasks(&project, &read_new(&args["tasks"])?)?;
            Ok(format!("added with the numbers {}; the user can start them now", Value::from(ids)))
        }
        "change_task" => {
            let task = hub.db.task(&project, number()?)?;
            let (title, text) = (args["title"].as_str().unwrap_or(&task.title), args["text"].as_str().unwrap_or(&task.text));
            let independent = args["independent"].as_bool().unwrap_or(task.after.is_none());
            hub.db.change_task(&project, task.id, title, text, independent)?;
            Ok("changed".into())
        }
        "remove_task" => hub.db.delete_task(&project, number()?).map(|()| "removed".into()),
        "start_tasks" => {
            let ids = numbers(args.get("numbers"));
            let (ai, model) = hub.db.last_ai(session)?.context("no AI")?;
            let count = start(hub, &project, &ids, &ai, model.as_deref()).await?;
            Ok(format!("{count} tasks started; you get a message when they have ended, so do not wait for them"))
        }
        "task_result" => {
            let task = hub.db.task(&project, number()?)?;
            let session = task.session.context("this task has not run yet")?;
            let answer = hub.db.last_text(&session)?.unwrap_or_else(|| "(no answer)".into());
            let who = owner(hub, &project)?;
            let patch = if hub.db.live(&session)?.is_some() {
                // Without what the tasks before it did.
                let first = hub.db.first_snapshot(&session)?;
                hub.session_diff(&who, &session, first, None).await.map_err(plain)?
            } else {
                Vec::new()
            };
            let patch = String::from_utf8_lossy(&patch);
            let changes = if patch.is_empty() { "no files changed".into() } else { cut(&patch, PATCH) };
            Ok(format!("{} [{}]\n\n{}\n\n{changes}", task.title, name(task.state), cut(&answer, 6_000)))
        }
        "list_files" => {
            let (place, state) = files().await?;
            let names = hub.files.list(&place, &state.commit).await?;
            Ok(show_names(&names, args["folder"].as_str().unwrap_or_default()))
        }
        "read_file" => {
            let (place, state) = files().await?;
            let path = args["path"].as_str().context("path is missing")?;
            let path = path.trim_start_matches("/work/repo/").trim_start_matches("./");
            let text = hub.files.read(&place, &state.commit, path, FILE).await?;
            let text = text.context("there is no such text file")?;
            Ok(show_lines(&text, args["from_line"].as_u64().unwrap_or(1) as usize))
        }
        "search_files" => {
            let (place, state) = files().await?;
            let text = args["text"].as_str().filter(|text| !text.trim().is_empty()).context("text is missing")?;
            hub.files.search(&place, &state.commit, text).await
        }
        _ => bail!("there is no such tool"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{login, start as start_hub};

    fn new(title: &str, independent: bool) -> NewTask {
        NewTask { title: title.into(), text: "do it".into(), independent }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn tasks_run_in_their_order() {
        let (_, hub) = start_hub().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let project = hub.create_project(&who, &serde_json::from_value(json!({"name": "a"})).unwrap()).await.unwrap();
        assert!(hub.db.is_planner(&hub.db.planner_of(&project).unwrap().unwrap()).unwrap());
        let ids = hub.db.add_tasks(&project, &[new("one", false), new("two", false), new("side", true)]).unwrap();
        let states = || hub.db.tasks(&project).unwrap().iter().map(|task| task.state).collect::<Vec<_>>();
        use TaskState::{Done, Failed, Open, Queued, Running};
        // The second one takes the first along.
        assert_eq!(start(&hub, &project, &ids[1..2], "codex", None).await.unwrap(), 2);
        assert_eq!(states(), [Running, Queued, Open]);
        let first = hub.db.task(&project, ids[0]).unwrap().session.unwrap();
        stop(&hub, &project).unwrap();
        assert_eq!(states()[1..], [Open, Open]);
        // The first one is as good as stopped; another end may come from the user's own message there.
        for _ in 0..200 {
            if states()[0] != Running {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(states()[0], Failed);
        assert!(hub.db.set_task(ids[0], &[Failed], Done).unwrap());
        assert!(hub.db.change_task(&project, ids[0], "x", "", false).is_err());
        assert_eq!(hub.db.task_of(&first).unwrap().unwrap().id, ids[0]);
        assert_eq!(hub.db.unchecked(&project).unwrap().len(), 1);
        assert!(hub.db.unchecked(&project).unwrap().is_empty());
        hub.db.delete_task(&project, ids[0]).unwrap();
        assert_eq!(hub.db.task(&project, ids[1]).unwrap().after, None);
        assert!(hub.db.task("other", ids[1]).is_err());
    }

    #[test]
    fn models_write_tasks_in_many_ways() {
        let one = json!({"title": "a", "text": "b"});
        for value in [json!([one]), one.clone(), Value::from(json!([one]).to_string())] {
            assert_eq!(read_new(&value).unwrap(), [NewTask { title: "a".into(), text: "b".into(), independent: false }]);
        }
        assert!(read_new(&json!([])).is_err() && read_new(&json!([{"text": "b"}])).is_err());
    }

    #[test]
    fn many_files_become_folders() {
        let names: Vec<_> = (0..400).map(|n| format!("src/{n}.rs")).chain(["z.md".into()]).collect();
        assert_eq!(show_names(&names, ""), "src/ (400 files)\nz.md");
        assert_eq!(show_names(&names[..2], "/src/"), "src/0.rs\nsrc/1.rs");
        assert_eq!(show_lines("a\nb", 2), "2\tb");
    }
}
