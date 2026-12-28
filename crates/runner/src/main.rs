//! Runs on a device, connects to the hub and executes commands in session VMs.
use std::{
    collections::HashMap,
    env,
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use robos_protocol::{CHUNK, ExecInput, ExecOutput, ExecSpec, FromRunner, ToRunner, VERSION, decode, encode};
use robos_vm::{Limits, Microsandbox, VmRuntime};
use serde_bytes::ByteBuf;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    sync::{mpsc, oneshot},
    time::{interval, sleep, timeout},
};
use tokio_tungstenite::{connect_async, tungstenite::Message, tungstenite::client::IntoClientRequest};

const IDLE_STOP: Duration = Duration::from_secs(15 * 60);
const HUB_LOST_STOP: Duration = Duration::from_secs(5 * 60);
const KILL_GRACE: Duration = Duration::from_secs(2);
const PING: Duration = Duration::from_secs(20);

struct Runner {
    vms: Box<dyn VmRuntime>,
    max_vms: usize,
    /// Last use and open commands per session, for stopping idle VMs.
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
    async fn ensure(&self, session: &str) -> Result<()> {
        let _guard = self.changes.lock().await;
        let running = self.vms.running().await?;
        if !running.iter().any(|s| s == session) && running.len() >= self.max_vms {
            bail!("all {} VMs of this device are in use", self.max_vms);
        }
        self.vms.ensure(session).await?;
        self.usage.lock().unwrap().entry(session.into()).or_insert((Instant::now(), 0)).0 = Instant::now();
        Ok(())
    }

    /// Stops running VMs that have been unused for `idle`.
    async fn stop_idle(&self, idle: Duration) {
        let _guard = self.changes.lock().await;
        for session in self.vms.running().await.unwrap_or_default() {
            let busy = {
                let mut usage = self.usage.lock().unwrap();
                let (last, open) = *usage.entry(session.clone()).or_insert((Instant::now(), 0));
                open > 0 || last.elapsed() < idle
            };
            if !busy {
                tracing::info!(session, "stopping idle VM");
                if let Err(error) = self.vms.stop(&session).await {
                    tracing::warn!(session, %error, "could not stop VM");
                }
            }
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

struct Open {
    input: mpsc::UnboundedSender<ExecInput>,
    _kill: oneshot::Sender<()>,
}

async fn serve(runner: &Arc<Runner>, url: &str, token: &str, device: &str) -> Result<()> {
    let mut request = url.into_client_request().context("invalid ROBOS_HUB_URL")?;
    request.headers_mut().insert("authorization", format!("Bearer {token}").parse()?);
    let (socket, _) = timeout(Duration::from_secs(20), connect_async(request)).await??;
    let (mut sink, mut source) = socket.split();
    sink.send(Message::Binary(encode(&FromRunner::Hello { version: VERSION, device: device.into() }).into())).await?;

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
                    ToRunner::Welcome => tracing::info!("connected to the hub"),
                    ToRunner::Refused(reason) => bail!("hub refused this device: {reason}"),
                    ToRunner::EnsureVm { request, session } => {
                        let (runner, to) = (runner.clone(), to.clone());
                        tokio::spawn(async move {
                            let error = runner.ensure(&session).await.err().map(|e| format!("{e:#}"));
                            to.send(FromRunner::VmReady { request, error }).await.ok();
                        });
                    }
                    ToRunner::Open { stream, session, spec } => {
                        let (input, input_rx) = mpsc::unbounded_channel();
                        let (kill, kill_rx) = oneshot::channel();
                        open.insert(stream, Open { input, _kill: kill });
                        tokio::spawn(exec(runner.clone(), session, spec, stream, input_rx, kill_rx, to.clone()));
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

fn setting(name: &str, default: &str) -> String {
    env::var(name).unwrap_or_else(|_| default.into())
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .with_writer(std::io::stderr)
        .init();
    let url = env::var("ROBOS_HUB_URL").context("set ROBOS_HUB_URL, for example wss://robos.example.com/runner")?;
    let token = env::var("ROBOS_TOKEN").context("set ROBOS_TOKEN to the hub's device code")?;
    let device = setting("ROBOS_DEVICE", "Mac");
    let limits = Limits { cpus: setting("ROBOS_VM_CPUS", "2").parse()?, memory: setting("ROBOS_VM_MEMORY", "2G") };
    let runner = Arc::new(Runner {
        vms: Box::new(Microsandbox { limits }),
        max_vms: setting("ROBOS_MAX_VMS", "4").parse()?,
        usage: Default::default(),
        changes: Default::default(),
    });
    runner.vms.prepare().await?;

    let lost_since = Arc::new(Mutex::new(Some(Instant::now())));
    tokio::spawn({
        let (runner, lost_since) = (runner.clone(), lost_since.clone());
        async move {
            loop {
                sleep(Duration::from_secs(30)).await;
                let lost = lost_since.lock().unwrap().is_some_and(|since| since.elapsed() > HUB_LOST_STOP);
                runner.stop_idle(if lost { Duration::ZERO } else { IDLE_STOP }).await;
            }
        }
    });

    let work = async {
        let mut wait = 1;
        loop {
            let started = Instant::now();
            *lost_since.lock().unwrap() = None;
            let error = serve(&runner, &url, &token, &device).await.expect_err("serve only ends with an error");
            // A connection that held for a while resets the waiting time.
            wait = if started.elapsed() > Duration::from_secs(60) { 1 } else { (wait * 2).min(30) };
            lost_since.lock().unwrap().get_or_insert_with(Instant::now);
            tracing::warn!("{error:#}; next attempt in {wait} s");
            sleep(Duration::from_secs(wait)).await;
        }
    };
    tokio::select! {
        () = work => {}
        _ = tokio::signal::ctrl_c() => runner.stop_idle(Duration::ZERO).await,
    }
    Ok(())
}
