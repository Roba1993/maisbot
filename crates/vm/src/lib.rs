//! Exchangeable VM runtime. Only this crate knows microsandbox.
use std::{
    collections::{HashMap, HashSet},
    env,
    io::Write as _,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
};

use anyhow::{Context, Result, bail};
use maisbot_protocol::{ExecSpec, Internet, Load, Network, Size};
use serde::Deserialize;
use tokio::{io::AsyncWriteExt as _, process::Command};

#[async_trait::async_trait]
pub trait VmRuntime: Send + Sync {
    /// Prepares what all VMs share. Slow the first time only.
    async fn prepare(&self) -> Result<()>;
    /// Creates the VM or starts it again with its files intact. Returns whether it did not run before.
    /// A VM that runs keeps its size and network.
    async fn ensure(&self, name: &str, network: &Network, size: Size) -> Result<bool>;
    /// Whether the VM was started with this network and size.
    async fn fits(&self, name: &str, network: &Network, size: Size) -> Result<bool>;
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub cpus: u32,
    /// As `msb` reads it, like the disk.
    pub memory: String,
    /// It can only grow.
    pub disk: String,
}

pub struct Microsandbox {
    /// What a VM gets if nobody has chosen. It can change at any time.
    pub usual: Arc<Mutex<Limits>>,
    /// What the device has. The memory is in GB.
    pub most: (u32, u32),
    /// Runners on the same computer need different ones, or they stop the VMs of each other.
    pub prefix: String,
    /// VMs that have the programs of this version.
    pub current: Mutex<HashSet<String>>,
    /// What was measured last.
    pub measured: Mutex<Measured>,
}

/// By VM: how long its processors have worked and how long it ran, both in seconds, and the load at that time.
pub type Measured = HashMap<String, (f64, f64, f64)>;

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
    // With the brackets nothing runs before all of it has arrived.
    format!("{{\nset -e\n{}}}\n", GUEST.map(install).concat())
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
    /// How long all processors together have worked. The `cpu_percent` beside it is always 0 in msb 0.8.
    vcpu_time_ns: u64,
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

/// The load of the processors is the one since the measurement before, and 0 for the first one. msb measures less often than
/// it is asked, so the same numbers can come again.
fn parse_metrics(prefix: &str, json: &str, measured: &mut Measured) -> Result<Vec<(String, Load)>> {
    let all: Vec<Metrics> = serde_json::from_str(json).context("unreadable measurements of msb")?;
    let before = std::mem::take(measured);
    let load = |vm: Metrics| {
        let name = vm.name.strip_prefix(prefix)?.to_owned();
        let (worked, ran) = (vm.vcpu_time_ns as f64 / 1e9, vm.uptime_secs);
        let cpu = match before.get(&name) {
            Some((_, r, cpu)) if ran == *r => *cpu,
            Some((w, r, _)) if worked >= *w && ran > *r => (worked - w) / (ran - r) / f64::from(vm.cpus.max(1)),
            // A restarted VM counts from zero again.
            _ => 0.,
        };
        measured.insert(name.clone(), (worked, ran, cpu));
        let disk = vm.upper_used_bytes.unwrap_or_default();
        let load = Load {
            cpu: (cpu * 100.).round().clamp(0., 100.) as u8,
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
    run(Command::new("msb").args(args), args[0]).await
}

/// Runs a shell script in a VM. It goes through the input, because Windows allows only 32 KB for a whole command.
async fn script(vm: &str, script: &str) -> Result<()> {
    let mut command = Command::new("msb");
    command.args(["exec", "-q", "--stream", vm, "--", "sh"]).kill_on_drop(true);
    let pipes = command.stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::piped());
    let mut child = pipes.spawn().context("msb is not installed")?;
    let mut input = child.stdin.take().context("no input")?;
    // If this fails, the program has ended and its own message says more.
    let write = async {
        input.write_all(script.as_bytes()).await.ok();
        input.shutdown().await.ok();
        drop(input);
    };
    let (_, out) = tokio::join!(write, child.wait_with_output());
    let out = out?;
    if !out.status.success() {
        bail!("msb exec: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

async fn run(command: &mut Command, name: &str) -> Result<String> {
    let out = command.stdin(Stdio::null()).kill_on_drop(true).output().await.context("msb is not installed")?;
    if !out.status.success() {
        let error = String::from_utf8_lossy(&out.stderr);
        bail!("msb {name}: {}", error.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// How often msb measures a VM, in milliseconds. Each time it goes through the whole memory of the VM. Once a second, as it
/// usually does, that alone takes a tenth of a processor for a VM that does nothing.
const PAUSE: u32 = 10_000;

/// The settings of the user for msb.
fn settings() -> Result<PathBuf> {
    let given = |name| env::var_os(name).filter(|value| !value.is_empty()).map(PathBuf::from);
    if let Some(file) = given("MSB_CONFIG_PATH") {
        return Ok(file);
    }
    let home = given("MSB_HOME").or_else(|| Some(env::home_dir()?.join(".microsandbox")));
    Ok(home.context("this user has no home folder")?.join("config.json"))
}

/// The same settings with our pause, unless the user has chosen one.
fn with_pause(settings: &str) -> Result<String> {
    let mut all: serde_json::Value = serde_json::from_str(settings).context("the settings of msb are not valid")?;
    let defaults = all.as_object_mut().context("the settings of msb are not valid")?;
    let defaults = defaults.entry("sandbox_defaults").or_insert_with(|| serde_json::json!({}));
    if let Some(defaults) = defaults.as_object_mut() {
        defaults.entry("metrics_sample_interval_ms").or_insert(PAUSE.into());
    }
    Ok(all.to_string())
}

/// Writes our settings beside those of the user, because paths in them count from their folder. msb has no option for the
/// pause, and VMs that do not belong to Maisbot shall stay as they are.
fn own_settings(settings: &Path) -> Result<PathBuf> {
    static ONE: Mutex<()> = Mutex::new(());
    let _one = ONE.lock().unwrap();
    let own = settings.with_file_name("maisbot.json");
    let text = match std::fs::read_to_string(settings) {
        Ok(text) => with_pause(&text)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => with_pause("{}")?,
        Err(error) => return Err(error).context("cannot read the settings of msb"),
    };
    if std::fs::read_to_string(&own).is_ok_and(|known| known == text) {
        return Ok(own);
    }
    // There can be passwords in it.
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&own).and_then(|mut file| file.write_all(text.as_bytes())).context("cannot write the settings for msb")?;
    Ok(own)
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

/// Labels of the VMs. They say what a VM was made and started with.
const NETWORK: &str = "maisbot.network";
const SIZE: &str = "maisbot.size";
/// The pause between measurements. A VM keeps the one that it was made with.
const MEASURED: &str = "maisbot.measured";

/// A short text that is the same for the same words (FNV-1a).
fn mark(words: &[String]) -> String {
    let bytes = words.iter().flat_map(|word| word.bytes().chain([0]));
    let hash = bytes.fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3));
    format!("{hash:016x}")
}

/// The label in what `msb inspect` says about the next start.
fn label(json: &str, name: &str) -> Result<Option<String>> {
    let vm: serde_json::Value = serde_json::from_str(json).context("unreadable description of msb")?;
    Ok(vm["config"]["labels"][name].as_str().map(Into::into))
}

impl Limits {
    fn mark(&self) -> String {
        mark(&[self.cpus.to_string(), self.memory.clone(), self.disk.clone()])
    }
}

impl Microsandbox {
    fn limits(&self, size: Size) -> Limits {
        let gb = |value: u32| format!("{value}G");
        let ((cpus, memory), usual) = (self.most, self.usual.lock().unwrap());
        Limits {
            cpus: size.cpus.map_or(usual.cpus, |wanted| wanted.clamp(1, cpus.max(1))),
            memory: size.memory.map_or(usual.memory.clone(), |wanted| gb(wanted.clamp(1, memory.max(1)))),
            disk: size.disk.map_or(usual.disk.clone(), |wanted| gb(wanted.clamp(Size::MIN_DISK, Size::MAX_DISK))),
        }
    }

    /// Makes a VM from a snapshot. Without a size for the disk it keeps the one that it has there.
    async fn create(&self, vm: &str, from: &str, network: &[String], limits: &Limits, disk: bool) -> Result<()> {
        let (net, size) = (format!("{NETWORK}={}", mark(network)), format!("{SIZE}={}", limits.mark()));
        let cpus = limits.cpus.to_string();
        // The long name would fill half of every prompt.
        let mut args = vec!["create", "--name", vm, "--hostname", "vm", "--cpus", &cpus, "--memory", &limits.memory];
        let measured = format!("{MEASURED}={PAUSE}");
        args.extend(["--from-snapshot", from, "--label", &net, "--label", &size, "--label", &measured]);
        args.extend(network.iter().map(String::as_str));
        if disk {
            args.extend(["--root-disk", &limits.disk]);
        }
        let own = tokio::task::block_in_place(|| own_settings(&settings()?))?;
        run(Command::new("msb").env("MSB_CONFIG_PATH", own).args(&args), args[0]).await.map(drop)
    }

    /// Gives a stopped VM another network or pause. msb cannot do that, so a new VM takes over the whole disk of the old one.
    /// From the first step on there is always the VM or its snapshot.
    async fn renew(&self, vm: &str, network: &[String], limits: &Limits, there: bool) -> Result<()> {
        let kept = kept(vm);
        if there {
            // One that is left from before is older than the VM.
            if has_snapshot(&kept).await? {
                msb(&["snapshot", "remove", "--all", &kept]).await?;
            }
            msb(&["snapshot", "create", &kept, "--sandbox", vm, "--name", "now"]).await?;
            msb(&["rm", vm]).await?;
        }
        self.create(vm, &kept, network, limits, false).await?;
        msb(&["stop", vm]).await?;
        msb(&["snapshot", "remove", "--all", &kept]).await.map(drop)
    }
}

impl Microsandbox {
    /// For the next start of a stopped VM.
    async fn resize(&self, vm: &str, limits: &Limits) -> Result<()> {
        if let Err(error) = msb(&["modify", vm, "--next-start", "--root-disk", &limits.disk]).await
            // It has this size already or is even larger.
            && !error.to_string().contains("only grow")
        {
            return Err(error);
        }
        let (cpus, size) = (limits.cpus.to_string(), format!("{SIZE}={}", limits.mark()));
        let memory = &limits.memory;
        let mut args = vec!["modify", vm, "--next-start", "--cpus", &cpus, "--max-cpus", &cpus];
        args.extend(["--memory", memory, "--max-memory", memory, "--label", &size]);
        msb(&args).await.map(drop)
    }
}

/// Name of the snapshot that a VM takes its disk from while it changes.
fn kept(vm: &str) -> String {
    format!("{vm}-kept")
}

async fn has_snapshot(name: &str) -> Result<bool> {
    Ok(msb(&["snapshot", "list"]).await?.lines().any(|line| line.split_whitespace().next() == Some(name)))
}

#[async_trait::async_trait]
impl VmRuntime for Microsandbox {
    async fn prepare(&self) -> Result<()> {
        if has_snapshot(BASE).await? {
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
        if has_snapshot(&kept(&vm)).await? {
            msb(&["snapshot", "remove", "--all", &kept(&vm)]).await?;
        }
        let Some((_, running)) = parse_list(&msb(&["ls"]).await?).into_iter().find(|(n, _)| *n == vm) else { return Ok(()) };
        if running {
            msb(&["stop", &vm]).await?;
        }
        msb(&["rm", &vm]).await.map(drop)
    }

    async fn fits(&self, name: &str, reach: &Network, size: Size) -> Result<bool> {
        let json = msb(&["inspect", "--format", "json", &valid(&self.prefix, name)?]).await?;
        Ok(label(&json, NETWORK)? == Some(mark(&network(reach)?)) && label(&json, SIZE)? == Some(self.limits(size).mark()))
    }

    async fn ensure(&self, name: &str, reach: &Network, size: Size) -> Result<bool> {
        let vm = valid(&self.prefix, name)?;
        let (network, limits) = (network(reach)?, self.limits(size));
        let state = parse_list(&msb(&["ls"]).await?).into_iter().find(|(n, _)| *n == vm).map(|(_, running)| running);
        let started = state != Some(true);
        if started {
            let there = state.is_some();
            let same = if there {
                let json = msb(&["inspect", "--format", "json", &vm]).await?;
                label(&json, NETWORK)? == Some(mark(&network)) && label(&json, MEASURED)? == Some(PAUSE.to_string())
            } else {
                false
            };
            if same {
                self.resize(&vm, &limits).await?;
                msb(&["start", &vm]).await?;
            } else if there || has_snapshot(&kept(&vm)).await? {
                self.renew(&vm, &network, &limits, there).await?;
                self.resize(&vm, &limits).await?;
                msb(&["start", &vm]).await?;
            } else {
                self.create(&vm, BASE, &network, &limits, true).await?;
            }
        }
        if started || !self.current.lock().unwrap().contains(&vm) {
            script(&vm, &guest_script()).await?;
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
        let json = msb(&["metrics", "--format", "json"]).await?;
        parse_metrics(&self.prefix, &json, &mut self.measured.lock().unwrap())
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
    fn sizes_stay_within_the_device() {
        let usual = Limits { cpus: 2, memory: "3G".into(), disk: "20G".into() };
        let vms = Microsandbox {
            usual: Arc::new(Mutex::new(usual)),
            most: (8, 16),
            prefix: PREFIX.into(),
            current: Default::default(),
            measured: Default::default(),
        };
        let limits = |cpus, memory, disk| {
            let limits = vms.limits(Size { cpus, memory, disk });
            (limits.cpus, limits.memory, limits.disk)
        };
        assert_eq!(limits(None, None, None), (2, "3G".into(), "20G".into()));
        assert_eq!(limits(Some(4), None, Some(50)), (4, "3G".into(), "50G".into()));
        assert_eq!(limits(Some(64), Some(256), Some(1)), (8, "16G".into(), "4G".into()));
    }

    #[test]
    fn labels_tell_what_a_vm_was_made_with() {
        let marks = [&["a", "b"][..], &["ab"], &["b", "a"], &[]]
            .map(|words| mark(&words.iter().map(|w| w.to_string()).collect::<Vec<_>>()));
        assert_eq!(marks.iter().collect::<HashSet<_>>().len(), 4);
        let json = r#"{"active_config":{"labels":{"maisbot.size":"old"}},"config":{"labels":{"maisbot.size":"new"}}}"#;
        assert_eq!((label(json, SIZE).unwrap(), label(json, NETWORK).unwrap()), (Some("new".into()), None));
    }

    #[test]
    fn metrics_become_shares_and_foreign_vms_stay_out() {
        let vm = |name: &str, worked: u64, ran: f64| {
            format!(
                r#"{{"name":"{name}","cpu_percent":0.0,"vcpu_time_ns":{worked},"cpus":2,"memory_bytes":5,"memory_limit_bytes":10,
                "upper_used_bytes":3,"upper_free_bytes":4,"net_rx_bytes":1,"net_tx_bytes":2,"uptime_secs":{ran},"more":null}}"#
            )
        };
        let mut measured = Measured::new();
        let mut read = |worked, ran| {
            let json = format!("[{},{}]", vm("maisbot-s-a", worked, ran), vm("other", worked, ran));
            parse_metrics(PREFIX, &json, &mut measured).unwrap()
        };
        let found = read(1_000_000_000, 9.5);
        assert_eq!(found.len(), 1);
        assert_eq!((found[0].0.as_str(), found[0].1.cpu, found[0].1.disk_total, found[0].1.uptime), ("a", 0, 7, 9));
        // 4.9 of 10 possible seconds, the same once more, then nothing, then a new start.
        let all = [(5_900_000_000, 14.5), (5_900_000_000, 14.5), (5_900_000_000, 19.5), (100, 1.)];
        assert_eq!(all.map(|(worked, ran)| read(worked, ran)[0].1.cpu), [49, 49, 0, 0]);
    }

    #[test]
    fn settings_of_the_user_stay() {
        let pause = |settings| {
            let all: serde_json::Value = serde_json::from_str(&with_pause(settings).unwrap()).unwrap();
            (all["log_level"].as_str().map(str::to_owned), all["sandbox_defaults"]["metrics_sample_interval_ms"].as_u64())
        };
        assert_eq!(pause("{}"), (None, Some(10_000)));
        assert_eq!(pause(r#"{"log_level":"info","sandbox_defaults":{"cpus":2}}"#), (Some("info".into()), Some(10_000)));
        assert_eq!(pause(r#"{"sandbox_defaults":{"metrics_sample_interval_ms":0}}"#), (None, Some(0)));
        assert!(with_pause("[]").is_err());
    }

    #[test]
    fn list_reads_name_and_state() {
        let table = "NAME   IMAGE   STATUS   CREATED\nmaisbot-s-a  debian:13-slim  running  2026-12-28 19:47:03\nmaisbot-s-b  debian:13-slim  stopped  2026-12-28 19:47:03\n";
        assert_eq!(parse_list(table), [("maisbot-s-a".into(), true), ("maisbot-s-b".into(), false)]);
    }
}
