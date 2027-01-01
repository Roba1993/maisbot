//! Opens commands in the session's VM through the hub's local socket.
use std::path::Path;

use anyhow::{Context, Result, bail};
use maisbot_protocol::{CHUNK, Clipped, ExecInput, ExecOutput, ExecSpec, Local, LocalHello, LocalReceiver, LocalSender};
use serde_bytes::ByteBuf;
use tokio::net::UnixStream;

pub async fn open(socket: &Path, token: &str, spec: ExecSpec) -> Result<(LocalSender, LocalReceiver)> {
    let stream = UnixStream::connect(socket).await.context("the hub is not reachable")?;
    let (mut tx, rx) = Local::new(stream).split();
    tx.send(&LocalHello::Exec { token: token.into(), spec }).await?;
    Ok((tx, rx))
}

/// Output of a finished command. Long output loses its middle, never its size.
pub struct Output {
    pub code: i32,
    pub stdout: Clipped,
    pub stderr: Clipped,
}

/// Runs a command to its end and keeps up to `limit` bytes of each output.
pub async fn run(socket: &Path, token: &str, spec: ExecSpec, stdin: &[u8], limit: usize) -> Result<Output> {
    let (mut tx, mut rx) = open(socket, token, spec).await?;
    let feed = async {
        for chunk in stdin.chunks(CHUNK) {
            tx.send(&ExecInput::Data(ByteBuf::from(chunk))).await?;
        }
        tx.send(&ExecInput::End).await?;
        std::future::pending::<Result<Output>>().await
    };
    let read = async {
        let (mut stdout, mut stderr) = (Clipped::new(limit / 2), Clipped::new(limit / 2));
        loop {
            match rx.next().await?.context("the hub closed the connection")? {
                ExecOutput::Stdout(data) => stdout.push(&data),
                ExecOutput::Stderr(data) => stderr.push(&data),
                ExecOutput::Exit(code) => {
                    return Ok(Output { code, stdout, stderr });
                }
                ExecOutput::Failed(error) => bail!(error),
            }
        }
    };
    tokio::select! {
        result = read => result,
        // The command may end before it has read all input; its result still counts.
        Err(error) = feed => Err(error),
    }
}
