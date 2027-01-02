//! What the symbol in the menu bar knows of the connection. Only macOS has one; elsewhere nobody looks at it.
use std::{
    collections::HashSet,
    sync::{Arc, Mutex},
};

use anyhow::Error;
use maisbot_protocol::{DeviceVm, FromRunner, VmAction};
use tokio::sync::mpsc;

use crate::Blocked;

#[derive(Default)]
pub struct Known {
    pub connected: bool,
    pub blocked: bool,
    /// Why there is no connection.
    pub problem: Option<String>,
    /// Nothing until the hub has sent them.
    pub vms: Option<Vec<DeviceVm>>,
    /// Sessions in which something was asked for that is not done yet.
    pub busy: HashSet<String>,
    to: Option<mpsc::Sender<FromRunner>>,
}

/// Is told about every change, and about what did not work.
type Tell = dyn Fn(&Known, Option<String>) + Send + Sync;

#[derive(Clone, Default)]
pub struct Menu {
    known: Arc<Mutex<Known>>,
    tell: Option<Arc<Tell>>,
}

impl Menu {
    pub fn new(tell: impl Fn(&Known, Option<String>) + Send + Sync + 'static) -> Self {
        Self { known: Default::default(), tell: Some(Arc::new(tell)) }
    }

    fn change(&self, problem: Option<String>, change: impl FnOnce(&mut Known)) {
        let mut known = self.known.lock().unwrap();
        change(&mut known);
        if let Some(tell) = &self.tell {
            tell(&known, problem);
        }
    }

    pub fn connected(&self, to: mpsc::Sender<FromRunner>) {
        self.change(None, |known| *known = Known { connected: true, to: Some(to), ..Default::default() });
    }

    /// After a change of the settings.
    pub fn changed(&self) {
        self.change(None, |_| ());
    }

    pub fn send(&self, message: FromRunner) {
        if let Some(to) = &self.known.lock().unwrap().to {
            to.try_send(message).ok();
        }
    }

    /// The VMs stay in sight, but nothing can be asked for.
    pub fn lost(&self, error: &Error) {
        let (blocked, problem) = (error.is::<Blocked>(), Some(format!("{error:#}")));
        self.change(None, |known| {
            *known = Known { blocked, problem, vms: std::mem::take(&mut known.vms), ..Default::default() };
        });
    }

    pub fn show(&self, vms: Vec<DeviceVm>) {
        self.change(None, |known| known.vms = Some(vms));
    }

    pub fn answered(&self, session: &str, result: Result<(), String>) {
        self.change(result.err(), |known| {
            known.busy.remove(session);
        });
    }

    /// Asks the hub, because it knows the work, the files and the size of the VM.
    pub fn ask(&self, session: String, action: VmAction) {
        self.change(None, |known| {
            let message = FromRunner::Ask { session: session.clone(), action };
            if known.to.as_ref().is_some_and(|to| to.try_send(message).is_ok()) {
                known.busy.insert(session);
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_or_a_lost_connection_ends_the_waiting() {
        let told = Arc::new(Mutex::new((0, None)));
        let menu = Menu::new({
            let told = told.clone();
            move |known, problem| *told.lock().unwrap() = (known.busy.len(), problem)
        });
        menu.ask("a".into(), VmAction::Start);
        assert_eq!(told.lock().unwrap().0, 0, "nobody is there to ask");
        let (to, mut sent) = mpsc::channel(4);
        menu.connected(to);
        menu.ask("a".into(), VmAction::Start);
        menu.ask("b".into(), VmAction::Stop);
        assert!(matches!(sent.try_recv(), Ok(FromRunner::Ask { action: VmAction::Start, .. })));
        assert_eq!(told.lock().unwrap().0, 2);
        menu.answered("a", Err("full".into()));
        assert_eq!(*told.lock().unwrap(), (1, Some("full".into())));
        menu.lost(&anyhow::anyhow!("gone"));
        assert_eq!(*told.lock().unwrap(), (0, None));
    }
}
