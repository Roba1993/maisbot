//! Gives a session another VM. Its history and files are on the hub, so everything else stays.
use std::{sync::Arc, time::Duration};

use anyhow::Context;
use axum::http::StatusCode;
use maisbot_protocol::{Entry, Role};
use tokio::{sync::oneshot, time::timeout};

use crate::{ApiError, Hub, RUNNER_BACK, auth::Caller, bad_request, turns};

/// How long the old device may take to delete the VM. It happens later if it takes longer.
const OLD_VM: Duration = Duration::from_secs(30);

/// Keeps tasks from starting while the session moves.
pub struct Pause(Arc<Hub>, String);

impl Drop for Pause {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().working.remove(&self.1);
        // Messages that came meanwhile.
        if let Err(error) = turns::start(&self.0, &self.1) {
            tracing::error!(session = self.1, "could not start the next turn: {error:#}");
        }
    }
}

impl Hub {
    pub fn pause(self: &Arc<Self>, session: &str) -> Result<Pause, ApiError> {
        let mut state = self.state.lock().unwrap();
        if state.working.contains_key(session) {
            return Err(ApiError(StatusCode::CONFLICT, "the session is working; stop it or wait until it is done".into()));
        }
        state.working.insert(session.into(), oneshot::channel().0);
        Ok(Pause(self.clone(), session.into()))
    }

    pub async fn move_session(self: &Arc<Self>, who: &Caller, session: &str, device: &str) -> Result<(), ApiError> {
        self.may_session(who, session, Role::Editor)?;
        if !self.db.has_machine(session)? {
            return Err(bad_request("the chats of this project have no files and VMs"));
        }
        let new = self.db.devices(&who.user)?.into_iter().find(|(id, _)| id == device);
        let (_, name) = new.ok_or_else(|| ApiError(StatusCode::NOT_FOUND, "no such device".into()))?;
        let old = self.db.device_of(session)?;
        if old.as_ref().is_some_and(|(id, _)| id == device) {
            return Ok(());
        }
        // Otherwise the late order to remove it could hit the new VM.
        if self.db.removals(device)?.iter().any(|gone| gone == session) {
            return Err(bad_request("this device still has to delete an old VM of the session; try again when it is connected"));
        }
        let _pause = self.pause(session)?;
        let mut note = format!("moved to the device {name}; ignored files and running programs did not come along");
        if !self.bring_files(session).await?
            && let Some((_, old)) = &old
        {
            note = format!("{note}. The device {old} is not connected, so the files are those that the hub had last");
        }
        self.drop_vm(session, Some(device)).await?;
        self.db.append(session, None, &Entry::Note { text: note })?;
        Ok(())
    }

    /// Stores the newest files of the VM in the hub. False if its device is not connected.
    pub async fn bring_files(self: &Arc<Self>, session: &str) -> Result<bool, ApiError> {
        let Some((device, _)) = self.db.device_of(session)? else { return Ok(true) };
        let Some(link) = self.runners.borrow().get(&device).cloned() else { return Ok(false) };
        // A session that never ran has no VM.
        if self.db.last_snapshot(session)?.is_some() || *link.ready(session).lock().await {
            // The VM may have been stopped, because nobody used it. It can hold more than the hub got last.
            let started = self.machine_now(session).await;
            started.context("the VM could not start to save its files, so nothing was changed")?;
            let saved = timeout(RUNNER_BACK, self.save_files(&link, session, None)).await;
            saved.map_err(|_| bad_request("the files could not be saved in time, so nothing was changed"))??;
        }
        Ok(true)
    }

    /// Deletes the VM of a session. The next one is made on this device, or on any.
    pub async fn drop_vm(&self, session: &str, next: Option<&str>) -> anyhow::Result<()> {
        let link = self.db.device_of(session)?.and_then(|(id, _)| self.runners.borrow().get(&id).cloned());
        let lock = self.sync_lock(session);
        let _only = lock.lock().await;
        self.db.move_session(session, next)?;
        let Some(link) = link else { return Ok(()) };
        *link.ready(session).lock().await = false;
        // If it does not arrive, the device hears it with its next connection.
        link.remove_vm(session).await.ok();
        // Two runners on one computer can share their VMs, so the new one must not start before the old one is gone.
        let mut changes = self.db.changed.subscribe();
        let gone = async {
            while self.db.removals(&link.id)?.iter().any(|gone| gone == session) {
                changes.changed().await?;
            }
            anyhow::Ok(())
        };
        timeout(OLD_VM, gone).await.ok();
        link.loads.lock().unwrap().forget(session);
        // Tells the interfaces.
        self.runners.send_modify(|_| {});
        Ok(())
    }
}
