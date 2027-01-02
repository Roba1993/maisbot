//! The settings of the runner. Variables of the environment win over what was chosen in the window.
use std::{fs, io::ErrorKind, path::Path};

use anyhow::{Context, Result};
use maisbot_protocol::{Size, Usual};
use maisbot_vm::Limits;
use serde::{Deserialize, Serialize};

const FILE: &str = "settings.json";
pub const MAX_VMS: u32 = 4;
/// In GB.
pub const DISK: u32 = 20;

/// Nothing means that the runner chooses itself. Memory and disk are in GB.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Stored {
    pub name: Option<String>,
    pub max_vms: Option<u32>,
    pub cpus: Option<u32>,
    pub memory: Option<u32>,
    pub disk: Option<u32>,
}

/// The variable `MAISBOT_…`, if it has a value.
pub fn variable(name: &str) -> Option<String> {
    maisbot_pair::setting(name).and_then(|value| value.into_string().ok())
}

pub fn text(name: &str, usual: &str) -> String {
    variable(name).unwrap_or_else(|| usual.into())
}

pub fn host_name() -> String {
    gethostname::gethostname().to_string_lossy().into_owned()
}

/// Several VMs run beside each other and beside the user's own programs. What they do not use costs nothing on the disk.
pub fn usual_size((cpus, memory): (u32, u32)) -> (u32, u32) {
    ((cpus / 2).clamp(1, 4), (memory / 8).clamp(1, 8))
}

impl Stored {
    pub fn load(data: &Path) -> Result<Self> {
        let file = data.join(FILE);
        match fs::read(&file) {
            Ok(text) => serde_json::from_slice(&text).with_context(|| format!("cannot understand {}", file.display())),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error).with_context(|| format!("cannot read {}", file.display())),
        }
    }

    pub fn save(&self, data: &Path) -> Result<()> {
        maisbot_pair::save_private(&data.join(FILE), &serde_json::to_vec_pretty(self)?)
    }

    pub fn name(&self) -> String {
        variable("DEVICE").or_else(|| self.name.clone()).unwrap_or_else(host_name)
    }

    pub fn max_vms(&self) -> Result<u32> {
        match variable("MAX_VMS") {
            Some(given) => given.parse().context("MAISBOT_MAX_VMS is not a number"),
            None => Ok(self.max_vms.unwrap_or(MAX_VMS)),
        }
    }

    /// For the VMs that are set to automatic, on a device with so many processors and so much memory.
    pub fn limits(&self, has: (u32, u32)) -> Result<Limits> {
        let (cpus, memory) = usual_size(has);
        let size = |name, chosen: Option<u32>, usual| variable(name).unwrap_or_else(|| format!("{}G", chosen.unwrap_or(usual)));
        Ok(Limits {
            cpus: match variable("VM_CPUS") {
                Some(given) => given.parse().context("MAISBOT_VM_CPUS is not a number")?,
                None => self.cpus.unwrap_or(cpus),
            },
            memory: size("VM_MEMORY", self.memory, memory),
            disk: size("VM_DISK", self.disk, DISK),
        })
    }

    /// What the hub shows of it. A variable may hold something else than whole GB.
    pub fn usual(&self, has: (u32, u32)) -> Result<Usual> {
        let limits = self.limits(has)?;
        let gigabytes = |text: &str| text.strip_suffix(['G', 'g']).and_then(|number| number.parse().ok());
        Ok(Usual {
            size: Size { cpus: Some(limits.cpus), memory: gigabytes(&limits.memory), disk: gigabytes(&limits.disk) },
            fixed: ["VM_CPUS", "VM_MEMORY", "VM_DISK"].into_iter().any(|name| variable(name).is_some()),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_was_chosen_is_kept_and_counts() {
        let data = std::env::temp_dir().join(format!("maisbot-stored-{}", std::process::id()));
        assert_eq!(Stored::load(&data).unwrap(), Stored::default());
        let chosen = Stored { name: Some("Studio".into()), max_vms: Some(2), memory: Some(6), ..Default::default() };
        chosen.save(&data).unwrap();
        let read = Stored::load(&data).unwrap();
        assert_eq!(read, chosen);
        let limits = read.limits((10, 32)).unwrap();
        assert_eq!((read.max_vms().unwrap(), limits.cpus, &*limits.memory, &*limits.disk), (2, 4, "6G", "20G"));
        let size = Size { cpus: Some(4), memory: Some(6), disk: Some(20) };
        assert_eq!(read.usual((10, 32)).unwrap(), Usual { size, fixed: false });
        fs::remove_dir_all(&data).unwrap();
    }
}
