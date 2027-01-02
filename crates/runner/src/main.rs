//! Runs on a device, connects to the hub and executes commands in session VMs.
mod autostart;
mod folder;
#[cfg(target_os = "macos")]
mod icon;
mod load;
#[cfg_attr(not(target_os = "macos"), allow(dead_code, reason = "only macOS has the symbol in the menu bar"))]
mod menu;
mod stored;

use std::{
    collections::HashMap,
    env, fs,
    io::{BufWriter, ErrorKind, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use folder::Folders;
use futures_util::{SinkExt, StreamExt};
use load::{Meter, Rates};
use maisbot_pair::{Login, pair, socket_url};
use maisbot_protocol::{
    AccessKind, CHUNK, ExecInput, ExecOutput, ExecSpec, FromRunner, Network, PairRequest, Size, ToRunner, Usual, VERSION,
    VmError, decode, encode,
};
use maisbot_vm::{Limits, Microsandbox, PREFIX, VmRuntime};
use menu::Menu;
use serde_bytes::ByteBuf;
use stored::Stored;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
    time::{interval, sleep, timeout},
};
use tokio_tungstenite::{
    connect_async,
    tungstenite::{Error, Message, client::IntoClientRequest},
};

const HELP: &str = "maisbot-runner                      run and execute what the hub asks for
maisbot-runner connect <address>    connect this device to a hub, for example https://maisbot.example.com
maisbot-runner allow <folder>       let Maisbot read and change a folder
maisbot-runner autostart            start the runner with your login, now and always
maisbot-runner autostart show|off   show how it would be started, or end that";

/// How long a VM may take to say whether something runs in it.
const ANSWER: Duration = Duration::from_secs(10);
const KILL_GRACE: Duration = Duration::from_secs(2);
const PING: Duration = Duration::from_secs(20);
const MEASURE: Duration = Duration::from_secs(5);
/// After so many failed measurements in a row the VMs count as stopped.
const LATE: u32 = 12;

struct Runner {
    vms: Box<dyn VmRuntime>,
    folders: Folders,
    max_vms: usize,
    /// Its processors, and its memory in GB.
    has: (u32, u32),
    /// The size of VMs for which nobody has chosen one.
    usual: Arc<Mutex<Limits>>,
    data: PathBuf,
    /// Last use and open commands per session, to find a VM that can make room.
    usage: Mutex<HashMap<String, (Instant, usize)>>,
    /// Serializes VM changes, so the limit holds.
    changes: tokio::sync::Mutex<()>,
}

struct InUse(Arc<Runner>, String);

impl InUse {
    fn new(runner: &Arc<Runner>, session: &str) -> Self {
        let mut usage = runner.usage.lock().unwrap();
        let entry = usage.entry(session.into()).or_insert((Instant::now(), 0));
        *entry = (Instant::now(), entry.1 + 1);
        Self(runner.clone(), session.into())
    }
}

impl Drop for InUse {
    fn drop(&mut self) {
        if let Some(entry) = self.0.usage.lock().unwrap().get_mut(&self.1) {
            *entry = (Instant::now(), entry.1.saturating_sub(1));
        }
    }
}

impl Runner {
    fn new(data: &Path, stored: &Stored) -> Result<Arc<Self>> {
        let prefix = stored::text("VM_PREFIX", PREFIX);
        let plain = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
        if !prefix.starts_with(|c: char| c.is_ascii_lowercase()) || !prefix.ends_with('-') || !prefix.bytes().all(plain) {
            bail!("MAISBOT_VM_PREFIX has only small letters, digits and -, begins with a letter and ends with -");
        }
        let has = load::device();
        let usual = Arc::new(Mutex::new(stored.limits(has)?));
        Ok(Arc::new(Self {
            vms: Box::new(Microsandbox {
                usual: usual.clone(),
                most: has,
                prefix,
                current: Default::default(),
                measured: Default::default(),
            }),
            folders: Folders::new(data.into()),
            max_vms: stored.max_vms()? as usize,
            has,
            usual,
            data: data.into(),
            usage: Default::default(),
            changes: Default::default(),
        }))
    }

    fn usual(&self) -> Result<Usual> {
        Stored::load(&self.data)?.usual(self.has)
    }

    /// Counts from the next start of each VM, without a restart of the runner.
    fn set_usual(&self, size: Size) -> Result<()> {
        if !size.is_valid() || self.usual()?.fixed {
            bail!("the default size of the VMs cannot be changed");
        }
        let mut stored = Stored::load(&self.data)?;
        stored.cpus = size.cpus.map(|cpus| cpus.min(self.has.0));
        stored.memory = size.memory.map(|memory| memory.min(self.has.1));
        stored.disk = size.disk;
        stored.save(&self.data)?;
        *self.usual.lock().unwrap() = stored.limits(self.has)?;
        Ok(())
    }

    /// Returns whether the VM is new.
    async fn ensure(&self, session: &str, network: &Network, size: Size) -> Result<bool, VmError> {
        let other = |error: anyhow::Error| VmError::Other(format!("{error:#}"));
        let _guard = self.changes.lock().await;
        let mut running = self.vms.running().await.map_err(other)?;
        // The VMs that nobody has used for the longest time make room; their files stay. Never one in which something runs.
        if !running.iter().any(|s| s == session) && running.len() >= self.max_vms {
            let mut unused = {
                let usage = self.usage.lock().unwrap();
                let last = |vm: &String| match usage.get(vm) {
                    Some((_, 1..)) => None,
                    known => Some((known.map(|(last, _)| *last), vm.clone())),
                };
                running.iter().filter_map(last).collect::<Vec<_>>()
            };
            unused.sort();
            for (_, idle) in unused {
                if running.len() < self.max_vms {
                    break;
                }
                if self.runs_something(&idle).await {
                    continue;
                }
                tracing::info!(session = idle, "stopping an unused VM to make room");
                self.vms.stop(&idle).await.map_err(other)?;
                running.retain(|vm| *vm != idle);
            }
            if running.len() >= self.max_vms {
                return Err(VmError::Full);
            }
        }
        // Another size or network needs a new start. That waits until nothing runs in the VM.
        let unused = !matches!(self.usage.lock().unwrap().get(session), Some((_, 1..)));
        if unused
            && running.iter().any(|vm| vm == session)
            && !self.vms.fits(session, network, size).await.map_err(other)?
            && !self.runs_something(session).await
        {
            tracing::info!(session, "starting the VM again with another size or network");
            self.vms.stop(session).await.map_err(other)?;
        }
        let new = self.vms.ensure(session, network, size).await.map_err(other)?;
        self.usage.lock().unwrap().entry(session.into()).or_insert((Instant::now(), 0)).0 = Instant::now();
        Ok(new)
    }

    async fn remove(&self, session: &str) -> Result<()> {
        let _guard = self.changes.lock().await;
        self.vms.remove(session).await?;
        self.usage.lock().unwrap().remove(session);
        Ok(())
    }

    async fn stop(&self, session: &str) -> Result<()> {
        let _guard = self.changes.lock().await;
        self.vms.stop(session).await
    }

    /// Whether a service or another server runs in the VM. One that does not say so counts as busy.
    async fn runs_something(&self, session: &str) -> bool {
        let mut command = self.vms.command(session, &ExecSpec::new(["maisbot-service", "busy"]));
        let status = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
        !matches!(timeout(ANSWER, status).await, Ok(Ok(status)) if status.code() == Some(1))
    }

    /// Before the runner ends. The hub starts the services again when the device is back.
    async fn stop_all(&self) {
        let _guard = self.changes.lock().await;
        for session in self.vms.running().await.unwrap_or_default() {
            tracing::info!(session, "stopping VM");
            if let Err(error) = self.vms.stop(&session).await {
                tracing::warn!(session, %error, "could not stop VM");
            }
        }
    }
}

/// Tells the hub what the device and its VMs use, until the connection ends.
async fn report_load(runner: Arc<Runner>, home: PathBuf, to: mpsc::Sender<FromRunner>) {
    let mut meter = match tokio::task::block_in_place(|| Meter::new(&home)) {
        Ok(meter) => meter,
        Err(error) => return tracing::warn!("cannot measure this device: {error:#}"),
    };
    let (mut rates, mut known, mut failed) = (Rates::default(), Vec::new(), 0);
    sleep(Duration::from_secs(1)).await;
    let mut tick = interval(MEASURE);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tick.tick().await;
        let mut vms = match timeout(MEASURE, runner.vms.load()).await.map_err(anyhow::Error::from).flatten() {
            Ok(vms) => {
                (known, failed) = (vms.clone(), 0);
                vms
            }
            Err(error) => {
                failed += 1;
                if failed == 1 {
                    tracing::warn!("cannot measure the VMs: {error:#}");
                }
                // A busy device answers late. That does not mean that its VMs have stopped.
                if failed > LATE {
                    known.clear();
                }
                known.clone()
            }
        };
        let mut device = tokio::task::block_in_place(|| meter.measure());
        let now = Instant::now();
        rates.apply("", &mut device, now);
        for (name, load) in &mut vms {
            rates.apply(name, load, now);
        }
        rates.keep(now);
        if to.send(FromRunner::Load { device, vms }).await.is_err() {
            return;
        }
    }
}

async fn pump(mut from: impl AsyncRead + Unpin, stream: u32, wrap: fn(ByteBuf) -> ExecOutput, to: mpsc::Sender<FromRunner>) {
    let mut buffer = vec![0; CHUNK];
    while let Ok(n @ 1..) = from.read(&mut buffer).await {
        if to.send(FromRunner::Output { stream, output: wrap(ByteBuf::from(&buffer[..n])) }).await.is_err() {
            return;
        }
    }
}

async fn exec(
    runner: Arc<Runner>,
    session: String,
    spec: ExecSpec,
    stream: u32,
    mut input: mpsc::UnboundedReceiver<ExecInput>,
    kill: oneshot::Receiver<()>,
    to: mpsc::Sender<FromRunner>,
) {
    let _in_use = InUse::new(&runner, &session);
    let run = async {
        let mut child =
            runner.vms.command(&session, &spec).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
        let mut stdin = child.stdin.take().context("no stdin")?;
        let feed = tokio::spawn(async move {
            while let Some(ExecInput::Data(data)) = input.recv().await {
                if stdin.write_all(&data).await.is_err() || stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        let out = pump(child.stdout.take().context("no stdout")?, stream, ExecOutput::Stdout, to.clone());
        let err = pump(child.stderr.take().context("no stderr")?, stream, ExecOutput::Stderr, to.clone());
        tokio::join!(out, err);
        let status = child.wait().await?;
        feed.abort();
        anyhow::Ok(status.code().unwrap_or(-1))
    };
    let output = tokio::select! {
        result = run => match result {
            Ok(code) => ExecOutput::Exit(code),
            Err(error) => ExecOutput::Failed(format!("{error:#}")),
        },
        // A cancelled command first sees the end of its input, so it can stop its own children.
        // Dropping `run` then kills it, also when the connection is gone.
        () = async { kill.await.ok(); sleep(KILL_GRACE).await } => ExecOutput::Failed("cancelled".into()),
    };
    to.send(FromRunner::Output { stream, output }).await.ok();
}

/// Lets blocking code read what the hub sends.
struct Incoming {
    input: mpsc::UnboundedReceiver<ExecInput>,
    rest: Vec<u8>,
    done: usize,
}

impl std::io::Read for Incoming {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        while self.done == self.rest.len() {
            match self.input.blocking_recv() {
                Some(ExecInput::Data(data)) => (self.rest, self.done) = (data.into_vec(), 0),
                Some(ExecInput::End) => self.input.close(),
                None => return Ok(0),
            }
        }
        let count = buffer.len().min(self.rest.len() - self.done);
        buffer[..count].copy_from_slice(&self.rest[self.done..self.done + count]);
        self.done += count;
        Ok(count)
    }
}

struct Outgoing {
    stream: u32,
    to: mpsc::Sender<FromRunner>,
    kill: oneshot::Receiver<()>,
}

impl std::io::Write for Outgoing {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        let part = &data[..data.len().min(CHUNK)];
        let output = ExecOutput::Stdout(ByteBuf::from(part));
        let cancelled = matches!(self.kill.try_recv(), Ok(()) | Err(oneshot::error::TryRecvError::Closed));
        if cancelled || self.to.blocking_send(FromRunner::Output { stream: self.stream, output }).is_err() {
            return Err(ErrorKind::BrokenPipe.into());
        }
        Ok(part.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Open {
    input: mpsc::UnboundedSender<ExecInput>,
    _kill: oneshot::Sender<()>,
}

/// The hub no longer accepts the key of this device.
#[derive(Debug)]
struct Blocked;

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("the hub does not know this device any more; connect it again with: maisbot-runner connect <address>")
    }
}

impl std::error::Error for Blocked {}

async fn serve(runner: &Arc<Runner>, login: &Login, device: &Device, menu: &Menu) -> Result<()> {
    let mut request = socket_url(&login.hub, "/runner").into_client_request().context("invalid address of the hub")?;
    request.headers_mut().insert("authorization", format!("Bearer {}", login.key).parse()?);
    let (socket, _) = match timeout(Duration::from_secs(20), connect_async(request)).await? {
        Err(Error::Http(response)) if response.status() == 401 => return Err(Blocked.into()),
        other => other?,
    };
    let (mut sink, mut source) = socket.split();
    sink.send(Message::Binary(
        encode(&FromRunner::Hello {
            version: VERSION,
            id: device.id.clone(),
            name: device.name.clone(),
            max_vms: runner.max_vms as u32,
            cpus: runner.has.0,
            memory: runner.has.1,
            usual: runner.usual()?,
        })
        .into(),
    ))
    .await?;

    let (to, mut outgoing) = mpsc::channel::<FromRunner>(64);
    let mut open = HashMap::<u32, Open>::new();
    let mut ping = interval(PING);
    let mut last_seen = Instant::now();
    loop {
        tokio::select! {
            Some(message) = outgoing.recv() => {
                if let FromRunner::Output { stream, output: ExecOutput::Exit(_) | ExecOutput::Failed(_) } = &message {
                    open.remove(stream);
                }
                sink.send(Message::Binary(encode(&message).into())).await?;
            }
            _ = ping.tick() => {
                if last_seen.elapsed() > PING * 3 {
                    bail!("hub does not answer");
                }
                sink.send(Message::Ping(Default::default())).await?;
            }
            message = source.next() => {
                let message = message.context("hub closed the connection")??;
                last_seen = Instant::now();
                let Message::Binary(data) = message else { continue };
                match decode::<ToRunner>(&data)? {
                    ToRunner::Welcome => {
                        tracing::info!("connected to the hub as {}", device.name);
                        menu.connected(to.clone());
                        tokio::spawn(report_load(runner.clone(), device.folder.clone(), to.clone()));
                    }
                    ToRunner::Refused(reason) => bail!("hub refused this device: {reason}"),
                    ToRunner::SetUsual(size) => {
                        if let Err(error) = runner.set_usual(size) {
                            tracing::warn!("{error:#}");
                        }
                        to.try_send(FromRunner::Usual(runner.usual()?)).ok();
                        menu.changed();
                    }
                    ToRunner::Vms(vms) => menu.show(vms),
                    ToRunner::Asked { session, result } => menu.answered(&session, result),
                    ToRunner::RemoveVm { session } => {
                        let (runner, to) = (runner.clone(), to.clone());
                        tokio::spawn(async move {
                            match runner.remove(&session).await {
                                Ok(()) => drop(to.send(FromRunner::VmRemoved { session }).await),
                                // The hub asks again with the next connection.
                                Err(error) => tracing::warn!(session, "could not delete VM: {error:#}"),
                            }
                        });
                    }
                    ToRunner::StopVm { session } => {
                        let runner = runner.clone();
                        tokio::spawn(async move {
                            if let Err(error) = runner.stop(&session).await {
                                tracing::warn!(session, "could not stop VM: {error:#}");
                            }
                        });
                    }
                    ToRunner::EnsureVm { request, session, network, size } => {
                        let (runner, to) = (runner.clone(), to.clone());
                        tokio::spawn(async move {
                            let result = runner.ensure(&session, &network, size).await;
                            to.send(FromRunner::VmReady { request, result }).await.ok();
                        });
                    }
                    ToRunner::Open { stream, session, spec } => {
                        let (input, input_rx) = mpsc::unbounded_channel();
                        let (kill, kill_rx) = oneshot::channel();
                        open.insert(stream, Open { input, _kill: kill });
                        tokio::spawn(exec(runner.clone(), session, spec, stream, input_rx, kill_rx, to.clone()));
                    }
                    ToRunner::Folder { stream, call } => {
                        let (input, input_rx) = mpsc::unbounded_channel();
                        let (kill, kill_rx) = oneshot::channel();
                        open.insert(stream, Open { input, _kill: kill });
                        let (runner, to) = (runner.clone(), to.clone());
                        tokio::task::spawn_blocking(move || {
                            let input = Incoming { input: input_rx, rest: Vec::new(), done: 0 };
                            let mut output = BufWriter::with_capacity(CHUNK, Outgoing { stream, to: to.clone(), kill: kill_rx });
                            let result = runner.folders.run(call, input, &mut output);
                            let result = result.and_then(|()| Ok(output.flush()?));
                            // What is left would otherwise be written after an error.
                            drop(output.into_parts());
                            let output = match result {
                                Ok(()) => ExecOutput::Exit(0),
                                Err(error) => ExecOutput::Failed(format!("{error:#}")),
                            };
                            to.blocking_send(FromRunner::Output { stream, output }).ok();
                        });
                    }
                    ToRunner::Input { stream, input } => {
                        if let Some(open) = open.get(&stream) {
                            open.input.send(input).ok();
                        }
                    }
                    ToRunner::Kill { stream } => drop(open.remove(&stream)),
                }
            }
        }
    }
}

fn data_folder() -> Result<PathBuf> {
    Ok(match maisbot_pair::setting("RUNNER_DATA") {
        Some(folder) => std::path::absolute(folder)?,
        None => maisbot_pair::data_folder()?.join("runner"),
    })
}

struct Device {
    id: String,
    name: String,
    folder: PathBuf,
}

impl Device {
    /// The id is created once, so the hub finds the device and its VMs again after any restart or rename.
    fn load(folder: &Path, stored: &Stored) -> Result<Self> {
        let file = folder.join("device-id");
        let id = match fs::read_to_string(&file) {
            Ok(id) => id.trim().to_owned(),
            Err(error) if error.kind() == ErrorKind::NotFound => {
                let id: String = rand::random::<[u8; 16]>().iter().map(|b| format!("{b:02x}")).collect();
                fs::create_dir_all(folder)?;
                fs::write(&file, &id)?;
                id
            }
            Err(error) => return Err(error).context(format!("cannot read {}", file.display())),
        };
        Ok(Self { id, name: stored.name(), folder: folder.into() })
    }
}

async fn stop_signal() {
    #[cfg(unix)]
    {
        let mut term = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()).expect("signal handler");
        tokio::select! { _ = term.recv() => {}, _ = tokio::signal::ctrl_c() => {} }
    }
    #[cfg(not(unix))]
    tokio::signal::ctrl_c().await.ok();
}

/// Only one runner may use the data, or the hub would see the same device twice.
fn lock(data: &Path) -> Result<fs::File> {
    let file = fs::File::create(data.join("lock"))?;
    let started = Instant::now();
    loop {
        match file.try_lock() {
            Ok(()) => return Ok(file),
            // With a restart the old runner may take a moment to end.
            Err(fs::TryLockError::WouldBlock) if started.elapsed() < Duration::from_secs(3) => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(fs::TryLockError::WouldBlock) => bail!("the runner is already running"),
            Err(fs::TryLockError::Error(error)) => return Err(error.into()),
        }
    }
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let data = data_folder()?;
    let stored = Stored::load(&data)?;
    let args: Vec<String> = env::args().skip(1).collect();
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {}
        ["connect", hub] => {
            connect(&data, &stored, hub, maisbot_pair::show)?;
            println!("Connected. Start the runner with: maisbot-runner");
            return Ok(());
        }
        ["autostart"] => {
            Login::load(&data.join("hub.json")).context("connect the device first")?;
            return autostart::on(&data);
        }
        ["autostart", "show"] => return autostart::show(&data),
        ["autostart", "off"] => return autostart::off(),
        ["allow", folder] => {
            println!("Maisbot may now read and change {}", Folders::new(data).allow(folder.as_ref())?.display());
            return Ok(());
        }
        _ => bail!("{HELP}"),
    }
    let device = Device::load(&data, &stored)?;
    let _lock = lock(&data)?;
    let runtime = tokio::runtime::Runtime::new()?;
    #[cfg(target_os = "macos")]
    if stored::text("ICON", "on") != "off" && maisbot_tray::is_possible() {
        return icon::run(&runtime, device, stored);
    }
    let login = Login::load(&data.join("hub.json")).context("not connected yet; run: maisbot-runner connect <address>")?;
    runtime.block_on(async {
        let runner = Runner::new(&data, &stored)?;
        runner.vms.prepare().await?;
        let menu = Menu::default();
        tokio::select! {
            () = work(&runner, &login, &device, &menu) => {}
            () = stop_signal() => {}
        }
        runner.stop_all().await;
        Ok(())
    })
}

/// Gets a key from the hub and keeps it. Blocks until the user has allowed it.
fn connect(data: &Path, stored: &Stored, hub: &str, show: impl Fn(&str, &str)) -> Result<()> {
    let device = Device::load(data, stored)?;
    let request = PairRequest { kind: AccessKind::Runner, name: device.name, device: Some(device.id) };
    pair(hub, &request, show)?.save(&data.join("hub.json"))
}

/// Serves the hub until it does not know this device any more.
async fn work(runner: &Arc<Runner>, login: &Login, device: &Device, menu: &Menu) {
    let mut wait = 1;
    loop {
        let started = Instant::now();
        let error = serve(runner, login, device, menu).await.expect_err("serve only ends with an error");
        menu.lost(&error);
        if error.is::<Blocked>() {
            return tracing::error!("{error}");
        }
        // A connection that held for a while resets the waiting time.
        wait = if started.elapsed() > Duration::from_secs(60) { 1 } else { (wait * 2).min(30) };
        tracing::warn!("{error:#}; next attempt in {wait} s");
        sleep(Duration::from_secs(wait)).await;
    }
}
