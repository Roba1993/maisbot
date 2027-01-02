//! Everything the hub must not forget. The history is only ever appended to.
use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, bail};
use maisbot_protocol::{
    Access, AccessKind, CLAUDE, CODEX, Connector, Document, Effort, Entry, FolderPlace, Internet, KeyInfo, LoginEvent, Network,
    NewProject, PasskeyInfo, Picture, ProjectInfo, Record, Role, ServerRun, SessionInfo, Size, Usage, UsageRow, title_of,
};
use rusqlite::{Connection, OptionalExtension, Row, ToSql, Transaction, params};
use tokio::sync::watch;

use crate::{
    ais::StoredAi,
    auth::{BROWSER_LIFE, Caller},
    chats,
    connectors::Stored,
    services::Known,
};

const SCHEMA: &str = "
CREATE TABLE hub (
    id TEXT PRIMARY KEY
) STRICT;
CREATE TABLE users (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    created INTEGER NOT NULL
) STRICT;
CREATE TABLE passkeys (
    id TEXT PRIMARY KEY,
    user TEXT NOT NULL REFERENCES users,
    name TEXT NOT NULL,
    key TEXT NOT NULL,
    created INTEGER NOT NULL,
    used INTEGER NOT NULL
) STRICT;
CREATE TABLE recovery (
    hash TEXT PRIMARY KEY,
    user TEXT NOT NULL REFERENCES users
) STRICT;
-- Browsers, apps and runners that are logged in. proved: last use of a passkey.
CREATE TABLE keys (
    id TEXT PRIMARY KEY,
    hash TEXT NOT NULL UNIQUE,
    user TEXT NOT NULL REFERENCES users,
    kind TEXT NOT NULL CHECK (kind IN ('browser', 'app', 'runner')),
    name TEXT NOT NULL,
    address TEXT NOT NULL,
    created INTEGER NOT NULL,
    seen INTEGER NOT NULL,
    proved INTEGER NOT NULL,
    device TEXT REFERENCES devices
) STRICT;
CREATE TABLE logins (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    user TEXT REFERENCES users,
    what TEXT NOT NULL,
    name TEXT NOT NULL,
    address TEXT NOT NULL
) STRICT;
CREATE TABLE devices (
    id TEXT PRIMARY KEY,
    owner TEXT NOT NULL REFERENCES users,
    name TEXT NOT NULL,
    seen INTEGER NOT NULL
) STRICT;
-- origin: the hub that created the project, for projects shared between hubs later.
CREATE TABLE projects (
    id TEXT PRIMARY KEY,
    origin TEXT NOT NULL,
    name TEXT NOT NULL,
    created INTEGER NOT NULL,
    internet INTEGER NOT NULL
) STRICT;
CREATE TABLE members (
    project TEXT NOT NULL REFERENCES projects,
    user TEXT NOT NULL REFERENCES users,
    role TEXT NOT NULL CHECK (role IN ('owner', 'editor', 'viewer')),
    PRIMARY KEY (project, user)
) STRICT;
CREATE INDEX members_user ON members (user);
CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    project TEXT NOT NULL REFERENCES projects,
    title TEXT NOT NULL,
    created INTEGER NOT NULL,
    device TEXT REFERENCES devices,
    -- Commit that changes are compared with; empty if the session started without files.
    base TEXT NOT NULL
) STRICT;
CREATE INDEX sessions_project ON sessions (project);
-- The folder that a project comes from, with its files as they were read last.
CREATE TABLE folders (
    project TEXT PRIMARY KEY REFERENCES projects,
    device TEXT NOT NULL REFERENCES devices,
    path TEXT NOT NULL,
    at INTEGER NOT NULL,
    commit_id TEXT NOT NULL,
    head TEXT NOT NULL,
    branch TEXT NOT NULL
) STRICT;
-- States of a session that were written to the folder.
CREATE TABLE applies (
    id TEXT PRIMARY KEY,
    session TEXT NOT NULL REFERENCES sessions,
    at INTEGER NOT NULL,
    commit_id TEXT NOT NULL,
    undone INTEGER NOT NULL
) STRICT;
CREATE INDEX applies_session ON applies (session);
CREATE TABLE threads (
    session TEXT NOT NULL REFERENCES sessions,
    agent TEXT NOT NULL,
    thread TEXT NOT NULL,
    PRIMARY KEY (session, agent)
) STRICT;
CREATE TABLE turns (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session TEXT NOT NULL REFERENCES sessions,
    agent TEXT NOT NULL,
    model TEXT,
    prompt TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('queued', 'running', 'ended'))
) STRICT;
CREATE INDEX turns_open ON turns (session, id) WHERE state != 'ended';
CREATE TABLE events (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    session TEXT NOT NULL REFERENCES sessions,
    turn INTEGER REFERENCES turns,
    at INTEGER NOT NULL,
    entry TEXT NOT NULL
) STRICT;
CREATE INDEX events_session ON events (session, seq);
CREATE TABLE states (
    session TEXT NOT NULL REFERENCES sessions,
    number INTEGER NOT NULL,
    turn INTEGER REFERENCES turns,
    at INTEGER NOT NULL,
    commit_id TEXT NOT NULL,
    head TEXT NOT NULL,
    branch TEXT NOT NULL,
    PRIMARY KEY (session, number)
) STRICT;
-- VMs of deleted sessions whose device has not deleted them yet.
CREATE TABLE removals (
    session TEXT PRIMARY KEY,
    device TEXT NOT NULL REFERENCES devices
) STRICT;
-- The files as last synchronized, also in the middle of a turn.
CREATE TABLE live (
    session TEXT PRIMARY KEY REFERENCES sessions,
    at INTEGER NOT NULL,
    commit_id TEXT NOT NULL,
    head TEXT NOT NULL,
    branch TEXT NOT NULL
) STRICT;
";

const CONNECTORS: &str = "
-- Tools beyond the VM. Without a project they belong to all projects that the user owns.
CREATE TABLE connectors (
    id TEXT PRIMARY KEY,
    user TEXT NOT NULL REFERENCES users,
    project TEXT REFERENCES projects,
    info TEXT NOT NULL,
    secret TEXT
) STRICT;
";

/// SQLite cannot change a condition of a table.
const MCP_KEYS: &str = "
CREATE TABLE new_keys (
    id TEXT PRIMARY KEY,
    hash TEXT NOT NULL UNIQUE,
    user TEXT NOT NULL REFERENCES users,
    kind TEXT NOT NULL CHECK (kind IN ('browser', 'app', 'runner', 'mcp')),
    name TEXT NOT NULL,
    address TEXT NOT NULL,
    created INTEGER NOT NULL,
    seen INTEGER NOT NULL,
    proved INTEGER NOT NULL,
    device TEXT REFERENCES devices
) STRICT;
INSERT INTO new_keys SELECT * FROM keys;
DROP TABLE keys;
ALTER TABLE new_keys RENAME TO keys;
";

/// What plugins keep for themselves, as JSON.
const PLUGIN_VALUES: &str = "
CREATE TABLE plugin_values (
    connector TEXT NOT NULL REFERENCES connectors ON DELETE CASCADE,
    name TEXT NOT NULL,
    value TEXT NOT NULL,
    PRIMARY KEY (connector, name)
) STRICT;
";

/// The hosts that VMs may reach if it is not the whole internet, one per line.
const HOSTS: &str = "ALTER TABLE projects ADD COLUMN hosts TEXT;";

/// What a login at an MCP server gave.
const LOGINS: &str = "ALTER TABLE connectors ADD COLUMN login TEXT;";

/// Settings of AIs, as JSON, and keys of the user's own model servers.
const AIS: &str = "
CREATE TABLE ais (
    id TEXT PRIMARY KEY,
    info TEXT NOT NULL,
    secret TEXT
) STRICT;
";

/// Whether VMs reach the local network of their device, and whether there are VMs at all.
const MACHINES: &str = "
ALTER TABLE projects ADD COLUMN local INTEGER NOT NULL DEFAULT 0;
ALTER TABLE projects ADD COLUMN machine INTEGER NOT NULL DEFAULT 1;
";

/// The last turn that the agent's own chat contains.
const SEEN: &str = "
ALTER TABLE threads ADD COLUMN seen INTEGER NOT NULL DEFAULT 0;
UPDATE threads SET seen = coalesce((
    SELECT max(id) FROM turns WHERE session = threads.session AND agent = threads.agent AND state = 'ended'), 0);
";

/// A session that moved can leave VMs on several devices. Each user has one project for chats without a project.
const MOVES: &str = "
CREATE TABLE new_removals (
    session TEXT NOT NULL,
    device TEXT NOT NULL REFERENCES devices,
    PRIMARY KEY (session, device)
) STRICT;
INSERT INTO new_removals SELECT session, device FROM removals;
DROP TABLE removals;
ALTER TABLE new_removals RENAME TO removals;
ALTER TABLE projects ADD COLUMN chats INTEGER NOT NULL DEFAULT 0;
";

/// For a short time projects had a port for previews. Now the servers in the VM are found.
const PORTS: &str = "ALTER TABLE projects ADD COLUMN port INTEGER;";
const NO_PORTS: &str = "ALTER TABLE projects DROP COLUMN port;";

/// Tools that are switched on or off at a place: a user, project or session. Connectors keep their usual state themselves.
const SWITCHES: &str = "
CREATE TABLE switches (
    place TEXT NOT NULL,
    tool TEXT NOT NULL,
    state INTEGER NOT NULL,
    PRIMARY KEY (place, tool)
) STRICT;
CREATE TRIGGER switches_session AFTER DELETE ON sessions BEGIN DELETE FROM switches WHERE place = old.id; END;
CREATE TRIGGER switches_project AFTER DELETE ON projects BEGIN DELETE FROM switches WHERE place = old.id; END;
CREATE TRIGGER switches_tool AFTER DELETE ON connectors BEGIN DELETE FROM switches WHERE tool = old.id; END;";

/// Chats with model servers of the user were in Codex. Maisbot's own agent starts them again with what was said.
const OWN_AGENT: &str = "DELETE FROM threads WHERE agent NOT IN ('claude', 'codex');";

/// Pictures of messages.
const PICTURES: &str = "
CREATE TABLE pictures (
    id TEXT PRIMARY KEY,
    session TEXT NOT NULL,
    kind TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE INDEX pictures_session ON pictures (session);";

/// Programs that go on running in VMs, and whether they come back with the VM.
const SERVICES: &str = "
CREATE TABLE services (
    session TEXT NOT NULL,
    name TEXT NOT NULL,
    folder TEXT NOT NULL,
    command TEXT NOT NULL,
    wanted INTEGER NOT NULL,
    PRIMARY KEY (session, name)
) STRICT;
CREATE TRIGGER services_session AFTER DELETE ON sessions BEGIN DELETE FROM services WHERE session = old.id; END;";

/// Every project gets a chat for planning, and a list of tasks.
const TASKS: &str = "
ALTER TABLE sessions ADD COLUMN planner INTEGER NOT NULL DEFAULT 0;
INSERT INTO sessions (id, project, title, created, device, base, planner)
    SELECT lower(hex(randomblob(16))), id, 'Planner', created, NULL, '', 1 FROM projects WHERE NOT chats;
CREATE TABLE tasks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL,
    title TEXT NOT NULL,
    text TEXT NOT NULL,
    after INTEGER,
    ai TEXT,
    model TEXT,
    state TEXT NOT NULL,
    session TEXT,
    -- Whether the planner knows how it ended.
    checked INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX tasks_project ON tasks (project);
CREATE TRIGGER tasks_session AFTER DELETE ON sessions BEGIN
    UPDATE tasks SET session = NULL, state = iif(state = 'done', 'done', 'open') WHERE session = old.id;
END;
CREATE TRIGGER tasks_project AFTER DELETE ON projects BEGIN DELETE FROM tasks WHERE project = old.id; END;";

/// Work that begins by itself.
const AUTOMATIONS: &str = "
CREATE TABLE automations (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    project TEXT NOT NULL,
    name TEXT NOT NULL,
    text TEXT NOT NULL,
    on_what TEXT NOT NULL,
    ai TEXT NOT NULL,
    model TEXT,
    enabled INTEGER NOT NULL,
    next INTEGER,
    last INTEGER,
    session TEXT,
    -- How often it ran in the hour with this number.
    runs INTEGER NOT NULL DEFAULT 0,
    hour INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE INDEX automations_project ON automations (project);
CREATE TRIGGER automations_session AFTER DELETE ON sessions BEGIN
    UPDATE automations SET session = NULL WHERE session = old.id;
END;
CREATE TRIGGER automations_project AFTER DELETE ON projects BEGIN DELETE FROM automations WHERE project = old.id; END;
-- When the crash was that everybody knows about.
ALTER TABLE services ADD COLUMN failed INTEGER NOT NULL DEFAULT 0;";

/// Old sessions can go out of sight, and all messages can be searched.
const ARCHIVE: &str = "
ALTER TABLE sessions ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
CREATE VIRTUAL TABLE search USING fts5 (text, session UNINDEXED, mine UNINDEXED, tokenize = 'trigram');
INSERT INTO search (rowid, text, session, mine)
    SELECT seq, entry ->> 'text', session, entry ->> 'type' = 'user' AND entry ->> 'by' IS NULL FROM events WHERE entry ->> 'type' IN ('user', 'text');
CREATE TRIGGER search_new AFTER INSERT ON events WHEN new.entry ->> 'type' IN ('user', 'text') BEGIN
    INSERT INTO search (rowid, text, session, mine)
        VALUES (new.seq, new.entry ->> 'text', new.session, new.entry ->> 'type' = 'user' AND new.entry ->> 'by' IS NULL);
END;
CREATE TRIGGER search_gone AFTER DELETE ON events WHEN old.entry ->> 'type' IN ('user', 'text') BEGIN
    DELETE FROM search WHERE rowid = old.seq;
END;";

/// Work can be published on a Git server.
const GIT: &str = "
ALTER TABLE projects ADD COLUMN git TEXT;
CREATE TABLE git_logins (
    user TEXT NOT NULL REFERENCES users,
    host TEXT NOT NULL,
    name TEXT NOT NULL,
    email TEXT NOT NULL,
    secret TEXT NOT NULL,
    PRIMARY KEY (user, host)
) STRICT;
CREATE TABLE pushes (
    session TEXT NOT NULL,
    branch TEXT NOT NULL,
    commit_id TEXT NOT NULL,
    at INTEGER NOT NULL
) STRICT;
CREATE INDEX pushes_session ON pushes (session);
CREATE TRIGGER pushes_session AFTER DELETE ON sessions BEGIN DELETE FROM pushes WHERE session = old.id; END;";

/// What each version added to the one before, starting with version 8.
const LARGE: &str = "ALTER TABLE projects ADD COLUMN large INTEGER NOT NULL DEFAULT 0;";

/// Entries before which the user went back, and how a message wants to be answered.
const BACK: &str = "
ALTER TABLE events ADD COLUMN gone INTEGER NOT NULL DEFAULT 0;
ALTER TABLE turns ADD COLUMN effort TEXT;
ALTER TABLE turns ADD COLUMN plan INTEGER NOT NULL DEFAULT 0;";

/// Turns in which an AI only sums up its chat.
const SUMMARIES: &str = "ALTER TABLE turns ADD COLUMN summarize INTEGER NOT NULL DEFAULT 0;";

/// VMs that the user has stopped.
const STOPPED: &str = "ALTER TABLE sessions ADD COLUMN stopped INTEGER NOT NULL DEFAULT 0;";

/// Automations can work in a VM that is already there. Without it they wait for the user, who may want another one.
const AUTOMATION_VMS: &str = "
ALTER TABLE automations ADD COLUMN vm TEXT;
ALTER TABLE automations ADD COLUMN chat INTEGER;
CREATE TRIGGER automations_vm AFTER DELETE ON sessions BEGIN
    UPDATE automations SET vm = NULL, enabled = 0, next = NULL WHERE vm = old.id;
END;";

/// Every VM can have its own size and network. Large ones were 6 processors, 8 GB of memory and 30 GB of disk.
const SIZES: &str = r#"
ALTER TABLE projects ADD COLUMN size TEXT NOT NULL DEFAULT '{}';
UPDATE projects SET size = '{"cpus":6,"memory":8,"disk":30}' WHERE large;
ALTER TABLE projects DROP COLUMN large;
ALTER TABLE sessions ADD COLUMN size TEXT;
ALTER TABLE sessions ADD COLUMN network TEXT;"#;

/// What agents ran on servers over SSH. The code is missing while a command runs.
const SERVER_RUNS: &str = "
CREATE TABLE server_runs (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    connector TEXT NOT NULL REFERENCES connectors ON DELETE CASCADE,
    session TEXT NOT NULL,
    at INTEGER NOT NULL,
    command TEXT NOT NULL,
    code INTEGER
) STRICT;
CREATE INDEX server_runs_connector ON server_runs (connector, id);";

const UPDATES: [&str; 30] = [
    CONNECTORS,
    MCP_KEYS,
    PLUGIN_VALUES,
    HOSTS,
    LOGINS,
    AIS,
    MACHINES,
    SEEN,
    MOVES,
    PORTS,
    NO_PORTS,
    SWITCHES,
    OWN_AGENT,
    PICTURES,
    SERVICES,
    TASKS,
    AUTOMATIONS,
    ARCHIVE,
    GIT,
    LARGE,
    BACK,
    crate::memory::TABLE,
    crate::documents::TABLE,
    SUMMARIES,
    STOPPED,
    chats::TABLE,
    AUTOMATION_VMS,
    SIZES,
    SERVER_RUNS,
    crate::search::TABLE,
];

pub struct Db {
    connection: Mutex<Connection>,
    /// Number of the newest event, for clients that follow a session.
    pub latest: watch::Sender<i64>,
    /// Changes with every write, for clients that show an overview.
    pub changed: watch::Sender<u64>,
}

#[derive(Debug, Clone)]
pub struct TurnRow {
    pub id: i64,
    pub session: String,
    pub chat: i64,
    /// Id of the AI.
    pub ai: String,
    pub model: Option<String>,
    pub prompt: String,
    pub wish: Wish,
}

/// How the user wants to be answered.
#[derive(Debug, Clone, Copy, Default)]
pub struct Wish {
    pub effort: Option<Effort>,
    pub plan: bool,
    /// The AI only sums up its chat; there is no answer.
    pub summarize: bool,
}

fn internet(open: bool, hosts: Option<String>) -> Internet {
    match hosts {
        _ if !open => Internet::None,
        Some(hosts) => Internet::Only(hosts.lines().map(Into::into).collect()),
        None => Internet::All,
    }
}

/// Ends all turns that match and returns them.
fn end_turns(tx: &rusqlite::Connection, filter: &str, values: &[&dyn rusqlite::ToSql]) -> Result<Vec<TurnRow>> {
    let sql = format!("UPDATE turns SET state = 'ended' WHERE {filter} RETURNING id, session, agent, model, prompt, chat");
    let mut statement = tx.prepare(&sql)?;
    let rows =
        statement.query_map(values, |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?, row.get(5)?)))?;
    rows.map(|row| {
        let (id, session, ai, model, prompt, chat) = row?;
        Ok(TurnRow { id, session, chat, ai, model, prompt, wish: Wish::default() })
    })
    .collect()
}

/// A stored state of the files. `commit` holds all files, `head` is the agent's own last commit.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Snapshot {
    pub number: i64,
    pub commit: String,
    pub head: String,
    pub branch: String,
}

fn kind_name(kind: AccessKind) -> &'static str {
    match kind {
        AccessKind::Browser => "browser",
        AccessKind::App => "app",
        AccessKind::Runner => "runner",
        AccessKind::Mcp => "mcp",
    }
}

fn kind(name: &str) -> Result<AccessKind> {
    Ok(match name {
        "browser" => AccessKind::Browser,
        "app" => AccessKind::App,
        "runner" => AccessKind::Runner,
        "mcp" => AccessKind::Mcp,
        _ => bail!("unknown kind of key in the database"),
    })
}

pub struct NewKey<'a> {
    pub hash: &'a str,
    pub user: &'a str,
    pub kind: AccessKind,
    pub name: &'a str,
    pub address: &'a str,
    pub device: Option<&'a str>,
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn set_live(tx: &Transaction, session: &str, new: &Snapshot) -> Result<()> {
    let values = params![session, now(), new.commit, new.head, new.branch];
    tx.execute("INSERT OR REPLACE INTO live VALUES (?1, ?2, ?3, ?4, ?5)", values)?;
    Ok(())
}

fn add_project(tx: &Transaction, user: &str, id: &str, name: &str) -> Result<()> {
    tx.execute(
        "INSERT INTO projects (id, origin, name, created, internet) SELECT ?1, id, ?2, ?3, 1 FROM hub",
        params![id, name, now()],
    )?;
    tx.execute("INSERT INTO members VALUES (?1, ?2, 'owner')", [id, user])?;
    Ok(())
}

fn change_project(tx: &Transaction, project: &str, name: &str, network: &Network, machine: bool) -> Result<()> {
    let hosts = if let Internet::Only(hosts) = &network.internet { Some(hosts.join("\n")) } else { None };
    let sql = "UPDATE projects SET name = ?2, internet = ?3, hosts = ?4, local = ?5, machine = ?6 WHERE id = ?1";
    tx.execute(sql, params![project, name, network.internet != Internet::None, hosts, network.local, machine])?;
    Ok(())
}

/// Goes into the chat of the turn. What has no turn is about the session, so it stands where somebody wrote last.
pub fn append(tx: &Transaction, session: &str, turn: Option<i64>, entry: &Entry) -> Result<i64> {
    let sql = "SELECT chat FROM turns WHERE id = ?1";
    let chat = match turn {
        Some(turn) => tx.prepare_cached(sql)?.query_row([turn], |row| row.get(0))?,
        None => chats::last(tx, session)?,
    };
    append_to(tx, session, chat, turn, entry)
}

pub fn append_to(tx: &Transaction, session: &str, chat: i64, turn: Option<i64>, entry: &Entry) -> Result<i64> {
    let entry = serde_json::to_string(entry)?;
    let sql = "INSERT INTO events (session, chat, turn, at, entry) VALUES (?1, ?2, ?3, ?4, ?5)";
    tx.prepare_cached(sql)?.execute(params![session, chat, turn, now(), entry])?;
    Ok(tx.last_insert_rowid())
}

/// The other VM gets the same network and size.
pub fn copy_vm(tx: &Transaction, from: &str, to: &str) -> Result<()> {
    let sql = "UPDATE sessions SET (network, size) = (SELECT network, size FROM sessions WHERE id = ?1) WHERE id = ?2";
    tx.execute(sql, [from, to])?;
    Ok(())
}

pub fn new_id() -> String {
    rand::random::<[u8; 16]>().iter().map(|b| format!("{b:02x}")).collect()
}

fn role(name: &str) -> Result<Role> {
    Ok(match name {
        "owner" => Role::Owner,
        "editor" => Role::Editor,
        "viewer" => Role::Viewer,
        _ => bail!("unknown role in the database"),
    })
}

/// The database in the hub's data folder.
pub fn file(folder: &Path) -> PathBuf {
    folder.join("maisbot.db")
}

impl Db {
    pub fn open(folder: &Path) -> Result<Self> {
        Self::prepare(Connection::open(file(folder))?)
    }

    fn prepare(mut connection: Connection) -> Result<Self> {
        // FULL: a stored answer also survives a power cut.
        connection.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")?;
        let tx = connection.transaction()?;
        let mut version = tx.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))? as usize;
        if version == 0 {
            tx.execute_batch(SCHEMA)?;
            version = 7;
        }
        let newest = 7 + UPDATES.len();
        match version {
            7.. if version <= newest => {
                for update in &UPDATES[version - 7..] {
                    tx.execute_batch(update)?;
                }
                tx.pragma_update(None, "user_version", newest as i64)?;
            }
            1..=6 => bail!("the database comes from an early test version; start with an empty data folder"),
            newer => bail!("the database has version {newer}; it needs a newer Maisbot"),
        }
        let latest = tx.query_row("SELECT coalesce(max(seq), 0) FROM events", [], |row| row.get(0))?;
        tx.commit()?;
        Ok(Self { connection: Mutex::new(connection), latest: watch::Sender::new(latest), changed: watch::Sender::new(0) })
    }

    #[cfg(test)]
    pub fn memory() -> Self {
        Self::prepare(Connection::open_in_memory().unwrap()).unwrap()
    }

    /// Runs `work` in one transaction. Waiting for the disk does not block other tasks.
    pub fn write<T>(&self, work: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
        let result = tokio::task::block_in_place(|| {
            let mut connection = self.connection.lock().unwrap();
            let tx = connection.transaction()?;
            let result = work(&tx)?;
            let latest: i64 = tx.query_row("SELECT coalesce(max(seq), 0) FROM events", [], |row| row.get(0))?;
            tx.commit()?;
            anyhow::Ok((result, latest))
        });
        let (result, latest) = result?;
        self.latest.send_if_modified(|current| {
            let newer = latest > *current;
            *current = latest.max(*current);
            newer
        });
        self.changed.send_modify(|count| *count += 1);
        Ok(result)
    }

    pub fn read<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        tokio::task::block_in_place(|| work(&self.connection.lock().unwrap()))
    }

    pub fn append(&self, session: &str, turn: Option<i64>, entry: &Entry) -> Result<i64> {
        self.write(|tx| append(tx, session, turn, entry))
    }

    /// Stores the message and queues its turn. Returns the turn and the number of the message.
    /// `ai` is the id and the name. Without a chat, it is the one that somebody wrote in last.
    #[allow(clippy::too_many_arguments)] // One message with all that belongs to it.
    pub fn queue_turn(
        &self,
        session: &str,
        chat: Option<i64>,
        ai: (&str, &str),
        model: Option<&str>,
        prompt: &str,
        pictures: &[Picture],
        documents: &[String],
        by: Option<&str>,
        wish: Wish,
    ) -> Result<(i64, i64)> {
        self.write(|tx| {
            tx.execute("UPDATE sessions SET archived = 0 WHERE id = ?1 AND archived", [session])?;
            let chat = chat.map_or_else(|| chats::last(tx, session), Ok)?;
            tx.execute("UPDATE chats SET title = ?2 WHERE id = ?1 AND title = ''", params![chat, title_of(prompt)])?;
            let effort = wish.effort.map(serde_json::to_value).transpose()?;
            let mut ids = Vec::new();
            for picture in pictures {
                let id = new_id();
                let sql = "INSERT INTO pictures (id, session, kind, data) VALUES (?1, ?2, ?3, ?4)";
                tx.execute(sql, params![id, session, picture.kind, picture.data])?;
                ids.push(id);
            }
            tx.execute(
                "INSERT INTO turns (session, chat, agent, model, prompt, state, effort, plan, summarize)
                 VALUES (?1, ?2, ?3, ?4, ?5, 'queued', ?6, ?7, ?8)",
                params![
                    session,
                    chat,
                    ai.0,
                    model,
                    prompt,
                    effort.as_ref().and_then(|effort| effort.as_str()),
                    wish.plan,
                    wish.summarize
                ],
            )?;
            let turn = tx.last_insert_rowid();
            let documents = crate::documents::attach(tx, session, documents)?;
            let entry = Entry::User { ai: ai.1.into(), text: prompt.into(), pictures: ids, documents, by: by.map(Into::into) };
            Ok((turn, append(tx, session, Some(turn), &entry)?))
        })
    }

    pub fn picture(&self, session: &str, id: &str) -> Result<Option<Picture>> {
        self.read(|connection| {
            let sql = "SELECT kind, data FROM pictures WHERE session = ?1 AND id = ?2";
            let row = |row: &rusqlite::Row| Ok(Picture { kind: row.get(0)?, data: row.get(1)? });
            Ok(connection.query_row(sql, [session, id], row).optional()?)
        })
    }

    /// Ids of the pictures of the message that started the turn, and its documents.
    pub fn attached_to(&self, turn: i64) -> Result<(Vec<String>, Vec<Document>)> {
        self.read(|connection| {
            let sql = "SELECT entry FROM events WHERE turn = ?1 ORDER BY seq LIMIT 1";
            let entry: Option<String> = connection.query_row(sql, [turn], |row| row.get(0)).optional()?;
            Ok(match entry.map(|entry| serde_json::from_str(&entry)).transpose()? {
                Some(Entry::User { pictures, documents, .. }) => (pictures, documents),
                _ => Default::default(),
            })
        })
    }

    /// Marks the oldest waiting turn of the session as running, unless one already runs.
    pub fn start_next(&self, session: &str) -> Result<Option<TurnRow>> {
        self.write(|tx| {
            let row = tx
                .query_row(
                    "SELECT id, agent, model, prompt, state, effort, plan, summarize, chat FROM turns WHERE session = ?1 AND state != 'ended'
                     ORDER BY state = 'running' DESC, id LIMIT 1",
                    [session],
                    |row| {
                        let state: String = row.get(4)?;
                        let effort: Option<String> = row.get(5)?;
                        let effort = effort.and_then(|effort| serde_json::from_value(effort.into()).ok());
                        let wish = Wish { effort, plan: row.get(6)?, summarize: row.get(7)? };
                        Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, state, wish, row.get(8)?))
                    },
                )
                .optional()?;
            let Some((id, ai, model, prompt, state, wish, chat)) = row else { return Ok(None) };
            if state == "running" {
                return Ok(None);
            }
            tx.execute("UPDATE turns SET state = 'running' WHERE id = ?1", [id])?;
            Ok(Some(TurnRow { id, session: session.into(), chat, ai, model, prompt, wish }))
        })
    }

    /// Ends the turn together with its last entry, so there is never one without the other.
    pub fn end_turn(&self, session: &str, turn: i64, entry: &Entry) -> Result<()> {
        self.write(|tx| {
            if tx.execute("UPDATE turns SET state = 'ended' WHERE id = ?1 AND state != 'ended'", [turn])? == 1 {
                append(tx, session, Some(turn), entry)?;
            }
            Ok(())
        })
    }

    /// Ends all turns of the chat, or of the whole session, that have not started.
    pub fn stop_waiting(&self, session: &str, chat: Option<i64>) -> Result<Vec<TurnRow>> {
        self.write(|tx| {
            let filter = "session = ?1 AND state = 'queued' AND (?2 IS NULL OR chat = ?2)";
            let turns = end_turns(tx, filter, &[&session, &chat])?;
            for turn in &turns {
                append(tx, session, Some(turn.id), &Entry::Stopped)?;
            }
            Ok(turns)
        })
    }

    /// After a start of the hub: ends turns that were cut off and names the sessions with waiting ones.
    pub fn recover(&self) -> Result<(Vec<TurnRow>, Vec<String>)> {
        self.write(|tx| {
            let cut = end_turns(tx, "state = 'running'", &[])?;
            for turn in &cut {
                append(tx, &turn.session, Some(turn.id), &Entry::Interrupted)?;
            }
            let mut statement = tx.prepare("SELECT DISTINCT session FROM turns WHERE state = 'queued'")?;
            let waiting = statement.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?;
            Ok((cut, waiting))
        })
    }

    /// Of one chat, or of the whole session.
    pub fn events(&self, session: &str, chat: Option<i64>, after: i64, limit: u32) -> Result<Vec<Record>> {
        self.read(|connection| {
            let one = if chat.is_some() { "chat = ?4" } else { "?4 IS NULL" };
            let mut statement = connection.prepare_cached(&format!(
                "SELECT seq, turn, at, entry FROM events WHERE session = ?1 AND seq > ?2 AND NOT gone AND {one} ORDER BY seq LIMIT ?3",
            ))?;
            let rows = statement.query_map(params![session, after, limit, chat], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<_, String>(3)?))
            })?;
            rows.map(|row| {
                let (seq, turn, at, entry) = row?;
                Ok(Record { seq, turn, at, entry: serde_json::from_str(&entry)? })
            })
            .collect()
        })
    }

    /// The only user of a fresh hub. Everything belongs to somebody from the start.
    pub fn first_user(&self) -> Result<String> {
        self.write(|tx| {
            let known = tx.query_row("SELECT id FROM users ORDER BY rowid LIMIT 1", [], |row| row.get(0)).optional()?;
            if let Some(id) = known {
                return Ok(id);
            }
            let id = new_id();
            tx.execute("INSERT INTO users VALUES (?1, 'admin', ?2)", params![id, now()])?;
            tx.execute("INSERT INTO hub VALUES (?1)", [new_id()])?;
            Ok(id)
        })
    }

    pub fn has_passkeys(&self) -> Result<bool> {
        self.read(|connection| Ok(connection.query_row("SELECT EXISTS (SELECT 1 FROM passkeys)", [], |row| row.get(0))?))
    }

    /// The stored passkeys of a user.
    pub fn passkeys(&self, user: &str) -> Result<Vec<String>> {
        self.read(|connection| {
            let mut statement = connection.prepare("SELECT key FROM passkeys WHERE user = ?1")?;
            Ok(statement.query_map([user], |row| row.get(0))?.collect::<Result<_, _>>()?)
        })
    }

    pub fn add_passkey(&self, id: &str, user: &str, name: &str, key: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("INSERT INTO passkeys VALUES (?1, ?2, ?3, ?4, ?5, ?5)", params![id, user, name, key, now()])?;
            Ok(())
        })
    }

    pub fn used_passkey(&self, id: &str, key: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("UPDATE passkeys SET key = ?2, used = ?3 WHERE id = ?1", params![id, key, now()])?;
            Ok(())
        })
    }

    /// Returns its name, or nothing if it is the user's last one and stays.
    pub fn remove_passkey(&self, user: &str, id: &str) -> Result<Option<String>> {
        self.write(|tx| {
            let sql = "DELETE FROM passkeys WHERE id = ?1 AND user = ?2
                       AND (SELECT count(*) FROM passkeys WHERE user = ?2) > 1 RETURNING name";
            Ok(tx.query_row(sql, [id, user], |row| row.get(0)).optional()?)
        })
    }

    pub fn set_recovery(&self, user: &str, hashes: &[String]) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM recovery WHERE user = ?1", [user])?;
            for hash in hashes {
                tx.execute("INSERT INTO recovery VALUES (?1, ?2)", [hash, user])?;
            }
            Ok(())
        })
    }

    pub fn recovery_owner(&self, hash: &str) -> Result<Option<String>> {
        self.read(|connection| {
            let sql = "SELECT user FROM recovery WHERE hash = ?1";
            Ok(connection.query_row(sql, [hash], |row| row.get(0)).optional()?)
        })
    }

    /// Returns whether the code was still there.
    pub fn use_recovery(&self, hash: &str) -> Result<bool> {
        self.write(|tx| Ok(tx.execute("DELETE FROM recovery WHERE hash = ?1", [hash])? == 1))
    }

    pub fn add_key(&self, new: &NewKey) -> Result<()> {
        self.write(|tx| {
            if let Some(device) = new.device {
                // A device that pairs again gets a new key instead of a second one.
                tx.execute("DELETE FROM keys WHERE device = ?1", [device])?;
            }
            let proved = if new.kind == AccessKind::Browser { now() } else { 0 };
            tx.execute(
                "INSERT INTO keys VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?7, ?8, ?9)",
                params![new_id(), new.hash, new.user, kind_name(new.kind), new.name, new.address, now(), proved, new.device],
            )?;
            Ok(())
        })
    }

    /// The owner of a key. Notes that it was used, but not on every request.
    pub fn key(&self, hash: &str) -> Result<Option<Caller>> {
        let found = self.read(|connection| {
            let sql = "SELECT id, user, kind, device, seen FROM keys WHERE hash = ?1";
            let row = |row: &rusqlite::Row| {
                Ok((row.get(0)?, row.get(1)?, row.get::<_, String>(2)?, row.get(3)?, row.get::<_, i64>(4)?))
            };
            Ok(connection.query_row(sql, [hash], row).optional()?)
        })?;
        let Some((key, user, name, device, seen)) = found else { return Ok(None) };
        let caller = Caller { key, user, kind: kind(&name)?, device };
        let unused = now() - seen;
        if caller.kind == AccessKind::Browser && unused > BROWSER_LIFE.as_millis() as i64 {
            self.remove_key(&caller.user, &caller.key)?;
            return Ok(None);
        }
        if unused > 10 * 60 * 1000 {
            self.touch(&caller.key)?;
        }
        Ok(Some(caller))
    }

    pub fn touch(&self, key: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("UPDATE keys SET seen = ?2 WHERE id = ?1", params![key, now()])?;
            Ok(())
        })
    }

    pub fn has_key(&self, id: &str) -> Result<bool> {
        self.read(|connection| {
            Ok(connection.query_row("SELECT EXISTS (SELECT 1 FROM keys WHERE id = ?1)", [id], |row| row.get(0))?)
        })
    }

    /// Returns its name if there was one.
    pub fn remove_key(&self, user: &str, id: &str) -> Result<Option<String>> {
        self.write(|tx| {
            let sql = "DELETE FROM keys WHERE id = ?1 AND user = ?2 RETURNING name";
            Ok(tx.query_row(sql, [id, user], |row| row.get(0)).optional()?)
        })
    }

    pub fn prove(&self, key: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("UPDATE keys SET proved = ?2 WHERE id = ?1", params![key, now()])?;
            Ok(())
        })
    }

    pub fn proven(&self, key: &str, life: Duration) -> Result<bool> {
        self.read(|connection| {
            let sql = "SELECT EXISTS (SELECT 1 FROM keys WHERE id = ?1 AND proved > ?2)";
            Ok(connection.query_row(sql, params![key, now() - life.as_millis() as i64], |row| row.get(0))?)
        })
    }

    #[cfg(test)]
    pub fn age_proof(&self, key: &str) {
        self.write(|tx| Ok(tx.execute("UPDATE keys SET proved = 0 WHERE id = ?1", [key])?)).unwrap();
    }

    pub fn log_access(&self, user: Option<&str>, what: &str, name: &str, address: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO logins (at, user, what, name, address) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![now(), user, what, name, address],
            )?;
            tx.execute("DELETE FROM logins WHERE seq <= (SELECT max(seq) FROM logins) - 1000", [])?;
            Ok(())
        })
    }

    /// Everything about logins that the user may see. Failed ones belong to nobody and are shown to all.
    pub fn access(&self, user: &str, current: &str) -> Result<Access> {
        self.read(|connection| {
            let mut statement =
                connection.prepare("SELECT id, name, created, used FROM passkeys WHERE user = ?1 ORDER BY created")?;
            let row = |row: &rusqlite::Row| {
                Ok(PasskeyInfo { id: row.get(0)?, name: row.get(1)?, created: row.get(2)?, used: row.get(3)? })
            };
            let passkeys = statement.query_map([user], row)?.collect::<Result<_, _>>()?;
            let mut statement = connection.prepare(
                "SELECT id, kind, name, address, created, seen, device FROM keys WHERE user = ?1 ORDER BY kind, seen DESC",
            )?;
            let mut rows = statement.query([user])?;
            let mut keys = Vec::new();
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                keys.push(KeyInfo {
                    current: id == current,
                    id,
                    kind: kind(&row.get::<_, String>(1)?)?,
                    name: row.get(2)?,
                    address: row.get(3)?,
                    created: row.get(4)?,
                    seen: row.get(5)?,
                    device: row.get(6)?,
                });
            }
            let mut statement = connection.prepare(
                "SELECT at, what, name, address FROM logins WHERE user = ?1 OR user IS NULL ORDER BY seq DESC LIMIT 50",
            )?;
            let row = |row: &rusqlite::Row| {
                Ok(LoginEvent { at: row.get(0)?, what: row.get(1)?, name: row.get(2)?, address: row.get(3)? })
            };
            let events = statement.query_map([user], row)?.collect::<Result<_, _>>()?;
            let sql = "SELECT count(*) FROM recovery WHERE user = ?1";
            let recovery: i64 = connection.query_row(sql, [user], |row| row.get(0))?;
            Ok(Access { passkeys, keys, events, recovery: recovery as usize })
        })
    }

    /// `files`: an id for the project, the folder that it comes from and the files there.
    pub fn create_project(&self, user: &str, new: &NewProject, files: Option<(&str, &FolderPlace, &Snapshot)>) -> Result<String> {
        self.write(|tx| {
            let id = files.map_or_else(new_id, |(id, ..)| id.into());
            add_project(tx, user, &id, &new.name)?;
            tx.execute(
                "INSERT INTO sessions (id, project, title, created, base, planner) VALUES (?1, ?2, 'Planner', ?3, '', 1)",
                params![new_id(), id, now()],
            )?;
            change_project(tx, &id, &new.name, &new.network, new.machine)?;
            if let Some((_, folder, Snapshot { commit, head, branch, .. })) = files {
                tx.execute(
                    "INSERT INTO folders VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                    params![id, folder.device, folder.path, now(), commit, head, branch],
                )?;
            }
            Ok(id)
        })
    }

    /// The project for the user's chats that belong to no other. It is created with the first one.
    pub fn chats(&self, user: &str) -> Result<String> {
        const FIND: &str = "SELECT p.id FROM projects p JOIN members m ON m.project = p.id
             WHERE m.user = ?1 AND m.role = 'owner' AND p.chats ORDER BY p.created LIMIT 1";
        if let Some(id) = self.read(|connection| Ok(connection.query_row(FIND, [user], |row| row.get(0)).optional()?))? {
            return Ok(id);
        }
        self.write(|tx| {
            // Another request may have been faster.
            if let Some(id) = tx.query_row(FIND, [user], |row| row.get(0)).optional()? {
                return Ok(id);
            }
            let id = new_id();
            add_project(tx, user, &id, "Chats")?;
            tx.execute("UPDATE projects SET chats = 1, machine = 0 WHERE id = ?1", [&id])?;
            Ok(id)
        })
    }

    /// The projects that the user is a member of.
    pub fn projects(&self, user: &str) -> Result<Vec<ProjectInfo>> {
        self.read(|connection| {
            let mut statement = connection.prepare(
                "SELECT p.id, p.name, m.role, f.device, f.path, p.internet, p.hosts, p.local, p.machine, p.chats, nullif(p.git, ''), p.size
                 FROM projects p JOIN members m ON m.project = p.id LEFT JOIN folders f ON f.project = p.id
                 WHERE m.user = ?1 ORDER BY p.created, p.id",
            )?;
            let mut rows = statement.query([user])?;
            let mut all = Vec::new();
            while let Some(row) = rows.next()? {
                let place = (row.get::<_, Option<String>>(3)?, row.get::<_, Option<String>>(4)?);
                let folder = if let (Some(device), Some(path)) = place { Some(FolderPlace { device, path }) } else { None };
                let role = role(&row.get::<_, String>(2)?)?;
                all.push(ProjectInfo {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    role,
                    folder,
                    network: Network { internet: internet(row.get(5)?, row.get(6)?), local: row.get(7)? },
                    machine: row.get(8)?,
                    chats: row.get(9)?,
                    git: row.get(10)?,
                    size: serde_json::from_str(&row.get::<_, String>(11)?)?,
                    tools: Default::default(),
                });
            }
            Ok(all)
        })
    }

    /// Whether others than the owner are in the project.
    pub fn is_shared(&self, project: &str) -> Result<bool> {
        self.read(|connection| {
            let sql = "SELECT count(*) > 1 FROM members WHERE project = ?1";
            Ok(connection.query_row(sql, [project], |row| row.get(0))?)
        })
    }

    #[cfg(test)]
    pub fn add_member(&self, project: &str, user: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("INSERT INTO users (id, name, created) VALUES (?1, ?1, 0)", [user])?;
            tx.execute("INSERT INTO members VALUES (?1, ?2, 'viewer')", [project, user])?;
            Ok(())
        })
    }

    /// What the user may do in the project; nothing if it is not theirs or does not exist.
    pub fn role_in_project(&self, user: &str, project: &str) -> Result<Option<Role>> {
        self.role(user, "SELECT role FROM members WHERE user = ?1 AND project = ?2", project)
    }

    pub fn role_in_session(&self, user: &str, session: &str) -> Result<Option<Role>> {
        let sql = "SELECT m.role FROM members m JOIN sessions s ON s.project = m.project WHERE m.user = ?1 AND s.id = ?2";
        self.role(user, sql, session)
    }

    fn role(&self, user: &str, sql: &str, id: &str) -> Result<Option<Role>> {
        self.read(|connection| {
            let name: Option<String> = connection.query_row(sql, [user, id], |row| row.get(0)).optional()?;
            name.as_deref().map(role).transpose()
        })
    }

    /// `files`: an id for the session, the files that it starts with and the commit that its changes are compared with.
    pub fn create_session(
        &self,
        project: &str,
        title: &str,
        device: Option<&str>,
        files: Option<(&str, &Snapshot, &str)>,
    ) -> Result<String> {
        self.write(|tx| {
            let id = files.map_or_else(new_id, |(id, ..)| id.into());
            let base = files.map_or("", |(.., base)| base);
            tx.execute(
                "INSERT INTO sessions (id, project, title, created, device, base) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![id, project, title, now(), device, base],
            )?;
            if let Some((_, files, _)) = files {
                set_live(tx, &id, files)?;
            }
            Ok(id)
        })
    }

    /// The project's folder and its files as they were read last.
    pub fn folder(&self, project: &str) -> Result<Option<(FolderPlace, Snapshot)>> {
        self.read(|connection| {
            let sql = "SELECT device, path, commit_id, head, branch FROM folders WHERE project = ?1";
            let read = |row: &rusqlite::Row| {
                let place = FolderPlace { device: row.get(0)?, path: row.get(1)? };
                Ok((place, Snapshot { number: 0, commit: row.get(2)?, head: row.get(3)?, branch: row.get(4)? }))
            };
            Ok(connection.query_row(sql, [project], read).optional()?)
        })
    }

    pub fn set_folder(&self, project: &str, files: &Snapshot) -> Result<()> {
        self.write(|tx| {
            let Snapshot { commit, head, branch, .. } = files;
            tx.execute(
                "UPDATE folders SET at = ?2, commit_id = ?3, head = ?4, branch = ?5 WHERE project = ?1",
                params![project, now(), commit, head, branch],
            )?;
            Ok(())
        })
    }

    pub fn add_apply(&self, session: &str, id: &str, commit: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("INSERT INTO applies VALUES (?1, ?2, ?3, ?4, 0)", params![id, session, now(), commit])?;
            Ok(())
        })
    }

    /// Id and commit of the newest state that is in the folder.
    pub fn last_apply(&self, session: &str) -> Result<Option<(String, String)>> {
        self.read(|connection| {
            let sql = "SELECT id, commit_id FROM applies WHERE session = ?1 AND NOT undone ORDER BY rowid DESC LIMIT 1";
            Ok(connection.query_row(sql, [session], |row| Ok((row.get(0)?, row.get(1)?))).optional()?)
        })
    }

    pub fn undo_apply(&self, id: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("UPDATE applies SET undone = 1 WHERE id = ?1", [id])?;
            Ok(())
        })
    }

    pub fn change_project(&self, project: &str, name: &str, network: &Network, machine: bool, size: Size) -> Result<()> {
        self.write(|tx| {
            change_project(tx, project, name, network, machine)?;
            tx.execute("UPDATE projects SET size = ?2 WHERE id = ?1", params![project, serde_json::to_string(&size)?])?;
            Ok(())
        })
    }

    pub fn rename_session(&self, session: &str, title: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("UPDATE sessions SET title = ?2 WHERE id = ?1", [session, title])?;
            Ok(())
        })
    }

    pub fn sessions_of(&self, project: &str) -> Result<Vec<String>> {
        self.read(|connection| {
            let mut statement = connection.prepare("SELECT id FROM sessions WHERE project = ?1")?;
            Ok(statement.query_map([project], |row| row.get(0))?.collect::<Result<_, _>>()?)
        })
    }

    /// Forgets the session and remembers that its VM has to go.
    pub fn delete_session(&self, session: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT OR IGNORE INTO removals SELECT id, device FROM sessions WHERE id = ?1 AND device IS NOT NULL",
                [session],
            )?;
            crate::documents::delete(tx, session)?;
            for table in ["applies", "live", "states", "events", "turns", "pictures"] {
                tx.execute(&format!("DELETE FROM {table} WHERE session = ?1"), [session])?;
            }
            tx.execute("DELETE FROM sessions WHERE id = ?1", [session])?;
            Ok(())
        })
    }

    /// Forgets a project without sessions.
    pub fn delete_project(&self, project: &str) -> Result<()> {
        self.write(|tx| {
            for table in ["folders", "members", "connectors", "memories"] {
                tx.execute(&format!("DELETE FROM {table} WHERE project = ?1"), [project])?;
            }
            tx.execute("DELETE FROM projects WHERE id = ?1", [project])?;
            Ok(())
        })
    }

    fn read_connectors(&self, filter: &str, values: &[&dyn ToSql]) -> Result<Vec<Stored>> {
        self.read(|connection| {
            let sql = format!(
                "SELECT id, project, info, secret, user, login IS NOT NULL FROM connectors {filter} ORDER BY info ->> 'name', id"
            );
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query(values)?;
            let mut found = Vec::new();
            while let Some(row) = rows.next()? {
                let secret: Option<String> = row.get(3)?;
                let info: Connector = serde_json::from_str(&row.get::<_, String>(2)?)?;
                let (id, project, login) = (row.get(0)?, row.get(1)?, row.get(5)?);
                let connector = Connector { id, project, secret: secret.is_some(), login, ..info };
                found.push(Stored { connector, user: row.get(4)?, secret });
            }
            Ok(found)
        })
    }

    pub fn connectors(&self, user: &str) -> Result<Vec<Connector>> {
        Ok(self.read_connectors("WHERE user = ?1", &[&user])?.into_iter().map(|stored| stored.connector).collect())
    }

    pub fn connector(&self, user: &str, id: &str) -> Result<Option<Stored>> {
        Ok(self.read_connectors("WHERE user = ?1 AND id = ?2", &[&user, &id])?.pop())
    }

    /// What the agents of a session may use.
    pub fn connectors_for(&self, session: &str) -> Result<Vec<Stored>> {
        let filter = "WHERE coalesce((SELECT state FROM switches WHERE tool = connectors.id AND place = ?1),
                (SELECT w.state FROM switches w JOIN sessions s ON s.project = w.place WHERE w.tool = connectors.id AND s.id = ?1),
                info ->> 'enabled') AND EXISTS (
            SELECT 1 FROM sessions s JOIN members m ON m.project = s.project
            WHERE s.id = ?1 AND m.user = connectors.user AND m.role = 'owner'
                AND coalesce(connectors.project, s.project) = s.project)";
        self.read_connectors(filter, &[&session])
    }

    /// Nothing forgets the choice of the place.
    pub fn switch(&self, place: &str, tool: &str, on: Option<bool>) -> Result<()> {
        self.write(|tx| {
            match on {
                Some(on) => tx.execute(
                    "INSERT INTO switches VALUES (?1, ?2, ?3) ON CONFLICT (place, tool) DO UPDATE SET state = ?3",
                    params![place, tool, on],
                )?,
                None => tx.execute("DELETE FROM switches WHERE place = ?1 AND tool = ?2", [place, tool])?,
            };
            Ok(())
        })
    }

    pub fn set_enabled(&self, connector: &str, on: bool) -> Result<()> {
        self.write(|tx| {
            let sql = "UPDATE connectors SET info = json_set(info, '$.enabled', json(iif(?2, 'true', 'false'))) WHERE id = ?1";
            tx.execute(sql, params![connector, on])?;
            Ok(())
        })
    }

    /// All choices of places that the user sees: place, tool and state.
    pub fn switches(&self, user: &str) -> Result<Vec<(String, String, bool)>> {
        self.read(|connection| {
            let mut statement = connection.prepare(
                "SELECT place, tool, state FROM switches WHERE place = ?1
                    OR place IN (SELECT project FROM members WHERE user = ?1)
                    OR place IN (SELECT s.id FROM sessions s JOIN members m ON m.project = s.project WHERE m.user = ?1)",
            )?;
            let rows = statement.query_map([user], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    /// Whether agents may use `WEB` or `MEMORY` in the session, whatever the network of the project allows.
    pub fn switched_on(&self, session: &str, tool: &str) -> Result<bool> {
        self.read(|connection| {
            let sql = "SELECT coalesce(
                    (SELECT state FROM switches WHERE tool = ?2 AND place = s.id),
                    (SELECT state FROM switches WHERE tool = ?2 AND place = s.project),
                    (SELECT min(w.state) FROM switches w JOIN members m ON m.user = w.place
                        WHERE w.tool = ?2 AND m.project = s.project AND m.role = 'owner'), 1)
                FROM sessions s WHERE s.id = ?1";
            Ok(connection.query_row(sql, [session, tool], |row| row.get(0))?)
        })
    }

    /// Without `login`, an earlier login ends.
    pub fn set_connector(&self, new: &Stored) -> Result<()> {
        let info = serde_json::to_string(&new.connector)?;
        self.write(|tx| {
            tx.execute(
                "INSERT INTO connectors (id, user, project, info, secret) VALUES (?1, ?2, ?3, ?4, ?5)
                    ON CONFLICT (id) DO UPDATE SET project = ?3, info = ?4, secret = ?5, login = iif(?6, login, NULL)",
                params![new.connector.id, new.user, new.connector.project, info, new.secret, new.connector.login],
            )?;
            Ok(())
        })
    }

    pub fn login(&self, connector: &str, address: &str) -> Result<Option<String>> {
        self.read(|connection| {
            let sql = "SELECT login FROM connectors WHERE id = ?1 AND info -> 'target' ->> 'http' = ?2";
            Ok(connection.query_row(sql, [connector, address], |row| row.get(0)).optional()?.flatten())
        })
    }

    /// Replaces the login, and with it the key. Tells whether the connector still has this address.
    pub fn set_login(&self, connector: &str, address: &str, login: Option<&str>) -> Result<bool> {
        self.write(|tx| {
            let sql = "UPDATE connectors SET login = ?3, secret = iif(?3 IS NULL, secret, NULL)
                WHERE id = ?1 AND info -> 'target' ->> 'http' = ?2";
            Ok(tx.execute(sql, params![connector, address, login])? == 1)
        })
    }

    fn read_ais(&self, filter: &str, values: &[&dyn ToSql]) -> Result<Vec<StoredAi>> {
        self.read(|connection| {
            let mut statement = connection.prepare(&format!("SELECT id, info, secret FROM ais {filter} ORDER BY rowid"))?;
            let mut rows = statement.query(values)?;
            let mut found = Vec::new();
            while let Some(row) = rows.next()? {
                let settings = serde_json::from_str(&row.get::<_, String>(1)?)?;
                found.push(StoredAi { id: row.get(0)?, settings, secret: row.get(2)? });
            }
            Ok(found)
        })
    }

    /// Those that somebody has changed or added.
    pub fn ais(&self) -> Result<Vec<StoredAi>> {
        self.read_ais("", &[])
    }

    pub fn ai(&self, id: &str) -> Result<Option<StoredAi>> {
        Ok(self.read_ais("WHERE id = ?1", &[&id])?.pop())
    }

    pub fn set_ai(&self, ai: &StoredAi) -> Result<()> {
        let info = serde_json::to_string(&ai.settings)?;
        self.write(|tx| {
            let sql = "INSERT INTO ais VALUES (?1, ?2, ?3) ON CONFLICT (id) DO UPDATE SET info = ?2, secret = ?3";
            tx.execute(sql, params![ai.id, info, ai.secret])?;
            Ok(())
        })
    }

    pub fn delete_ai(&self, id: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM ais WHERE id = ?1", [id])?;
            Ok(())
        })
    }

    pub fn delete_connector(&self, user: &str, id: &str) -> Result<bool> {
        self.write(|tx| Ok(tx.execute("DELETE FROM connectors WHERE id = ?1 AND user = ?2", [id, user])? == 1))
    }

    /// Notes a command before it runs. Of each server the newest `keep` stay.
    pub fn add_server_run(&self, connector: &str, session: &str, command: &str, keep: i64) -> Result<i64> {
        self.write(|tx| {
            let sql = "INSERT INTO server_runs (connector, session, at, command) VALUES (?1, ?2, ?3, ?4)";
            tx.execute(sql, params![connector, session, now(), command])?;
            let id = tx.last_insert_rowid();
            let sql = "DELETE FROM server_runs WHERE connector = ?1 AND id <=
                (SELECT id FROM server_runs WHERE connector = ?1 ORDER BY id DESC LIMIT 1 OFFSET ?2)";
            tx.execute(sql, params![connector, keep])?;
            Ok(id)
        })
    }

    pub fn end_server_run(&self, id: i64, code: u32) -> Result<()> {
        self.write(|tx| {
            tx.execute("UPDATE server_runs SET code = ?2 WHERE id = ?1", params![id, code])?;
            Ok(())
        })
    }

    /// The newest first.
    pub fn server_runs(&self, connector: &str, limit: i64) -> Result<Vec<ServerRun>> {
        self.read(|connection| {
            let sql = "SELECT r.at, s.title, r.command, r.code FROM server_runs r LEFT JOIN sessions s ON s.id = r.session
                WHERE r.connector = ?1 ORDER BY r.id DESC LIMIT ?2";
            let mut statement = connection.prepare(sql)?;
            let run = |row: &rusqlite::Row| {
                Ok(ServerRun { at: row.get(0)?, session: row.get(1)?, command: row.get(2)?, code: row.get(3)? })
            };
            Ok(statement.query_map(params![connector, limit], run)?.collect::<rusqlite::Result<_>>()?)
        })
    }

    pub fn plugins(&self) -> Result<Vec<Stored>> {
        self.read_connectors("WHERE info ->> 'enabled' AND info -> 'target' ->> 'plugin' IS NOT NULL", &[])
    }

    pub fn plugin_value(&self, connector: &str, name: &str) -> Result<Option<serde_json::Value>> {
        self.read(|connection| {
            let sql = "SELECT value FROM plugin_values WHERE connector = ?1 AND name = ?2";
            let value: Option<String> = connection.query_row(sql, [connector, name], |row| row.get(0)).optional()?;
            Ok(value.map(|value| serde_json::from_str(&value)).transpose()?)
        })
    }

    pub fn set_plugin_value(&self, connector: &str, name: &str, value: Option<&str>, limit: i64) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM plugin_values WHERE connector = ?1 AND name = ?2", [connector, name])?;
            if let Some(value) = value {
                let sql = "SELECT count(*) FROM plugin_values WHERE connector = ?1";
                let count: i64 = tx.query_row(sql, [connector], |row| row.get(0))?;
                anyhow::ensure!(count < limit, "a plugin may keep at most {limit} values");
                tx.execute("INSERT INTO plugin_values VALUES (?1, ?2, ?3)", [connector, name, value])?;
            }
            Ok(())
        })
    }

    /// Title of a session and name of its project.
    pub fn names_of(&self, session: &str) -> Result<(String, String)> {
        self.read(|connection| {
            let sql = "SELECT s.title, p.name FROM sessions s JOIN projects p ON p.id = s.project WHERE s.id = ?1";
            Ok(connection.query_row(sql, [session], |row| Ok((row.get(0)?, row.get(1)?)))?)
        })
    }

    /// The last text that the agent wrote in a turn.
    pub fn last_answer(&self, turn: i64) -> Result<Option<String>> {
        self.read(|connection| {
            let mut statement = connection.prepare("SELECT entry FROM events WHERE turn = ?1 ORDER BY seq DESC")?;
            let mut rows = statement.query([turn])?;
            while let Some(row) = rows.next()? {
                if let Entry::Text { text } = serde_json::from_str(&row.get::<_, String>(0)?)? {
                    return Ok(Some(text));
                }
            }
            Ok(None)
        })
    }

    /// The last text that an agent wrote in the chat.
    pub fn last_text(&self, chat: i64) -> Result<Option<String>> {
        self.read(|connection| {
            let sql = "SELECT entry ->> 'text' FROM events WHERE chat = ?1 AND NOT gone
                 AND entry ->> 'type' = 'text' ORDER BY seq DESC LIMIT 1";
            Ok(connection.query_row(sql, [chat], |row| row.get(0)).optional()?)
        })
    }

    /// The steps that an AI named last in the chat of the turn.
    pub fn steps(&self, turn: i64) -> Result<Option<Vec<String>>> {
        self.read(|connection| {
            let sql = "SELECT entry FROM events WHERE chat = (SELECT chat FROM turns WHERE id = ?1) AND NOT gone
                 AND entry ->> 'type' = 'steps' ORDER BY seq DESC LIMIT 1";
            let entry: Option<String> = connection.query_row(sql, [turn], |row| row.get(0)).optional()?;
            Ok(match entry.map(|entry| serde_json::from_str(&entry)).transpose()? {
                Some(Entry::Steps { steps, .. }) => Some(steps),
                _ => None,
            })
        })
    }

    /// Whether an AI has asked something and nobody has written since.
    pub fn has_question(&self, chat: i64) -> Result<bool> {
        self.read(|connection| {
            let sql = "SELECT coalesce((SELECT entry ->> 'type' FROM events WHERE chat = ?1 AND NOT gone
                 AND entry ->> 'type' IN ('user', 'question') AND entry ->> 'by' IS NOT 'summary' ORDER BY seq DESC LIMIT 1) = 'question', 0)";
            Ok(connection.query_row(sql, [chat], |row| row.get(0))?)
        })
    }

    /// Whether a turn runs or waits.
    pub fn is_busy(&self, session: &str) -> Result<bool> {
        self.read(|connection| {
            let sql = "SELECT EXISTS (SELECT 1 FROM turns WHERE session = ?1 AND state != 'ended')";
            Ok(connection.query_row(sql, [session], |row| row.get(0))?)
        })
    }

    pub fn removals(&self, device: &str) -> Result<Vec<String>> {
        self.read(|connection| {
            let mut statement = connection.prepare("SELECT session FROM removals WHERE device = ?1")?;
            Ok(statement.query_map([device], |row| row.get(0))?.collect::<Result<_, _>>()?)
        })
    }

    pub fn removed(&self, device: &str, session: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM removals WHERE device = ?1 AND session = ?2", [device, session])?;
            Ok(())
        })
    }

    /// Tokens in the user's projects since a time.
    pub fn usage(&self, user: &str, since: i64) -> Result<Vec<UsageRow>> {
        self.read(|connection| {
            let mut statement = connection.prepare(
                "SELECT s.project, coalesce(a.info ->> 'name', ''), t.agent, count(*), sum(e.entry ->> '$.usage.input'), sum(e.entry ->> '$.usage.output')
                 FROM events e JOIN turns t ON t.id = e.turn JOIN sessions s ON s.id = e.session
                 JOIN members m ON m.project = s.project LEFT JOIN ais a ON a.id = t.agent
                 WHERE m.user = ?1 AND e.at >= ?2 AND e.entry ->> 'type' = 'done'
                 GROUP BY s.project, t.agent ORDER BY 5 DESC",
            )?;
            let mut rows = statement.query(params![user, since])?;
            let mut all = Vec::new();
            while let Some(row) = rows.next()? {
                let count = |ix| row.get::<_, i64>(ix).map(i64::unsigned_abs);
                let usage = Usage { input: count(4)?, output: count(5)? };
                let (name, id): (String, String) = (row.get(1)?, row.get(2)?);
                let ai = match id.as_str() {
                    CLAUDE => "Claude".into(),
                    CODEX => "Codex".into(),
                    _ => name,
                };
                all.push(UsageRow { project: row.get(0)?, ai, turns: count(3)?, usage });
            }
            Ok(all)
        })
    }

    /// What VMs of the session reach.
    pub fn network(&self, session: &str) -> Result<Network> {
        self.read(|connection| {
            let sql = "SELECT p.internet, p.hosts, p.local, s.network
                FROM projects p JOIN sessions s ON s.project = p.id WHERE s.id = ?1";
            let read = |row: &rusqlite::Row| {
                let network = Network { internet: internet(row.get(0)?, row.get(1)?), local: row.get(2)? };
                Ok((network, row.get::<_, Option<String>>(3)?))
            };
            let (network, own) = connection.query_row(sql, [session], read)?;
            Ok(own.map(|own| serde_json::from_str(&own)).transpose()?.unwrap_or(network))
        })
    }

    /// The size of the session's VM. What it does not have of its own comes from the project.
    pub fn size(&self, session: &str) -> Result<Size> {
        self.read(|connection| {
            let sql = "SELECT s.size, p.size FROM projects p JOIN sessions s ON s.project = p.id WHERE s.id = ?1";
            let row = |row: &Row| Ok((row.get::<_, Option<String>>(0)?, row.get::<_, String>(1)?));
            let (own, project) = connection.query_row(sql, [session], row)?;
            let own: Size = own.map(|own| serde_json::from_str(&own)).transpose()?.unwrap_or_default();
            Ok(own.or(serde_json::from_str(&project)?))
        })
    }

    pub fn copy_vm(&self, from: &str, to: &str) -> Result<()> {
        self.write(|tx| copy_vm(tx, from, to))
    }

    /// Without its own, the VM follows the project.
    pub fn change_vm(&self, session: &str, network: Option<&Network>, size: Option<Size>) -> Result<()> {
        let network = network.map(serde_json::to_string).transpose()?;
        let size = size.map(|size| serde_json::to_string(&size)).transpose()?;
        self.write(|tx| {
            tx.execute("UPDATE sessions SET network = ?2, size = ?3 WHERE id = ?1", params![session, network, size])?;
            Ok(())
        })
    }

    /// Whether the session has files and a VM.
    pub fn has_machine(&self, session: &str) -> Result<bool> {
        self.read(|connection| {
            let sql = "SELECT p.machine AND NOT s.planner FROM projects p JOIN sessions s ON s.project = p.id WHERE s.id = ?1";
            Ok(connection.query_row(sql, [session], |row| row.get(0))?)
        })
    }

    pub fn project_of(&self, session: &str) -> Result<String> {
        self.read(|connection| {
            Ok(connection.query_row("SELECT project FROM sessions WHERE id = ?1", [session], |row| row.get(0))?)
        })
    }

    /// All sessions in projects of the user.
    pub fn sessions(&self, user: &str) -> Result<Vec<SessionInfo>> {
        self.read(|connection| {
            let mut statement = connection.prepare(
                "SELECT s.id, s.project, s.title,
                    (SELECT name FROM devices WHERE id = s.device),
                    (SELECT count(*) FROM turns WHERE session = s.id AND state = 'queued'),
                    EXISTS (SELECT 1 FROM turns WHERE session = s.id AND state = 'running'),
                    (SELECT count(*) FROM turns WHERE session = s.id),
                    (SELECT max(number) FROM states WHERE session = s.id),
                    EXISTS (SELECT 1 FROM applies WHERE session = s.id AND NOT undone),
                    coalesce((SELECT entry ->> 'type' FROM events WHERE session = s.id AND NOT gone
                        AND entry ->> 'type' IN ('done', 'failed', 'stopped', 'interrupted') ORDER BY seq DESC LIMIT 1)
                        IN ('failed', 'interrupted'), 0), s.device, s.planner, s.archived,
                    coalesce((SELECT entry ->> 'type' FROM events WHERE session = s.id AND NOT gone
                        AND entry ->> 'type' IN ('user', 'question') ORDER BY seq DESC LIMIT 1) = 'question', 0),
                    coalesce((SELECT at FROM events WHERE session = s.id AND entry ->> 'type' = 'user'
                        ORDER BY seq DESC LIMIT 1), s.created),
                    EXISTS (SELECT 1 FROM states WHERE session = s.id AND (turn IS NOT NULL OR number > 1) AND at > max(
                        coalesce((SELECT max(at) FROM pushes WHERE session = s.id), 0),
                        coalesce((SELECT max(at) FROM applies WHERE session = s.id AND NOT undone), 0))), s.network, s.size
                 FROM sessions s JOIN members m ON m.project = s.project
                 WHERE m.user = ?1 ORDER BY s.created, s.id",
            )?;
            let mut rows = statement.query([user])?;
            let mut all = Vec::new();
            while let Some(row) = rows.next()? {
                let (network, size): (Option<String>, Option<String>) = (row.get(16)?, row.get(17)?);
                all.push(SessionInfo {
                    id: row.get(0)?,
                    project: row.get(1)?,
                    title: row.get(2)?,
                    device: row.get(3)?,
                    waiting: row.get(4)?,
                    working: row.get(5)?,
                    turns: row.get(6)?,
                    saved: row.get(7)?,
                    applied: row.get(8)?,
                    failed: row.get(9)?,
                    device_id: row.get(10)?,
                    planner: row.get(11)?,
                    archived: row.get(12)?,
                    asks: row.get(13)?,
                    runs: false,
                    at: row.get(14)?,
                    unpublished: row.get(15)?,
                    tools: Default::default(),
                    network: network.map(|network| serde_json::from_str(&network)).transpose()?,
                    size: size.map(|size| serde_json::from_str(&size)).transpose()?,
                });
            }
            Ok(all)
        })
    }

    pub fn thread(&self, chat: i64, ai: &str) -> Result<Option<String>> {
        self.read(|connection| {
            let mut statement = connection.prepare_cached("SELECT thread FROM threads WHERE chat = ?1 AND agent = ?2")?;
            Ok(statement.query_row(params![chat, ai], |row| row.get(0)).optional()?)
        })
    }

    pub fn set_thread(&self, chat: i64, ai: &str, thread: Option<&str>) -> Result<()> {
        self.write(|tx| {
            match thread {
                Some(thread) => tx.execute(
                    "INSERT INTO threads (chat, agent, thread) VALUES (?1, ?2, ?3)
                     ON CONFLICT DO UPDATE SET thread = excluded.thread",
                    params![chat, ai, thread],
                )?,
                None => tx.execute("DELETE FROM threads WHERE chat = ?1 AND agent = ?2", params![chat, ai])?,
            };
            Ok(())
        })
    }

    /// Remembers that the agent's own chat contains everything up to this turn.
    pub fn set_seen(&self, turn: &TurnRow) -> Result<()> {
        self.write(|tx| {
            let values = params![turn.chat, turn.ai, turn.id];
            tx.execute("UPDATE threads SET seen = ?3 WHERE chat = ?1 AND agent = ?2", values)?;
            Ok(())
        })
    }

    /// What happened in the chat before this turn that the agent's own chat does not contain.
    pub fn missed(&self, turn: &TurnRow) -> Result<Vec<Entry>> {
        self.read(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT entry FROM events WHERE chat = ?1 AND turn < ?3 AND NOT gone
                     AND turn > coalesce((SELECT seen FROM threads WHERE chat = ?1 AND agent = ?2), 0)
                 ORDER BY turn, seq",
            )?;
            let rows = statement.query_map(params![turn.chat, turn.ai, turn.id], |row| row.get::<_, String>(0))?;
            rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
        })
    }

    pub fn last_snapshot(&self, session: &str) -> Result<Option<Snapshot>> {
        let sql = "SELECT number, commit_id, head, branch FROM states WHERE session = ?1 ORDER BY number DESC LIMIT 1";
        self.snapshot(sql, params![session])
    }

    pub fn numbered_snapshot(&self, session: &str, number: i64) -> Result<Option<Snapshot>> {
        let sql = "SELECT number, commit_id, head, branch FROM states WHERE session = ?1 AND number = ?2";
        self.snapshot(sql, params![session, number])
    }

    fn snapshot(&self, sql: &str, values: &[&dyn ToSql]) -> Result<Option<Snapshot>> {
        self.read(|connection| {
            let snapshot = connection.query_row(sql, values, |row| {
                Ok(Snapshot { number: row.get(0)?, commit: row.get(1)?, head: row.get(2)?, branch: row.get(3)? })
            });
            Ok(snapshot.optional()?)
        })
    }

    pub fn base(&self, session: &str) -> Result<String> {
        self.read(|connection| Ok(connection.query_row("SELECT base FROM sessions WHERE id = ?1", [session], |row| row.get(0))?))
    }

    pub fn add_snapshot(
        &self,
        session: &str,
        turn: Option<i64>,
        new: &Snapshot,
        files: usize,
        total: maisbot_api::Total,
    ) -> Result<()> {
        self.write(|tx| {
            let values = params![session, new.number, turn, now(), new.commit, new.head, new.branch];
            tx.execute("INSERT INTO states VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)", values)?;
            append(tx, session, turn, &Entry::Saved { number: new.number, files, total: Some(total) })?;
            Ok(())
        })
    }

    /// The newest files that the hub has. The number is not set.
    pub fn live(&self, session: &str) -> Result<Option<Snapshot>> {
        self.read(|connection| {
            let sql = "SELECT commit_id, head, branch FROM live WHERE session = ?1";
            let live = connection.query_row(sql, [session], |row| {
                Ok(Snapshot { number: 0, commit: row.get(0)?, head: row.get(1)?, branch: row.get(2)? })
            });
            Ok(live.optional()?)
        })
    }

    pub fn set_live(&self, session: &str, new: &Snapshot) -> Result<()> {
        self.write(|tx| set_live(tx, session, new))
    }

    pub fn services(&self, session: &str) -> Result<Vec<Known>> {
        self.read(|connection| {
            let mut statement = connection
                .prepare_cached("SELECT name, folder, command, wanted FROM services WHERE session = ?1 ORDER BY name")?;
            let known =
                |row: &Row| Ok(Known { name: row.get(0)?, folder: row.get(1)?, command: row.get(2)?, wanted: row.get(3)? });
            Ok(statement.query_map([session], known)?.collect::<Result<_, _>>()?)
        })
    }

    pub fn set_service(&self, session: &str, new: &Known) -> Result<()> {
        self.write(|tx| {
            let values = params![session, new.name, new.folder, new.command, new.wanted];
            tx.execute(
                "INSERT OR REPLACE INTO services (session, name, folder, command, wanted) VALUES (?1, ?2, ?3, ?4, ?5)",
                values,
            )?;
            Ok(())
        })
    }

    pub fn end_service(&self, session: &str, name: &str, forget: bool) -> Result<()> {
        let sql = if forget {
            "DELETE FROM services WHERE session = ?1 AND name = ?2"
        } else {
            "UPDATE services SET wanted = 0 WHERE session = ?1 AND name = ?2"
        };
        self.write(|tx| Ok(tx.execute(sql, [session, name]).map(drop)?))
    }

    /// Sessions on this device whose services should run, the newest first.
    pub fn with_services(&self, device: &str) -> Result<Vec<String>> {
        self.read(|connection| {
            let sql = "SELECT id FROM sessions WHERE device = ?1 AND NOT archived AND NOT stopped \
                       AND id IN (SELECT session FROM services WHERE wanted) ORDER BY created DESC";
            let mut statement = connection.prepare_cached(sql)?;
            Ok(statement.query_map([device], |row| row.get(0))?.collect::<Result<_, _>>()?)
        })
    }

    /// Remembers a connected device under its current name. A device never changes its owner this way.
    pub fn see_device(&self, id: &str, owner: &str, name: &str) -> Result<()> {
        self.write(|tx| {
            let changed = tx.execute(
                "INSERT INTO devices VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (id) DO UPDATE SET name = ?3, seen = ?4 WHERE owner = ?2",
                params![id, owner, name, now()],
            )?;
            if changed == 0 {
                bail!("this device belongs to another user");
            }
            Ok(())
        })
    }

    /// Id and name of the user's devices.
    pub fn devices(&self, user: &str) -> Result<Vec<(String, String)>> {
        self.read(|connection| {
            let mut statement = connection.prepare_cached("SELECT id, name FROM devices WHERE owner = ?1 ORDER BY name, id")?;
            Ok(statement.query_map([user], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?)
        })
    }

    pub fn owns_device(&self, user: &str, device: &str) -> Result<bool> {
        self.read(|connection| {
            let sql = "SELECT EXISTS (SELECT 1 FROM devices WHERE id = ?1 AND owner = ?2)";
            Ok(connection.query_row(sql, [device, user], |row| row.get(0))?)
        })
    }

    pub fn has_device_key(&self, device: &str) -> Result<bool> {
        self.read(|connection| {
            Ok(connection.query_row("SELECT EXISTS (SELECT 1 FROM keys WHERE device = ?1)", [device], |row| row.get(0))?)
        })
    }

    /// Names of the projects that come from folders of the device.
    pub fn folder_projects(&self, device: &str) -> Result<Vec<String>> {
        self.read(|connection| {
            let sql = "SELECT p.name FROM folders f JOIN projects p ON p.id = f.project WHERE f.device = ?1 ORDER BY p.name";
            Ok(connection.prepare(sql)?.query_map([device], |row| row.get(0))?.collect::<Result<_, _>>()?)
        })
    }

    /// Returns its name. Sessions that had their VM there get another device when they need one.
    pub fn forget_device(&self, device: &str) -> Result<String> {
        self.write(|tx| {
            tx.execute("UPDATE sessions SET device = NULL WHERE device = ?1", [device])?;
            tx.execute("DELETE FROM removals WHERE device = ?1", [device])?;
            Ok(tx.query_row("DELETE FROM devices WHERE id = ?1 RETURNING name", [device], |row| row.get(0))?)
        })
    }

    /// Id and name of the device that holds the session's VM.
    pub fn device_of(&self, session: &str) -> Result<Option<(String, String)>> {
        self.read(|connection| {
            let mut statement = connection
                .prepare_cached("SELECT d.id, d.name FROM sessions s JOIN devices d ON d.id = s.device WHERE s.id = ?1")?;
            Ok(statement.query_row([session], |row| Ok((row.get(0)?, row.get(1)?))).optional()?)
        })
    }

    /// Gives the session to another device, or to none for now. The VM on the old one is to be removed.
    pub fn move_session(&self, session: &str, device: Option<&str>) -> Result<()> {
        self.write(|tx| {
            let sql = "INSERT OR IGNORE INTO removals SELECT id, device FROM sessions WHERE id = ?1 AND device IS NOT NULL";
            tx.execute(sql, [session])?;
            tx.execute("UPDATE sessions SET device = ?2 WHERE id = ?1", params![session, device])?;
            Ok(())
        })
    }

    /// Gives the session to the device with the fewest sessions. An earlier choice stays. Returns whether
    /// the session has a device now; only devices of the project's members are considered.
    pub fn assign_device(&self, session: &str, devices: &[String]) -> Result<bool> {
        self.write(|tx| {
            let mut best: Option<(i64, &String)> = None;
            for device in devices {
                let allowed: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM devices d JOIN members m ON m.user = d.owner JOIN sessions s ON s.project = m.project
                     WHERE d.id = ?1 AND s.id = ?2 AND m.role != 'viewer'
                     AND NOT EXISTS (SELECT 1 FROM removals WHERE session = s.id AND device = d.id))",
                    [device.as_str(), session],
                    |row| row.get(0),
                )?;
                if !allowed {
                    continue;
                }
                let count = tx.query_row("SELECT count(*) FROM sessions WHERE device = ?1", [device], |row| row.get(0))?;
                if best.is_none_or(|(fewest, _)| count < fewest) {
                    best = Some((count, device));
                }
            }
            if let Some((_, device)) = best {
                tx.execute("UPDATE sessions SET device = ?2 WHERE id = ?1 AND device IS NULL", [session, device])?;
            }
            Ok(tx.query_row("SELECT device IS NOT NULL FROM sessions WHERE id = ?1", [session], |row| row.get(0))?)
        })
    }
}

#[cfg(test)]
mod tests {
    use maisbot_protocol::WEB;

    use super::*;

    /// A database with a user and sessions of the given names.
    fn fill(db: Db, sessions: &[&str]) -> (Db, String, String) {
        let user = db.first_user().unwrap();
        let project = db.create_project(&user, &NewProject::named("p"), None).unwrap();
        for id in sessions {
            db.write(|tx| {
                tx.execute(
                    "INSERT INTO sessions (id, project, title, created, base) VALUES (?1, ?2, ?1, 0, '')",
                    [*id, &project],
                )?;
                Ok(())
            })
            .unwrap();
        }
        (db, user, project)
    }

    #[test]
    fn projects_keep_their_network() {
        let db = Db::memory();
        let user = db.first_user().unwrap();
        let project = db.create_project(&user, &NewProject::named("a"), None).unwrap();
        let session = db.create_session(&project, "s", None, None).unwrap();
        let known = || db.projects(&user).unwrap().remove(0);
        assert_eq!((known().network, known().machine), (Network::default(), true));
        for (internet, local) in [
            (Internet::only("a.example *.b.example"), true),
            (Internet::None, false),
            (Internet::None, true),
            (Internet::All, false),
        ] {
            let network = Network { internet, local };
            let size = Size { cpus: local.then_some(3), ..Default::default() };
            db.change_project(&project, "a", &network, local, size).unwrap();
            assert_eq!((known().size, db.size(&session).unwrap()), (size, size));
            assert_eq!((known().network, known().machine), (network.clone(), local));
            assert_eq!((db.network(&session).unwrap(), db.has_machine(&session).unwrap()), (network, local));
        }
        // What the VM has of its own counts more, and only for itself.
        let other = db.create_session(&project, "o", None, None).unwrap();
        let (network, size) = (Network { internet: Internet::None, local: true }, Size { disk: Some(50), ..Default::default() });
        db.change_vm(&session, Some(&network), Some(size)).unwrap();
        assert_eq!((db.network(&session).unwrap(), db.size(&session).unwrap()), (network.clone(), size));
        assert_eq!((db.network(&other).unwrap(), db.size(&other).unwrap()), Default::default());
        let info = db.sessions(&user).unwrap().into_iter().find(|info| info.id == session).unwrap();
        assert_eq!((info.network, info.size), (Some(network), Some(size)));
        db.copy_vm(&session, &other).unwrap();
        assert_eq!((db.network(&other).unwrap(), db.size(&other).unwrap()), (db.network(&session).unwrap(), size));
        let project_size = Size { cpus: Some(2), disk: Some(30), ..Default::default() };
        db.change_project(&project, "a", &Network::default(), true, project_size).unwrap();
        assert_eq!(db.size(&session).unwrap(), Size { cpus: Some(2), disk: Some(50), memory: None }, "each value by itself");
        db.change_project(&project, "a", &Network::default(), true, Size::default()).unwrap();
        db.change_vm(&session, None, None).unwrap();
        assert_eq!((db.network(&session).unwrap(), db.size(&session).unwrap()), Default::default());
    }

    #[test]
    fn turns_run_one_after_the_other() {
        let (db, ..) = fill(Db::memory(), &["a"]);
        let (first, _) = db.queue_turn("a", None, ("claude", "Claude"), None, "one", &[], &[], None, Wish::default()).unwrap();
        let (second, _) =
            db.queue_turn("a", None, ("codex", "Codex"), Some("m"), "two", &[], &[], None, Wish::default()).unwrap();
        assert_eq!(db.start_next("a").unwrap().unwrap().id, first);
        assert!(db.start_next("a").unwrap().is_none());
        db.end_turn("a", first, &Entry::Done { usage: Usage::default(), context: None }).unwrap();
        let next = db.start_next("a").unwrap().unwrap();
        assert_eq!((next.id, next.ai.as_str(), next.model.as_deref()), (second, "codex", Some("m")));
    }

    #[test]
    fn an_ai_gets_only_what_it_missed() {
        let (db, ..) = fill(Db::memory(), &["a", "b"]);
        // Runs a turn and returns the messages and answers that its AI missed.
        let run = |ai: &str, prompt: &str, answers: bool| {
            db.queue_turn("a", None, (ai, ai), None, prompt, &[], &[], None, Wish::default()).unwrap();
            let turn = db.start_next("a").unwrap().unwrap();
            let missed = db.missed(&turn).unwrap().into_iter().filter_map(|entry| match entry {
                Entry::User { text, .. } | Entry::Text { text } => Some(text),
                _ => None,
            });
            let missed = missed.collect::<Vec<_>>().join(" ");
            db.set_thread(turn.chat, ai, Some(ai)).unwrap();
            if answers {
                db.append("a", Some(turn.id), &Entry::Text { text: prompt.to_uppercase() }).unwrap();
                db.set_seen(&turn).unwrap();
            }
            db.end_turn("a", turn.id, &Entry::Done { usage: Usage::default(), context: None }).unwrap();
            missed
        };
        assert_eq!(run("claude", "one", true), "");
        assert_eq!(run("claude", "two", true), "");
        assert_eq!(run("codex", "three", false), "one ONE two TWO");
        // It never answered, so nobody knows whether it got that.
        assert_eq!(run("codex", "four", true), "one ONE two TWO three");
        assert_eq!(run("codex", "five", true), "");
        assert_eq!(run("claude", "six", true), "three four FOUR five FIVE");
        // Its own chat is lost.
        db.set_thread(db.last_chat("a").unwrap(), "claude", None).unwrap();
        assert!(run("claude", "seven", true).starts_with("one ONE two"));
    }

    #[test]
    fn a_restart_keeps_answers_and_waiting_messages() {
        let folder = std::env::temp_dir().join(format!("maisbot-db-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let answer = Entry::Text { text: "done with ünicode".into() };
        let (turn, seq) = {
            let (db, ..) = fill(Db::open(&folder).unwrap(), &["a"]);
            let ids = db.queue_turn("a", None, ("claude", "Claude"), None, "one", &[], &[], None, Wish::default()).unwrap();
            db.start_next("a").unwrap();
            db.append("a", Some(ids.0), &answer).unwrap();
            db.queue_turn("a", None, ("claude", "Claude"), None, "two", &[], &[], None, Wish::default()).unwrap();
            ids
        };
        let db = Db::open(&folder).unwrap();
        let (cut, waiting) = db.recover().unwrap();
        assert_eq!((cut.len(), waiting), (1, vec!["a".to_owned()]));
        let entries: Vec<_> = db.events("a", None, seq, 10).unwrap().into_iter().map(|r| r.entry).collect();
        assert_eq!(
            entries,
            [
                answer,
                Entry::User { ai: "Claude".into(), text: "two".into(), pictures: Vec::new(), documents: Vec::new(), by: None },
                Entry::Interrupted
            ]
        );
        assert_eq!(db.start_next("a").unwrap().unwrap().prompt, "two");
        // A late end of the old turn changes nothing.
        db.end_turn("a", turn, &Entry::Stopped).unwrap();
        assert_eq!(db.events("a", None, 0, 10).unwrap().len(), 4);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn stopping_ends_waiting_turns_only() {
        let (db, user, _) = fill(Db::memory(), &["a"]);
        db.queue_turn("a", None, ("claude", "Claude"), None, "one", &[], &[], None, Wish::default()).unwrap();
        db.start_next("a").unwrap();
        db.queue_turn("a", None, ("claude", "Claude"), None, "two", &[], &[], None, Wish::default()).unwrap();
        assert_eq!(db.stop_waiting("a", None).unwrap().len(), 1);
        let info = &db.sessions(&user).unwrap()[0];
        assert_eq!((info.waiting, info.working, info.turns), (0, true, 2));
    }

    #[test]
    fn sessions_spread_over_devices_and_stay_there() {
        let (db, user, _) = fill(Db::memory(), &["a", "b", "c", "d"]);
        let devices = ["d1".to_owned(), "d2".to_owned()];
        for id in &devices {
            db.see_device(id, &user, "same name").unwrap();
        }
        for session in ["a", "b", "c", "d"] {
            assert!(db.assign_device(session, &devices).unwrap());
        }
        let of = |session| db.device_of(session).unwrap().unwrap().0;
        assert_eq!([of("a"), of("b"), of("c"), of("d")], ["d1", "d2", "d1", "d2"]);
        db.assign_device("a", &devices[1..]).unwrap();
        assert_eq!(of("a"), "d1");
    }

    #[test]
    fn users_only_see_and_use_what_is_theirs() {
        let (db, user, project) = fill(Db::memory(), &["a"]);
        db.write(|tx| Ok(tx.execute("INSERT INTO users VALUES ('other', 'other', 1)", [])?)).unwrap();
        assert_eq!(db.role_in_session(&user, "a").unwrap(), Some(Role::Owner));
        assert_eq!(db.role_in_session("other", "a").unwrap(), None);
        assert_eq!(db.role_in_project("other", &project).unwrap(), None);
        assert!(db.projects("other").unwrap().is_empty() && db.sessions("other").unwrap().is_empty());
        // Nobody else's device gets the session, and no device changes its owner.
        db.see_device("d", "other", "x").unwrap();
        assert!(!db.assign_device("a", &["d".into()]).unwrap());
        assert!(db.see_device("d", &user, "x").is_err());
        // The clock may have been wrong; the first one stays the first.
        assert_eq!(db.first_user().unwrap(), user);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_deleted_session_leaves_only_its_vm_to_remove() {
        let db = Db::memory();
        let user = db.first_user().unwrap();
        db.see_device("d", &user, "alpha").unwrap();
        let project = db.create_project(&user, &NewProject::named("p"), None).unwrap();
        let session = db.create_session(&project, "s", Some("d"), None).unwrap();
        let (turn, _) = db.queue_turn(&session, None, ("codex", "Codex"), None, "hi", &[], &[], None, Wish::default()).unwrap();
        db.start_next(&session).unwrap();
        db.add_snapshot(&session, Some(turn), &Snapshot::default(), 1, maisbot_api::Total::default()).unwrap();
        db.end_turn(&session, turn, &Entry::Done { usage: Usage { input: 5, output: 2 }, context: None }).unwrap();
        assert_eq!(db.usage(&user, 0).unwrap()[0].usage, Usage { input: 5, output: 2 });
        assert!(db.usage(&user, i64::MAX).unwrap().is_empty() && db.usage("other", 0).unwrap().is_empty());
        db.delete_session(&session).unwrap();
        db.delete_session(&db.planner_of(&project).unwrap().unwrap()).unwrap();
        db.delete_project(&project).unwrap();
        assert!(db.sessions(&user).unwrap().is_empty() && db.projects(&user).unwrap().is_empty());
        assert_eq!(db.removals("d").unwrap(), std::slice::from_ref(&session));
        db.removed("d", &session).unwrap();
        assert!(db.removals("d").unwrap().is_empty());
    }

    #[test]
    fn a_moved_session_leaves_a_vm_on_each_old_device() {
        let (db, user, _) = fill(Db::memory(), &["a"]);
        for device in ["d", "e", "f"] {
            db.see_device(device, &user, device).unwrap();
            db.move_session("a", Some(device)).unwrap();
        }
        assert_eq!(db.device_of("a").unwrap().unwrap().0, "f");
        db.delete_session("a").unwrap();
        assert!(["d", "e", "f"].iter().all(|device| db.removals(device).unwrap() == ["a"]));
    }

    #[test]
    fn a_session_decides_before_its_project() {
        let (db, user, project) = fill(Db::memory(), &["a", "b"]);
        let connector = Connector {
            id: "c".into(),
            name: "c".into(),
            project: None,
            target: maisbot_protocol::ConnectorTarget::Hub,
            ask: maisbot_protocol::AskWhen::Never,
            enabled: true,
            secret: false,
            login: false,
        };
        db.set_connector(&Stored { connector, user: user.clone(), secret: None }).unwrap();
        let state = |session: &str| (db.switched_on(session, WEB).unwrap(), db.connectors_for(session).unwrap().len());
        assert_eq!(state("a"), (true, 1));
        db.switch(&user, WEB, Some(false)).unwrap();
        db.set_enabled("c", false).unwrap();
        assert_eq!(state("a"), (false, 0));
        for tool in [WEB, "c"] {
            db.switch(&project, tool, Some(true)).unwrap();
            db.switch("a", tool, Some(false)).unwrap();
        }
        assert_eq!((state("a"), state("b")), ((false, 0), (true, 1)));
        assert!(db.switches("other").unwrap().is_empty());
        db.switch("a", "c", None).unwrap();
        assert_eq!(state("a"), (false, 1));
        db.delete_session("a").unwrap();
        db.delete_connector(&user, "c").unwrap();
        // Of the user and of the project, both about the web.
        assert_eq!(db.switches(&user).unwrap().len(), 2);
    }

    #[test]
    fn wanted_services_come_back_with_their_device() {
        let (db, user, _) = fill(Db::memory(), &["a"]);
        db.see_device("d", &user, "d").unwrap();
        db.assign_device("a", &["d".into()]).unwrap();
        let web = Known { name: "Web".into(), folder: "/".into(), command: "serve".into(), wanted: true };
        db.set_service("a", &web).unwrap();
        assert_eq!((db.with_services("d").unwrap(), db.services("a").unwrap()), (vec!["a".to_owned()], vec![web]));
        db.set_stopped("a", true).unwrap();
        assert!(db.with_services("d").unwrap().is_empty() && db.services("a").unwrap()[0].wanted);
        db.set_stopped("a", false).unwrap();
        db.end_service("a", "Web", false).unwrap();
        assert!(db.with_services("d").unwrap().is_empty() && !db.services("a").unwrap()[0].wanted);
        db.end_service("a", "Web", true).unwrap();
        assert!(db.services("a").unwrap().is_empty());
    }

    #[test]
    fn chats_without_a_project_share_one() {
        let (db, user, project) = fill(Db::memory(), &["a"]);
        let chats = db.chats(&user).unwrap();
        assert!(chats != project && db.chats(&user).unwrap() == chats);
        let known = db.projects(&user).unwrap();
        let flags = |id: &str| known.iter().find(|known| known.id == id).map(|known| (known.chats, known.machine));
        assert_eq!((flags(&chats), flags(&project)), (Some((true, false)), Some((false, true))));
        assert!(!db.has_machine(&db.create_session(&chats, "s", None, None).unwrap()).unwrap());
    }
}
