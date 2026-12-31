//! Work that begins by itself: at a time, after a task or when a service has crashed.
use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, bail, ensure};
use futures_util::future::join_all;
use jiff::{Timestamp, tz::TimeZone};
use maisbot_protocol::{Automation, Entry, Service, Task, Trigger, TurnRequest};
use rusqlite::{OptionalExtension, Row, params};

use crate::{
    ApiError, Hub,
    connectors::cut,
    db::{Db, now},
    services, tasks, turns,
};

const HOUR: i64 = 3_600_000;
const NAME: usize = 100;
const TEXT: usize = 8_000;
const COUNT: i64 = 50;
/// A service that crashes again and again would use up the AI.
const CRASHES_AN_HOUR: i64 = 3;
/// What ends sooner never ran; whoever started it has seen that.
const RAN: i64 = 3_000;
/// What stands above messages that nobody typed.
pub const BY: &str = "automation";

const COLUMNS: &str = "id, project, name, text, on_what, ai, model, enabled, next, last, session, vm, chat";

fn read(row: &Row) -> rusqlite::Result<Automation> {
    let trigger: String = row.get(4)?;
    Ok(Automation {
        id: row.get(0)?,
        project: row.get(1)?,
        name: row.get(2)?,
        text: row.get(3)?,
        trigger: serde_json::from_str(&trigger)
            .map_err(|error| rusqlite::Error::FromSqlConversionFailure(4, rusqlite::types::Type::Text, error.into()))?,
        ai: row.get(5)?,
        model: row.get(6)?,
        enabled: row.get(7)?,
        next: row.get(8)?,
        last: row.get(9)?,
        session: row.get(10)?,
        vm: row.get(11)?,
        chat: row.get(12)?,
    })
}

/// When a trigger is due after `now`. Nothing if it does not depend on the time.
fn next(trigger: &Trigger, now: i64) -> Result<Option<i64>> {
    match trigger {
        Trigger::Every { hours } => {
            ensure!((1..=24 * 7).contains(hours), "the pause must be 1 to 168 hours");
            Ok(Some(now + i64::from(*hours) * HOUR))
        }
        Trigger::Time { at, days, zone } => {
            ensure!(*at < 24 * 60 && days.iter().any(|day| (1..=7).contains(day)), "choose a time and at least one day");
            let zone = TimeZone::get(zone).context("unknown time zone")?;
            let mut date = Timestamp::from_millisecond(now)?.to_zoned_datetime(zone.clone()).date();
            // The time of today may be over, so the same day of the next week counts too.
            for _ in 0..8 {
                let time = date.at((at / 60) as i8, (at % 60) as i8, 0, 0).to_zoned_datetime(zone.clone())?;
                let time = time.timestamp().as_millisecond();
                if time > now && days.contains(&(date.weekday().to_monday_one_offset() as u8)) {
                    return Ok(Some(time));
                }
                date = date.tomorrow()?;
            }
            bail!("this time never comes")
        }
        Trigger::TaskDone | Trigger::ServiceFailed => Ok(None),
    }
}

impl Db {
    pub fn all_automations(&self, user: &str) -> Result<Vec<Automation>> {
        self.find_automations("project IN (SELECT project FROM members WHERE user = ?1)", user)
    }

    fn find_automations(&self, filter: &str, value: &str) -> Result<Vec<Automation>> {
        self.read(|connection| {
            let mut statement =
                connection.prepare_cached(&format!("SELECT {COLUMNS} FROM automations WHERE {filter} ORDER BY id"))?;
            Ok(statement.query_map([value], read)?.collect::<Result<_, _>>()?)
        })
    }

    pub fn automation(&self, project: &str, id: i64) -> Result<Automation> {
        self.read(|connection| {
            let sql = format!("SELECT {COLUMNS} FROM automations WHERE project = ?1 AND id = ?2");
            connection.query_row(&sql, params![project, id], read).optional()?.context("there is no such automation")
        })
    }

    pub fn project_of_automation(&self, id: i64) -> Result<String> {
        self.read(|connection| {
            let project = connection.query_row("SELECT project FROM automations WHERE id = ?1", [id], |row| row.get(0));
            project.optional()?.context("there is no such automation")
        })
    }

    /// Adds it if its number is 0. Another project than before is a move.
    pub fn save_automation(&self, new: &Automation) -> Result<i64> {
        let name = new.name.trim();
        ensure!(!name.is_empty() && name.chars().count() <= NAME, "the name has 1 to {NAME} characters");
        ensure!(!new.text.trim().is_empty() && new.text.chars().count() <= TEXT, "the text has 1 to {TEXT} characters");
        let next = next(&new.trigger, now())?.filter(|_| new.enabled);
        let trigger = serde_json::to_string(&new.trigger)?;
        let vm = new.vm.as_ref().filter(|_| !new.trigger.is_event());
        self.write(|tx| {
            if let Some(vm) = vm {
                let sql = "SELECT EXISTS (SELECT 1 FROM sessions WHERE id = ?1 AND project = ?2 AND NOT planner)";
                let known: bool = tx.query_row(sql, [vm, &new.project], |row| row.get(0))?;
                ensure!(known, "there is no such VM in this project");
            }
            let sql = "SELECT count(*) FROM automations WHERE project = ?1 AND id != ?2";
            let others: i64 = tx.query_row(sql, params![new.project, new.id], |row| row.get(0))?;
            ensure!(others < COUNT, "a project has at most {COUNT} automations");
            if new.id == 0 {
                tx.execute(
                    "INSERT INTO automations (project, name, text, on_what, ai, model, enabled, next, vm)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![new.project, name, new.text.trim(), trigger, new.ai, new.model, new.enabled, next, vm],
                )?;
                return Ok(tx.last_insert_rowid());
            }
            // A VM of the user must not be taken for one that it made for itself, which goes with the next run.
            tx.execute(
                "UPDATE automations SET session = NULL, chat = NULL
                 WHERE id = ?2 AND (project != ?1 OR vm IS NOT ?3 OR on_what ->> 'type' != ?4 ->> 'type')",
                params![new.project, new.id, vm, trigger],
            )?;
            let changed = tx.execute(
                "UPDATE automations SET project = ?1, name = ?3, text = ?4, on_what = ?5, ai = ?6, model = ?7, enabled = ?8, next = ?9, vm = ?10, hour = 0
                 WHERE id = ?2",
                params![new.project, new.id, name, new.text.trim(), trigger, new.ai, new.model, new.enabled, next, vm],
            )?;
            ensure!(changed == 1, "there is no such automation");
            Ok(new.id)
        })
    }

    pub fn delete_automation(&self, project: &str, id: i64) -> Result<()> {
        self.write(|tx| {
            Ok(tx.execute("DELETE FROM automations WHERE project = ?1 AND id = ?2", params![project, id]).map(drop)?)
        })
    }

    fn automation_ran(&self, id: i64, session: &str, chat: i64) -> Result<()> {
        self.write(|tx| {
            let sql = "UPDATE automations SET last = ?2, session = ?3, chat = ?4 WHERE id = ?1";
            Ok(tx.execute(sql, params![id, now(), session, chat]).map(drop)?)
        })
    }

    /// Those that are due, each only once.
    fn due(&self, at: i64) -> Result<Vec<Automation>> {
        const DUE: &str = "enabled AND next <= CAST(?1 AS INTEGER)";
        // Mostly there is none, and a write would tell every client.
        let due = self.find_automations(DUE, &at.to_string())?;
        for one in &due {
            let next = next(&one.trigger, at).unwrap_or_default();
            self.write(|tx| {
                Ok(tx.execute("UPDATE automations SET next = ?2 WHERE id = ?1", params![one.id, next]).map(drop)?)
            })?;
        }
        Ok(due)
    }

    /// Counts a crash. False if there were too many within an hour; then the automation is switched off.
    fn may_repair(&self, id: i64) -> Result<bool> {
        self.write(|tx| {
            let hour = now() / HOUR;
            tx.execute("UPDATE automations SET runs = iif(hour = ?2, runs + 1, 1), hour = ?2 WHERE id = ?1", params![id, hour])?;
            let runs: i64 = tx.query_row("SELECT runs FROM automations WHERE id = ?1", [id], |row| row.get(0))?;
            if runs > CRASHES_AN_HOUR {
                tx.execute("UPDATE automations SET enabled = 0 WHERE id = ?1", [id])?;
            }
            Ok(runs <= CRASHES_AN_HOUR)
        })
    }

    /// Whether this end of the service is new.
    fn service_failed(&self, session: &str, name: &str, ended: i64) -> Result<bool> {
        let known: Option<i64> = self.read(|connection| {
            let sql = "SELECT failed FROM services WHERE session = ?1 AND name = ?2 AND wanted";
            Ok(connection.query_row(sql, [session, name], |row| row.get(0)).optional()?)
        })?;
        if known.is_none_or(|known| known == ended) {
            return Ok(false);
        }
        self.write(|tx| {
            let sql = "UPDATE services SET failed = ?3 WHERE session = ?1 AND name = ?2";
            Ok(tx.execute(sql, params![session, name, ended])? == 1)
        })
    }
}

/// Gives the AI its text in a chat of its own: in this session, in the one of the automation or in a new one.
async fn work(hub: &Arc<Hub>, one: &Automation, there: Option<&str>, reason: &str) -> Result<()> {
    let there = there.or(one.vm.as_deref());
    let session = match there {
        Some(session) => session.to_owned(),
        None => tasks::fresh_session(hub, &one.project, &one.name, None).await?,
    };
    if let Some(last) = one.session.as_ref().filter(|last| **last != session)
        && there.is_none()
        && !hub.db.has_changes(last)?
    {
        // Runs that changed nothing would only pile up. One that is still at work stays.
        hub.put_away(last).await.ok();
    }
    let prompt = if reason.is_empty() { one.text.clone() } else { format!("{}\n\n{reason}", one.text) };
    let chat = hub.db.new_chat(&session, &one.name)?;
    hub.db.automation_ran(one.id, &session, chat)?;
    let request = TurnRequest {
        session: session.clone(),
        chat: Some(chat),
        ai: one.ai.clone(),
        model: one.model.clone(),
        prompt,
        ..Default::default()
    };
    hub.queue(&request, Some(BY)).map_err(|ApiError(_, reason)| anyhow::anyhow!(reason))?;
    turns::start(hub, &session)
}

/// Like `work`; what goes wrong stands in the planner of the project.
async fn run(hub: &Arc<Hub>, one: &Automation, there: Option<&str>, reason: &str) {
    if let Err(error) = work(hub, one, there, reason).await {
        let text = format!("the automation {} could not start: {error:#}", one.name);
        let note = || hub.db.append(&hub.db.planner_of(&one.project)?.context("no planner")?, None, &Entry::Note { text });
        if let Err(error) = note() {
            tracing::warn!("automations: {error:#}");
        }
    }
}

/// The user wants to see it work.
pub async fn run_now(hub: &Arc<Hub>, project: &str, id: i64) -> Result<()> {
    let one = hub.db.automation(project, id)?;
    if one.trigger == Trigger::ServiceFailed {
        bail!("this one begins only when a service has crashed");
    }
    work(hub, &one, None, "").await
}

pub async fn task_done(hub: &Arc<Hub>, task: &Task) -> Result<()> {
    let reason = format!("[The task \"{}\" is done. You work on in the same VM.]", task.title);
    for one in hub.db.find_automations("project = ?1 AND enabled", &task.project)? {
        if one.trigger == Trigger::TaskDone {
            run(hub, &one, task.session.as_deref(), &reason).await;
        }
    }
    Ok(())
}

/// Tells about services that ended although nobody stopped them.
async fn look_at_services(hub: &Arc<Hub>) -> Result<()> {
    let links: Vec<_> = hub.runners.borrow().values().cloned().collect();
    let mut sessions = Vec::new();
    for link in links {
        for session in hub.db.with_services(&link.id)? {
            // An AI that is at work may stop and start them itself.
            if hub.running_machine(&session)?.is_some() && !hub.db.is_busy(&session)? {
                sessions.push(session);
            }
        }
    }
    let look = async |session: &String| {
        let found = services::list(hub, session).await?;
        for service in found.all.iter().filter(|service| crashed(service)) {
            if hub.db.service_failed(session, &service.name, service.ended.unwrap_or_default())? {
                service_failed(hub, session, service).await?;
            }
        }
        anyhow::Ok(())
    };
    for result in join_all(sessions.iter().map(look)).await {
        result?;
    }
    Ok(())
}

fn crashed(service: &Service) -> bool {
    let ran = service.ended.unwrap_or_default() - service.started >= RAN;
    !service.runs && !service.stopped && service.code.is_some_and(|code| code != 0) && ran
}

async fn service_failed(hub: &Arc<Hub>, session: &str, service: &Service) -> Result<()> {
    let (name, code) = (&service.name, service.code.unwrap_or_default());
    hub.db.append(session, None, &Entry::Note { text: format!("the service {name} has crashed with code {code}") })?;
    let output = services::log(hub, session, name).await.unwrap_or_default();
    let end = output.char_indices().rev().nth(3_000).map_or(0, |(at, _)| at);
    let reason = format!(
        "[The service \"{name}\" in this session has crashed with code {code}. Its command: {}\nThe end of its output:\n{}]",
        cut(&service.command, 500),
        &output[end..]
    );
    for one in hub.db.find_automations("project = ?1 AND enabled", &hub.db.project_of(session)?)? {
        if one.trigger != Trigger::ServiceFailed {
            continue;
        }
        if hub.db.may_repair(one.id)? {
            run(hub, &one, Some(session), &reason).await;
        } else {
            let text = format!("the automation {} is switched off, because the service crashes again and again", one.name);
            hub.db.append(session, None, &Entry::Note { text })?;
        }
    }
    Ok(())
}

async fn look_at_time(hub: &Arc<Hub>) -> Result<()> {
    for one in hub.db.due(now())? {
        // The last one has not even finished.
        let busy = one.chat.map_or(Ok(false), |chat| hub.db.is_chat_busy(chat))?;
        if !busy {
            run(hub, &one, None, "").await;
        }
    }
    Ok(())
}

/// Runs for as long as the hub.
pub async fn clock(hub: Arc<Hub>, pause: Duration) {
    loop {
        tokio::time::sleep(pause).await;
        for result in [look_at_time(&hub).await, look_at_services(&hub).await] {
            if let Err(error) = result {
                tracing::warn!("automations: {error:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use maisbot_protocol::{AccessKind, NewSession};
    use serde_json::json;

    use super::*;
    use crate::tests::{login, start};

    fn at(text: &str) -> i64 {
        text.parse::<Timestamp>().unwrap().as_millisecond()
    }

    #[test]
    fn times_follow_the_zone_of_the_user() {
        let six = |days: &[u8]| Trigger::Time { at: 360, days: days.into(), zone: "Europe/Berlin".into() };
        // A Tuesday.
        let now = at("2026-12-29T22:00:00Z");
        assert_eq!(next(&six(&[1, 2, 3, 4, 5, 6, 7]), now).unwrap(), Some(at("2026-12-30T05:00:00Z")));
        assert_eq!(next(&six(&[1]), now).unwrap(), Some(at("2027-01-04T05:00:00Z")));
        // Later on the same day, a week later, and in summer.
        assert_eq!(next(&six(&[2]), at("2026-12-29T01:00:00Z")).unwrap(), Some(at("2026-12-29T05:00:00Z")));
        assert_eq!(next(&six(&[2]), now).unwrap(), Some(at("2027-01-05T05:00:00Z")));
        assert_eq!(next(&six(&[1]), at("2027-07-04T12:00:00Z")).unwrap(), Some(at("2027-07-05T04:00:00Z")));
        assert_eq!(next(&Trigger::Every { hours: 2 }, 0).unwrap(), Some(2 * HOUR));
        assert_eq!(next(&Trigger::TaskDone, 0).unwrap(), None);
        for wrong in [six(&[]), Trigger::Every { hours: 0 }, Trigger::Time { at: 1, days: vec![1], zone: "x".into() }] {
            assert!(next(&wrong, 0).is_err());
        }
    }

    #[test]
    fn only_real_crashes_count() {
        let ended =
            |started, code, stopped| Service { started, ended: Some(10_000), code: Some(code), stopped, ..Default::default() };
        assert!(crashed(&ended(0, 1, false)));
        assert!(!crashed(&ended(0, 0, false)) && !crashed(&ended(0, 1, true)) && !crashed(&ended(9_000, 127, false)));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn automations_begin_when_they_are_due() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let project = hub.create_project(&who, &serde_json::from_value(json!({"name": "a"})).unwrap()).await.unwrap();
        let mut one = Automation {
            id: 0,
            project: project.clone(),
            name: "Look".into(),
            text: "look".into(),
            trigger: Trigger::Every { hours: 1 },
            ai: "codex".into(),
            model: None,
            enabled: true,
            next: None,
            last: None,
            session: None,
            vm: None,
            chat: None,
        };
        one.id = hub.db.save_automation(&one).unwrap();
        assert!(hub.db.due(now()).unwrap().is_empty());
        let later = now() + 2 * HOUR;
        assert_eq!(hub.db.due(later).unwrap().len(), 1);
        assert!(hub.db.due(later).unwrap().is_empty());
        run_now(&hub, &project, one.id).await.unwrap();
        let session = hub.db.automation(&project, one.id).unwrap().session.unwrap();
        let chat = hub.db.last_chat(&session).unwrap();
        assert_eq!(hub.db.began_by(chat).unwrap().as_deref(), Some(BY));
        assert!(hub.db.is_chat_busy(chat).unwrap());
        assert_eq!((0..4).map(|_| hub.db.may_repair(one.id).unwrap()).collect::<Vec<_>>(), [true, true, true, false]);
        assert!(!hub.db.automation(&project, one.id).unwrap().enabled);
        assert!(hub.db.save_automation(&Automation { name: " ".into(), ..one.clone() }).is_err());
        assert!(hub.db.automation("other", one.id).is_err());
        assert_eq!(hub.db.all_automations(&who.user).unwrap().len(), 1);
        // In a VM of the user every run is a chat of its own, and the VM stays when another choice is made.
        let new = NewSession { project: Some(project.clone()), title: "Mine".into(), device: None, tools: Default::default() };
        let vm = hub.create_session(&who, &new).await.unwrap();
        one = Automation { vm: Some(vm.clone()), ..one };
        hub.db.save_automation(&one).unwrap();
        assert_eq!(hub.db.automation(&project, one.id).unwrap().session, None);
        run_now(&hub, &project, one.id).await.unwrap();
        let first = hub.db.automation(&project, one.id).unwrap();
        run_now(&hub, &project, one.id).await.unwrap();
        let second = hub.db.automation(&project, one.id).unwrap();
        assert_eq!((first.session.as_ref(), second.session.as_ref()), (Some(&vm), Some(&vm)));
        assert_ne!(first.chat, second.chat);
        assert!(hub.db.save_automation(&Automation { vm: Some("other".into()), ..one.clone() }).is_err());
        hub.db.save_automation(&Automation { vm: None, ..one.clone() }).unwrap();
        assert_eq!(hub.db.automation(&project, one.id).unwrap().session, None);
        // Moved to another project it needs another VM, and the last run stays where it was.
        let other = hub.create_project(&who, &serde_json::from_value(json!({"name": "b"})).unwrap()).await.unwrap();
        run_now(&hub, &project, one.id).await.unwrap();
        assert!(hub.db.save_automation(&Automation { project: other.clone(), ..one.clone() }).is_err());
        hub.db.save_automation(&Automation { project: other.clone(), vm: None, ..one.clone() }).unwrap();
        assert_eq!(hub.db.project_of_automation(one.id).unwrap(), other);
        assert!(hub.db.automation(&project, one.id).is_err());
        assert_eq!(hub.db.automation(&other, one.id).unwrap().session, None);
        hub.db.save_automation(&one).unwrap();
        hub.delete_session(&who, &vm).await.unwrap();
        let left = hub.db.automation(&project, one.id).unwrap();
        assert_eq!((left.vm, left.enabled, left.next), (None, false, None));
        hub.db.delete_automation(&project, one.id).unwrap();
        assert!(hub.db.all_automations(&who.user).unwrap().is_empty());
    }
}
