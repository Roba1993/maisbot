//! Everything the hub must not forget. The history is only ever appended to.
use std::{
    path::Path,
    sync::Mutex,
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Result, bail};
use robos_protocol::{Agent, Entry, Record, SessionInfo};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use tokio::sync::watch;

const SCHEMA: &str = "
CREATE TABLE devices (
    id TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    seen INTEGER NOT NULL
) STRICT;
CREATE TABLE sessions (
    id TEXT PRIMARY KEY,
    created INTEGER NOT NULL,
    device TEXT REFERENCES devices
) STRICT;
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
    PRIMARY KEY (session, number)
) STRICT;
";

pub struct Db {
    connection: Mutex<Connection>,
    /// Number of the newest event, for clients that follow a session.
    pub latest: watch::Sender<i64>,
}

#[derive(Debug, Clone)]
pub struct TurnRow {
    pub id: i64,
    pub session: String,
    pub agent: Agent,
    pub model: Option<String>,
    pub prompt: String,
}

/// A recorded state of the files. The files themselves are in the VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileState {
    pub number: i64,
    pub commit: String,
}

fn agent_name(agent: Agent) -> &'static str {
    match agent {
        Agent::Claude => "claude",
        Agent::Codex => "codex",
    }
}

fn agent(name: &str) -> Result<Agent> {
    Ok(match name {
        "claude" => Agent::Claude,
        "codex" => Agent::Codex,
        _ => bail!("unknown agent in the database"),
    })
}

fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

fn append(tx: &Transaction, session: &str, turn: Option<i64>, entry: &Entry) -> Result<i64> {
    let entry = serde_json::to_string(entry)?;
    tx.prepare_cached("INSERT INTO events (session, turn, at, entry) VALUES (?1, ?2, ?3, ?4)")?.execute(params![
        session,
        turn,
        now(),
        entry
    ])?;
    Ok(tx.last_insert_rowid())
}

fn create_session(tx: &Transaction, session: &str) -> Result<()> {
    tx.execute("INSERT INTO sessions (id, created) VALUES (?1, ?2) ON CONFLICT DO NOTHING", params![session, now()])?;
    Ok(())
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        Self::prepare(Connection::open(path)?)
    }

    fn prepare(mut connection: Connection) -> Result<Self> {
        // FULL: a stored answer also survives a power cut.
        connection.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = FULL; PRAGMA foreign_keys = ON;")?;
        let tx = connection.transaction()?;
        match tx.query_row("PRAGMA user_version", [], |row| row.get::<_, i64>(0))? {
            0 => tx.execute_batch(&format!("{SCHEMA} PRAGMA user_version = 2;"))?,
            2 => {}
            1 => bail!("the database comes from an early test version; start with an empty data folder"),
            newer => bail!("the database has version {newer}; it needs a newer robos"),
        }
        let latest = tx.query_row("SELECT coalesce(max(seq), 0) FROM events", [], |row| row.get(0))?;
        tx.commit()?;
        Ok(Self { connection: Mutex::new(connection), latest: watch::Sender::new(latest) })
    }

    #[cfg(test)]
    pub fn memory() -> Self {
        Self::prepare(Connection::open_in_memory().unwrap()).unwrap()
    }

    /// Runs `work` in one transaction. Waiting for the disk does not block other tasks.
    fn write<T>(&self, work: impl FnOnce(&Transaction) -> Result<T>) -> Result<T> {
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
        Ok(result)
    }

    fn read<T>(&self, work: impl FnOnce(&Connection) -> Result<T>) -> Result<T> {
        tokio::task::block_in_place(|| work(&self.connection.lock().unwrap()))
    }

    pub fn append(&self, session: &str, turn: Option<i64>, entry: &Entry) -> Result<i64> {
        self.write(|tx| {
            create_session(tx, session)?;
            append(tx, session, turn, entry)
        })
    }

    /// Stores the message and queues its turn. Returns the turn and the number of the message.
    pub fn queue_turn(&self, session: &str, agent: Agent, model: Option<&str>, prompt: &str) -> Result<(i64, i64)> {
        self.write(|tx| {
            create_session(tx, session)?;
            tx.execute(
                "INSERT INTO turns (session, agent, model, prompt, state) VALUES (?1, ?2, ?3, ?4, 'queued')",
                params![session, agent_name(agent), model, prompt],
            )?;
            let turn = tx.last_insert_rowid();
            Ok((turn, append(tx, session, Some(turn), &Entry::User { agent, text: prompt.into() })?))
        })
    }

    /// Marks the oldest waiting turn of the session as running, unless one already runs.
    pub fn start_next(&self, session: &str) -> Result<Option<TurnRow>> {
        self.write(|tx| {
            let row = tx
                .query_row(
                    "SELECT id, agent, model, prompt, state FROM turns WHERE session = ?1 AND state != 'ended'
                     ORDER BY state = 'running' DESC, id LIMIT 1",
                    [session],
                    |row| {
                        let state: String = row.get(4)?;
                        Ok((row.get(0)?, row.get::<_, String>(1)?, row.get(2)?, row.get(3)?, state))
                    },
                )
                .optional()?;
            let Some((id, name, model, prompt, state)) = row else { return Ok(None) };
            if state == "running" {
                return Ok(None);
            }
            tx.execute("UPDATE turns SET state = 'running' WHERE id = ?1", [id])?;
            Ok(Some(TurnRow { id, session: session.into(), agent: agent(&name)?, model, prompt }))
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

    /// Ends all turns of the session that have not started.
    pub fn stop_waiting(&self, session: &str) -> Result<usize> {
        self.write(|tx| {
            let mut statement =
                tx.prepare("UPDATE turns SET state = 'ended' WHERE session = ?1 AND state = 'queued' RETURNING id")?;
            let turns: Vec<i64> = statement.query_map([session], |row| row.get(0))?.collect::<Result<_, _>>()?;
            for turn in &turns {
                append(tx, session, Some(*turn), &Entry::Stopped)?;
            }
            Ok(turns.len())
        })
    }

    /// After a start of the hub: ends turns that were cut off and names the sessions with waiting ones.
    pub fn recover(&self) -> Result<Vec<String>> {
        self.write(|tx| {
            let mut statement = tx.prepare("UPDATE turns SET state = 'ended' WHERE state = 'running' RETURNING id, session")?;
            let cut: Vec<(i64, String)> =
                statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?.collect::<Result<_, _>>()?;
            for (turn, session) in cut {
                append(tx, &session, Some(turn), &Entry::Interrupted)?;
            }
            let mut statement = tx.prepare("SELECT DISTINCT session FROM turns WHERE state = 'queued'")?;
            Ok(statement.query_map([], |row| row.get(0))?.collect::<Result<_, _>>()?)
        })
    }

    pub fn events(&self, session: &str, after: i64, limit: u32) -> Result<Vec<Record>> {
        self.read(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT seq, turn, at, entry FROM events WHERE session = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
            )?;
            let rows = statement.query_map(params![session, after, limit], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get::<_, String>(3)?))
            })?;
            rows.map(|row| {
                let (seq, turn, at, entry) = row?;
                Ok(Record { seq, turn, at, entry: serde_json::from_str(&entry)? })
            })
            .collect()
        })
    }

    pub fn sessions(&self) -> Result<Vec<SessionInfo>> {
        self.read(|connection| {
            let mut statement = connection.prepare(
                "SELECT id,
                    (SELECT count(*) FROM turns WHERE session = s.id AND state = 'queued'),
                    EXISTS (SELECT 1 FROM turns WHERE session = s.id AND state = 'running'),
                    (SELECT count(*) FROM turns WHERE session = s.id),
                    (SELECT max(number) FROM states WHERE session = s.id),
                    (SELECT name FROM devices WHERE id = s.device)
                 FROM sessions s ORDER BY created, id",
            )?;
            let rows = statement.query_map([], |row| {
                Ok(SessionInfo {
                    session: row.get(0)?,
                    waiting: row.get(1)?,
                    working: row.get(2)?,
                    turns: row.get(3)?,
                    saved: row.get(4)?,
                    device: row.get(5)?,
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }

    pub fn thread(&self, session: &str, agent: Agent) -> Result<Option<String>> {
        self.read(|connection| {
            let mut statement = connection.prepare_cached("SELECT thread FROM threads WHERE session = ?1 AND agent = ?2")?;
            Ok(statement.query_row([session, agent_name(agent)], |row| row.get(0)).optional()?)
        })
    }

    pub fn set_thread(&self, session: &str, agent: Agent, thread: Option<&str>) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM threads WHERE session = ?1 AND agent = ?2", [session, agent_name(agent)])?;
            if let Some(thread) = thread {
                tx.execute("INSERT INTO threads VALUES (?1, ?2, ?3)", [session, agent_name(agent), thread])?;
            }
            Ok(())
        })
    }

    pub fn first_state(&self, session: &str) -> Result<Option<FileState>> {
        self.state(session, "ASC")
    }

    pub fn last_state(&self, session: &str) -> Result<Option<FileState>> {
        self.state(session, "DESC")
    }

    fn state(&self, session: &str, order: &str) -> Result<Option<FileState>> {
        self.read(|connection| {
            let sql = format!("SELECT number, commit_id FROM states WHERE session = ?1 ORDER BY number {order} LIMIT 1");
            let state = connection.query_row(&sql, [session], |row| Ok(FileState { number: row.get(0)?, commit: row.get(1)? }));
            Ok(state.optional()?)
        })
    }

    pub fn add_state(&self, session: &str, turn: Option<i64>, state: &FileState, files: usize) -> Result<()> {
        self.write(|tx| {
            create_session(tx, session)?;
            let values = params![session, state.number, turn, now(), state.commit];
            tx.execute("INSERT INTO states VALUES (?1, ?2, ?3, ?4, ?5)", values)?;
            append(tx, session, turn, &Entry::Saved { number: state.number, files })?;
            Ok(())
        })
    }

    /// The VM with the files is gone. Returns whether there were any.
    pub fn forget_states(&self, session: &str) -> Result<bool> {
        self.write(|tx| Ok(tx.execute("DELETE FROM states WHERE session = ?1", [session])? > 0))
    }

    /// Remembers a connected device under its current name.
    pub fn see_device(&self, id: &str, name: &str) -> Result<()> {
        self.write(|tx| {
            tx.execute(
                "INSERT INTO devices VALUES (?1, ?2, ?3) ON CONFLICT (id) DO UPDATE SET name = ?2, seen = ?3",
                params![id, name, now()],
            )?;
            Ok(())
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

    pub fn devices_named(&self, name: &str) -> Result<Vec<String>> {
        self.read(|connection| {
            let mut statement = connection.prepare("SELECT id FROM devices WHERE name = ?1")?;
            Ok(statement.query_map([name], |row| row.get(0))?.collect::<Result<_, _>>()?)
        })
    }

    /// Gives the session to the device with the fewest sessions. An earlier choice stays.
    pub fn assign_device(&self, session: &str, devices: &[String]) -> Result<()> {
        self.write(|tx| {
            create_session(tx, session)?;
            let mut best: Option<(i64, &String)> = None;
            for device in devices {
                let count = tx.query_row("SELECT count(*) FROM sessions WHERE device = ?1", [device], |row| row.get(0))?;
                if best.is_none_or(|(fewest, _)| count < fewest) {
                    best = Some((count, device));
                }
            }
            if let Some((_, device)) = best {
                tx.execute("UPDATE sessions SET device = ?2 WHERE id = ?1 AND device IS NULL", [session, device])?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turns_run_one_after_the_other() {
        let db = Db::memory();
        let (first, _) = db.queue_turn("a", Agent::Claude, None, "one").unwrap();
        let (second, _) = db.queue_turn("a", Agent::Codex, Some("m"), "two").unwrap();
        assert_eq!(db.start_next("a").unwrap().unwrap().id, first);
        assert!(db.start_next("a").unwrap().is_none());
        db.end_turn("a", first, &Entry::Done { usage: String::new() }).unwrap();
        let next = db.start_next("a").unwrap().unwrap();
        assert_eq!((next.id, next.agent, next.model.as_deref()), (second, Agent::Codex, Some("m")));
    }

    #[test]
    fn a_restart_keeps_answers_and_waiting_messages() {
        let folder = std::env::temp_dir().join(format!("robos-db-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = folder.join("test.db");
        let answer = Entry::Text { text: "done with ünicode".into() };
        let (turn, seq) = {
            let db = Db::open(&path).unwrap();
            let ids = db.queue_turn("a", Agent::Claude, None, "one").unwrap();
            db.start_next("a").unwrap();
            db.append("a", Some(ids.0), &answer).unwrap();
            db.queue_turn("a", Agent::Claude, None, "two").unwrap();
            ids
        };
        let db = Db::open(&path).unwrap();
        assert_eq!(db.recover().unwrap(), ["a"]);
        let entries: Vec<_> = db.events("a", seq, 10).unwrap().into_iter().map(|r| r.entry).collect();
        assert_eq!(entries, [answer, Entry::User { agent: Agent::Claude, text: "two".into() }, Entry::Interrupted]);
        assert_eq!(db.start_next("a").unwrap().unwrap().prompt, "two");
        // A late end of the old turn changes nothing.
        db.end_turn("a", turn, &Entry::Stopped).unwrap();
        assert_eq!(db.events("a", 0, 10).unwrap().len(), 4);
        std::fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn stopping_ends_waiting_turns_only() {
        let db = Db::memory();
        db.queue_turn("a", Agent::Claude, None, "one").unwrap();
        db.start_next("a").unwrap();
        db.queue_turn("a", Agent::Claude, None, "two").unwrap();
        assert_eq!(db.stop_waiting("a").unwrap(), 1);
        let info = &db.sessions().unwrap()[0];
        assert_eq!((info.waiting, info.working, info.turns), (0, true, 2));
    }

    #[test]
    fn sessions_spread_over_devices_and_stay_there() {
        let db = Db::memory();
        let devices = ["d1".to_owned(), "d2".to_owned()];
        for id in &devices {
            db.see_device(id, "same name").unwrap();
        }
        for session in ["a", "b", "c", "d"] {
            db.assign_device(session, &devices).unwrap();
        }
        let of = |session| db.device_of(session).unwrap().unwrap().0;
        assert_eq!([of("a"), of("b"), of("c"), of("d")], ["d1", "d2", "d1", "d2"]);
        db.assign_device("a", &devices[1..]).unwrap();
        assert_eq!(of("a"), "d1");
        assert_eq!(db.devices_named("same name").unwrap().len(), 2);
    }
}
