//! What the runner shows in the menu bar of its device: the VMs there, and what the user does with them.
use std::{sync::Arc, time::Duration};

use anyhow::Result;
use maisbot_protocol::{DeviceVm, Role, SessionInfo, Size, ToRunner, VmAction};
use tokio::time::{sleep, timeout};

use crate::{ApiError, Hub, auth::Caller, bad_request, check_size, runner_link::Link};

/// Many things change at once, and nobody looks at a menu that closely.
const PAUSE: Duration = Duration::from_millis(500);
/// So long the first report of a device may take.
const FIRST: Duration = Duration::from_secs(15);

fn vms(hub: &Hub, user: &str, link: &Link) -> Result<Vec<DeviceVm>> {
    let running = link.loads.lock().unwrap().running();
    let (projects, usual) = (hub.db.projects(user)?, link.usual.lock().unwrap().size);
    let here = hub.db.sessions(user)?.into_iter().filter(|session| session.device_id.as_ref() == Some(&link.id));
    // Planners have no VM.
    let mut all: Vec<_> = here.filter(|session| !session.archived && !session.planner).collect();
    all.sort_by_key(|session| (!running.contains(&session.id), std::cmp::Reverse(session.at)));
    let vm = |session: SessionInfo| {
        let project = projects.iter().find(|project| project.id == session.project);
        DeviceVm {
            runs: running.contains(&session.id),
            project: project.map(|project| project.name.clone()).unwrap_or_default(),
            title: session.title,
            working: session.working,
            size: session.size.unwrap_or_default(),
            usual: project.map_or(usual, |project| project.size.or(usual)),
            session: session.id,
        }
    };
    Ok(all.into_iter().map(vm).collect())
}

/// Sends the VMs of the device now and after every change, until the connection ends.
pub async fn send(hub: Arc<Hub>, user: String, link: Arc<Link>) {
    let (mut data, mut runners) = (hub.db.changed.subscribe(), hub.runners.subscribe());
    let mut sent = None;
    // Until then all VMs would look as if they had stopped.
    let known = async {
        while !link.loads.lock().unwrap().known() {
            sleep(PAUSE).await;
        }
    };
    timeout(FIRST, known).await.ok();
    loop {
        data.borrow_and_update();
        runners.borrow_and_update();
        match vms(&hub, &user, &link) {
            Ok(now) if sent.as_ref() != Some(&now) => {
                if link.send(ToRunner::Vms(now.clone())).await.is_err() {
                    return;
                }
                sent = Some(now);
            }
            Ok(_) => {}
            Err(error) => tracing::warn!("menu of a device: {error:#}"),
        }
        let changed = tokio::select! { changed = data.changed() => changed, changed = runners.changed() => changed };
        if changed.is_err() {
            return;
        }
        sleep(PAUSE).await;
    }
}

/// The key of a device must not reach the VMs of others.
fn is_here(hub: &Hub, link: &Link, session: &str) -> Result<(), ApiError> {
    match hub.db.device_of(session)? {
        Some((device, _)) if device == link.id => Ok(()),
        _ => Err(bad_request("this VM is not on this device")),
    }
}

async fn act(hub: &Arc<Hub>, who: &Caller, link: &Link, session: &str, action: VmAction) -> Result<(), ApiError> {
    is_here(hub, link, session)?;
    match action {
        VmAction::Start => hub.start_session(who, session).await,
        VmAction::Stop => hub.stop_session(who, session).await,
        VmAction::Restart => hub.restart_session(who, session).await,
        VmAction::Delete => hub.archive(who, session, true).await,
        VmAction::Resize { size, restart } => {
            hub.may_session(who, session, Role::Owner)?;
            check_size(&size)?;
            let info = hub.db.sessions(&who.user)?.into_iter().find(|info| info.id == session);
            let network = info.and_then(|info| info.network);
            hub.db.change_vm(session, network.as_ref(), Some(size).filter(|size| *size != Size::default()))?;
            // It may have stopped since the user looked.
            let runs = link.loads.lock().unwrap().running().iter().any(|id| id == session);
            if restart && runs { hub.restart_session(who, session).await } else { Ok(()) }
        }
    }
}

pub async fn answer(hub: Arc<Hub>, who: Caller, link: Arc<Link>, session: String, action: VmAction) {
    let result = act(&hub, &who, &link, &session, action).await.map_err(|error| error.1);
    // Before the answer, or the menu would show the old state for a moment.
    if let Ok(now) = vms(&hub, &who.user, &link) {
        link.send(ToRunner::Vms(now)).await.ok();
    }
    link.send(ToRunner::Asked { session, result }).await.ok();
}

#[cfg(test)]
mod tests {
    use maisbot_protocol::{AccessKind, NewProject};
    use tokio::sync::mpsc;

    use super::*;
    use crate::tests::{login, start};

    #[tokio::test(flavor = "multi_thread")]
    async fn a_device_sees_and_changes_only_its_own_vms() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::Runner, Some("here"));
        hub.db.see_device("there", &who.user, "other").unwrap();
        let project = hub.db.create_project(&who.user, &NewProject::named("Shop"), None).unwrap();
        let make = |title, device| hub.db.create_session(&project, title, Some(device), None).unwrap();
        let (own, other) = (make("own", "here"), make("other", "there"));
        let (to, mut sent) = mpsc::channel(8);
        let link = Link::new("here".into(), "d".into(), 4, (8, 16), to);

        link.loads.lock().unwrap().add(Default::default(), Vec::new(), crate::load::now());

        let menu = tokio::spawn(send(hub.clone(), who.user.clone(), link.clone()));
        let Some(ToRunner::Vms(all)) = sent.recv().await else { panic!("no list") };
        menu.abort();
        assert_eq!(all.iter().map(|vm| (&*vm.session, &*vm.project)).collect::<Vec<_>>(), [(&*own, "Shop")]);

        let size = Size { memory: Some(8), ..Default::default() };
        answer(hub.clone(), who.clone(), link.clone(), own.clone(), VmAction::Resize { size, restart: true }).await;
        assert!(matches!(sent.recv().await, Some(ToRunner::Vms(all)) if all[0].size == size));
        assert!(matches!(sent.recv().await, Some(ToRunner::Asked { result: Ok(()), .. })));

        for action in
            [VmAction::Start, VmAction::Stop, VmAction::Restart, VmAction::Delete, VmAction::Resize { size, restart: true }]
        {
            answer(hub.clone(), who.clone(), link.clone(), other.clone(), action).await;
            assert!(matches!(sent.recv().await, Some(ToRunner::Vms(all)) if all.len() == 1));
            assert!(matches!(sent.recv().await, Some(ToRunner::Asked { result: Err(_), .. })));
        }
        assert!(hub.db.sessions(&who.user).unwrap().iter().all(|session| !session.archived));
    }
}
