//! Opens commands in the session's VM through the hub's local socket.
use std::path::Path;

use anyhow::{Context, Result, bail};
use maisbot_protocol::{CHUNK, ExecInput, ExecOutput, ExecSpec, Local, LocalHello, LocalReceiver, LocalSender};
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

/// Keeps the first and last `half` bytes.
pub struct Clipped {
    half: usize,
    head: Vec<u8>,
    tail: Vec<u8>,
    pub cut: usize,
}

impl Clipped {
    pub fn new(half: usize) -> Self {
        Self { half, head: Vec::new(), tail: Vec::new(), cut: 0 }
    }

    pub fn push(&mut self, data: &[u8]) {
        let (head, rest) = data.split_at(data.len().min(self.half - self.head.len()));
        self.head.extend_from_slice(head);
        self.tail.extend_from_slice(rest);
        let extra = self.tail.len().saturating_sub(self.half);
        self.tail.drain(..extra);
        self.cut += extra;
    }

    pub fn text(&self) -> String {
        if self.cut == 0 {
            return String::from_utf8_lossy(&[&self.head[..], &self.tail].concat()).into_owned();
        }
        let (head, tail) = (String::from_utf8_lossy(&self.head), String::from_utf8_lossy(&self.tail));
        format!("{head}\n[... {} bytes cut ...]\n{tail}", self.cut)
    }

    /// The whole output, or `None` if something was cut.
    pub fn whole(self) -> Option<Vec<u8>> {
        (self.cut == 0).then(|| [self.head, self.tail].concat())
    }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_output_keeps_both_ends() {
        let mut clipped = Clipped::new(4);
        for byte in b"abcdefghijkl" {
            clipped.push(&[*byte]);
        }
        assert_eq!(clipped.text(), "abcd\n[... 4 bytes cut ...]\nijkl");
        assert!(clipped.whole().is_none());
        let mut short = Clipped::new(4);
        short.push(b"abcdefgh");
        assert_eq!(short.whole().unwrap(), b"abcdefgh");
    }
}
