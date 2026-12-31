//! Projects that come from a folder of a device, and the way back into it.
use anyhow::{Context, Result};
use axum::http::StatusCode;
use maisbot_protocol::{
    Entry, FileState, FolderCall, FolderInfo, FolderList, FolderPlace, FolderPlan, FolderState, LastState, NewProject,
    NewSession, Role,
};
use serde::de::DeserializeOwned;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::{
    ApiError, Hub,
    auth::Caller,
    bad_request, check_name, check_network,
    db::{Snapshot, new_id},
    files::Place,
};

const ANSWER_LIMIT: usize = 64 * 1024 * 1024;
/// Has the place of a session in the project's files. Real sessions have longer names.
const FOLDER: &str = "folder";

impl Hub {
    /// Only the owner of a device may look into its folders or change them.
    async fn folder<T: DeserializeOwned>(
        &self,
        who: &Caller,
        device: &str,
        call: FolderCall,
        input: impl AsyncRead + Unpin,
    ) -> Result<T, ApiError> {
        if !self.db.owns_device(&who.user, device)? {
            return Err(ApiError(StatusCode::NOT_FOUND, "no such device".into()));
        }
        let link = self.runners.borrow().get(device).cloned();
        let link = link.ok_or_else(|| bad_request("the device of the folder is not connected"))?;
        let answer = link.folder(call).await?.collect(input, ANSWER_LIMIT).await?;
        Ok(serde_json::from_slice(&answer.stdout).context("unreadable answer of the device")?)
    }

    pub async fn list_folders(&self, who: &Caller, device: &str, path: Option<String>) -> Result<FolderList, ApiError> {
        self.folder(who, device, FolderCall::List { path }, &[][..]).await
    }

    pub async fn scan_folder(&self, who: &Caller, place: FolderPlace) -> Result<FolderInfo, ApiError> {
        self.folder(who, &place.device, FolderCall::Scan { path: place.path }, &[][..]).await
    }

    pub async fn create_project(&self, who: &Caller, new: &NewProject) -> Result<String, ApiError> {
        check_name(&new.name)?;
        check_network(&new.network)?;
        let Some(folder) = &new.folder else { return Ok(self.db.create_project(&who.user, new, None)?) };
        if !new.machine {
            return Err(bad_request("a project with a folder needs its files"));
        }
        if !self.db.owns_device(&who.user, &folder.device)? {
            return Err(ApiError(StatusCode::NOT_FOUND, "no such device".into()));
        }
        // The project appears only after its files have arrived.
        let project = new_id();
        let state = self.read_folder(&project, folder, None).await?;
        self.db.create_project(&who.user, new, Some((&project, folder, &snapshot(&state))))?;
        self.db.suggest_git(&project, state.info.origin.as_deref())?;
        Ok(project)
    }

    async fn read_folder(&self, project: &str, folder: &FolderPlace, last: Option<&Snapshot>) -> Result<FolderState> {
        let place = Place { project: project.into(), session: FOLDER.into() };
        let known = if last.is_some() { self.files.known(&place).await? } else { Vec::new() };
        let last = match last {
            Some(last) => {
                let tree = self.files.tree(&place, &last.commit).await?;
                Some(LastState { commit: last.commit.clone(), head: last.head.clone(), tree })
            }
            None => None,
        };
        let link = self.runners.borrow().get(&folder.device).cloned().context("the device of the folder is not connected")?;
        let exec = link.folder(FolderCall::Read { path: folder.path.clone(), known, last }).await?;
        self.files.take_in(exec, &place).await
    }

    /// Creates a session with the files that the folder of the project has now.
    pub async fn create_session(&self, who: &Caller, new: &NewSession) -> Result<String, ApiError> {
        if let Some(project) = new.project.as_ref().filter(|_| !new.tools.is_empty()) {
            self.may_project(who, project, Role::Owner)?;
        }
        for tool in new.tools.keys() {
            self.known_tool(who, tool)?;
        }
        let id = self.new_session(who, new).await?;
        for (tool, on) in &new.tools {
            self.db.switch(&id, tool, Some(*on))?;
        }
        Ok(id)
    }

    async fn new_session(&self, who: &Caller, new: &NewSession) -> Result<String, ApiError> {
        check_name(&new.title)?;
        let Some(project) = &new.project else {
            let project = self.db.chats(&who.user)?;
            return Ok(self.db.create_session(&project, &new.title, None, None)?);
        };
        self.may_project(who, project, Role::Editor)?;
        if let Some(device) = &new.device
            && !self.db.owns_device(&who.user, device)?
        {
            return Err(ApiError(StatusCode::NOT_FOUND, "no such device".into()));
        }
        let Some((from, state, notes)) = self.folder_files(project).await? else {
            return Ok(self.db.create_session(project, &new.title, new.device.as_deref(), None)?);
        };
        let id = new_id();
        self.files.copy(&from, &Place { session: id.clone(), ..from.clone() }, &state, "live").await?;
        self.db.create_session(project, &new.title, new.device.as_deref(), Some((&id, &state, &state.commit)))?;
        for text in notes {
            self.db.append(&id, None, &Entry::Note { text })?;
        }
        Ok(id)
    }

    /// The files that the folder of the project has now, and what the user should know about them.
    pub async fn folder_files(&self, project: &str) -> Result<Option<(Place, Snapshot, Vec<String>)>> {
        let Some((folder, last)) = self.db.folder(project)? else { return Ok(None) };
        let lock = self.sync_lock(project);
        let _only = lock.lock().await;
        let mut notes = Vec::new();
        let state = match self.read_folder(project, &folder, Some(&last)).await {
            Ok(state) => {
                let now = snapshot(&state);
                self.db.set_folder(project, &now)?;
                self.db.suggest_git(project, state.info.origin.as_deref())?;
                let left_out = [&state.info.secrets[..], &state.info.skipped].concat();
                if !left_out.is_empty() {
                    notes.push(format!("not copied from the folder: {}", left_out.join(", ")));
                }
                now
            }
            Err(error) => {
                notes.push(format!("the folder could not be read, so the session starts with its last known files: {error:#}"));
                last
            }
        };
        Ok(Some((Place { project: project.into(), session: FOLDER.into() }, state, notes)))
    }

    /// Whether the project's folder already has all files of the session.
    pub fn is_in_folder(&self, session: &str) -> Result<bool> {
        let (applied, live) = (self.db.last_apply(session)?, self.db.live(session)?);
        Ok(applied.is_some_and(|(_, commit)| live.is_some_and(|live| live.commit == commit)))
    }

    /// Creates a session that goes on with the files of another one of the project.
    pub async fn follow_session(&self, who: &Caller, project: &str, title: &str, before: &str) -> Result<String, ApiError> {
        let live = self.db.live(before)?;
        let Some(live) = live.filter(|_| !self.is_in_folder(before).unwrap_or(false)) else {
            let new = NewSession { project: Some(project.into()), title: title.into(), device: None, tools: Default::default() };
            return self.create_session(who, &new).await;
        };
        check_name(title)?;
        self.may_project(who, project, Role::Editor)?;
        let id = new_id();
        let from = Place { project: project.into(), session: before.into() };
        self.files.copy(&from, &Place { session: id.clone(), ..from.clone() }, &live, "live").await?;
        // What is not in the folder yet belongs to the changes of the new session too.
        let base = self.db.last_apply(before)?.map_or_else(|| self.db.base(before), |(_, commit)| Ok(commit))?;
        self.db.create_session(project, title, None, Some((&id, &live, &base)))?;
        self.db.copy_vm(before, &id)?;
        self.follow_push(before, &Place { session: id.clone(), ..from }).await?;
        Ok(id)
    }

    /// Brings the changes of a session into the project's folder. `commit` is the state that the user has seen;
    /// without it nothing is written. Returns what happens to each file, and that state.
    pub async fn apply(&self, who: &Caller, session: &str, commit: Option<String>) -> Result<(FolderPlan, String), ApiError> {
        self.may_session(who, session, Role::Editor)?;
        let place = self.place(session)?;
        let (folder, _) = self.db.folder(&place.project)?.ok_or_else(|| bad_request("this project has no folder"))?;
        let live = self.db.live(session)?.ok_or_else(|| bad_request("the session has no files yet"))?;
        if commit.as_ref().is_some_and(|commit| *commit != live.commit) {
            return Err(ApiError(StatusCode::CONFLICT, "the files of the session have changed; look at them again".into()));
        }
        let lock = self.sync_lock(&place.project);
        let _only = lock.lock().await;
        // What was applied before is in the folder already, perhaps together with the user's own changes.
        let base = match self.db.last_apply(session)? {
            Some((_, commit)) => commit,
            None => self.db.base(session)?,
        };
        let changes = self.files.changes(&place, &base, &live.commit).await?;
        let mut header = serde_json::to_vec(&changes).context("list of changes")?;
        header.push(b'\n');
        let (id, write) = (new_id(), commit.is_some());
        let pack = self.files.pack(&place, &changes)?;
        let call = FolderCall::Apply { path: folder.path, id: id.clone(), write };
        let plan: FolderPlan = self.folder(who, &folder.device, call, header.chain(pack)).await?;
        if plan.written {
            self.db.add_apply(session, &id, &live.commit)?;
            let count = plan.files.iter().filter(|file| file.state != FileState::Same).count();
            self.db.append(session, None, &Entry::Note { text: format!("written to the folder: {count} files") })?;
        }
        Ok((plan, live.commit))
    }

    /// Takes back the last `apply` of the session.
    pub async fn undo(&self, who: &Caller, session: &str, write: bool) -> Result<FolderPlan, ApiError> {
        self.may_session(who, session, Role::Editor)?;
        let project = self.db.project_of(session)?;
        let (folder, _) = self.db.folder(&project)?.ok_or_else(|| bad_request("this project has no folder"))?;
        let lock = self.sync_lock(&project);
        let _only = lock.lock().await;
        let (id, _) = self.db.last_apply(session)?.ok_or_else(|| bad_request("there is nothing to take back"))?;
        let call = FolderCall::Undo { path: folder.path, id: id.clone(), write };
        let plan: FolderPlan = self.folder(who, &folder.device, call, &[][..]).await?;
        if plan.written {
            self.db.undo_apply(&id)?;
            self.db.append(session, None, &Entry::Note { text: "taken back from the folder".into() })?;
        }
        Ok(plan)
    }
}

fn snapshot(state: &FolderState) -> Snapshot {
    Snapshot { number: 0, commit: state.commit.clone(), head: state.head.clone(), branch: state.branch.clone() }
}
