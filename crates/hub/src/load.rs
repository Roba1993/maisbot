//! What devices and VMs use, kept in memory for some minutes.
use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use maisbot_protocol::{DeviceLoad, LOAD_SPAN, Load, LoadHistory, LoadPoint};

use crate::{Hub, auth::Caller};

/// More VMs than this are no honest report.
const MAX_VMS: usize = 200;
/// Runners report every 5 seconds. What comes much faster is ignored.
const PAUSE: i64 = 2000;

#[derive(Default)]
struct History {
    now: Load,
    points: VecDeque<LoadPoint>,
}

impl History {
    fn add(&mut self, load: Load, at: i64) {
        let percent = (load.memory as f64 / load.memory_total.max(1) as f64 * 100.).round().min(100.) as u8;
        self.points.retain(|point| point.at > at - LOAD_SPAN);
        self.points.push_back(LoadPoint { at, cpu: load.cpu.min(100), memory: percent });
        self.now = load;
    }

    fn since(&self, after: i64) -> LoadHistory {
        LoadHistory { now: self.now.clone(), points: self.points.iter().filter(|point| point.at > after).copied().collect() }
    }
}

/// The measurements of one connected device.
#[derive(Default)]
pub struct Loads {
    last: i64,
    device: Option<History>,
    vms: HashMap<String, History>,
    /// VMs that have started since the last report.
    fresh: HashSet<String>,
}

impl Loads {
    /// Returns whether other VMs run than before.
    pub fn add(&mut self, device: Load, mut vms: Vec<(String, Load)>, at: i64) -> bool {
        if at < self.last + PAUSE {
            return false;
        }
        self.last = at;
        self.device.get_or_insert_default().add(device, at);
        vms.truncate(MAX_VMS);
        // A VM that stopped is no longer shown.
        let running: HashSet<_> = vms.iter().map(|(session, _)| session.clone()).collect();
        let known: HashSet<_> = self.running().into_iter().collect();
        self.fresh.clear();
        self.vms.retain(|session, _| running.contains(session));
        for (session, load) in vms {
            self.vms.entry(session).or_default().add(load, at);
        }
        known != running
    }

    pub fn started(&mut self, session: &str) {
        self.fresh.insert(session.into());
    }

    /// The VM was told to stop. Returns whether it was running.
    pub fn forget(&mut self, session: &str) -> bool {
        self.fresh.remove(session) | self.vms.remove(session).is_some()
    }

    /// Whether the device has told yet which VMs run.
    pub fn known(&self) -> bool {
        self.last > 0
    }

    /// The sessions whose VMs run.
    pub fn running(&self) -> Vec<String> {
        self.vms.keys().chain(self.fresh.iter().filter(|session| !self.vms.contains_key(*session))).cloned().collect()
    }
}

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

impl Hub {
    /// The user's own devices, and of other devices only the VMs of sessions that the user can see.
    pub fn load(&self, who: &Caller, after: i64) -> Result<Vec<DeviceLoad>> {
        let own: HashSet<_> = self.db.devices(&who.user)?.into_iter().map(|(id, _)| id).collect();
        let sessions: HashSet<_> = self.db.sessions(&who.user)?.into_iter().map(|session| session.id).collect();
        let runners = self.runners.borrow();
        let mut all: Vec<_> = runners
            .values()
            .filter_map(|link| {
                let loads = link.loads.lock().unwrap();
                let load = loads.device.as_ref().filter(|_| own.contains(&link.id)).map(|load| load.since(after));
                let vms = loads.vms.iter().filter(|(session, _)| sessions.contains(*session));
                let mut vms: Vec<_> = vms.map(|(session, load)| (session.clone(), load.since(after))).collect();
                vms.sort_by(|a, b| a.0.cmp(&b.0));
                let seen = own.contains(&link.id) || !vms.is_empty();
                seen.then(|| DeviceLoad { id: link.id.clone(), name: link.name.clone(), max_vms: link.max_vms, load, vms })
            })
            .collect();
        all.sort_by(|a, b| (&a.name, &a.id).cmp(&(&b.name, &b.id)));
        Ok(all)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_points_and_stopped_vms_go_away() {
        let load = |memory| Load { cpu: 7, memory, memory_total: 200, ..Default::default() };
        let mut loads = Loads::default();
        assert!(loads.add(load(50), vec![("a".into(), load(1)), ("b".into(), load(100))], 5000));
        assert!(!loads.add(load(50), Vec::new(), 5001));
        assert!(loads.add(load(60), vec![("b".into(), load(120))], 10_000));
        assert_eq!(loads.running(), ["b"]);
        assert_eq!(loads.vms.len(), 1);
        let memory = |after| loads.vms["b"].since(after).points.iter().map(|point| point.memory).collect::<Vec<_>>();
        assert_eq!((memory(0), memory(5000)), (vec![50, 60], vec![60]));
        loads.add(load(70), Vec::new(), 5000 + LOAD_SPAN);
        assert_eq!(loads.device.unwrap().points.len(), 2);
    }

    #[test]
    fn only_a_start_or_an_end_of_a_vm_is_news() {
        let mut loads = Loads::default();
        let mut add = |names: &[&str], at| {
            loads.add(Load::default(), names.iter().map(|name| (name.to_string(), Load::default())).collect(), at)
        };
        assert_eq!([add(&["a"], 5000), add(&["a"], 10_000), add(&["b"], 15_000), add(&[], 20_000)], [true, false, true, true]);
    }
}
