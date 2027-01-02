//! The hub's side of a connected runner.
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
};

use anyhow::{Context, Result, bail};
use maisbot_protocol::{
    CHUNK, ExecInput, ExecOutput, ExecResult, ExecSpec, FolderCall, FromRunner, Network, Size, ToRunner, Usual, VmError,
};
use serde_bytes::ByteBuf;
use tokio::{
    io::{AsyncRead, AsyncReadExt},
    sync::{mpsc, oneshot},
};

use crate::load::{self, Loads};

/// Unread output of one command, in messages of up to 32 KiB.
const OUTPUT_QUEUE: usize = 1024;

pub struct Link {
    pub id: String,
    pub name: String,
    pub max_vms: u32,
    /// Its processors, and its memory in GB.
    pub has: (u32, u32),
    pub usual: Mutex<Usual>,
    pub loads: Mutex<Loads>,
    to: mpsc::Sender<ToRunner>,
    next: AtomicU32,
    waiting: Mutex<Waiting>,
    /// Sessions whose VM was prepared over this connection.
    ready: Mutex<HashMap<String, Arc<tokio::sync::Mutex<bool>>>>,
}

#[derive(Default)]
struct Waiting {
    closed: bool,
    vms: HashMap<u32, oneshot::Sender<Result<bool, VmError>>>,
    streams: HashMap<u32, mpsc::Sender<ExecOutput>>,
}

impl Link {
    pub fn new(id: String, name: String, max_vms: u32, has: (u32, u32), to: mpsc::Sender<ToRunner>) -> Arc<Self> {
        Arc::new(Self {
            id,
            name,
            max_vms,
            has,
            usual: Default::default(),
            loads: Default::default(),
            to,
            next: AtomicU32::new(1),
            waiting: Default::default(),
            ready: Default::default(),
        })
    }

    pub fn ready(&self, session: &str) -> Arc<tokio::sync::Mutex<bool>> {
        self.ready.lock().unwrap().entry(session.into()).or_default().clone()
    }

    pub fn is_closed(&self) -> bool {
        self.waiting.lock().unwrap().closed
    }

    pub async fn remove_vm(&self, session: &str) -> Result<()> {
        self.to.send(ToRunner::RemoveVm { session: session.into() }).await.context("the runner is gone")
    }

    pub async fn send(&self, message: ToRunner) -> Result<()> {
        self.to.send(message).await.context("the runner is gone")
    }

    pub async fn stop_vm(&self, session: &str) -> Result<()> {
        self.to.send(ToRunner::StopVm { session: session.into() }).await.context("the runner is gone")
    }

    /// Returns whether the VM did not run before, or nothing if the device has no place for it right now.
    pub async fn ensure_vm(&self, session: &str, network: Network, size: Size) -> Result<Option<bool>> {
        let request = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut waiting = self.waiting.lock().unwrap();
            if waiting.closed {
                bail!("the runner is gone");
            }
            waiting.vms.insert(request, tx);
        }
        self.to
            .send(ToRunner::EnsureVm { request, session: session.into(), network, size })
            .await
            .context("the runner is gone")?;
        match rx.await.context("the runner is gone")? {
            Ok(new) => Ok(Some(new)),
            Err(VmError::Full) => Ok(None),
            Err(VmError::Other(error)) => bail!("VM could not start: {error}"),
        }
    }

    pub async fn open(self: &Arc<Self>, session: &str, spec: ExecSpec) -> Result<Exec> {
        let session = session.into();
        self.start(|stream| ToRunner::Open { stream, session, spec }).await
    }

    /// Works on a folder of the device itself.
    pub async fn folder(self: &Arc<Self>, call: FolderCall) -> Result<Exec> {
        self.start(|stream| ToRunner::Folder { stream, call }).await
    }

    async fn start(self: &Arc<Self>, message: impl FnOnce(u32) -> ToRunner) -> Result<Exec> {
        let stream = self.next.fetch_add(1, Ordering::Relaxed);
        let (tx, output) = mpsc::channel(OUTPUT_QUEUE);
        {
            let mut waiting = self.waiting.lock().unwrap();
            if waiting.closed {
                bail!("the runner is gone");
            }
            waiting.streams.insert(stream, tx);
        }
        let exec = Exec { link: self.clone(), stream, output };
        self.to.send(message(stream)).await.context("the runner is gone")?;
        Ok(exec)
    }

    /// Handles one message of the runner. Never waits, so one command cannot block the others.
    /// Returns whether other VMs run than before.
    pub fn receive(&self, message: FromRunner) -> bool {
        if let FromRunner::Load { device, vms } = message {
            return self.loads.lock().unwrap().add(device, vms, load::now());
        }
        let mut waiting = self.waiting.lock().unwrap();
        match message {
            FromRunner::Hello { .. }
            | FromRunner::Usual(_)
            | FromRunner::VmRemoved { .. }
            | FromRunner::Ask { .. }
            | FromRunner::Load { .. } => {}
            FromRunner::VmReady { request, result } => {
                if let Some(tx) = waiting.vms.remove(&request) {
                    tx.send(result).ok();
                }
            }
            FromRunner::Output { stream, output } => {
                let last = matches!(output, ExecOutput::Exit(_) | ExecOutput::Failed(_));
                let full = waiting.streams.get(&stream).is_some_and(|tx| tx.try_send(output).is_err());
                // A reader that cannot keep up loses the command instead of filling the memory.
                if last || full {
                    waiting.streams.remove(&stream);
                }
            }
        }
        false
    }

    /// Ends everything that still waits for this runner.
    pub fn close(&self) {
        *self.waiting.lock().unwrap() = Waiting { closed: true, ..Default::default() };
    }
}

/// A running command. Dropping it ends the command.
pub struct Exec {
    link: Arc<Link>,
    stream: u32,
    output: mpsc::Receiver<ExecOutput>,
}

impl Exec {
    /// The next output; always ends with `Exit` or `Failed`.
    pub async fn next(&mut self) -> ExecOutput {
        self.output.recv().await.unwrap_or_else(|| ExecOutput::Failed("connection to the command was lost".into()))
    }

    pub fn input(&self) -> Input {
        Input { to: self.link.to.clone(), stream: self.stream }
    }

    /// Sends all input at once.
    pub async fn feed(&self, stdin: impl AsyncRead + Unpin) -> Result<()> {
        Self::feed_to(self.input(), stdin).await
    }

    async fn feed_to(input: Input, mut stdin: impl AsyncRead + Unpin) -> Result<()> {
        let mut buffer = vec![0; CHUNK];
        loop {
            match stdin.read(&mut buffer).await? {
                0 => return input.send(ExecInput::End).await,
                n => input.send(ExecInput::Data(ByteBuf::from(&buffer[..n]))).await?,
            }
        }
    }

    /// Feeds `stdin`, then collects at most `limit` bytes of output.
    pub async fn collect(mut self, stdin: impl AsyncRead + Unpin, limit: usize) -> Result<ExecResult> {
        let input = self.input();
        let feed = async {
            Self::feed_to(input, stdin).await?;
            // Only the output side decides when the command is over.
            std::future::pending::<Result<()>>().await
        };
        let read = async {
            let mut result = ExecResult::default();
            loop {
                match self.next().await {
                    ExecOutput::Stdout(data) => result.stdout.extend_from_slice(&data),
                    ExecOutput::Stderr(data) => result.stderr.extend_from_slice(&data),
                    ExecOutput::Exit(code) => {
                        result.code = code;
                        return Ok(result);
                    }
                    ExecOutput::Failed(error) => bail!(error),
                }
                if result.stdout.len() + result.stderr.len() > limit {
                    bail!("the command printed more than {limit} bytes");
                }
            }
        };
        tokio::select! {
            result = read => result,
            result = feed => result.map(|()| ExecResult::default()),
        }
    }
}

#[derive(Clone)]
pub struct Input {
    to: mpsc::Sender<ToRunner>,
    stream: u32,
}

impl Input {
    pub async fn send(&self, input: ExecInput) -> Result<()> {
        self.to.send(ToRunner::Input { stream: self.stream, input }).await.context("the runner is gone")
    }
}

impl Drop for Exec {
    fn drop(&mut self) {
        self.link.waiting.lock().unwrap().streams.remove(&self.stream);
        let (to, stream) = (self.link.to.clone(), self.stream);
        tokio::spawn(async move { to.send(ToRunner::Kill { stream }).await.ok() });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_lost_runner_fails_open_commands() {
        let (to, _keep) = mpsc::channel(8);
        let link = Link::new("id".into(), "test".into(), 4, (8, 16), to);
        let mut exec = link.open("a", ExecSpec::new(["true"])).await.unwrap();
        link.close();
        assert!(matches!(exec.next().await, ExecOutput::Failed(_)));
        assert!(link.open("a", ExecSpec::new(["true"])).await.is_err());
        assert!(link.ensure_vm("a", Network::default(), Size::default()).await.is_err());
    }

    #[tokio::test]
    async fn dropping_a_command_kills_it() {
        let (to, mut sent) = mpsc::channel(8);
        let link = Link::new("id".into(), "test".into(), 4, (8, 16), to);
        let exec = link.open("a", ExecSpec::new(["true"])).await.unwrap();
        let stream = exec.stream;
        drop(exec);
        assert!(matches!(sent.recv().await, Some(ToRunner::Open { .. })));
        assert!(matches!(sent.recv().await, Some(ToRunner::Kill { stream: s }) if s == stream));
    }

    #[tokio::test]
    async fn a_flood_of_output_ends_the_command() {
        let (to, _keep) = mpsc::channel(8);
        let link = Link::new("id".into(), "test".into(), 4, (8, 16), to);
        let mut exec = link.open("a", ExecSpec::new(["yes"])).await.unwrap();
        for _ in 0..OUTPUT_QUEUE + 5 {
            link.receive(FromRunner::Output { stream: exec.stream, output: ExecOutput::Stdout(ByteBuf::new()) });
        }
        for _ in 0..OUTPUT_QUEUE {
            assert!(matches!(exec.next().await, ExecOutput::Stdout(_)));
        }
        assert!(matches!(exec.next().await, ExecOutput::Failed(_)));
    }
}
