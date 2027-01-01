//! Runs the turns of all sessions: one at a time per session, independent of any client.
use std::{collections::HashSet, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use maisbot_protocol::{Agent, AgentEvent, Entry, Picture, SearchWith, ToBridge, Turn};
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    Draft, Grant, Hub, command,
    connectors::Toolbox,
    db::TurnRow,
    history::{self, with_missed},
    plugins, random_code, room,
    runner_link::Link,
    skills, talk, tasks,
};

/// Tells an agent without a VM what it is there for.
const ONLY_CHAT: &str = "This is only a chat: there is no machine, so you have no files and cannot run commands. Answer in \
    the chat itself. If a task needs files or commands, say that the user can turn them on in the settings of the project.";

/// A cancelled command gets 2 s to end; only then the files are final.
const COMMANDS_END: Duration = Duration::from_secs(3);

/// Larger rules are left out; an agent can still read the file itself.
const RULES_LIMIT: usize = 64 * 1024;

/// How many pictures of messages to other AIs come along.
const EARLIER_PICTURES: usize = 3;

/// Starts the next waiting turn of the session unless one is running.
pub fn start(hub: &Arc<Hub>, session: &str) -> Result<()> {
    let mut state = hub.state.lock().unwrap();
    if state.working.contains_key(session) {
        return Ok(());
    }
    if let Some(turn) = hub.db.start_next(session)? {
        let (stop, stopped) = oneshot::channel();
        state.working.insert(session.into(), stop);
        tokio::spawn(run(hub.clone(), turn, stopped));
    }
    Ok(())
}

/// Ends the turn that runs in the session, or only one of this chat.
pub fn stop(hub: &Hub, session: &str, chat: Option<i64>) {
    if chat.is_some() && hub.db.running_chat(session).ok().flatten() != chat {
        return;
    }
    // The entry stays until the turn has cleaned up, so the next one cannot overlap.
    if let Some(stop) = hub.state.lock().unwrap().working.get_mut(session) {
        std::mem::replace(stop, oneshot::channel().0).send(()).ok();
    }
}

async fn run(hub: Arc<Hub>, turn: TurnRow, stopped: oneshot::Receiver<()>) {
    let end = tokio::select! {
        result = work(&hub, &turn) => result.unwrap_or_else(|error| Entry::Failed { error: format!("{error:#}") }),
        _ = stopped => Entry::Stopped,
    };
    sums_up(&hub, turn.chat, false);
    // What the AI had written before it was cut off is worth keeping.
    let mut begun = None;
    hub.drafts.send_if_modified(|all| {
        begun = all.remove(&turn.chat);
        begun.is_some()
    });
    if let Some(Draft { text, .. }) = begun.filter(|draft| !draft.text.trim().is_empty()) {
        hub.db.append(&turn.session, Some(turn.id), &Entry::Text { text }).ok();
    }
    // The answer is safe before anything else can go wrong.
    if let Err(error) = hub.db.end_turn(&turn.session, turn.id, &end) {
        tracing::error!(turn = turn.id, "could not store the end of the turn: {error:#}");
    }
    if !matches!(end, Entry::Done { .. }) {
        tokio::time::sleep(COMMANDS_END).await;
    }
    let device = hub.db.device_of(&turn.session).ok().flatten();
    let link = device.and_then(|(id, _)| hub.runners.borrow().get(&id).cloned());
    if let Some(link) = link
        && *link.ready(&turn.session).lock().await
    {
        save(&hub, &link, &turn.session, Some(turn.id)).await;
    }
    hub.state.lock().unwrap().working.remove(&turn.session);
    // Nothing was done or answered there.
    if !turn.wish.summarize {
        plugins::task_ended(&hub, &turn, &end);
        tasks::turn_ended(&hub, &turn, &end);
    }
    if let Err(error) = start(&hub, &turn.session) {
        tracing::error!(session = turn.session, "could not start the next turn: {error:#}");
    }
}

/// Interfaces show it as long as it lasts.
fn sums_up(hub: &Hub, chat: i64, now: bool) {
    let change = |all: &mut HashSet<i64>| if now { all.insert(chat) } else { all.remove(&chat) };
    hub.summing.send_if_modified(change);
}

/// Files that cannot be stored are no reason to stop working, but the user must know.
async fn save(hub: &Hub, link: &Arc<Link>, session: &str, turn: Option<i64>) {
    if let Err(error) = hub.save_files(link, session, turn).await {
        tracing::warn!(session, "files not stored: {error:#}");
        let text = format!("the files could not be stored: {error:#}");
        hub.db.append(session, turn, &Entry::Note { text }).ok();
    }
}

/// What a turn holds while it runs. Dropping it takes the agent's access to the VM away.
struct Access<'a> {
    hub: &'a Hub,
    turn: i64,
    token: String,
    bridge: mpsc::UnboundedSender<ToBridge>,
}

impl Drop for Access<'_> {
    fn drop(&mut self) {
        let mut state = self.hub.state.lock().unwrap();
        state.tokens.remove(&self.token);
        state.turns.remove(&self.turn);
        // For a finished turn this does nothing.
        self.bridge.send(ToBridge::Cancel { turn: self.turn }).ok();
    }
}

/// The pictures of the message, after the newest ones that the AI missed. Also returns how many those are.
fn pictures(hub: &Hub, turn: &TurnRow, own: &[String], missed: &[Entry]) -> Result<(Vec<Picture>, usize)> {
    let ids = missed.iter().filter_map(|entry| match entry {
        Entry::User { pictures, .. } => Some(pictures),
        _ => None,
    });
    let ids: Vec<_> = ids.flatten().collect();
    let earlier = &ids[ids.len().saturating_sub(EARLIER_PICTURES)..];
    let load = |id: &String| hub.db.picture(&turn.session, id).transpose();
    let mut pictures = earlier.iter().copied().filter_map(load).collect::<Result<Vec<_>>>()?;
    while pictures.iter().map(|picture| picture.data.len()).sum::<usize>() > Picture::LIMIT {
        pictures.remove(0);
    }
    let count = pictures.len();
    for id in own {
        pictures.extend(hub.db.picture(&turn.session, id)?);
    }
    Ok((pictures, count))
}

/// The project's own rules, from the file for this agent or else from the one for the other.
async fn rules(hub: &Hub, turn: &TurnRow, agent: Agent) -> Result<Option<String>> {
    let Some(live) = hub.db.live(&turn.session)? else { return Ok(None) };
    let place = hub.place(&turn.session)?;
    let names = match agent {
        Agent::Claude => ["CLAUDE.md", "AGENTS.md"],
        Agent::Codex => ["AGENTS.md", "CLAUDE.md"],
    };
    for name in names {
        if let Some(text) = hub.files.read(&place, &live.commit, name, RULES_LIMIT).await?
            && !text.trim().is_empty()
        {
            return Ok(Some(format!("Rules of this project from its file {name}:\n\n{text}")));
        }
    }
    Ok(None)
}

async fn work(hub: &Arc<Hub>, turn: &TurnRow) -> Result<Entry> {
    let (agent, mut server) = hub.agent_of(turn)?;
    let record = |entry: Entry| hub.db.append(&turn.session, Some(turn.id), &entry);
    if !turn.wish.summarize
        && let Some(reason) = hub.missing_device(&turn.session)?
    {
        record(Entry::Waiting { reason })?;
    }
    // First the device, so a missing one does not take a place from others.
    let summarize = turn.wish.summarize;
    let (machine, planner) = (hub.db.has_machine(&turn.session)? && !summarize, hub.db.is_planner(&turn.session)?);
    if machine {
        hub.device(&turn.session).await?;
    }
    let _place = match hub.places.clone().try_acquire_owned() {
        Ok(place) => place,
        Err(_) => {
            record(Entry::Waiting { reason: format!("{} agents are already working", hub.max_agents) })?;
            hub.places.clone().acquire_owned().await?
        }
    };
    let link = if machine { Some(hub.machine(&turn.session, true).await?) } else { None };
    if let Some(link) = &link {
        // Changes without a state yet, for example of a turn that was cut off, get their own state.
        save(hub, link, &turn.session, None).await;
    }
    if hub.bridge.borrow().is_none() {
        record(Entry::Waiting { reason: "the agents are starting".into() })?;
    }
    // A project that may not reach the whole internet must not get around that.
    let web = hub.may_web(&turn.session)?;
    let bridge = hub.bridge.subscribe().wait_for(Option::is_some).await?.clone().context("no agents")?;

    if let Some(server) = &mut server {
        let found = room::ask(server, turn.model.as_deref().unwrap_or_default()).await;
        server.context = Some(room::agree(server.context, found));
        if found.is_some_and(|found| found < room::LITTLE) && hub.db.thread(turn.chat, &turn.ai)?.is_none() {
            record(Entry::Note { text: room::TOO_LITTLE.into() })?;
        }
    }

    let (toolbox, problems) = Toolbox::open(hub, link.as_ref(), &turn.session).await?;
    for text in problems {
        record(Entry::Note { text })?;
    }
    let tools = toolbox.version();
    let hint = machine.then(|| command::hint(&toolbox));
    let (toolbox, over) = (Arc::new(toolbox), watch::Sender::new(()));
    let commands = command::serve(hub.clone(), turn.session.clone(), turn.id, toolbox.clone(), over.subscribe());
    let token = random_code();
    let (tx, mut events) = mpsc::unbounded_channel();
    {
        let mut state = hub.state.lock().unwrap();
        state.turns.insert(turn.id, tx);
        let (session, turn) = (turn.session.clone(), turn.id);
        state.tokens.insert(token.clone(), Grant { session, turn, toolbox, alive: over });
    }
    let _access = Access { hub, turn: turn.id, token: token.clone(), bridge: bridge.clone() };
    let missed = hub.db.missed(turn)?;
    let (own, documents) = hub.db.attached_to(turn.id)?;
    let (mut pictures, earlier) = pictures(hub, turn, &own, &missed)?;
    let mut prompt = turn.prompt.clone();
    if prompt.trim().is_empty() && !summarize {
        prompt = if documents.is_empty() { "Look at the picture." } else { "Read what is attached and say in short what it is." }
            .into();
    }
    if let Some(link) = &link
        && let Err(error) = hub.put_documents(link, &turn.session).await
    {
        record(Entry::Note { text: format!("the documents are not on the machine: {error:#}") })?;
    }
    let room = Picture::LIMIT.saturating_sub(pictures.iter().map(|picture| picture.data.len()).sum());
    let attached = hub.attached(&documents, machine, pictures.len(), room)?;
    pictures.extend(attached.pictures);
    prompt = format!("{}{prompt}{}", attached.text, attached.after);
    if earlier > 0 {
        prompt = format!("[The first {earlier} of the attached pictures are from earlier messages of the user.]\n\n{prompt}");
    }
    let own = if planner {
        Some(tasks::planner_rules(hub, &turn.session)?)
    } else if !machine {
        Some(ONLY_CHAT.into())
    } else {
        tasks::task_rules(hub, turn)?
    };
    // Without them the agent can still work.
    let skills = if machine || planner { hub.skills_of(&turn.session).await.unwrap_or_default() } else { Vec::new() };
    let rules = rules(hub, turn, agent).await?;
    let notes: Vec<_> = own
        .into_iter()
        .chain(turn.wish.plan.then(|| talk::PLANNING.into()))
        .chain(hub.memory_hint(&turn.session)?)
        .chain(hint)
        .chain(rules)
        .chain(skills::hint(&skills))
        .collect();
    // It only sums up what it knows. The rest comes with the next message.
    let up_to_date = missed.is_empty();
    let missed = if summarize { Vec::new() } else { missed };
    let limit = server.as_ref().map_or(history::LIMIT, |server| server.context.unwrap_or(room::USUAL) as usize * 3 / 4);
    let (prompt, earlier) = with_missed(missed, &prompt, limit.min(history::LIMIT), server.is_some());
    let message = Turn {
        id: turn.id,
        session: turn.session.clone(),
        token,
        agent,
        machine,
        server,
        model: turn.model.clone(),
        thread: hub.db.thread(turn.chat, &turn.ai)?,
        prompt,
        pictures,
        rules: Some(notes.join("\n\n")).filter(|notes| !notes.is_empty()),
        tools,
        web,
        search: if web { hub.settle_search()? } else { SearchWith::default() },
        effort: turn.wish.effort,
        plan: turn.wish.plan,
        summarize,
        earlier,
    };
    if bridge.send(ToBridge::Turn(Box::new(message))).is_err() {
        return Ok(Entry::Interrupted);
    }
    let follow = async {
        match &link {
            Some(link) => drop(tokio::join!(hub.follow_files(link, &turn.session), commands)),
            None => std::future::pending().await,
        }
    };
    tokio::pin!(follow);
    let (mut answered, mut drafting, mut drafts, mut context) = (summarize && !up_to_date, false, 0, None);
    loop {
        let event = tokio::select! {
            event = events.recv() => event,
            () = &mut follow => unreachable!("runs until it is dropped"),
        };
        let Some(event) = event else { break };
        // Only an answer proves that the message arrived in the agent's chat.
        if !answered && matches!(event, AgentEvent::Text { .. } | AgentEvent::Tool { .. } | AgentEvent::Done { .. }) {
            answered = true;
            hub.db.set_seen(turn)?;
        }
        sums_up(hub, turn.chat, matches!(event, AgentEvent::SummingUp));
        if let AgentEvent::Delta { text } = event {
            drafts += u64::from(!drafting);
            drafting = true;
            hub.drafts.send_modify(|all| {
                let draft = all.entry(turn.chat).or_default();
                let number = (turn.id as u64) << 20 | drafts;
                if draft.number != number {
                    *draft = Draft { number, text: String::new() };
                }
                draft.text.push_str(&text);
            });
            continue;
        }
        if matches!(event, AgentEvent::Text { .. } | AgentEvent::Tool { .. }) && std::mem::take(&mut drafting) {
            // Interfaces show the draft until the entry has come.
            hub.drafts.send_if_modified(|all| all.remove(&turn.chat).is_some());
        }
        match event {
            AgentEvent::Thread { id } => hub.db.set_thread(turn.chat, &turn.ai, Some(&id))?,
            AgentEvent::ThreadLost => hub.db.set_thread(turn.chat, &turn.ai, None)?,
            AgentEvent::Text { text } => drop(record(Entry::Text { text })?),
            AgentEvent::Tool { id, name, detail, more } => drop(record(Entry::Tool { id, name, detail, more })?),
            AgentEvent::Output { id, text, failed } => drop(record(Entry::Output { id, text, failed })?),
            AgentEvent::Note { text } => drop(record(Entry::Note { text })?),
            AgentEvent::Delta { .. }
            | AgentEvent::SummingUp
            | AgentEvent::Limits { .. }
            | AgentEvent::Models { .. }
            | AgentEvent::Account { .. }
            | AgentEvent::Login { .. } => {}
            AgentEvent::Summary { text, before, after } => drop(record(Entry::Summary { text, before, after })?),
            AgentEvent::Fill { fill } => context = Some(fill),
            AgentEvent::Done { usage } => return Ok(Entry::Done { usage, context }),
            AgentEvent::Failed { error } => return Ok(Entry::Failed { error }),
        }
    }
    // The agents went away in the middle of the turn.
    Ok(Entry::Interrupted)
}
