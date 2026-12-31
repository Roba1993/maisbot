//! The task list of a project. The planner writes it together with the user; each task runs in a certain
//! VM, as a chat of its own that everybody can watch. Tasks in the same VM run one after another.
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use maisbot_protocol::{AccessKind, Entry, NewSession, Task, TaskState, TaskVm, TurnRequest};
use rusqlite::{OptionalExtension, Row, params};
use serde_json::{Value, json};

use crate::{
    ApiError, Hub,
    auth::Caller,
    automations,
    connectors::cut,
    db::{Db, Snapshot, TurnRow},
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
/// How many VMs the planner is told.
const VMS: usize = 20;
/// More files are shown as folders.
const NAMES: usize = 300;
/// What wrote messages that nobody typed: the plan itself, or the wish to look at what came out.
pub const PLAN: &str = "plan";
const CHECK: &str = "check";

const COLUMNS: &str = "id, project, title, text, ai, model, state, session, chat";

/// A task that somebody wants to add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTask {
    pub title: String,
    pub text: String,
    pub vm: TaskVm,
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
        ai: row.get(4)?,
        model: row.get(5)?,
        state: state(&row.get::<_, String>(6)?),
        session: row.get(7)?,
        chat: row.get(8)?,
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

    pub fn task_of(&self, chat: i64) -> Result<Option<Task>> {
        self.read(|connection| {
            let sql = format!("SELECT {COLUMNS} FROM tasks WHERE chat = ?1");
            Ok(connection.query_row(&sql, [chat], read).optional()?)
        })
    }

    /// Each with the session that it runs in.
    fn add_tasks(&self, project: &str, new: &[(NewTask, String)]) -> Result<Vec<i64>> {
        self.write(|tx| {
            let mut ids = Vec::new();
            for (task, session) in new {
                tx.execute(
                    "INSERT INTO tasks (project, title, text, session, state) VALUES (?1, ?2, ?3, ?4, 'open')",
                    params![project, task.title.trim(), task.text.trim(), session],
                )?;
                ids.push(tx.last_insert_rowid());
            }
            Ok(ids)
        })
    }

    fn change_task(&self, project: &str, id: i64, title: &str, text: &str, session: Option<&str>) -> Result<()> {
        self.write(|tx| {
            // What has begun stays in its VM.
            let changed = tx.execute(
                "UPDATE tasks SET title = ?3, text = ?4, session = iif(chat IS NULL, coalesce(?5, session), session)
                 WHERE project = ?1 AND id = ?2 AND state IN ('open', 'queued', 'failed')",
                params![project, id, title.trim(), text.trim(), session],
            )?;
            if changed == 0 {
                bail!("only tasks that have not run yet can change");
            }
            Ok(())
        })
    }

    pub fn delete_task(&self, project: &str, id: i64) -> Result<()> {
        self.write(|tx| {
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

    fn set_task_chat(&self, id: i64, session: &str, chat: i64) -> Result<()> {
        let sql = "UPDATE tasks SET session = ?2, chat = ?3 WHERE id = ?1";
        self.write(|tx| Ok(tx.execute(sql, params![id, session, chat]).map(drop)?))
    }

    /// What waits in a VM is only planned again, because it builds on something that is not there.
    fn hold_tasks(&self, session: &str) -> Result<()> {
        let sql = "UPDATE tasks SET state = 'open' WHERE session = ?1 AND state = 'queued'";
        self.write(|tx| Ok(tx.execute(sql, [session]).map(drop)?))
    }

    /// The session of the project that was used last. Those that automations made for themselves do not count.
    fn last_session(&self, project: &str) -> Result<Option<String>> {
        self.read(|connection| {
            let sql = "SELECT id FROM sessions s WHERE project = ?1 AND NOT planner AND NOT archived
                 AND NOT EXISTS (SELECT 1 FROM automations WHERE session = s.id AND vm IS NULL
                     AND on_what NOT LIKE '%service_failed%' AND on_what NOT LIKE '%task_done%')
                 ORDER BY coalesce((SELECT max(at) FROM events WHERE session = s.id AND entry ->> 'type' = 'user'), created) DESC,
                     rowid DESC LIMIT 1";
            Ok(connection.query_row(sql, [project], |row| row.get(0)).optional()?)
        })
    }

    /// Id of the session with this name in the project, or of the one with this id.
    fn named_session(&self, project: &str, name: &str) -> Result<Option<String>> {
        let name = name.trim().to_lowercase();
        let all = self.vms(project)?.into_iter();
        Ok(all.filter(|(id, title)| *id == name || title.to_lowercase() == name).map(|(id, _)| id).next())
    }

    /// Number of the newest state that the turns of a chat left.
    fn state_after(&self, chat: i64) -> Result<Option<i64>> {
        self.read(|connection| {
            let sql = "SELECT max(number) FROM states WHERE turn IN (SELECT id FROM turns WHERE chat = ?1)";
            Ok(connection.query_row(sql, [chat], |row| row.get(0))?)
        })
    }

    fn first_turn(&self, chat: i64) -> Result<Option<i64>> {
        self.read(|connection| Ok(connection.query_row("SELECT min(id) FROM turns WHERE chat = ?1", [chat], |row| row.get(0))?))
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

    /// Id and name of the VMs that are not archived, the newest first.
    fn vms(&self, project: &str) -> Result<Vec<(String, String)>> {
        self.read(|connection| {
            let sql = "SELECT id, title FROM sessions WHERE project = ?1 AND NOT planner AND NOT archived ORDER BY created DESC";
            let mut statement = connection.prepare(sql)?;
            Ok(statement.query_map([project], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?)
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

/// Adds tasks at the end of the list. A VM that is still missing is made at once, so everybody sees where they will run.
pub async fn add(hub: &Arc<Hub>, project: &str, new: Vec<NewTask>) -> Result<Vec<i64>> {
    new.iter().try_for_each(|task| check(&task.title, &task.text))?;
    if hub.db.tasks(project)?.len() + new.len() > TASKS {
        bail!("a project has at most {TASKS} tasks; remove some first");
    }
    let mut placed: Vec<(NewTask, String)> = Vec::new();
    for task in new {
        let session = match (&task.vm, placed.last()) {
            (TaskVm::Last, Some((_, session))) => session.clone(),
            _ => place(hub, project, &task).await?,
        };
        placed.push((task, session));
    }
    hub.db.add_tasks(project, &placed)
}

pub async fn change(hub: &Arc<Hub>, project: &str, id: i64, new: NewTask) -> Result<()> {
    check(&new.title, &new.text)?;
    let old = hub.db.task(project, id)?;
    // Without a wish it stays where it is.
    let stays = old.chat.is_some() || (new.vm == TaskVm::Last && old.session.is_some());
    let session = if stays { None } else { Some(place(hub, project, &new).await?) };
    hub.db.change_task(project, id, &new.title, &new.text, session.as_deref())
}

/// The session that the task runs in.
async fn place(hub: &Arc<Hub>, project: &str, task: &NewTask) -> Result<String> {
    match &task.vm {
        TaskVm::Last => match hub.db.last_session(project)? {
            Some(last) => Ok(last),
            None => fresh_session(hub, project, task.title.trim(), None).await,
        },
        TaskVm::Known(id) => {
            let known = hub.db.project_of(id).is_ok_and(|found| found == project) && !hub.db.is_planner(id)?;
            if known { Ok(id.clone()) } else { bail!("there is no such VM in this project") }
        }
        // Whoever names one that exists means it.
        TaskVm::New(name) => match hub.db.named_session(project, name)? {
            Some(known) => Ok(known),
            None => {
                let name = if name.trim().is_empty() { &task.title } else { name };
                fresh_session(hub, project, name.trim(), None).await
            }
        },
    }
}

/// Starts these tasks, or all that wait if there are none.
pub async fn start(hub: &Arc<Hub>, project: &str, ids: &[i64], ai: &str, model: Option<&str>) -> Result<usize> {
    let mut count = 0;
    for task in hub.db.tasks(project)?.iter().filter(|task| ids.is_empty() || ids.contains(&task.id)) {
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
        if let (TaskState::Running, Some(session), Some(chat)) = (task.state, &task.session, task.chat) {
            hub.db.stop_waiting(session, Some(chat))?;
            turns::stop(hub, session, Some(chat));
        }
    }
    Ok(())
}

/// Begins the first task that waits in each VM, unless another one runs there.
async fn advance(hub: &Arc<Hub>, project: &str) -> Result<()> {
    let all = hub.db.tasks(project)?;
    let free = |task: &&Task| {
        let before = |other: &Task| {
            other.session == task.session
                && (other.state == TaskState::Running || (other.state == TaskState::Queued && other.id < task.id))
        };
        task.state == TaskState::Queued && !all.iter().any(before)
    };
    for task in all.iter().filter(free) {
        // Somebody else may have been faster.
        if !hub.db.set_task(task.id, &[TaskState::Queued], TaskState::Running)? {
            continue;
        }
        if let Err(error) = begin(hub, task).await {
            hub.db.set_task(task.id, &[TaskState::Running], TaskState::Failed)?;
            if let Some(session) = &task.session {
                hub.db.hold_tasks(session)?;
            }
            if let Some(planner) = hub.db.planner_of(project)? {
                let text = format!("the task {} could not start: {error:#}", task.title);
                hub.db.append(&planner, None, &Entry::Note { text })?;
            }
        }
    }
    Ok(())
}

async fn begin(hub: &Arc<Hub>, task: &Task) -> Result<()> {
    let ai = task.ai.clone().context("no AI was chosen")?;
    let session = match &task.session {
        Some(session) => session.clone(),
        None => fresh_session(hub, &task.project, &task.title, None).await?,
    };
    let (chat, prompt) = match task.chat {
        Some(chat) => (chat, "This task did not finish. Look at what is there and go on with it.".to_owned()),
        None => {
            let text = if task.text.is_empty() { task.title.clone() } else { format!("**{}**\n\n{}", task.title, task.text) };
            (hub.db.new_chat(&session, &task.title)?, text)
        }
    };
    hub.db.set_task_chat(task.id, &session, chat)?;
    let request =
        TurnRequest { session: session.clone(), chat: Some(chat), ai, model: task.model.clone(), prompt, ..Default::default() };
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

/// Goes on with the plan after a turn.
pub fn turn_ended(hub: &Arc<Hub>, turn: &TurnRow, end: &Entry) {
    let (hub, session, chat, end) = (hub.clone(), turn.session.clone(), turn.chat, end.clone());
    tokio::spawn(async move {
        let work = async {
            let Some(task) = hub.db.task_of(chat)? else { return Ok(()) };
            let done = matches!(end, Entry::Done { .. });
            // With a question it is not done yet; the answer lets it go on.
            if done && (hub.db.is_chat_busy(chat)? || hub.db.has_question(chat)?) {
                return Ok(());
            }
            let to = if done { TaskState::Done } else { TaskState::Failed };
            // The user may also have helped a failed one to its end.
            if !hub.db.set_task(task.id, &[TaskState::Running, TaskState::Failed], to)? {
                return Ok(());
            }
            if done {
                automations::task_done(&hub, &task).await?;
            } else {
                hub.db.hold_tasks(&session)?;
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
            let busy = task.chat.map_or(Ok(false), |chat| hub.db.is_chat_busy(chat))?;
            let asks = task.chat.map_or(Ok(false), |chat| hub.db.has_question(chat))?;
            if !busy && !asks {
                hub.db.set_task(task.id, &[TaskState::Running], TaskState::Failed)?;
                if let Some(session) = &task.session {
                    hub.db.hold_tasks(session)?;
                }
            }
        }
        advance(hub, &project).await?;
    }
    Ok(())
}

impl Hub {
    /// The session whose files a new VM starts with. A project with a folder has them there.
    fn origin(&self, project: &str) -> Result<Option<String>> {
        if self.db.folder(project)?.is_some() { Ok(None) } else { self.db.newest_files(project) }
    }

    /// The files as the next task would find them, or as a certain task left them.
    pub async fn planned_files(&self, project: &str, task: Option<i64>) -> Result<Option<(Place, Snapshot)>> {
        let place = |session: String| Place { project: project.into(), session };
        if let Some(id) = task {
            let task = self.db.task(project, id)?;
            let (session, chat) = task.session.zip(task.chat).context("this task has not run yet")?;
            let state = match self.db.state_after(chat)? {
                Some(number) => self.db.numbered_snapshot(&session, number)?,
                None => self.db.live(&session)?,
            };
            return Ok(state.map(|files| (place(session), files)));
        }
        let session = match self.db.last_session(project)? {
            Some(last) if self.db.live(&last)?.is_some() && !self.is_in_folder(&last)? => Some(last),
            _ => self.origin(project)?,
        };
        let Some(session) = session else {
            return Ok(self.folder_files(project).await?.map(|(place, files, _)| (place, files)));
        };
        Ok(self.db.live(&session)?.map(|files| (place(session), files)))
    }
}

/// What the planner must know about its work.
pub fn planner_rules(hub: &Hub, session: &str) -> Result<String> {
    let (_, project) = hub.db.names_of(session)?;
    let id = hub.db.project_of(session)?;
    let last = hub.db.last_session(&id)?;
    let vms: Vec<_> = hub.db.vms(&id)?.into_iter().take(VMS).collect();
    let vms = vms.iter().map(|(id, title)| {
        let last = if Some(id) == last.as_ref() { " (used last)" } else { "" };
        format!("\"{title}\"{last}")
    });
    let vms = vms.collect::<Vec<_>>().join(", ");
    let vms = if vms.is_empty() { "none yet; the first task makes one".into() } else { vms };
    Ok(format!(
        "You are the planner of the project \"{project}\". You talk with the user about it, plan the work, keep the list of tasks \
         and check results. You have no machine and never write code yourself; other AIs do the tasks. Look at the project with \
         list_files, search_files and read_file before you say how something is done there.\n\
         When the user wants something built or changed, ask only what you must know. Then write the plan with add_tasks. The AI \
         of a task knows nothing but its text and the files, so the text says what to do, where, and how to check it. Prefer \
         few tasks that each end with something that works; a small wish is one task.\n\
         Every task runs in a VM with its own copy of the project. Tasks in the same VM run one after another, share its files \
         and what is built and installed there. The VMs are: {vms}. Usually leave the VM out; then it is the one used last. \
         Name a new VM, with a short name for its topic, only for work that is clearly separate and may run at the same time.\n\
         The user sees the list and starts it with a button. Use start_tasks only if the user tells you to start. Do not repeat \
         the whole list in your answer, and call tasks by their title, because the user sees no numbers. Simple questions need no task."
    ))
}

/// What the AI of a task must know.
pub fn task_rules(hub: &Hub, turn: &TurnRow) -> Result<Option<String>> {
    let alone = hub.db.began_by(turn.chat)?.is_some_and(|by| by == PLAN || by == automations::BY);
    Ok(alone.then(|| {
        "This chat began by itself with one task. Nobody watches, so decide small things yourself instead of asking, finish the task \
         and check that it works. End with a short summary: what you did, how you checked it, and what is still open."
            .into()
    }))
}

pub fn tools() -> Vec<OwnTool> {
    let text = |hint: &str| json!({"type": "string", "description": hint});
    let number = |hint: &str| json!({"type": "integer", "description": hint});
    let vm = text("Name of the VM it runs in. A name that does not exist makes a new VM. Leave it out for the one used last");
    let task = json!({"type": "object", "required": ["title", "text"], "properties": {
        "title": text("Short title"), "text": text("Everything the AI must know to do and check it"), "vm": vm}});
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
                "vm": text("Name of another VM for it")}),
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

/// `vms` are ids and names.
fn list(tasks: &[Task], vms: &[(String, String)]) -> String {
    let line = |task: &Task| {
        let vm = vms.iter().find(|(id, _)| Some(id) == task.session.as_ref()).map_or("new", |(_, title)| title);
        format!("{}. {} [{}, VM: {vm}]\n{}", task.id, task.title, name(task.state), cut(&task.text, 300))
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
            vm: read_vm(&task["vm"]),
        })
    };
    let all = all.iter().map(read).collect::<Result<Vec<_>>>()?;
    if all.is_empty() { bail!("tasks is empty") } else { Ok(all) }
}

fn read_vm(value: &Value) -> TaskVm {
    let name = value.as_str().map(|name| name.trim().trim_matches('"')).filter(|name| !name.is_empty());
    name.map_or(TaskVm::Last, |name| TaskVm::New(name.chars().take(TITLE).collect()))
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
        "tasks" => Ok(list(&hub.db.tasks(&project)?, &hub.db.vms(&project)?)),
        "add_tasks" => {
            let ids = add(hub, &project, read_new(&args["tasks"])?).await?;
            Ok(format!("added with the numbers {}; the user can start them now", Value::from(ids)))
        }
        "change_task" => {
            let task = hub.db.task(&project, number()?)?;
            let (title, text) = (args["title"].as_str().unwrap_or(&task.title), args["text"].as_str().unwrap_or(&task.text));
            let new = NewTask { title: title.into(), text: text.into(), vm: read_vm(&args["vm"]) };
            change(hub, &project, task.id, new).await?;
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
            let (session, chat) = task.session.zip(task.chat).context("this task has not run yet")?;
            let answer = hub.db.last_text(chat)?.unwrap_or_else(|| "(no answer)".into());
            let who = owner(hub, &project)?;
            let patch = match hub.db.state_after(chat)? {
                Some(after) => {
                    // Without what others did before it.
                    let first = hub.db.first_turn(chat)?.context("this task has not run yet")?;
                    let before = hub.db.state_before(&session, first)?.map(|state| state.number);
                    hub.session_diff(&who, &session, before, Some(after)).await.map_err(plain)?
                }
                None => Vec::new(),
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

    fn new(title: &str, vm: TaskVm) -> NewTask {
        NewTask { title: title.into(), text: "do it".into(), vm }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn tasks_run_in_their_vms() {
        let (_, hub) = start_hub().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let project = hub.create_project(&who, &serde_json::from_value(json!({"name": "a"})).unwrap()).await.unwrap();
        assert!(hub.db.is_planner(&hub.db.planner_of(&project).unwrap().unwrap()).unwrap());
        let tasks = vec![
            new("one", TaskVm::Last),
            new("two", TaskVm::Last),
            new("side", TaskVm::New("Side".into())),
            new("three", TaskVm::New("ONE".into())),
        ];
        let ids = add(&hub, &project, tasks).await.unwrap();
        // The first one made its VM, and the last one named it.
        let sessions = || hub.db.tasks(&project).unwrap().into_iter().map(|task| task.session.unwrap()).collect::<Vec<_>>();
        let there = sessions();
        assert!(there[0] == there[1] && there[0] == there[3] && there[0] != there[2]);
        assert_eq!(hub.db.names_of(&there[2]).unwrap().0, "Side");
        let states = || hub.db.tasks(&project).unwrap().iter().map(|task| task.state).collect::<Vec<_>>();
        use TaskState::{Done, Failed, Open, Queued, Running};
        // One at a time in each VM.
        assert_eq!(start(&hub, &project, &[], "codex", None).await.unwrap(), 4);
        assert_eq!(states(), [Running, Queued, Running, Queued]);
        let first = hub.db.task(&project, ids[0]).unwrap().chat.unwrap();
        assert!(hub.db.is_chat_busy(first).unwrap());
        stop(&hub, &project).unwrap();
        // They are as good as stopped; another end may come from the user's own message there.
        for _ in 0..200 {
            if !states().contains(&Running) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(states(), [Failed, Open, Failed, Open]);
        assert!(hub.db.set_task(ids[0], &[Failed], Done).unwrap());
        let change = |id, vm| change(&hub, &project, id, new("x", vm));
        assert!(change(ids[0], TaskVm::Last).await.is_err());
        change(ids[1], TaskVm::Known(there[2].clone())).await.unwrap();
        assert!(change(ids[1], TaskVm::Known("other".into())).await.is_err());
        // What has begun stays where it is.
        change(ids[2], TaskVm::Known(there[0].clone())).await.unwrap();
        assert_eq!(sessions(), [&there[0], &there[2], &there[2], &there[0]].map(String::clone));
        assert_eq!(hub.db.task_of(first).unwrap().unwrap().id, ids[0]);
        assert_eq!(hub.db.unchecked(&project).unwrap().len(), 2);
        assert!(hub.db.unchecked(&project).unwrap().is_empty());
        hub.db.delete_task(&project, ids[0]).unwrap();
        assert!(hub.db.task("other", ids[1]).is_err());
        // With a VM its tasks go too.
        hub.db.delete_session(&there[2]).unwrap();
        assert_eq!(sessions(), [there[0].clone()]);
    }

    #[test]
    fn models_write_tasks_in_many_ways() {
        let one = json!({"title": "a", "text": "b"});
        for value in [json!([one]), one.clone(), Value::from(json!([one]).to_string())] {
            assert_eq!(read_new(&value).unwrap(), [NewTask { title: "a".into(), text: "b".into(), vm: TaskVm::Last }]);
        }
        assert_eq!(read_new(&json!({"title": "a", "vm": " \"Side\" "})).unwrap()[0].vm, TaskVm::New("Side".into()));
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
