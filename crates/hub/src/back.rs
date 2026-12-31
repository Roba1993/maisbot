//! Going back in a chat, and making a second session that goes on from the same place.
use std::sync::Arc;

use anyhow::Result;
use axum::http::StatusCode;
use maisbot_protocol::{Entry, Role};
use rusqlite::{OptionalExtension as _, params};

use crate::{
    ApiError, Hub,
    auth::Caller,
    bad_request,
    db::{Db, Snapshot, append_to, copy_vm, new_id},
    files::Place,
};

impl Db {
    /// The turn and the chat of a message that still counts.
    fn turn_of(&self, session: &str, message: i64) -> Result<Option<(i64, i64)>> {
        self.read(|connection| {
            let sql = "SELECT turn, chat FROM events WHERE session = ?1 AND seq = ?2 AND NOT gone AND entry ->> 'type' = 'user'";
            Ok(connection.query_row(sql, params![session, message], |row| Ok((row.get(0)?, row.get(1)?))).optional()?)
        })
    }

    /// The files that this turn started with. Changes that the user made before it have a state of their own.
    pub fn state_before(&self, session: &str, turn: i64) -> Result<Option<Snapshot>> {
        let number = self.read(|connection| {
            let sql = "SELECT max(number) FROM states WHERE session = ?1 AND coalesce(turn, 0) < ?2
                 AND at <= (SELECT max(at) FROM events WHERE turn = ?2)";
            Ok(connection.query_row(sql, params![session, turn], |row| row.get::<_, Option<i64>>(0))?)
        })?;
        number.map_or(Ok(None), |number| self.numbered_snapshot(session, number))
    }

    /// Nothing is deleted, but neither people nor AIs see it any more. The AIs start new chats of their own.
    fn go_back(&self, session: &str, chat: i64, turn: i64, message: i64) -> Result<()> {
        self.write(|tx| {
            let sql = "UPDATE events SET gone = 1 WHERE chat = ?1 AND NOT gone AND (turn >= ?2 OR (turn IS NULL AND seq >= ?3))";
            tx.execute(sql, params![chat, turn, message])?;
            // The search has its own index for this, but not for the chat.
            let sql = "DELETE FROM search WHERE rowid IN (SELECT seq FROM events WHERE chat = ?1 AND gone)";
            tx.execute(sql, [chat])?;
            tx.execute("DELETE FROM threads WHERE chat = ?1", [chat])?;
            append_to(tx, session, chat, None, &Entry::Back { to: message })?;
            Ok(())
        })
    }

    /// Copies what was said in a chat, up to a turn or whole. States of the files keep their numbers only in the old session.
    fn copy_history(&self, from: &str, chat: i64, to: &str, before: Option<(i64, i64)>) -> Result<()> {
        let (turn, message) = before.unwrap_or((i64::MAX, i64::MAX));
        self.write(|tx| {
            let sql = "SELECT e.turn, e.at, e.entry FROM events e LEFT JOIN turns t ON t.id = e.turn
                 WHERE e.chat = ?1 AND NOT e.gone AND ((e.turn < ?2 AND t.state = 'ended') OR (e.turn IS NULL AND e.seq < ?3))
                 ORDER BY e.seq";
            let mut statement = tx.prepare(sql)?;
            let rows = statement.query_map(params![chat, turn, message], |row| {
                Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, i64>(1)?, row.get::<_, String>(2)?))
            })?;
            let target = crate::chats::last(tx, to)?;
            tx.execute("UPDATE chats SET title = (SELECT title FROM chats WHERE id = ?2) WHERE id = ?1", [target, chat])?;
            let (mut turns, mut copies) = (std::collections::HashMap::new(), Vec::new());
            for row in rows {
                let (turn, at, entry) = row?;
                let turn = match turn {
                    Some(old) if !turns.contains_key(&old) => {
                        let sql = "INSERT INTO turns (session, chat, agent, model, prompt, state, effort, plan)
                             SELECT ?1, ?3, agent, model, prompt, 'ended', effort, plan FROM turns WHERE id = ?2";
                        tx.execute(sql, params![to, old, target])?;
                        let new = tx.last_insert_rowid();
                        turns.insert(old, new);
                        Some(new)
                    }
                    Some(old) => turns.get(&old).copied(),
                    None => None,
                };
                let mut entry: Entry = serde_json::from_str(&entry)?;
                match &mut entry {
                    Entry::Saved { .. } | Entry::Back { .. } => continue,
                    // These tokens were used only once.
                    Entry::Done { usage, context } => (*usage, *context) = Default::default(),
                    Entry::User { pictures, documents, .. } => {
                        for picture in pictures {
                            let id = new_id();
                            let sql = "INSERT INTO pictures SELECT ?1, ?2, kind, data FROM pictures WHERE id = ?3";
                            tx.execute(sql, [id.as_str(), to, picture.as_str()])?;
                            *picture = id;
                        }
                        for document in documents {
                            // One that was sent twice is copied once.
                            let known = copies.iter().find(|(old, _)| *old == document.id).map(|(_, new)| new);
                            if let Some(new) = known {
                                document.id = String::clone(new);
                                continue;
                            }
                            let old = document.id.clone();
                            crate::documents::copy(tx, document, to)?;
                            copies.push((old, document.id.clone()));
                        }
                    }
                    _ => {}
                }
                let sql = "INSERT INTO events (session, chat, turn, at, entry) VALUES (?1, ?2, ?3, ?4, ?5)";
                tx.execute(sql, params![to, target, turn, at, serde_json::to_string(&entry)?])?;
            }
            tx.execute("INSERT INTO switches SELECT ?2, tool, state FROM switches WHERE place = ?1", [from, to])?;
            copy_vm(tx, from, to)?;
            Ok(())
        })
    }
}

/// `Name`, `Name 2`, `Name 3` and so on.
fn next_title(title: &str, known: &[String]) -> String {
    let name = match title.rsplit_once(' ') {
        Some((name, number)) if number.parse::<u16>().is_ok() => name,
        _ => title,
    };
    // The longest title has room for a number too.
    let name: String = name.chars().take(90).collect();
    let mut titles = (2..).map(|number| format!("{name} {number}"));
    titles.find(|title| !known.contains(title)).unwrap_or_default()
}

impl Hub {
    fn message(&self, session: &str, message: i64) -> Result<(i64, i64), ApiError> {
        let gone = || ApiError(StatusCode::NOT_FOUND, "there is no such message".into());
        self.db.turn_of(session, message)?.ok_or_else(gone)
    }

    pub async fn go_back(self: &Arc<Self>, who: &Caller, session: &str, to: i64, files: bool) -> Result<(), ApiError> {
        self.may_session(who, session, Role::Editor)?;
        let _pause = self.pause(session)?;
        let (turn, chat) = self.message(session, to)?;
        let mut used = None;
        // Without a stored state no AI has worked there yet.
        if files && self.db.has_machine(session)? && self.db.last_snapshot(session)?.is_some() {
            let wanted = self.db.state_before(session, turn)?;
            let link = self.machine_now(session).await?;
            // What is there now stays as a state, so nothing gets lost.
            self.save_files(&link, session, None).await?;
            let same =
                |live: &Snapshot| wanted.as_ref().is_some_and(|old| (&old.commit, &old.head) == (&live.commit, &live.head));
            if !self.db.live(session)?.as_ref().is_some_and(same) {
                let lock = self.sync_lock(session);
                let _only = lock.lock().await;
                self.files.reset(&link, &self.place(session)?, wanted.as_ref()).await?;
                used = Some(link);
            }
        }
        self.db.go_back(session, chat, turn, to)?;
        if let Some(link) = used {
            self.save_files(&link, session, None).await?;
        }
        Ok(())
    }

    /// Returns the new session. It has only this one chat.
    pub async fn fork(&self, who: &Caller, session: &str, chat: i64, to: Option<i64>) -> Result<String, ApiError> {
        self.may_chat(who, session, chat, Role::Editor)?;
        if self.db.is_planner(session)? {
            return Err(bad_request("a project has only one planner"));
        }
        let before = to.map(|to| anyhow::Ok((self.message(session, to).map_err(|error| anyhow::anyhow!(error.1))?.0, to)));
        let before = before.transpose()?;
        let state = before.map_or(Ok(None), |(turn, _)| self.db.state_before(session, turn))?;
        let base = self.db.base(session)?;
        let (files, name) = match state {
            Some(state) => {
                let name = state.number.to_string();
                (Some(state), name)
            }
            // It began with these files, or it is copied as it is.
            None if before.is_none() || !base.is_empty() => (self.db.live(session)?, "live".into()),
            None => (None, "live".into()),
        };
        let place = self.place(session)?;
        let (title, _) = self.db.names_of(session)?;
        let known = self.db.sessions(&who.user)?.into_iter().filter(|info| info.project == place.project);
        let title = next_title(&title, &known.map(|info| info.title).collect::<Vec<_>>());
        let new = match files {
            Some(files) => {
                let id = new_id();
                let to = Place { session: id.clone(), ..place.clone() };
                self.files.copy(&place, &to, &files, &name).await?;
                self.db.create_session(&place.project, &title, None, Some((&id, &files, &base)))?;
                self.follow_push(session, &to).await?;
                id
            }
            None => self.db.create_session(&place.project, &title, None, None)?,
        };
        self.db.copy_history(session, chat, &new, before)?;
        Ok(new)
    }
}

#[cfg(test)]
mod tests {
    use maisbot_protocol::Usage;

    use super::*;
    use crate::db::Wish;

    #[test]
    fn titles_count_up() {
        let known = ["Login".to_owned(), "Login 2".into()];
        assert_eq!(next_title("Login", &known), "Login 3");
        assert_eq!(next_title("Login 2", &known), "Login 3");
        assert_eq!(next_title("Web 2.0", &known), "Web 2.0 2");
    }

    fn ask(db: &Db, session: &str, text: &str, commit: &str) -> (i64, i64) {
        let (turn, seq) = db.queue_turn(session, None, ("own", "Own"), None, text, &[], &[], None, Wish::default()).unwrap();
        db.start_next(session).unwrap();
        db.append(session, Some(turn), &Entry::Text { text: format!("re {text}") }).unwrap();
        db.end_turn(session, turn, &Entry::Done { usage: Usage { input: 5, output: 5 }, context: None }).unwrap();
        let number = db.last_snapshot(session).unwrap().map_or(0, |last| last.number) + 1;
        let state = Snapshot { number, commit: commit.into(), ..Default::default() };
        db.add_snapshot(session, Some(turn), &state, 1, Default::default()).unwrap();
        (turn, seq)
    }

    fn said(db: &Db, session: &str) -> Vec<String> {
        let texts = db.events(session, None, 0, 100).unwrap().into_iter().filter_map(|record| match record.entry {
            Entry::User { text, .. } | Entry::Text { text } => Some(text),
            _ => None,
        });
        texts.collect()
    }

    #[test]
    fn what_is_gone_no_longer_counts() {
        let db = Db::memory();
        let user = db.first_user().unwrap();
        let project = db.create_project(&user, &maisbot_protocol::NewProject::named("p"), None).unwrap();
        let session = db.create_session(&project, "s", None, None).unwrap();
        let (first, _) = ask(&db, &session, "one", "a");
        let (second, message) = ask(&db, &session, "two", "b");
        ask(&db, &session, "three", "c");
        let state = |turn| db.state_before(&session, turn).unwrap().map(|state| state.commit);
        assert_eq!((state(first), state(second)), (None, Some("a".into())));
        let chat = db.last_chat(&session).unwrap();
        db.set_thread(chat, "own", Some("t")).unwrap();

        // The copy has the same words, and its tokens do not count twice.
        let copy = db.create_session(&project, "s 2", None, None).unwrap();
        db.copy_history(&session, chat, &copy, Some((second, message))).unwrap();
        assert_eq!(said(&db, &copy), ["one", "re one"]);
        assert_eq!(db.usage(&user, 0).unwrap()[0].usage.input, 15);

        db.go_back(&session, chat, second, message).unwrap();
        assert_eq!(said(&db, &session), ["one", "re one"]);
        assert_eq!(db.thread(chat, "own").unwrap(), None);
        assert_eq!(db.last_text(chat).unwrap().as_deref(), Some("re one"));
        assert_eq!(db.turn_of(&session, message).unwrap(), None);
        // A new message gets only what still counts.
        db.queue_turn(&session, None, ("own", "Own"), None, "four", &[], &[], None, Wish::default()).unwrap();
        let turn = db.start_next(&session).unwrap().unwrap();
        let missed = db.missed(&turn).unwrap();
        assert_eq!(missed.iter().filter(|entry| matches!(entry, Entry::User { .. } | Entry::Text { .. })).count(), 2);
        db.end_turn(&session, turn.id, &Entry::Stopped).unwrap();
        // The old session can go without the new one.
        db.delete_session(&session).unwrap();
        assert_eq!(said(&db, &copy), ["one", "re one"]);
    }
}
