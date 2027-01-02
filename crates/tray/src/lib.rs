//! A symbol in the menu bar of macOS with the VMs of this device, and a window for the settings of the runner.
#![cfg(target_os = "macos")]

mod mac;
mod text;

use std::{
    process::Command,
    sync::{Arc, Mutex},
};

pub use mac::{failed, run, update};

/// Of a VM. Memory and disk are in GB.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
    pub cpus: Option<u32>,
    pub memory: Option<u32>,
    pub disk: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Vm {
    pub id: String,
    pub title: String,
    pub project: String,
    pub runs: bool,
    /// An AI works in it.
    pub working: bool,
    /// Something was asked for that is not done yet.
    pub busy: bool,
    /// What was chosen for it.
    pub size: Size,
    /// What it gets for the rest.
    pub usual: Size,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Link {
    /// No hub is known yet.
    #[default]
    New,
    /// The hub does not know the device any more.
    Blocked,
    /// It is tried again and again.
    Waiting,
    Connected,
}

/// One setting. Nothing means that the runner chooses itself.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Field<T> {
    pub value: Option<T>,
    /// What the runner chooses.
    pub usual: T,
    /// A variable of the environment decides, so it cannot be changed here.
    pub fixed: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub name: Field<String>,
    pub max_vms: Field<u32>,
    pub cpus: Field<u32>,
    /// The size of VMs for which nobody has chosen one. In GB, like the disk.
    pub memory: Field<u32>,
    pub disk: Field<u32>,
}

/// What the user has chosen in the window.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Chosen {
    pub name: Option<String>,
    pub max_vms: Option<u32>,
    pub cpus: Option<u32>,
    pub memory: Option<u32>,
    pub disk: Option<u32>,
}

#[derive(Debug, Clone, Default)]
pub struct State {
    pub link: Link,
    /// Address of the hub.
    pub hub: Option<String>,
    /// Why there is no connection.
    pub problem: Option<String>,
    pub max_vms: u32,
    /// Nothing until they are known.
    pub vms: Option<Vec<Vm>>,
    pub autostart: bool,
    pub settings: Settings,
    /// Processors and memory in GB of the device.
    pub has: (u32, u32),
    pub log: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Start(String),
    Stop(String),
    Restart(String),
    Delete(String),
    /// Also whether the VM starts again at once.
    Resize(String, Size, bool),
    Autostart(bool),
    /// Asks the hub at this address for a key.
    Connect(String),
    Save(Chosen),
    RestartRunner,
    Quit,
}

pub type Shared = Arc<Mutex<State>>;

/// Whether somebody sees a menu bar here. Over SSH there is none.
pub fn is_possible() -> bool {
    let answer = Command::new("/bin/launchctl").arg("managername").output();
    answer.is_ok_and(|answer| String::from_utf8_lossy(&answer.stdout).trim() == "Aqua")
}
