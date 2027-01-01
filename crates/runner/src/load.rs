//! Measures what the device and its VMs use.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::Result;
use maisbot_protocol::Load;
use sysinfo::{Disks, Networks, System};

/// Connections inside of the device or on top of a real one, which would count twice.
const VIRTUAL: [&str; 9] = ["lo", "utun", "tun", "tap", "bridge", "br-", "docker", "veth", "vmenet"];

/// Turns counters into bytes per second.
#[derive(Default)]
pub struct Rates(HashMap<String, (Instant, u64, u64)>);

impl Rates {
    pub fn apply(&mut self, name: &str, load: &mut Load, now: Instant) {
        let (received, sent) = (load.received, load.sent);
        let before = self.0.insert(name.into(), (now, received, sent));
        (load.received, load.sent) = match before {
            // A restarted VM counts from zero again.
            Some((at, r, s)) if received >= r && sent >= s => {
                let seconds = now.duration_since(at).as_secs_f64().max(0.1);
                (((received - r) as f64 / seconds) as u64, ((sent - s) as f64 / seconds) as u64)
            }
            _ => (0, 0),
        };
    }

    /// Forgets what was not measured at this time.
    pub fn keep(&mut self, now: Instant) {
        self.0.retain(|_, (at, ..)| *at == now);
    }
}

/// Processors of the device, and its memory in GB.
pub fn device() -> (u32, u32) {
    let cpus = std::thread::available_parallelism().map_or(1, |all| all.get() as u32);
    let memory = System::new().map_or(1, |mut system| {
        system.refresh_memory();
        (system.total_memory() as f64 / f64::from(1 << 30)).round() as u32
    });
    (cpus, memory.max(1))
}

pub struct Meter {
    system: System,
    networks: Networks,
    disks: Disks,
    /// Its disk is the one that counts, because VMs and files are there.
    home: PathBuf,
}

impl Meter {
    /// The first measurement has to come a moment later, because the processors are measured between two calls.
    pub fn new(home: &Path) -> Result<Self> {
        let mut system = System::new()?;
        system.refresh_cpu_all();
        let home = crate::folder::real(home).unwrap_or_else(|_| home.into());
        Ok(Self { system, networks: Networks::new_with_refreshed_list()?, disks: Disks::new_with_refreshed_list()?, home })
    }

    /// `received` and `sent` are counters. Blocks for some milliseconds.
    pub fn measure(&mut self) -> Load {
        self.system.refresh_cpu_all();
        self.system.refresh_memory();
        self.networks.refresh(true);
        self.disks.refresh(true);
        let disk = self.disks.iter().filter(|disk| self.home.starts_with(disk.mount_point()));
        let disk = disk.max_by_key(|disk| disk.mount_point().as_os_str().len());
        let (total, free) = disk.map_or((0, 0), |disk| (disk.total_space(), disk.available_space()));
        let real =
            self.networks.iter().filter(|(name, _)| !VIRTUAL.iter().any(|start| name.to_string_lossy().starts_with(start)));
        let (received, sent) = real.fold((0, 0), |(r, s), (_, net)| (r + net.total_received(), s + net.total_transmitted()));
        Load {
            cpu: self.system.global_cpu_usage().round().clamp(0., 100.) as u8,
            cpus: self.system.cpus().len() as u32,
            memory: self.system.used_memory(),
            memory_total: self.system.total_memory(),
            disk: total.saturating_sub(free),
            disk_total: total,
            received,
            sent,
            uptime: System::uptime().unwrap_or_default(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn counters_become_rates() {
        let (mut rates, start) = (Rates::default(), Instant::now());
        let mut ask = |received, seconds| {
            let mut load = Load { received, ..Default::default() };
            rates.apply("a", &mut load, start + Duration::from_secs(seconds));
            load.received
        };
        assert_eq!([ask(1000, 0), ask(6000, 5), ask(6000, 10), ask(10, 15), ask(20, 20)], [0, 1000, 0, 0, 2]);
        rates.keep(start);
        assert!(rates.0.is_empty());
    }

    #[test]
    fn this_device_can_be_measured() {
        let mut meter = Meter::new(&std::env::temp_dir()).unwrap();
        std::thread::sleep(Duration::from_millis(300));
        let load = meter.measure();
        assert!(load.cpus > 0 && load.cpu <= 100 && load.uptime > 0, "{load:?}");
        assert!(load.memory > 0 && load.memory < load.memory_total, "{load:?}");
        assert!(load.disk > 0 && load.disk < load.disk_total, "{load:?}");
    }
}
