//! The connection of an interface: one WebSocket with JSON messages, the same for app and browser.
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, bail};
use axum::extract::ws::{Message, WebSocket};
use base64::{Engine as _, prelude::BASE64_STANDARD};
use futures_util::{SinkExt, StreamExt};
use maisbot_protocol::{
    API_VERSION, AccessKind, Call, ClientMessage, ConsoleInput, DeviceInfo, LOGIN_NEEDED, Login, MAX_CONSOLES, MEMORY, Overview,
    Reply, Role, Scope, ScreenInput, ServerMessage, Tool, TurnStarted, WEB,
};
use serde::Serialize;
use tokio::{
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};

use crate::{
    ApiError, Hub, PING, auth::Caller, automations, bad_request, check_name, check_network, check_size, live, memory::Place,
    preview, services, tasks, turns,
};

/// Changes that come close together are sent as one.
const GATHER: Duration = Duration::from_millis(100);
const PAGE: u32 = 200;
const PATCH_LIMIT: usize = 10 * 1024 * 1024;

/// Ends its task when the client goes away or follows something else.
struct Guard(JoinHandle<()>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub fn text(message: &ServerMessage) -> Message {
    Message::Text(serde_json::to_string(message).expect("messages always serialize").into())
}

/// `browser` is the login of the cookie, if there is one.
pub async fn serve(hub: Arc<Hub>, browser: Option<Caller>, socket: WebSocket) -> Result<()> {
    let (mut sink, mut source) = socket.split();
    let first = timeout(Duration::from_secs(10), source.next()).await?.context("closed before login")??;
    let login = match serde_json::from_slice::<Login>(&first.into_data()) {
        Ok(login) if login.version != API_VERSION => Err("the interface and the hub have different versions"),
        Ok(login) if login.key.is_empty() => browser.ok_or(LOGIN_NEEDED),
        Ok(login) => hub.caller(&login.key).filter(|who| who.kind == AccessKind::App).ok_or(LOGIN_NEEDED),
        Err(_) => Err("unreadable login"),
    };
    let who = match login {
        Ok(who) => who,
        Err(reason) => {
            sink.send(text(&ServerMessage::Refused(reason.into()))).await?;
            bail!(reason);
        }
    };
    let who = &who;
    let revoked = hub.revoked(&who.key);
    tokio::pin!(revoked);
    let mut touch = tokio::time::interval(Duration::from_secs(3600));

    let (to, mut outgoing) = mpsc::channel::<Message>(64);
    let _overview = Guard(tokio::spawn(send_overview(hub.clone(), who.clone(), to.clone())));
    let mut _following = None;
    let mut views = Views { screen: None, consoles: HashMap::new(), to: to.clone() };
    let mut ping = tokio::time::interval(PING);
    let mut last_sign = tokio::time::Instant::now();
    loop {
        tokio::select! {
            Some(message) = outgoing.recv() => sink.send(message).await?,
            () = &mut revoked => {
                sink.send(text(&ServerMessage::Refused(LOGIN_NEEDED.into()))).await?;
                return Ok(());
            }
            _ = touch.tick() => hub.db.touch(&who.key)?,
            _ = ping.tick() => {
                if last_sign.elapsed() > PING * 3 {
                    bail!("client does not answer");
                }
                sink.send(Message::Ping(Default::default())).await?;
            }
            message = source.next() => {
                last_sign = tokio::time::Instant::now();
                let data = match message {
                    Some(Ok(Message::Text(data))) => data,
                    Some(Ok(Message::Close(_))) | None => return Ok(()),
                    Some(Ok(_)) => continue,
                    Some(Err(error)) => return Err(error.into()),
                };
                let ClientMessage { id, call } = serde_json::from_str(&data).context("unreadable message")?;
                let result = match call {
                    Call::Follow { session, chat, after } => hub.may_chat(who, &session, chat, Role::Viewer).map(|()| {
                        _following = Some(Guard(tokio::spawn(follow(hub.clone(), session, chat, after, to.clone()))));
                        Reply::Nothing
                    }),
                    call => match views.handle(&hub, who, &call) {
                        Some(result) => result,
                        // These can take long; the connection stays usable meanwhile. Others keep their order.
                        None if matches!(
                            call,
                            Call::CreateProject(_)
                                | Call::CreateSession(_)
                                | Call::AddDocument { .. }
                                | Call::Document { .. }
                                | Call::SaveTask { .. }
                                | Call::Diff { .. }
                                | Call::SaveFile { .. }
                                | Call::Moments { .. }
                                | Call::Changed { .. }
                                | Call::Folders { .. }
                                | Call::ScanFolder(_)
                                | Call::Apply { .. }
                                | Call::Undo { .. }
                                | Call::SaveGitLogin { .. }
                                | Call::Skills { .. }
                                | Call::Skill { .. }
                                | Call::PreparePush { .. }
                                | Call::Push { .. }
                                | Call::TestConnector { .. }
                                | Call::CheckServer { .. }
                                | Call::LogInConnector { .. }
                                | Call::AwaitLogin { .. }
                                | Call::AwaitProof
                                | Call::FindModels { .. }
                                | Call::TestSearch { .. }
                                | Call::MoveSession { .. }
                                | Call::GoBack { .. }
                                | Call::Fork { .. }
                                | Call::InVm { .. }
                                | Call::StartTasks { .. }
                                | Call::Search { .. }
                                | Call::ArchiveSession { .. }
                                | Call::StopSession { .. }
                                | Call::StartSession { .. }
                                | Call::RestartSession { .. }
                                | Call::RunAutomation { .. }
                                | Call::Services { .. }
                                | Call::StartService { .. }
                                | Call::StopService { .. }
                                | Call::ServiceLog { .. }
                                | Call::DeleteSession { .. }
                                | Call::DeleteProject { .. }
                        ) =>
                        {
                            let (hub, who, to) = (hub.clone(), who.clone(), to.clone());
                            tokio::spawn(async move {
                                let result = answer(&hub, &who, call).await.map_err(|error| error.1);
                                to.send(text(&ServerMessage::Answer { id, result })).await.ok();
                            });
                            continue;
                        }
                        None => answer(&hub, who, call).await,
                    },
                };
                sink.send(text(&ServerMessage::Answer { id, result: result.map_err(|error| error.1) })).await?;
            }
        }
    }
}

/// The screen and the consoles that this client has open.
struct Views {
    screen: Option<(mpsc::Sender<ScreenInput>, Guard)>,
    consoles: HashMap<u8, (mpsc::Sender<ConsoleInput>, Guard)>,
    to: mpsc::Sender<Message>,
}

impl Views {
    /// Nothing if the call is for something else.
    fn handle(&mut self, hub: &Arc<Hub>, who: &Caller, call: &Call) -> Option<Result<Reply, ApiError>> {
        match call {
            Call::OpenScreen { session } => {
                self.screen = None;
                if let Err(error) = hub.may_session(who, session, Role::Editor) {
                    return Some(Err(error));
                }
                let (send, inputs) = mpsc::channel(256);
                let view = live::view(hub.clone(), session.clone(), inputs, self.to.clone());
                self.screen = Some((send, Guard(tokio::spawn(view))));
            }
            Call::Screen(input) => {
                // A full queue means that the screen hangs; more clicks would not help.
                if let Some((send, _)) = &self.screen {
                    send.try_send(input.clone()).ok();
                }
            }
            Call::CloseScreen => self.screen = None,
            Call::OpenConsole { session, number, columns, rows } => {
                self.consoles.remove(number);
                if *number >= MAX_CONSOLES {
                    return Some(Err(bad_request("there are too many consoles")));
                }
                if let Err(error) = hub.may_session(who, session, Role::Editor) {
                    return Some(Err(error));
                }
                let (send, inputs) = mpsc::channel(256);
                let view = live::console(hub.clone(), session.clone(), *number, (*columns, *rows), inputs, self.to.clone());
                self.consoles.insert(*number, (send, Guard(tokio::spawn(view))));
            }
            Call::Console { number, input } => {
                let sent = self.consoles.get(number).is_none_or(|(send, _)| send.try_send(input.clone()).is_ok());
                if !sent {
                    return Some(Err(bad_request("the console does not take more input right now")));
                }
            }
            Call::CloseConsole { number } => drop(self.consoles.remove(number)),
            _ => return None,
        }
        Some(Ok(Reply::Nothing))
    }
}

pub async fn answer(hub: &Arc<Hub>, who: &Caller, call: Call) -> Result<Reply, ApiError> {
    Ok(match call {
        Call::CreateProject(new) => Reply::Created(hub.create_project(who, &new).await?),
        Call::CreateSession(new) => Reply::Created(hub.create_session(who, &new).await?),
        Call::Send(new) => {
            hub.may_session(who, &new.session, Role::Editor)?;
            let (turn, seq) = hub.queue(&new, None)?;
            turns::start(hub, &new.session)?;
            Reply::Started(TurnStarted { turn, seq })
        }
        Call::Stop { session, chat } => {
            hub.may_session(who, &session, Role::Editor)?;
            hub.stop_work(&session, chat)?;
            Reply::Nothing
        }
        Call::Diff { session, from, to } => {
            let patch = hub.session_diff(who, &session, from, to).await?;
            if patch.len() > PATCH_LIMIT {
                return Err(bad_request("the changes are too large to show"));
            }
            Reply::Diff(String::from_utf8_lossy(&patch).into_owned())
        }
        Call::Files { session, at } => Reply::Files(hub.files_at(who, &session, &at).await?),
        Call::Picture { session, id } => {
            hub.may_session(who, &session, Role::Viewer)?;
            Reply::Picture(hub.db.picture(&session, &id)?.ok_or_else(|| bad_request("there is no such picture"))?)
        }
        Call::AddDocument { name, data } => Reply::Document(hub.add_document(who, &name, &data).await?),
        Call::Document { session, id } => {
            hub.may_session(who, &session, Role::Viewer)?;
            let data = hub.db.document(&session, &id)?.ok_or_else(|| bad_request("there is no such document"))?;
            Reply::Data(BASE64_STANDARD.encode(data))
        }
        Call::File { session, path, at } => Reply::File(hub.file_at(who, &session, &path, &at).await?),
        Call::SaveFile { session, path, text, known } => {
            Reply::Written(hub.save_file(who, &session, &path, &text, known.as_deref()).await?)
        }
        Call::Moments { session } => Reply::Moments(hub.moments(who, &session).await?),
        Call::Changed { session, from, to } => Reply::Changed(hub.changed(who, &session, &from, &to).await?),
        Call::ChangeProject { project, name, network, machine, size } => {
            hub.may_project(who, &project, Role::Owner)?;
            check_name(&name)?;
            check_network(&network)?;
            check_size(&size)?;
            if machine && hub.db.chats(&who.user)? == project {
                return Err(bad_request("chats without a project have no files"));
            }
            if !machine && hub.db.folder(&project)?.is_some() {
                return Err(bad_request("a project with a folder needs its files"));
            }
            hub.db.change_project(&project, name.trim(), &network, machine, size)?;
            Reply::Nothing
        }
        Call::RenameSession { session, title } => {
            hub.may_session(who, &session, Role::Editor)?;
            check_name(&title)?;
            hub.db.rename_session(&session, title.trim())?;
            Reply::Nothing
        }
        Call::MoveSession { session, device } => {
            hub.move_session(who, &session, &device).await?;
            Reply::Nothing
        }
        Call::GoBack { session, to, files } => {
            hub.go_back(who, &session, to, files).await?;
            Reply::Nothing
        }
        Call::Fork { session, chat, to } => Reply::Created(hub.fork(who, &session, chat, to).await?),
        Call::DeleteSession { session } => {
            hub.delete_session(who, &session).await?;
            Reply::Nothing
        }
        Call::DeleteProject { project } => {
            hub.delete_project(who, &project).await?;
            Reply::Nothing
        }
        Call::Usage { since } => Reply::Usage(hub.db.usage(&who.user, since)?),
        Call::Load { after } => Reply::Load(hub.load(who, after)?),
        Call::Folders { device, path } => Reply::Folders(hub.list_folders(who, &device, path).await?),
        Call::ScanFolder(place) => Reply::Folder(hub.scan_folder(who, place).await?),
        Call::Apply { session, commit } => {
            let (plan, commit) = hub.apply(who, &session, commit).await?;
            Reply::Plan { plan, commit }
        }
        Call::Skills { project } => {
            hub.may_project(who, &project, Role::Viewer)?;
            Reply::Skills(hub.project_skills(&project).await?)
        }
        Call::Skill { project, path } => {
            hub.may_project(who, &project, Role::Viewer)?;
            Reply::File(hub.read_skill(&project, &path).await?)
        }
        Call::SetGit { project, address } => {
            hub.set_git(who, &project, &address)?;
            Reply::Nothing
        }
        Call::SaveGitLogin { login, secret } => {
            hub.save_git_login(who, login, &secret).await?;
            Reply::Nothing
        }
        Call::DeleteGitLogin { host } => {
            hub.db.delete_git_login(&who.user, &host)?;
            Reply::Nothing
        }
        Call::PreparePush { session, branch, message } => {
            Reply::Publish(hub.prepare_push(who, &session, branch.as_deref(), message.as_deref()).await?)
        }
        Call::Push { session, branch, commit, pull } => {
            Reply::Published(hub.publish(who, &session, &branch, &commit, pull).await?)
        }
        Call::Undo { session } => Reply::Undone(hub.undo(who, &session, true).await?),
        Call::InVm { session } => {
            hub.may_session(who, &session, Role::Editor)?;
            Reply::InVm(preview::in_vm(hub, &session).await?)
        }
        Call::SaveTask { project, id, title, text, vm } => {
            hub.may_project(who, &project, Role::Editor)?;
            match id {
                Some(id) => tasks::change(hub, &project, id, tasks::NewTask { title, text, vm }).await?,
                None => drop(tasks::add(hub, &project, vec![tasks::NewTask { title, text, vm }]).await?),
            }
            Reply::Nothing
        }
        Call::DeleteTask { project, id } => {
            hub.may_project(who, &project, Role::Editor)?;
            hub.db.delete_task(&project, id)?;
            Reply::Nothing
        }
        Call::StartTasks { project, ids, ai, model } => {
            hub.may_project(who, &project, Role::Editor)?;
            tasks::start(hub, &project, &ids, &ai, model.as_deref()).await?;
            Reply::Nothing
        }
        Call::StopTasks { project } => {
            hub.may_project(who, &project, Role::Editor)?;
            tasks::stop(hub, &project)?;
            Reply::Nothing
        }
        Call::ArchiveSession { session, archived } => {
            hub.archive(who, &session, archived).await?;
            Reply::Nothing
        }
        Call::StopSession { session } => {
            hub.stop_session(who, &session).await?;
            Reply::Nothing
        }
        Call::StartSession { session } => {
            hub.start_session(who, &session).await?;
            Reply::Nothing
        }
        Call::RestartSession { session } => {
            hub.restart_session(who, &session).await?;
            Reply::Nothing
        }
        Call::RemoveDevice { device } => {
            hub.remove_device(who, &device)?;
            Reply::Nothing
        }
        Call::ChangeDevice { device, size } => {
            check_size(&size)?;
            if !hub.db.owns_device(&who.user, &device)? {
                return Err(bad_request("this is not your device"));
            }
            let link = hub.runners.borrow().get(&device).cloned();
            let link = link.ok_or_else(|| bad_request("the device is not connected"))?;
            if link.usual.lock().unwrap().fixed {
                return Err(bad_request("variables on the device decide about its default size"));
            }
            link.send(maisbot_protocol::ToRunner::SetUsual(size)).await?;
            Reply::Nothing
        }
        Call::ChangeVm { session, network, size } => {
            // Like in the project, only its owner opens the way to the internet.
            hub.may_session(who, &session, Role::Owner)?;
            network.as_ref().map_or(Ok(()), check_network)?;
            size.as_ref().map_or(Ok(()), check_size)?;
            hub.db.change_vm(&session, network.as_ref(), size)?;
            Reply::Nothing
        }
        Call::NewChat { session } => Reply::Chat(hub.new_chat(who, &session)?),
        Call::RenameChat { session, chat, title } => {
            check_name(&title)?;
            hub.rename_chat(who, &session, chat, title.trim())?;
            Reply::Nothing
        }
        Call::DeleteChat { session, chat } => {
            hub.delete_chat(who, &session, chat)?;
            Reply::Nothing
        }
        Call::Search { text, session } => {
            let (hub, user) = (hub.clone(), who.user.clone());
            let work = move || hub.db.search(&user, &text, session.as_deref(), None);
            Reply::Found(tokio::task::spawn_blocking(work).await.map_err(anyhow::Error::from)??)
        }
        Call::SaveMemory { project, id, text } => {
            let place = match &project {
                Some(project) => {
                    hub.may_project(who, project, Role::Editor)?;
                    Place::Project(project)
                }
                None => Place::User(&who.user),
            };
            hub.db.remember(place, id, &text, None).map_err(|error| bad_request(&format!("{error}")))?;
            Reply::Nothing
        }
        Call::DeleteMemory { id } => {
            match hub.db.memory_place(id)? {
                Some((_, Some(project))) => hub.may_project(who, &project, Role::Editor)?,
                Some((user, _)) if user.as_ref() == Some(&who.user) => {}
                _ => return Err(ApiError(axum::http::StatusCode::NOT_FOUND, "not found".into())),
            }
            hub.db.forget(id)?;
            Reply::Nothing
        }
        Call::SaveAutomation(new) => {
            hub.may_project(who, &new.project, Role::Editor)?;
            if new.id != 0 {
                // It may come from another project.
                hub.may_project(who, &hub.db.project_of_automation(new.id)?, Role::Editor)?;
            }
            hub.db.save_automation(&new)?;
            Reply::Nothing
        }
        Call::DeleteAutomation { project, id } => {
            hub.may_project(who, &project, Role::Editor)?;
            hub.db.delete_automation(&project, id)?;
            Reply::Nothing
        }
        Call::RunAutomation { project, id } => {
            hub.may_project(who, &project, Role::Editor)?;
            automations::run_now(hub, &project, id).await?;
            Reply::Nothing
        }
        Call::Services { session } => {
            hub.may_session(who, &session, Role::Viewer)?;
            Reply::Services(services::list(hub, &session).await?)
        }
        Call::StartService { session, name, command, folder } => {
            hub.may_session(who, &session, Role::Editor)?;
            services::start(hub, &session, &name, &command, folder.as_deref()).await?;
            Reply::Nothing
        }
        Call::StopService { session, name, forget } => {
            hub.may_session(who, &session, Role::Editor)?;
            services::stop(hub, &session, &name, forget).await?;
            Reply::Nothing
        }
        Call::ServiceLog { session, name } => {
            hub.may_session(who, &session, Role::Viewer)?;
            Reply::ServiceLog(services::log(hub, &session, &name).await?)
        }
        Call::Preview { session, port } => Reply::Preview(preview::open(hub, who, &session, port)?),
        Call::Access => Reply::Access(hub.access(who)?),
        Call::FindPair { code } => Reply::Pair(hub.find_pair(who, &code)?),
        Call::AllowPair { code } => {
            hub.allow_pair(who, &code)?;
            Reply::Nothing
        }
        Call::AskProof => match hub.ask_proof(who)? {
            Some(code) => Reply::Proof { link: hub.auth.confirm_link(&code), code },
            None => Reply::Nothing,
        },
        Call::AwaitProof => Reply::Proven(hub.await_proof(who).await?),
        Call::Overview => Reply::Overview(overview(hub, who)?),
        Call::LogOut => {
            hub.revoke(who, &who.key)?;
            Reply::Nothing
        }
        Call::Revoke { id } => {
            hub.revoke(who, &id)?;
            Reply::Nothing
        }
        Call::RemovePasskey { id } => {
            hub.remove_passkey(who, &id)?;
            Reply::Nothing
        }
        Call::NewKey { name } => Reply::Key(hub.new_key(who, &name)?),
        Call::NewRecovery => Reply::Recovery(hub.new_recovery(who)?),
        Call::Permit { session, id, permission } => {
            hub.may_session(who, &session, Role::Editor)?;
            hub.permit(who, &session, &id, permission)?;
            Reply::Nothing
        }
        Call::Switch { scope, tool, on } => {
            hub.known_tool(who, &tool)?;
            // What an owner connected works in their name, so only they decide about it.
            match (&scope, on) {
                (Scope::Usual, on) if tool == WEB || tool == MEMORY => hub.db.switch(&who.user, &tool, on)?,
                (Scope::Usual, Some(on)) => hub.db.set_enabled(&tool, on)?,
                (Scope::Usual, None) => return Err(bad_request("say whether it should be on")),
                (Scope::Project(project), on) => {
                    hub.may_project(who, project, Role::Owner)?;
                    hub.db.switch(project, &tool, on)?;
                }
                (Scope::Session(session), on) => {
                    hub.may_session(who, session, Role::Owner)?;
                    hub.db.switch(session, &tool, on)?;
                }
            }
            Reply::Nothing
        }
        Call::Connectors => Reply::Connectors(hub.db.connectors(&who.user)?),
        Call::SaveConnector { connector, secret, server } => Reply::Created(hub.save_connector(who, connector, secret, &server)?),
        Call::DeleteConnector { id } => {
            if hub.db.delete_connector(&who.user, &id)? {
                hub.state.lock().unwrap().permissions.forget_connector(&id);
                hub.plugins.forget(&id);
                hub.logins.forget(&id);
            }
            Reply::Nothing
        }
        Call::PluginLog { id } => {
            hub.db.connector(&who.user, &id)?.ok_or_else(|| bad_request("this connection no longer exists"))?;
            Reply::PluginLog(hub.plugins.lines(&id))
        }
        Call::TestConnector { id } => Reply::Tools(hub.test_connector(who, &id).await?),
        Call::CheckServer { id } => Reply::Server(hub.check_server(who, &id).await?),
        Call::ServerLog { id } => Reply::ServerLog(hub.server_log(who, &id)?),
        Call::LogInConnector { id } => Reply::Link(hub.start_login(who, &id).await?),
        Call::AwaitLogin { id } => {
            hub.wait_for_login(who, &id).await?;
            Reply::Nothing
        }
        Call::SaveAi { ai, secret } => Reply::Created(hub.save_ai(who, ai, secret)?),
        Call::DeleteAi { id } => {
            hub.delete_ai(who, &id)?;
            Reply::Nothing
        }
        Call::FindModels { ai, secret } => Reply::Models(hub.find_models(who, &ai, secret).await?),
        Call::SaveSearch { search, secret } => {
            hub.save_search(who, search, secret)?;
            Reply::Nothing
        }
        Call::TestSearch { search, secret } => Reply::Searched(hub.test_search(who, &search, secret).await?),
        Call::LogInAi { id, way } => {
            hub.log_in_ai(who, &id, way)?;
            Reply::Nothing
        }
        Call::LoginInput { id, text } => {
            hub.login_input(who, &id, &text)?;
            Reply::Nothing
        }
        Call::CancelLogin { id } => {
            hub.cancel_login(who, &id)?;
            Reply::Nothing
        }
        Call::LogOutAi { id } => {
            hub.log_out_ai(who, &id)?;
            Reply::Nothing
        }
        _ => return Err(bad_request("this needs an open connection")),
    })
}

#[derive(Serialize)]
pub struct Status {
    version: &'static str,
    devices: Vec<DeviceInfo>,
    agents: bool,
    working: Vec<String>,
}

pub fn status(hub: &Hub, who: &Caller) -> Result<Status> {
    let now = overview(hub, who)?;
    let devices = now.devices.into_iter().filter(|device| device.online).collect();
    let working = now.sessions.into_iter().filter(|session| session.working).map(|session| session.id).collect();
    Ok(Status { version: env!("CARGO_PKG_VERSION"), devices, agents: now.agents, working })
}

pub fn overview(hub: &Hub, who: &Caller) -> Result<Overview> {
    let online = hub.runners.borrow();
    let device = |(id, name): (String, String)| {
        let link = online.get(&id);
        let (cpus, memory) = link.map(|link| link.has).unzip();
        let usual = link.map(|link| *link.usual.lock().unwrap());
        DeviceInfo {
            online: link.is_some(),
            max_vms: link.map(|link| link.max_vms),
            cpus,
            memory,
            usual: usual.map(|usual| usual.size),
            usual_fixed: usual.is_some_and(|usual| usual.fixed),
            id,
            name,
        }
    };
    let manages_ais = hub.manages_ais(who);
    let (mut sessions, mut chats) = (hub.db.sessions(&who.user)?, hub.db.all_chats(&who.user)?);
    let ask: HashSet<_> = {
        let state = hub.state.lock().unwrap();
        for chat in &mut chats {
            let permission = chat.working && state.permissions.open.values().any(|question| question.session == chat.session);
            // Its next answer may settle it.
            chat.asks = permission || (chat.asks && !chat.working && chat.waiting == 0);
        }
        chats.iter().filter(|chat| chat.asks).map(|chat| chat.session.clone()).collect()
    };
    sessions.iter_mut().for_each(|session| session.asks = ask.contains(&session.id));
    let running: HashSet<_> = online.values().flat_map(|link| link.loads.lock().unwrap().running()).collect();
    sessions.iter_mut().for_each(|session| session.runs = running.contains(&session.id));
    let mut projects = hub.db.projects(&who.user)?;
    let connectors = hub.db.connectors(&who.user)?.into_iter();
    let connectors = connectors.map(|c| Tool { id: c.id, name: c.name, project: c.project, on: c.enabled });
    let web = Tool { id: WEB.into(), name: "web".into(), project: None, on: true };
    let memory = Tool { id: MEMORY.into(), name: "memory".into(), project: None, on: true };
    let mut tools: Vec<_> = [web, memory].into_iter().chain(connectors).collect();
    for (place, tool, on) in hub.db.switches(&who.user)? {
        if place == who.user {
            tools.iter_mut().filter(|known| known.id == tool).for_each(|known| known.on = on);
        } else if let Some(project) = projects.iter_mut().find(|project| project.id == place) {
            project.tools.insert(tool, on);
        } else if let Some(session) = sessions.iter_mut().find(|session| session.id == place) {
            session.tools.insert(tool, on);
        }
    }
    Ok(Overview {
        projects,
        tools,
        sessions,
        chats,
        devices: hub.db.devices(&who.user)?.into_iter().map(device).collect(),
        agents: hub.bridge.borrow().is_some(),
        max_agents: hub.max_agents,
        ais: hub.ais(manages_ais)?,
        manages_ais,
        search: if manages_ais { Some(hub.search_view()?) } else { None },
        limits: hub.reports.borrow().limits.clone(),
        tasks: hub.db.all_tasks(&who.user)?,
        automations: hub.db.all_automations(&who.user)?,
        git: hub.db.git_logins(&who.user)?.into_iter().map(|stored| stored.login).collect(),
        memories: hub.db.memories(&who.user)?,
    })
}

async fn send_overview(hub: Arc<Hub>, who: Caller, to: mpsc::Sender<Message>) {
    let (mut data, mut runners, mut bridge) = (hub.db.changed.subscribe(), hub.runners.subscribe(), hub.bridge.subscribe());
    let mut reports = hub.reports.subscribe();
    let mut sent = None;
    loop {
        data.borrow_and_update();
        runners.borrow_and_update();
        bridge.borrow_and_update();
        reports.borrow_and_update();
        match overview(&hub, &who) {
            Ok(now) if sent.as_ref() != Some(&now) => {
                if to.send(text(&ServerMessage::Overview(now.clone()))).await.is_err() {
                    return;
                }
                sent = Some(now);
            }
            Ok(_) => {}
            Err(error) => tracing::error!("overview: {error:#}"),
        }
        sleep(GATHER).await;
        tokio::select! { _ = data.changed() => {}, _ = runners.changed() => {}, _ = bridge.changed() => {}, _ = reports.changed() => {} }
    }
}

async fn follow(hub: Arc<Hub>, session: String, chat: i64, mut after: i64, to: mpsc::Sender<Message>) {
    let (mut latest, mut data) = (hub.db.latest.subscribe(), hub.db.changed.subscribe());
    let mut files = None;
    let (mut drafts, mut summing) = (hub.drafts.subscribe(), hub.summing.subscribe());
    let mut sums_up = false;
    // Number of the draft that the client has, and how much of it.
    let mut draft = (0, 0);
    loop {
        latest.borrow_and_update();
        data.borrow_and_update();
        loop {
            let records = match hub.db.events(&session, Some(chat), after, PAGE) {
                Ok(records) => records,
                Err(error) => return tracing::error!("history: {error:#}"),
            };
            let Some(last) = records.last() else { break };
            after = last.seq;
            if to.send(text(&ServerMessage::Records { chat, records })).await.is_err() {
                return;
            }
        }
        let more = drafts.borrow_and_update().get(&chat).and_then(|now| {
            let known = if now.number == draft.0 { draft.1 } else { 0 };
            draft = (now.number, now.text.len());
            (known < now.text.len()).then(|| now.text[known..].to_owned())
        });
        if let Some(more) = more {
            let message = ServerMessage::Draft { chat, number: draft.0, text: more };
            if to.send(text(&message)).await.is_err() {
                return;
            }
        }
        let now = summing.borrow_and_update().contains(&chat);
        if now != sums_up {
            sums_up = now;
            if to.send(text(&ServerMessage::SummingUp { chat, now })).await.is_err() {
                return;
            }
        }
        let now = hub.db.live(&session).ok().flatten().map(|live| (live.commit, live.head));
        if now != files {
            files = now;
            if to.send(text(&ServerMessage::FilesChanged { session: session.clone() })).await.is_err() {
                return;
            }
        }
        tokio::select! { _ = latest.changed() => {}, _ = summing.changed() => {}, _ = drafts.changed() => sleep(GATHER / 2).await, _ = data.changed() => sleep(GATHER / 4).await }
    }
}
