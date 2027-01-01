//! What the AIs keep for later sessions: short notes about a project and about its owner.
//!
//! Every AI hears all notes at the start of a turn, so there may only be a few of them.
use anyhow::{Context, Result, bail, ensure};
use maisbot_protocol::{Entry, MEMORY, Memory};
use rusqlite::{OptionalExtension as _, Row, params};
use serde_json::{Value, json};

use crate::{
    Hub,
    db::{Db, now},
    own::OwnTool,
};

pub const REMEMBER: &str = "remember";
pub const FORGET: &str = "forget";

/// Characters of one note and of all notes of a place. Local models have little room.
const NOTE: usize = 300;
const PROJECT: usize = 4_000;
const USER: usize = 2_000;

pub const TABLE: &str = "
CREATE TABLE memories (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user TEXT REFERENCES users,
    project TEXT,
    text TEXT NOT NULL,
    session TEXT,
    ai INTEGER NOT NULL,
    at INTEGER NOT NULL,
    CHECK ((user IS NULL) <> (project IS NULL))
) STRICT;";

const SELECT: &str =
    "SELECT m.id, m.project, m.text, s.title, m.ai, m.at FROM memories m LEFT JOIN sessions s ON s.id = m.session";

fn read(row: &Row) -> rusqlite::Result<Memory> {
    Ok(Memory { id: row.get(0)?, project: row.get(1)?, text: row.get(2)?, from: row.get(3)?, ai: row.get(4)?, at: row.get(5)? })
}

/// Whom or what a note is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place<'a> {
    User(&'a str),
    Project(&'a str),
}

impl<'a> Place<'a> {
    fn columns(self) -> (Option<&'a str>, Option<&'a str>) {
        match self {
            Self::User(id) => (Some(id), None),
            Self::Project(id) => (None, Some(id)),
        }
    }
}

/// Where the notes of a session belong.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places {
    /// Not in a project with others, who would otherwise read them.
    user: Option<String>,
    /// Chats without a project have none.
    project: Option<String>,
}

impl Places {
    fn all(&self) -> impl Iterator<Item = Place<'_>> {
        let user = self.user.as_deref().map(Place::User);
        self.project.as_deref().map(Place::Project).into_iter().chain(user)
    }
}

impl Db {
    /// All notes that the user may see.
    pub fn memories(&self, user: &str) -> Result<Vec<Memory>> {
        self.read(|connection| {
            let sql =
                format!("{SELECT} WHERE m.user = ?1 OR m.project IN (SELECT project FROM members WHERE user = ?1) ORDER BY m.id");
            Ok(connection.prepare(&sql)?.query_map([user], read)?.collect::<Result<_, _>>()?)
        })
    }

    fn notes(&self, place: Place) -> Result<Vec<Memory>> {
        self.read(|connection| {
            let (user, project) = place.columns();
            let sql = format!("{SELECT} WHERE m.user IS ?1 AND m.project IS ?2 ORDER BY m.id");
            Ok(connection.prepare(&sql)?.query_map([user, project], read)?.collect::<Result<_, _>>()?)
        })
    }

    /// User and project of a note.
    pub fn memory_place(&self, id: i64) -> Result<Option<(Option<String>, Option<String>)>> {
        self.read(|connection| {
            let sql = "SELECT user, project FROM memories WHERE id = ?1";
            Ok(connection.query_row(sql, [id], |row| Ok((row.get(0)?, row.get(1)?))).optional()?)
        })
    }

    /// Writes a note or replaces one of the same place. `session` if an AI writes it. Returns its number and the text before.
    pub fn remember(&self, place: Place, id: Option<i64>, text: &str, session: Option<&str>) -> Result<(i64, Option<String>)> {
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        ensure!(!text.is_empty(), "the note is empty");
        let length = text.chars().count();
        ensure!(length <= NOTE, "a note may have at most {NOTE} characters");
        let known = self.notes(place)?;
        let old = id.map(|id| known.iter().find(|note| note.id == id).context("there is no such note")).transpose()?;
        ensure!(known.iter().all(|note| note.text != text), "there is already a note that says that");
        let others = known.iter().filter(|note| Some(note.id) != id).map(|note| note.text.chars().count()).sum::<usize>();
        let limit = if matches!(place, Place::User(_)) { USER } else { PROJECT };
        ensure!(others + length <= limit, "the memory is full; replace or forget a note first");
        let (user, project) = place.columns();
        let number = self.write(|tx| {
            let ai = session.is_some();
            Ok(match id {
                Some(id) => {
                    let sql = "UPDATE memories SET text = ?2, session = ?3, ai = ?4, at = ?5 WHERE id = ?1";
                    tx.execute(sql, params![id, text, session, ai, now()])?;
                    id
                }
                None => {
                    let sql = "INSERT INTO memories (user, project, text, session, ai, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)";
                    tx.execute(sql, params![user, project, text, session, ai, now()])?;
                    tx.last_insert_rowid()
                }
            })
        })?;
        Ok((number, old.map(|note| note.text.clone())))
    }

    pub fn forget(&self, id: i64) -> Result<()> {
        self.write(|tx| {
            tx.execute("DELETE FROM memories WHERE id = ?1", [id])?;
            Ok(())
        })
    }

    /// Whether the AI has read something in the session that others may have written: pages, documents or answers of connected tools.
    fn has_read_others(&self, session: &str) -> Result<bool> {
        self.read(|connection| {
            let sql = "SELECT EXISTS (SELECT 1 FROM events WHERE session = ?1 AND NOT gone AND entry ->> 'type' = 'tool' AND (
                entry ->> 'name' IN ('WebSearch', 'web_search', 'WebFetch', 'search_web', 'read_page', 'run_tool') OR instr(entry ->> 'name', '__')
                OR instr(entry ->> 'detail', '://') OR instr(entry ->> 'detail', 'maisbot ')
                OR instr(entry ->> 'more', '://') OR instr(entry ->> 'more', 'maisbot ')))
                OR EXISTS (SELECT 1 FROM documents WHERE session = ?1)";
            Ok(connection.query_row(sql, [session], |row| row.get(0))?)
        })
    }
}

impl Hub {
    /// Nothing if the user has switched the memory off for the session.
    pub fn memory_places(&self, session: &str) -> Result<Option<Places>> {
        if !self.db.switched_on(session, MEMORY)? {
            return Ok(None);
        }
        let project = self.db.project_of(session)?;
        let user = if self.db.is_shared(&project)? { None } else { Some(self.db.owner_of(&project)?) };
        let project = if self.db.is_chat(session)? { None } else { Some(project) };
        Ok(Some(Places { user, project }).filter(|places| places.all().next().is_some()))
    }

    /// What every AI hears about earlier sessions.
    pub fn memory_hint(&self, session: &str) -> Result<Option<String>> {
        let Some(places) = self.memory_places(session)? else { return Ok(None) };
        let mut text = String::new();
        for place in places.all() {
            let notes = self.db.notes(place)?;
            if notes.is_empty() {
                continue;
            }
            text.push_str(if matches!(place, Place::User(_)) { "\nAbout the user:" } else { "\nAbout this project:" });
            notes.iter().for_each(|note| text.push_str(&format!("\n[{}] {}", note.id, note.text)));
        }
        let head = "Your memory from earlier sessions. Keep to it unless the user says something else. It can be outdated.";
        Ok((!text.is_empty()).then(|| format!("{head}{text}")))
    }
}

pub fn tools(places: &Places) -> Vec<OwnTool> {
    let mut properties = json!({
        "text": {"type": "string", "description": "Only one fact, in the language of the user, short and clear without this chat. Like: Always run the tests with `just test`"},
        "source": {"type": "string", "enum": ["user", "work", "read"],
            "description": "user: the user said it. work: you found it out by trying. read: it stands in a file, page or answer"},
        "replaces": {"type": "integer", "description": "Number of the note in your memory that this one corrects"}});
    if places.user.is_some() && places.project.is_some() {
        properties["about"] = json!({"type": "string", "enum": ["project", "user"],
            "description": "project: only holds here. user: who the user is or what they want everywhere"});
    }
    let schema = |properties: Value, required: Value| json!({"type": "object", "properties": properties, "required": required, "additionalProperties": false});
    vec![
        OwnTool {
            name: REMEMBER,
            description: "Keeps one short note for all later sessions; call it again for each further fact. Use it by yourself when the user says how they want things or \
                corrects you, or when you found out something lasting that nobody sees in the files. Do not write such things into files instead. Not for what you did, and \
                never for passwords or keys.",
            schema: schema(properties, json!(["text", "source"])),
            reads: false,
        },
        OwnTool {
            name: FORGET,
            description: "Removes a note from your memory that is wrong or that the user wants gone.",
            schema: schema(json!({"note": {"type": "integer", "description": "Its number"}}), json!(["note"])),
            reads: false,
        },
    ]
}

/// Models write numbers as text, or as in the list.
fn number(value: &Value) -> Option<i64> {
    let text = |text: &str| text.trim().trim_matches(['[', ']', '#']).parse().ok();
    value.as_i64().or_else(|| value.as_str().and_then(text)).filter(|number| *number > 0)
}

/// What the user is asked before the AI keeps it, because it may come from somebody else.
pub fn question(hub: &Hub, session: &str, name: &str, input: &Value) -> Result<Option<String>> {
    let own = matches!(input["source"].as_str(), Some("user" | "work"));
    let asks = name == REMEMBER && (!own || hub.db.has_read_others(session)?);
    Ok(asks.then(|| input["text"].as_str().unwrap_or_default().trim().to_owned()).filter(|text| !text.is_empty()))
}

pub fn call(hub: &Hub, (session, turn): (&str, i64), name: &str, input: &Value) -> Result<String> {
    let places = hub.memory_places(session)?.context("the user has switched the memory off")?;
    let place_of = |id: i64| -> Result<Place> {
        let (user, project) = hub.db.memory_place(id)?.context("there is no such note")?;
        places.all().find(|place| place.columns() == (user.as_deref(), project.as_deref())).context("there is no such note")
    };
    let (entry, answer) = match name {
        REMEMBER => {
            let text = input["text"].as_str().unwrap_or_default();
            let id = number(&input["replaces"]);
            let about_user = |place: &Place| matches!(place, Place::User(_)) == (input["about"] == "user");
            let place = match id {
                Some(id) => place_of(id)?,
                None => places.all().find(about_user).or_else(|| places.all().next()).context("there is no memory here")?,
            };
            let (id, old) = hub.db.remember(place, id, text, Some(session))?;
            let text = hub.db.notes(place)?.into_iter().find(|note| note.id == id).map(|note| note.text);
            (
                Entry::Memory { id, user: matches!(place, Place::User(_)), text, old },
                format!("Kept as note {id}. The user sees it."),
            )
        }
        FORGET => {
            let id = number(&input["note"]).context("note is missing")?;
            let place = place_of(id)?;
            let old = hub.db.notes(place)?.into_iter().find(|note| note.id == id).map(|note| note.text);
            hub.db.forget(id)?;
            (Entry::Memory { id, user: matches!(place, Place::User(_)), text: None, old }, "Forgotten.".into())
        }
        _ => bail!("there is no such tool"),
    };
    hub.db.append(session, Some(turn), &entry)?;
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use maisbot_protocol::{AccessKind, NewProject};

    use super::*;
    use crate::tests::{login, start};

    #[tokio::test(flavor = "multi_thread")]
    async fn notes_reach_only_the_right_sessions() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let project = |name: &str| {
            let new = NewProject { name: name.into(), folder: None, network: Default::default(), machine: true };
            hub.db.create_project(&who.user, &new, None).unwrap()
        };
        let (a, b, chats) = (project("a"), project("b"), hub.db.chats(&who.user).unwrap());
        let [one, two, chat] = [&a, &b, &chats].map(|project| hub.db.create_session(project, "x", None, None).unwrap());
        for session in [&one, &two, &chat] {
            hub.db.queue_turn(session, None, ("own", "Own"), None, "x", &[], &[], None, Default::default()).unwrap();
        }
        let call = |session: &str, name: &str, input: Value| super::call(&hub, (session, 1), name, &input);
        call(&one, REMEMBER, json!({"text": "Tests  with just", "source": "work"})).unwrap();
        call(&one, REMEMBER, json!({"text": "Speaks German", "source": "user", "about": "user"})).unwrap();
        assert!(call(&one, REMEMBER, json!({"text": "Tests with just", "source": "work"})).is_err());

        let hint = |session: &str| hub.memory_hint(session).unwrap().unwrap_or_default();
        assert!(hint(&one).contains("[1] Tests with just") && hint(&one).contains("[2] Speaks German"));
        assert!(!hint(&two).contains("just") && hint(&two).contains("German"));
        assert!(hint(&chat).contains("German"));
        // Another project cannot change it.
        assert!(call(&two, FORGET, json!({"note": 1})).is_err());
        call(&one, REMEMBER, json!({"text": "Tests with make", "source": "user", "replaces": "[1]"})).unwrap();
        assert!(hint(&one).contains("[1] Tests with make"));

        // Others in the project do not hear about the owner.
        hub.db.add_member(&a, "other").unwrap();
        assert!(hint(&one).contains("make") && !hint(&one).contains("German"));
        hub.db.switch(&one, MEMORY, Some(false)).unwrap();
        assert_eq!((hint(&one), hub.memory_places(&one).unwrap()), (String::new(), None));
        assert!(call(&one, FORGET, json!({"note": 1})).is_err());
        call(&chat, FORGET, json!({"note": 2})).unwrap();
        assert_eq!(hint(&chat), "");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn what_others_may_have_written_is_asked() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let session = hub.db.create_session(&hub.db.chats(&who.user).unwrap(), "x", None, None).unwrap();
        let asks = |source: &str| question(&hub, &session, REMEMBER, &json!({"text": "a", "source": source})).unwrap().is_some();
        assert!(asks("read") && asks("?") && !asks("user") && !asks("work"));
        let page = Entry::Tool { name: "search_web".into(), detail: String::new(), id: String::new(), more: String::new() };
        hub.db.append(&session, None, &page).unwrap();
        assert!(asks("user"));
    }

    #[test]
    fn the_memory_stays_small() {
        let db = Db::memory();
        let place = Place::Project("p");
        assert!(db.remember(place, None, &"a".repeat(NOTE + 1), None).is_err() && db.remember(place, None, " ", None).is_err());
        let mut count = 0;
        while db.remember(place, None, &format!("{count:0>300}"), None).is_ok() {
            count += 1;
        }
        assert_eq!(count, PROJECT / NOTE);
        // A note that gets shorter still fits.
        assert!(db.remember(place, Some(1), "short", None).is_ok());
    }
}
