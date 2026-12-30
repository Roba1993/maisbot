//! Puts sessions out of sight without losing anything, and finds what was said in all of them.
use anyhow::{Result, bail};
use maisbot_protocol::{Hit, Role};
use rusqlite::params;

use crate::{ApiError, Hub, auth::Caller, bad_request, db::Db};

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
            let titles = "SELECT s.id, 0 AS seq, s.created AS at, s.title, 1 FROM sessions s WHERE NOT s.planner
                 AND NOT EXISTS (SELECT 1 FROM json_each(?5) WHERE instr(lower(s.title), value) = 0)";
            let texts = format!(
                "SELECT search.session, search.rowid, e.at, search.text, search.mine FROM search JOIN events e ON e.seq = search.rowid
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
                let text: String = row.get(3)?;
                let excerpt = excerpt(&text, &words[0]);
                Ok(Hit { session: row.get(0)?, seq: row.get(1)?, at: row.get(2)?, text: excerpt, mine: row.get(4)? })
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
    /// Its VM and services stop; a new message brings the session back.
    pub async fn archive(&self, who: &Caller, session: &str, archived: bool) -> Result<(), ApiError> {
        self.may_session(who, session, Role::Editor)?;
        if !archived {
            return Ok(self.db.set_archived(session, false)?);
        }
        if self.db.is_planner(session)? {
            return Err(bad_request("the planner belongs to its project"));
        }
        self.put_away(session).await.map_err(|error| bad_request(&format!("{error:#}")))
    }

    pub async fn put_away(&self, session: &str) -> Result<()> {
        if self.db.is_busy(session)? {
            bail!("an AI is still working in this session");
        }
        self.db.set_archived(session, true)?;
        if let Some(link) = self.running_machine(session)? {
            let ready = link.ready(session);
            *ready.lock().await = false;
            link.stop_vm(session).await?;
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
        let (one, two) =
            (db.create_session(&project, "Übersicht bauen", None, None), db.create_session(&project, "b", None, None));
        let (one, two) = (one.unwrap(), two.unwrap());
        db.queue_turn(&one, ("codex", "Codex"), None, "Bitte die Farbe \"Blau\" ändern", &[], &[], None, Default::default())
            .unwrap();
        db.append(&two, None, &Entry::Text { text: "Die FARBE ist jetzt rot, ok".into() }).unwrap();
        db.append(&two, None, &Entry::Note { text: "farbe in a note".into() }).unwrap();
        let find = |text: &str, session: Option<&str>| {
            db.search(&user, text, session, None).unwrap().into_iter().map(|hit| (hit.session, hit.mine)).collect::<Vec<_>>()
        };
        assert_eq!(find("farbe", None), [(two.clone(), false), (one.clone(), true)]);
        assert_eq!(find("farbe", Some(&one)), [(one.clone(), true)]);
        assert_eq!(find("\"blau\" farb", None).len(), 1);
        assert_eq!(find("ok rot", None), [(two.clone(), false)]);
        assert_eq!(find("ok", None).len(), 1);
        assert_eq!(find("ändern", None).len(), 1);
        assert_eq!(find("bauen", None), [(one.clone(), true)]);
        assert!(find("  ", None).is_empty() && find("grün", None).is_empty());
        assert!(db.search("other", "farbe", None, None).unwrap().is_empty());
        assert!(db.search(&user, "farbe", None, Some("other")).unwrap().is_empty());
        db.delete_session(&two).unwrap();
        assert_eq!(find("farbe", None).len(), 1);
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
        db.queue_turn(&session, ("codex", "Codex"), None, "hi", &[], &[], None, Default::default()).unwrap();
        assert!(!archived());
    }

    #[test]
    fn excerpts_show_the_word() {
        let text = format!("{} Wort {}", "x ".repeat(100), "y ".repeat(300));
        let shown = excerpt(&text, "wort");
        assert!(shown.starts_with('…') && shown.ends_with('…') && shown.contains("Wort"));
        assert_eq!(excerpt("a\n b", "zz"), "a b");
    }
}
