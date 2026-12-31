//! Deletes sessions and projects with everything that belongs to them.
use std::{sync::Arc, time::Duration};

use axum::http::StatusCode;
use maisbot_protocol::Role;
use tokio::time::sleep;

use crate::{ApiError, Hub, auth::Caller, bad_request, turns};

/// How long a stopped turn gets to clean up.
const TURN_ENDS: Duration = Duration::from_secs(30);

impl Hub {
    pub async fn delete_session(self: &Arc<Self>, who: &Caller, session: &str) -> Result<(), ApiError> {
        self.may_session(who, session, Role::Editor)?;
        if self.db.is_planner(session)? {
            return Err(bad_request("the planner belongs to its project"));
        }
        self.remove_session(session).await
    }

    async fn remove_session(self: &Arc<Self>, session: &str) -> Result<(), ApiError> {
        self.db.stop_waiting(session, None)?;
        turns::stop(self, session, None);
        let ended = async {
            while self.state.lock().unwrap().working.contains_key(session) {
                sleep(Duration::from_millis(100)).await;
            }
        };
        if tokio::time::timeout(TURN_ENDS, ended).await.is_err() {
            return Err(ApiError(StatusCode::CONFLICT, "the session is still working; try again".into()));
        }
        let place = self.place(session)?;
        let device = self.db.device_of(session)?;
        // Nobody may write files of the session while they are deleted.
        let lock = self.sync_lock(session);
        let _only = lock.lock().await;
        self.db.delete_session(session)?;
        let link = device.and_then(|(id, _)| self.runners.borrow().get(&id).cloned());
        if let Some(link) = link {
            link.remove_vm(session).await.ok();
        }
        self.files.forget(&place).await?;
        let mut state = self.state.lock().unwrap();
        state.syncs.remove(session);
        state.permissions.forget(session);
        Ok(())
    }

    pub async fn delete_project(self: &Arc<Self>, who: &Caller, project: &str) -> Result<(), ApiError> {
        self.may_project(who, project, Role::Owner)?;
        // Otherwise the end of one task would start the next.
        self.db.forget_tasks(project)?;
        for session in self.db.sessions_of(project)? {
            self.remove_session(&session).await?;
        }
        self.db.delete_project(project)?;
        Ok(self.files.forget_project(project).await?)
    }
}
