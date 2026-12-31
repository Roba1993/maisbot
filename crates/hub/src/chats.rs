//! The chats of a session. They share its VM and files, but an AI knows only what was said in its own chat.
use std::sync::Arc;

use anyhow::Result;
use axum::http::StatusCode;
use maisbot_protocol::{ChatInfo, Role};
use rusqlite::{Connection, OptionalExtension as _, params};

use crate::{
    ApiError, Hub,
    auth::Caller,
    bad_request,
    db::{Db, now},
};

/// Every session has a chat from the start. What was there before becomes the first one.
pub const TABLE: &str = "
CREATE TABLE chats (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session TEXT NOT NULL REFERENCES sessions ON DELETE CASCADE,
    -- Empty until the first message.
    title TEXT NOT NULL,
    created INTEGER NOT NULL
) STRICT;
CREATE INDEX chats_session ON chats (session);
INSERT INTO chats (session, title, created)
    SELECT id, coalesce((SELECT nullif(trim(replace(substr(entry ->> 'text', 1, 50), char(10), ' ')), '') FROM events
        WHERE session = sessions.id AND NOT gone AND entry ->> 'type' = 'user' ORDER BY seq LIMIT 1),
        CASE WHEN EXISTS (SELECT 1 FROM turns WHERE session = sessions.id) THEN title ELSE '' END), created
    FROM sessions ORDER BY created, id;
CREATE TRIGGER chats_first AFTER INSERT ON sessions BEGIN
    INSERT INTO chats (session, title, created) VALUES (new.id, '', new.created);
END;
ALTER TABLE turns ADD COLUMN chat INTEGER;
UPDATE turns SET chat = (SELECT id FROM chats WHERE session = turns.session);
CREATE INDEX turns_chat ON turns (chat, id);
ALTER TABLE events ADD COLUMN chat INTEGER;
UPDATE events SET chat = (SELECT id FROM chats WHERE session = events.session);
CREATE INDEX events_chat ON events (chat, seq);
CREATE TABLE new_threads (
    chat INTEGER NOT NULL REFERENCES chats ON DELETE CASCADE,
    agent TEXT NOT NULL,
    thread TEXT NOT NULL,
    seen INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (chat, agent)
) STRICT;
INSERT INTO new_threads SELECT c.id, t.agent, t.thread, t.seen FROM threads t JOIN chats c ON c.session = t.session;
DROP TABLE threads;
ALTER TABLE new_threads RENAME TO threads;
-- Every task has its VM from the start, and there its order.
ALTER TABLE tasks ADD COLUMN chat INTEGER;
UPDATE tasks SET chat = (SELECT id FROM chats WHERE session = tasks.session) WHERE session IS NOT NULL;
UPDATE tasks SET session = (SELECT id FROM sessions s WHERE s.project = tasks.project AND NOT s.planner AND NOT s.archived
    ORDER BY (SELECT max(id) FROM turns WHERE session = s.id) DESC, s.created DESC LIMIT 1) WHERE session IS NULL;
ALTER TABLE tasks DROP COLUMN after;
DROP TRIGGER tasks_session;
CREATE TRIGGER tasks_session AFTER DELETE ON sessions BEGIN DELETE FROM tasks WHERE session = old.id; END;";

/// The chat of the last message, or else the newest one.
pub fn last(connection: &Connection, session: &str) -> Result<i64> {
    let sql = "SELECT coalesce((SELECT chat FROM turns WHERE session = ?1 ORDER BY id DESC LIMIT 1),
        (SELECT max(id) FROM chats WHERE session = ?1))";
    Ok(connection.query_row(sql, [session], |row| row.get(0))?)
}

impl Db {
    pub fn last_chat(&self, session: &str) -> Result<i64> {
        self.read(|connection| last(connection, session))
    }

    /// An empty chat of the session. One that nobody has written in is used again, unless something else wants a chat with a
    /// title while the user may be typing there.
    pub fn new_chat(&self, session: &str, title: &str) -> Result<i64> {
        self.write(|tx| {
            let sql =
                "SELECT id FROM chats c WHERE session = ?1 AND title = '' AND NOT EXISTS (SELECT 1 FROM turns WHERE chat = c.id)
                 AND (?2 = '' OR (SELECT count(*) FROM chats WHERE session = ?1) = 1) ORDER BY id DESC LIMIT 1";
            if let Some(empty) = tx.query_row(sql, [session, title], |row| row.get::<_, i64>(0)).optional()? {
                tx.execute("UPDATE chats SET title = ?2, created = ?3 WHERE id = ?1", params![empty, title, now()])?;
                return Ok(empty);
            }
            tx.execute("INSERT INTO chats (session, title, created) VALUES (?1, ?2, ?3)", params![session, title, now()])?;
            Ok(tx.last_insert_rowid())
        })
    }

    pub fn is_chat_of(&self, chat: i64, session: &str) -> Result<bool> {
        self.read(|connection| {
            let sql = "SELECT EXISTS (SELECT 1 FROM chats WHERE id = ?1 AND session = ?2)";
            Ok(connection.query_row(sql, params![chat, session], |row| row.get(0))?)
        })
    }

    /// Whether a turn of the chat runs or waits.
    pub fn is_chat_busy(&self, chat: i64) -> Result<bool> {
        self.read(|connection| {
            let sql = "SELECT EXISTS (SELECT 1 FROM turns WHERE chat = ?1 AND state != 'ended')";
            Ok(connection.query_row(sql, [chat], |row| row.get(0))?)
        })
    }

    pub fn running_chat(&self, session: &str) -> Result<Option<i64>> {
        self.read(|connection| {
            let sql = "SELECT chat FROM turns WHERE session = ?1 AND state = 'running'";
            Ok(connection.query_row(sql, [session], |row| row.get(0)).optional()?)
        })
    }

    /// Whether the first message came from something that works by itself, such as a task.
    pub fn began_by(&self, chat: i64) -> Result<Option<String>> {
        self.read(|connection| {
            let sql = "SELECT entry ->> 'by' FROM events WHERE chat = ?1 AND NOT gone AND entry ->> 'type' = 'user'
                 ORDER BY seq LIMIT 1";
            Ok(connection.query_row(sql, [chat], |row| row.get(0)).optional()?.flatten())
        })
    }

    fn rename_chat(&self, chat: i64, title: &str) -> Result<()> {
        self.write(|tx| Ok(tx.execute("UPDATE chats SET title = ?2 WHERE id = ?1", params![chat, title]).map(drop)?))
    }

    /// Forgets what was said. States of the files stay, because later ones build on them.
    fn delete_chat(&self, session: &str, chat: i64) -> Result<()> {
        self.write(|tx| {
            tx.execute("UPDATE states SET turn = NULL WHERE turn IN (SELECT id FROM turns WHERE chat = ?1)", [chat])?;
            tx.execute("DELETE FROM tasks WHERE chat = ?1", [chat])?;
            tx.execute("DELETE FROM events WHERE chat = ?1", [chat])?;
            tx.execute("DELETE FROM turns WHERE chat = ?1", [chat])?;
            tx.execute("DELETE FROM chats WHERE id = ?1", [chat])?;
            // A session without a chat would be a dead end.
            let sql = "INSERT INTO chats (session, title, created) SELECT ?1, '', ?2
                 WHERE NOT EXISTS (SELECT 1 FROM chats WHERE session = ?1)";
            tx.execute(sql, params![session, now()])?;
            Ok(())
        })
    }

    /// The chats of all sessions in projects of the user.
    pub fn all_chats(&self, user: &str) -> Result<Vec<ChatInfo>> {
        self.read(|connection| {
            let mut statement = connection.prepare_cached(
                "SELECT c.id, c.session, c.title,
                    EXISTS (SELECT 1 FROM turns WHERE session = c.session AND state = 'running' AND chat = c.id),
                    (SELECT count(*) FROM turns WHERE session = c.session AND state = 'queued' AND chat = c.id),
                    coalesce((SELECT entry ->> 'type' FROM events WHERE chat = c.id AND NOT gone
                        AND entry ->> 'type' IN ('user', 'question') ORDER BY seq DESC LIMIT 1) = 'question', 0),
                    coalesce((SELECT entry ->> 'type' FROM events WHERE chat = c.id AND NOT gone
                        AND entry ->> 'type' IN ('done', 'failed', 'stopped', 'interrupted') ORDER BY seq DESC LIMIT 1)
                        IN ('failed', 'interrupted'), 0),
                    (SELECT count(*) FROM turns WHERE chat = c.id),
                    coalesce((SELECT at FROM events WHERE chat = c.id AND entry ->> 'type' = 'user'
                        ORDER BY seq DESC LIMIT 1), c.created)
                 FROM chats c JOIN sessions s ON s.id = c.session JOIN members m ON m.project = s.project
                 WHERE m.user = ?1 ORDER BY c.id",
            )?;
            let rows = statement.query_map([user], |row| {
                Ok(ChatInfo {
                    id: row.get(0)?,
                    session: row.get(1)?,
                    title: row.get(2)?,
                    working: row.get(3)?,
                    waiting: row.get(4)?,
                    asks: row.get(5)?,
                    failed: row.get(6)?,
                    turns: row.get(7)?,
                    at: row.get(8)?,
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }
}

impl Hub {
    pub fn may_chat(&self, who: &Caller, session: &str, chat: i64, needed: Role) -> Result<(), ApiError> {
        self.may_session(who, session, needed)?;
        if self.db.is_chat_of(chat, session)? {
            return Ok(());
        }
        Err(ApiError(StatusCode::NOT_FOUND, "there is no such chat".into()))
    }

    pub fn new_chat(&self, who: &Caller, session: &str) -> Result<i64, ApiError> {
        self.may_session(who, session, Role::Editor)?;
        Ok(self.db.new_chat(session, "")?)
    }

    pub fn rename_chat(&self, who: &Caller, session: &str, chat: i64, title: &str) -> Result<(), ApiError> {
        self.may_chat(who, session, chat, Role::Editor)?;
        Ok(self.db.rename_chat(chat, title)?)
    }

    pub fn delete_chat(self: &Arc<Self>, who: &Caller, session: &str, chat: i64) -> Result<(), ApiError> {
        self.may_chat(who, session, chat, Role::Editor)?;
        if self.db.is_chat_busy(chat)? {
            return Err(bad_request("an AI still works in this chat; stop it first"));
        }
        Ok(self.db.delete_chat(session, chat)?)
    }
}

#[cfg(test)]
mod tests {
    use maisbot_protocol::{Entry, NewProject};

    use super::*;
    use crate::db::Wish;

    #[test]
    fn chats_of_a_session_work_one_after_the_other_and_know_nothing_of_each_other() {
        let db = Db::memory();
        let user = db.first_user().unwrap();
        let project = db.create_project(&user, &NewProject::named("p"), None).unwrap();
        let session = db.create_session(&project, "s", None, None).unwrap();
        let first = db.last_chat(&session).unwrap();
        // Nobody has written in it yet.
        assert_eq!(db.new_chat(&session, "").unwrap(), first);
        let ask = |chat, text| db.queue_turn(&session, Some(chat), ("own", "Own"), None, text, &[], &[], None, Wish::default());
        ask(first, "one").unwrap();
        let second = db.new_chat(&session, "").unwrap();
        ask(second, "two").unwrap();
        ask(first, "three").unwrap();
        let chats = || db.all_chats(&user).unwrap().into_iter().filter(|chat| chat.session == session).collect::<Vec<_>>();
        assert_eq!(chats().iter().map(|chat| (&*chat.title, chat.waiting)).collect::<Vec<_>>(), [("one", 2), ("two", 1)]);
        let mut knew = Vec::new();
        while let Some(turn) = db.start_next(&session).unwrap() {
            assert!(chats().iter().all(|chat| chat.working == (chat.id == turn.chat)));
            assert!(db.start_next(&session).unwrap().is_none());
            knew.push((turn.chat, db.missed(&turn).unwrap().len()));
            db.append(&session, Some(turn.id), &Entry::Text { text: "ok".into() }).unwrap();
            db.end_turn(&session, turn.id, &Entry::Stopped).unwrap();
        }
        assert_eq!(knew, [(first, 0), (second, 0), (first, 3)]);
        assert_eq!(db.last_chat(&session).unwrap(), first);
        assert_eq!(db.events(&session, Some(second), 0, 10).unwrap().len(), 3);
        db.delete_chat(&session, first).unwrap();
        assert_eq!(chats().iter().map(|chat| chat.id).collect::<Vec<_>>(), [second]);
        db.delete_chat(&session, second).unwrap();
        assert_eq!(chats().iter().map(|chat| (&*chat.title, chat.turns)).collect::<Vec<_>>(), [("", 0)]);
        db.delete_session(&session).unwrap();
        assert!(chats().is_empty());
    }
}
