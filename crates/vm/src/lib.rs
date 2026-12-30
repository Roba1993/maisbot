//! Exchangeable VM runtime. Only this crate knows microsandbox.
use std::{collections::HashSet, process::Stdio, sync::Mutex};

use anyhow::{Context, Result, bail};
use maisbot_protocol::{ExecSpec, Internet, Load, Network};
use serde::Deserialize;
use tokio::process::Command;

#[async_trait::async_trait]
pub trait VmRuntime: Send + Sync {
    /// Prepares what all VMs share. Slow the first time only.
    async fn prepare(&self) -> Result<()>;
    /// Creates the VM or starts it again with its files intact. Returns whether it did not run before.
    /// A VM that runs keeps its size.
    async fn ensure(&self, name: &str, network: &Network, large: bool) -> Result<bool>;
    /// Whether the running VM has this size.
    async fn has_size(&self, name: &str, large: bool) -> Result<bool>;
    /// Deletes the VM with its files. Fine if there is none.
    async fn remove(&self, name: &str) -> Result<()>;
    async fn stop(&self, name: &str) -> Result<()>;
    /// Names of the running VMs that belong to Maisbot.
    async fn running(&self) -> Result<Vec<String>>;
    /// What the running VMs of Maisbot use. `received` and `sent` count from the start of each VM.
    async fn load(&self) -> Result<Vec<(String, Load)>>;
    /// A command that runs `spec` in the VM. Killing it also ends the process in the VM.
    fn command(&self, name: &str, spec: &ExecSpec) -> Command;
}

pub struct Limits {
    pub cpus: u32,
    pub memory: String,
    /// Size of the disk, or the usual one. It can only grow.
    pub disk: Option<String>,
}

pub struct Microsandbox {
    pub limits: Limits,
    /// For projects that want more.
    pub large: Limits,
    /// Runners on the same computer need different ones, or they stop the VMs of each other.
    pub prefix: String,
    /// VMs that have the programs of this version.
    pub current: Mutex<HashSet<String>>,
}

const IMAGE: &str = "debian:13-slim";
/// Change the number whenever base.sh changes.
const BASE: &str = "maisbot-base-3";
/// What the names of the VMs begin with, unless the runner has a setting for it.
pub const PREFIX: &str = "maisbot-s-";

/// Maisbot's own programs in every VM.
const GUEST: [(&str, &str); 5] = [
    ("browser", include_str!("guest/browser.py")),
    ("maisbot", include_str!("guest/maisbot.py")),
    ("maisbot-console", include_str!("guest/console.py")),
    ("maisbot-service", include_str!("guest/service.py")),
    ("screen", include_str!("guest/screen.py")),
];

/// Installs these programs. Every VM gets it once per start of the runner, so also old ones have the newest.
fn guest_script() -> String {
    let install = |(name, code): (&str, &str)| {
        format!("cat > /usr/local/bin/{name} <<'END_OF_FILE'\n{code}END_OF_FILE\nchmod 755 /usr/local/bin/{name}\n")
    };
    GUEST.map(install).concat()
}

/// The options of `msb create` for the network. Without a rule nothing is reachable: no local network, host or other VMs.
fn network(Network { internet, local }: &Network) -> Result<Vec<String>> {
    if !internet.is_valid() {
        bail!("the list of allowed hosts is not valid");
    }
    let options = |list: &[&str]| list.iter().map(|option| (*option).to_owned()).collect();
    let mut all = match internet {
        Internet::All if *local => options(&["--net", "public,private"]),
        Internet::All => options(&["--net", "public"]),
        Internet::None if *local => options(&["--net", "private"]),
        Internet::None => options(&["--net", "none"]),
        Internet::Only(hosts) => {
            // Not strict: strict would need to read encrypted connections. The name that a connection
            // asks for and the address still have to belong to an allowed host.
            let mut all: Vec<String> = options(&["--no-net", "--net-strict=false", "--net-rule", "allow@dns"]);
            all.extend(hosts.iter().flat_map(|host| ["--net-rule".to_owned(), format!("allow@{host}")]));
            if *local {
                all.extend(options(&["--net-rule", "allow@private"]));
            }
            all
        }
    };
    if *local {
        // Names of computers in the local network have private addresses, which are otherwise taken for an attack.
        all.push("--no-dns-rebind-protection".into());
    }
    Ok(all)
}

/// One entry of `msb metrics`.
#[derive(Deserialize)]
struct Metrics {
    name: String,
    /// 100 is one busy processor.
    cpu_percent: f64,
    cpus: u32,
    memory_bytes: u64,
    memory_limit_bytes: u64,
    #[serde(default)]
    upper_used_bytes: Option<u64>,
    #[serde(default)]
    upper_free_bytes: Option<u64>,
    net_rx_bytes: u64,
    net_tx_bytes: u64,
    uptime_secs: f64,
}

fn parse_metrics(prefix: &str, json: &str) -> Result<Vec<(String, Load)>> {
    let all: Vec<Metrics> = serde_json::from_str(json).context("unreadable measurements of msb")?;
    let load = |vm: Metrics| {
        let name = vm.name.strip_prefix(prefix)?.to_owned();
        let disk = vm.upper_used_bytes.unwrap_or_default();
        let load = Load {
            cpu: (vm.cpu_percent / f64::from(vm.cpus.max(1))).round().clamp(0., 100.) as u8,
            cpus: vm.cpus,
            memory: vm.memory_bytes,
            memory_total: vm.memory_limit_bytes,
            disk,
            disk_total: disk + vm.upper_free_bytes.unwrap_or_default(),
            received: vm.net_rx_bytes,
            sent: vm.net_tx_bytes,
            uptime: vm.uptime_secs as u64,
        };
        Some((name, load))
    };
    Ok(all.into_iter().filter_map(load).collect())
}

/// The name of the VM. The prefix comes from the device itself.
fn valid(prefix: &str, name: &str) -> Result<String> {
    if name.is_empty() || name.len() > 40 || !name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit()) {
        bail!("invalid VM name");
    }
    Ok(format!("{prefix}{name}"))
}

async fn msb(args: &[&str]) -> Result<String> {
    let out =
        Command::new("msb").args(args).stdin(Stdio::null()).kill_on_drop(true).output().await.context("msb is not installed")?;
    if !out.status.success() {
        let error = String::from_utf8_lossy(&out.stderr);
        bail!("msb {}: {}", args[0], error.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Reads `NAME ... STATUS` tables of `msb ls`.
fn parse_list(table: &str) -> Vec<(String, bool)> {
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let name = words.next()?.to_string();
            Some((name, words.any(|w| w == "running")))
        })
        .collect()
}

impl Microsandbox {
    fn size(&self, large: bool) -> &Limits {
        if large { &self.large } else { &self.limits }
    }
}

#[async_trait::async_trait]
impl VmRuntime for Microsandbox {
    async fn prepare(&self) -> Result<()> {
        if msb(&["snapshot", "list"]).await?.lines().any(|l| l.split_whitespace().next() == Some(BASE)) {
            return Ok(());
        }
        tracing::info!("preparing the base VM, this takes a few minutes once");
        msb(&["create", "--name", BASE, "--replace", "--cpus", "4", "--memory", "2G", "--net", "public", IMAGE]).await?;
        msb(&["exec", "-q", BASE, "--", "sh", "-c", include_str!("base.sh")]).await.context("base VM setup failed")?;
        msb(&["stop", BASE]).await?;
        msb(&["snapshot", "create", BASE, "--sandbox", BASE, "--name", "ready"]).await?;
        tracing::info!("base VM is ready");
        Ok(())
    }

    async fn remove(&self, name: &str) -> Result<()> {
        let vm = valid(&self.prefix, name)?;
        self.current.lock().unwrap().remove(&vm);
        let Some((_, running)) = parse_list(&msb(&["ls"]).await?).into_iter().find(|(n, _)| *n == vm) else { return Ok(()) };
        if running {
            msb(&["stop", &vm]).await?;
        }
        msb(&["rm", &vm]).await.map(drop)
    }

    async fn has_size(&self, name: &str, large: bool) -> Result<bool> {
        let wanted = self.size(large).cpus;
        Ok(self.load().await?.into_iter().find(|(vm, _)| vm == name).is_none_or(|(_, load)| load.cpus == wanted))
    }

    async fn ensure(&self, name: &str, reach: &Network, large: bool) -> Result<bool> {
        let vm = valid(&self.prefix, name)?;
        let size = self.size(large);
        let cpus = size.cpus.to_string();
        let started = match parse_list(&msb(&["ls"]).await?).into_iter().find(|(n, _)| *n == vm) {
            Some((_, true)) => false,
            Some((_, false)) => {
                msb(&["modify", &vm, "--next-start", "--cpus", &cpus, "--memory", &size.memory]).await?;
                if let Some(disk) = &size.disk
                    && let Err(error) = msb(&["modify", &vm, "--next-start", "--root-disk", disk]).await
                    // It has this size already or is even larger.
                    && !error.to_string().contains("only grow")
                {
                    return Err(error);
                }
                msb(&["start", &vm]).await?;
                true
            }
            None => {
                let network = network(reach)?;
                let mut args = vec![
                    "create",
                    "--name",
                    &vm,
                    // The long name would fill half of every prompt.
                    "--hostname",
                    "vm",
                    "--cpus",
                    &cpus,
                    "--memory",
                    &size.memory,
                    "--from-snapshot",
                    BASE,
                ];
                args.extend(network.iter().map(String::as_str));
                args.extend(size.disk.iter().flat_map(|disk| ["--root-disk", disk]));
                msb(&args).await?;
                true
            }
        };
        if started || !self.current.lock().unwrap().contains(&vm) {
            msb(&["exec", "-q", &vm, "--", "sh", "-c", &guest_script()]).await?;
            self.current.lock().unwrap().insert(vm);
        }
        Ok(started)
    }

    async fn stop(&self, name: &str) -> Result<()> {
        msb(&["stop", &valid(&self.prefix, name)?]).await.map(drop)
    }

    async fn running(&self) -> Result<Vec<String>> {
        let list = parse_list(&msb(&["ls"]).await?);
        Ok(list.into_iter().filter(|(_, up)| *up).filter_map(|(n, _)| n.strip_prefix(&self.prefix).map(Into::into)).collect())
    }

    async fn load(&self) -> Result<Vec<(String, Load)>> {
        parse_metrics(&self.prefix, &msb(&["metrics", "--format", "json"]).await?)
    }

    fn command(&self, name: &str, spec: &ExecSpec) -> Command {
        let mut command = Command::new("msb");
        // An invalid name cannot match any VM, so msb reports the error.
        let vm = valid(&self.prefix, name).unwrap_or_else(|_| format!("{}invalid", self.prefix));
        command.args(["exec", "-q", "--stream", "-u", "agent", "-w", &spec.cwd, &vm, "--"]).args(&spec.argv).kill_on_drop(true);
        command
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn networks_only_open_what_is_allowed() {
        let network = |internet, local| network(&Network { internet, local });
        assert_eq!(network(Internet::None, false).unwrap(), ["--net", "none"]);
        assert_eq!(network(Internet::All, false).unwrap(), ["--net", "public"]);
        assert_eq!(network(Internet::All, true).unwrap(), ["--net", "public,private", "--no-dns-rebind-protection"]);
        assert_eq!(network(Internet::None, true).unwrap()[..2], ["--net", "private"]);
        let some = network(Internet::only("a.example"), true).unwrap();
        assert_eq!(some[some.len() - 3..], ["--net-rule", "allow@private", "--no-dns-rebind-protection"]);
        let some = network(Internet::only("a.example *.b.example"), false).unwrap();
        assert_eq!(some[0], "--no-net");
        assert_eq!(some[2..], ["--net-rule", "allow@dns", "--net-rule", "allow@a.example", "--net-rule", "allow@*.b.example"]);
        for bad in ["private", "192.168.1.1", "a.example,allow@private"] {
            assert!(network(Internet::Only(vec![bad.into()]), false).is_err(), "{bad}");
        }
    }

    #[test]
    fn names_cannot_smuggle_options() {
        assert!(valid(PREFIX, "abc123").is_ok());
        for bad in ["", "--help", "a b", "../x", "A"] {
            assert!(valid(PREFIX, bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn metrics_become_shares_and_foreign_vms_stay_out() {
        let vm = |name: &str| {
            format!(
                r#"{{"name":"{name}","cpu_percent":97.6,"cpus":2,"memory_bytes":5,"memory_limit_bytes":10,"upper_used_bytes":3,
                "upper_free_bytes":4,"net_rx_bytes":1,"net_tx_bytes":2,"uptime_secs":9.5,"more":null}}"#
            )
        };
        let found = parse_metrics(PREFIX, &format!("[{},{}]", vm("maisbot-s-a"), vm("other"))).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].0.as_str(), found[0].1.cpu, found[0].1.disk_total, found[0].1.uptime), ("a", 49, 7, 9));
    }

    #[test]
    fn list_reads_name_and_state() {
        let table = "NAME   IMAGE   STATUS   CREATED\nmaisbot-s-a  debian:13-slim  running  2026-12-28 19:47:03\nmaisbot-s-b  debian:13-slim  stopped  2026-12-28 19:47:03\n";
        assert_eq!(parse_list(table), [("maisbot-s-a".into(), true), ("maisbot-s-b".into(), false)]);
    }
}
