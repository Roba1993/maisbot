//! Stops sessions, puts them out of sight without losing anything, and finds what was said in all of them.
use std::{sync::Arc, time::Duration};

use anyhow::Result;
use axum::http::StatusCode;
use maisbot_protocol::{Entry, Hit, Role};
use rusqlite::params;
use tokio::time::{sleep, timeout};

use crate::{ApiError, Hub, auth::Caller, bad_request, db::Db, plugins, turns};

/// How long the end of a turn may take, with the storing of its files.
const WORK_ENDS: Duration = Duration::from_secs(60);
/// Its files may have to come from the hub.
const VM_STARTS: Duration = Duration::from_secs(300);

const HITS: usize = 60;
/// Characters around the first word that was found.
const BEFORE: usize = 60;
const SHOWN: usize = 240;
/// The index knows groups of three characters. Shorter words are compared one by one.
const GROUP: usize = 3;

impl Db {
    pub fn set_archived(&self, session: &str, archived: bool) -> Result<()> {
        self.write(|tx| {
            Ok(tx.execute("UPDATE sessions SET archived = ?2 WHERE id = ?1", params![session, archived]).map(drop)?)
        })
    }

    /// Whether the user has stopped the VM. Then its services do not bring it back.
    pub fn set_stopped(&self, session: &str, stopped: bool) -> Result<()> {
        self.write(|tx| Ok(tx.execute("UPDATE sessions SET stopped = ?2 WHERE id = ?1", params![session, stopped]).map(drop)?))
    }

    /// Whether the session has more files than it began with.
    pub fn has_changes(&self, session: &str) -> Result<bool> {
        self.read(|connection| {
            let sql = "SELECT EXISTS (SELECT 1 FROM states WHERE session = ?1 AND turn IS NOT NULL)";
            Ok(connection.query_row(sql, [session], |row| row.get(0))?)
        })
    }

    /// Messages and answers with all these words, the newest first.
    pub fn search(&self, user: &str, text: &str, session: Option<&str>, project: Option<&str>) -> Result<Vec<Hit>> {
        let words: Vec<_> = text.split_whitespace().take(10).map(str::to_lowercase).collect();
        if words.is_empty() {
            return Ok(Vec::new());
        }
        let (long, short): (Vec<_>, Vec<_>) = words.iter().partition(|word| word.chars().count() >= GROUP);
        let quoted = |word: &&String| format!("\"{}\"", word.replace('"', "\"\""));
        let wanted = long.iter().map(quoted).collect::<Vec<_>>().join(" ");
        let found = if wanted.is_empty() { "?4 = ''" } else { "search MATCH ?4" };
        let short = serde_json::to_string(&short)?;
        self.read(|connection| {
            // Titles count too; they have no number of a message.
            let titles = "SELECT t.session AS id, t.chat, 0 AS seq, t.at, t.title, 1 FROM (
                    SELECT id AS session, NULL AS chat, created AS at, title FROM sessions WHERE NOT planner
                    UNION ALL SELECT c.session, c.id, c.created, c.title FROM chats c JOIN sessions s ON s.id = c.session
                    WHERE c.title != s.title
                        -- Most titles come from the first message, which is found anyway.
                        AND NOT EXISTS (SELECT 1 FROM events WHERE chat = c.id AND entry ->> 'type' = 'user'
                            AND instr(replace(entry ->> 'text', char(10), ' '), rtrim(c.title, '…')) > 0)
                 ) t WHERE NOT EXISTS (SELECT 1 FROM json_each(?5) WHERE instr(lower(t.title), value) = 0)";
            let texts = format!(
                "SELECT search.session, e.chat, search.rowid, e.at, search.text, search.mine FROM search JOIN events e ON e.seq = search.rowid
                 WHERE {found} AND NOT EXISTS (SELECT 1 FROM json_each(?6) WHERE instr(lower(search.text), value) = 0)"
            );
            let sql = format!(
                "SELECT f.* FROM ({titles} UNION ALL {texts}) f JOIN sessions s ON s.id = f.id JOIN members m ON m.project = s.project
                 WHERE m.user = ?1 AND (?2 IS NULL OR s.id = ?2) AND (?3 IS NULL OR s.project = ?3)
                 ORDER BY f.seq = 0 DESC, f.at DESC, f.seq DESC LIMIT {HITS}"
            );
            let mut statement = connection.prepare_cached(&sql)?;
            let all = serde_json::to_string(&words)?;
            let rows = statement.query_map(params![user, session, project, wanted, all, short], |row| {
                let text: String = row.get(4)?;
                let excerpt = excerpt(&text, &words[0]);
                Ok(Hit {
                    session: row.get(0)?,
                    chat: row.get(1)?,
                    seq: row.get(2)?,
                    at: row.get(3)?,
                    text: excerpt,
                    mine: row.get(5)?,
                })
            })?;
            Ok(rows.collect::<Result<_, _>>()?)
        })
    }
}

/// The part of the text around the word, in one line.
fn excerpt(text: &str, word: &str) -> String {
    let chars: Vec<char> = text.split_whitespace().collect::<Vec<_>>().join(" ").chars().collect();
    // Compared one by one, because a capital letter can have another length.
    let same = |at: usize| {
        let mut rest = chars[at..].iter().flat_map(|c| c.to_lowercase());
        word.chars().all(|c| rest.next() == Some(c))
    };
    let found = (0..chars.len()).find(|at| same(*at)).unwrap_or_default();
    let start = found.saturating_sub(BEFORE);
    let shown: String = chars.iter().skip(start).take(SHOWN).collect();
    let (before, after) = (if start > 0 { "…" } else { "" }, if start + SHOWN < chars.len() { "…" } else { "" });
    format!("{before}{shown}{after}")
}

impl Hub {
    /// Its VM is deleted, chats and files stay in the hub. A new message brings the session back with a new VM.
    pub async fn archive(self: &Arc<Self>, who: &Caller, session: &str, archived: bool) -> Result<(), ApiError> {
        self.may_session(who, session, Role::Editor)?;
        if !archived {
            return Ok(self.db.set_archived(session, false)?);
        }
        if self.db.is_planner(session)? {
            return Err(bad_request("the planner belongs to its project"));
        }
        self.put_away(session).await
    }

    pub async fn put_away(self: &Arc<Self>, session: &str) -> Result<(), ApiError> {
        if self.db.is_busy(session)? {
            return Err(bad_request("an AI is still working in this VM"));
        }
        let _pause = self.pause(session)?;
        if self.db.has_machine(session)? {
            // Without its device the files are those that the hub had last. More is not to be had from there.
            self.bring_files(session).await?;
            self.drop_vm(session, None).await?;
        }
        self.db.set_archived(session, true)?;
        Ok(self.db.set_stopped(session, false)?)
    }

    /// Ends what the AI does and what waits, in one chat or in the whole session.
    pub fn stop_work(self: &Arc<Self>, session: &str, chat: Option<i64>) -> Result<()> {
        for turn in self.db.stop_waiting(session, chat)? {
            plugins::task_ended(self, &turn, &Entry::Stopped);
        }
        turns::stop(self, session, chat);
        Ok(())
    }

    /// The VM keeps its files. It starts again with the next message, or when the user opens something in it.
    pub async fn stop_session(self: &Arc<Self>, who: &Caller, session: &str) -> Result<(), ApiError> {
        self.may_session(who, session, Role::Editor)?;
        self.stop_work(session, None)?;
        // The files of the last turn are stored first. Then no new one may begin before the VM has stopped.
        let ended = async {
            loop {
                match self.pause(session) {
                    Ok(pause) => return pause,
                    Err(_) => sleep(Duration::from_millis(100)).await,
                }
            }
        };
        let busy = |_| ApiError(StatusCode::CONFLICT, "the AI does not end its work; try again".into());
        let _pause = timeout(WORK_ENDS, ended).await.map_err(busy)?;
        self.db.set_stopped(session, true)?;
        Ok(self.stop_machine(session).await?)
    }

    /// Starts the VM for the user, without work for an AI. One from the archive comes back.
    pub async fn start_session(&self, who: &Caller, session: &str) -> Result<(), ApiError> {
        self.may_session(who, session, Role::Editor)?;
        if self.missing_device(session)?.is_some() {
            return Err(bad_request("the device of this VM is not connected"));
        }
        self.db.set_archived(session, false)?;
        let start = async {
            let link = self.device(session).await?;
            self.wake(&link, session, true).await
        };
        let late = |_| ApiError(StatusCode::GATEWAY_TIMEOUT, "the device does not answer".into());
        match timeout(VM_STARTS, start).await.map_err(late)?? {
            true => Ok(()),
            false => Err(bad_request("all places for VMs on the device are taken; stop another VM first")),
        }
    }

    pub async fn restart_session(self: &Arc<Self>, who: &Caller, session: &str) -> Result<(), ApiError> {
        self.stop_session(who, session).await?;
        self.start_session(who, session).await
    }

    async fn stop_machine(&self, session: &str) -> Result<()> {
        let Some((device, _)) = self.db.device_of(session)? else { return Ok(()) };
        let Some(link) = self.runners.borrow().get(&device).cloned() else { return Ok(()) };
        let ready = link.ready(session);
        // Locked while the VM starts.
        let mut ready = ready.lock().await;
        // After a restart of the hub it may run although nobody has used it yet.
        let runs = link.loads.lock().unwrap().forget(session);
        if std::mem::take(&mut *ready) || runs {
            link.stop_vm(session).await?;
            // Tells the interfaces.
            self.runners.send_modify(|_| {});
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use maisbot_protocol::{Entry, NewProject};

    use super::*;

    #[test]
    fn words_are_found_everywhere() {
        let db = Db::memory();
        let user = db.first_user().unwrap();
        let project = db.create_project(&user, &NewProject::named("p"), None).unwrap();
        let (one, two) = (db.create_session(&project, "Résumé page", None, None), db.create_session(&project, "b", None, None));
        let (one, two) = (one.unwrap(), two.unwrap());
        db.queue_turn(
            &one,
            None,
            ("codex", "Codex"),
            None,
            "Please change the colour \"Blue\" of the café",
            &[],
            &[],
            None,
            Default::default(),
        )
        .unwrap();
        db.append(&two, None, &Entry::Text { text: "The COLOUR is red now, ok".into() }).unwrap();
        db.append(&two, None, &Entry::Note { text: "colour in a note".into() }).unwrap();
        let find = |text: &str, session: Option<&str>| {
            db.search(&user, text, session, None).unwrap().into_iter().map(|hit| (hit.session, hit.mine)).collect::<Vec<_>>()
        };
        assert_eq!(find("colour", None), [(two.clone(), false), (one.clone(), true)]);
        assert_eq!(find("colour", Some(&one)), [(one.clone(), true)]);
        assert_eq!(find("\"blue\" colo", None).len(), 1);
        assert_eq!(find("ok red", None), [(two.clone(), false)]);
        assert_eq!(find("ok", None).len(), 1);
        assert_eq!(find("CAFÉ", None).len(), 1);
        assert_eq!(find("résumé", None), [(one.clone(), true)]);
        assert!(find("  ", None).is_empty() && find("naïve", None).is_empty());
        assert!(db.search("other", "colour", None, None).unwrap().is_empty());
        assert!(db.search(&user, "colour", None, Some("other")).unwrap().is_empty());
        db.delete_session(&two).unwrap();
        assert_eq!(find("colour", None).len(), 1);
    }

    #[test]
    fn a_message_brings_a_session_back() {
        let db = Db::memory();
        let user = db.first_user().unwrap();
        let project = db.create_project(&user, &NewProject::named("p"), None).unwrap();
        let session = db.create_session(&project, "s", None, None).unwrap();
        let archived = || db.sessions(&user).unwrap().iter().any(|info| info.archived);
        db.set_archived(&session, true).unwrap();
        assert!(archived());
        db.queue_turn(&session, None, ("codex", "Codex"), None, "hi", &[], &[], None, Default::default()).unwrap();
        assert!(!archived());
    }

    #[test]
    fn excerpts_show_the_word() {
        let text = format!("{} Word {}", "x ".repeat(100), "y ".repeat(300));
        let shown = excerpt(&text, "word");
        assert!(shown.starts_with('…') && shown.ends_with('…') && shown.contains("Word"));
        assert_eq!(excerpt("a\n b", "zz"), "a b");
    }
}
