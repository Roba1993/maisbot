//! Messages between hub, runner and agent bridge.
use anyhow::{Context, Result};
use bytes::Bytes;
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_bytes::ByteBuf;
use tokio::net::UnixStream;
use tokio_util::codec::{Framed, LengthDelimitedCodec};

/// Raised on every incompatible change; the hub refuses other versions.
pub const VERSION: u32 = 3;
/// Where the project lives inside every VM.
pub const REPO_DIR: &str = "/work/repo";
/// Largest data chunk in one message.
pub const CHUNK: usize = 32 * 1024;
const MAX_FRAME: usize = 1024 * 1024;

/// A command to run in a session's VM.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExecSpec {
    pub argv: Vec<String>,
    pub cwd: String,
}

impl ExecSpec {
    pub fn new<S: Into<String>>(argv: impl IntoIterator<Item = S>) -> Self {
        Self { argv: argv.into_iter().map(Into::into).collect(), cwd: REPO_DIR.into() }
    }

    /// Runs a shell script; `args` arrive as `$1`, `$2` and so on.
    pub fn sh<'a>(script: &'a str, args: impl IntoIterator<Item = &'a str>) -> Self {
        Self::new(["sh", "-c", script, "sh"].into_iter().chain(args))
    }

    pub fn cwd(mut self, cwd: &str) -> Self {
        self.cwd = cwd.into();
        self
    }
}

/// Input for a running command.
#[derive(Debug, Serialize, Deserialize)]
pub enum ExecInput {
    Data(ByteBuf),
    End,
}

/// Output of a running command. `Exit` and `Failed` are always last.
#[derive(Debug, Serialize, Deserialize)]
pub enum ExecOutput {
    Stdout(ByteBuf),
    Stderr(ByteBuf),
    Exit(i32),
    Failed(String),
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ToRunner {
    Welcome,
    Refused(String),
    /// Create, start or wake the session's VM. Answered by `VmReady`.
    EnsureVm {
        request: u32,
        session: String,
    },
    Open {
        stream: u32,
        session: String,
        spec: ExecSpec,
    },
    Input {
        stream: u32,
        input: ExecInput,
    },
    Kill {
        stream: u32,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum FromRunner {
    /// `id` stays the same for the life of the device, `name` is for people.
    Hello {
        version: u32,
        id: String,
        name: String,
    },
    /// Whether the VM is new, or why it could not start.
    VmReady {
        request: u32,
        result: Result<bool, String>,
    },
    Output {
        stream: u32,
        output: ExecOutput,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Codex,
}

/// One message for an agent. `token` opens commands in this session's VM only, until the turn ends.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Turn {
    pub id: i64,
    pub session: String,
    pub token: String,
    pub agent: Agent,
    pub model: Option<String>,
    /// The agent's own chat id from an earlier turn.
    pub thread: Option<String>,
    pub prompt: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    Thread {
        id: String,
    },
    /// The agent no longer knows the chat; the next turn has to start a new one.
    ThreadLost,
    Text {
        text: String,
    },
    Tool {
        name: String,
        detail: String,
    },
    Done {
        usage: String,
    },
    Failed {
        error: String,
    },
}

/// Body of the hub's `/api/exec`, answered with `ExecResult`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ExecRequest {
    pub session: String,
    pub spec: ExecSpec,
    pub stdin: ByteBuf,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct ExecResult {
    pub code: i32,
    pub stdout: ByteBuf,
    pub stderr: ByteBuf,
}

/// Body of the hub's `/api/turn`, answered with `TurnStarted`. The turn runs without the client.
#[derive(Debug, Serialize, Deserialize)]
pub struct TurnRequest {
    pub session: String,
    pub agent: Agent,
    pub model: Option<String>,
    pub prompt: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct TurnStarted {
    pub turn: i64,
    /// Number of the stored message; the turn's events follow after it.
    pub seq: i64,
}

/// One line of a session's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Entry {
    /// The user's message, stored before anything else happens.
    User {
        agent: Agent,
        text: String,
    },
    /// The turn cannot start yet.
    Waiting {
        reason: String,
    },
    Text {
        text: String,
    },
    Tool {
        name: String,
        detail: String,
    },
    /// The VM recorded a new state of the files.
    Saved {
        number: i64,
        files: usize,
    },
    Note {
        text: String,
    },
    Done {
        usage: String,
    },
    Failed {
        error: String,
    },
    Stopped,
    /// Hub or agents went down during the turn.
    Interrupted,
}

impl Entry {
    /// Whether this entry ends its turn.
    pub fn is_end(&self) -> bool {
        matches!(self, Self::Done { .. } | Self::Failed { .. } | Self::Stopped | Self::Interrupted)
    }
}

/// Body of the hub's `/api/sessions`. A session stays on its device, because its VM is there.
#[derive(Debug, Serialize, Deserialize)]
pub struct NewSession {
    pub project: String,
    pub title: String,
    /// Id of a device; without one the hub chooses.
    pub device: Option<String>,
}

/// `seq` only grows, so a client continues after the last number it has seen.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub seq: i64,
    pub turn: Option<i64>,
    /// Milliseconds since 1970.
    pub at: i64,
    pub entry: Entry,
}

/// What a member may do: a viewer only looks, an editor works, an owner also manages the project.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Editor,
    Owner,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    pub role: Role,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub project: String,
    pub title: String,
    /// Name of the device that holds the session's VM.
    pub device: Option<String>,
    pub waiting: i64,
    pub working: bool,
    pub turns: i64,
    /// Number of the newest stored state of the files.
    pub saved: Option<i64>,
}

/// Answer to a request that created something.
#[derive(Debug, Serialize, Deserialize)]
pub struct Created {
    pub id: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct NewProject {
    pub name: String,
}

/// First message on the hub's local socket; it decides what the connection is for.
#[derive(Debug, Serialize, Deserialize)]
pub enum LocalHello {
    Bridge {
        version: u32,
    },
    /// The connection then carries `ExecInput` one way and `ExecOutput` the other.
    Exec {
        token: String,
        spec: ExecSpec,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ToBridge {
    Turn(Turn),
    Cancel { turn: i64 },
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FromBridge {
    pub turn: i64,
    pub event: AgentEvent,
}

pub fn encode<T: Serialize>(message: &T) -> Vec<u8> {
    rmp_serde::to_vec_named(message).expect("protocol messages always serialize")
}

pub fn decode<T: DeserializeOwned>(data: &[u8]) -> Result<T> {
    rmp_serde::from_slice(data).context("unreadable message")
}

/// Length-framed messages over the hub's local socket.
pub struct Local(Framed<UnixStream, LengthDelimitedCodec>);

pub struct LocalSender(futures_util::stream::SplitSink<Framed<UnixStream, LengthDelimitedCodec>, Bytes>);
pub struct LocalReceiver(futures_util::stream::SplitStream<Framed<UnixStream, LengthDelimitedCodec>>);

impl Local {
    pub fn new(stream: UnixStream) -> Self {
        Self(LengthDelimitedCodec::builder().max_frame_length(MAX_FRAME).new_framed(stream))
    }

    pub fn split(self) -> (LocalSender, LocalReceiver) {
        let (tx, rx) = self.0.split();
        (LocalSender(tx), LocalReceiver(rx))
    }
}

impl LocalSender {
    pub async fn send<T: Serialize>(&mut self, message: &T) -> Result<()> {
        Ok(self.0.send(encode(message).into()).await?)
    }
}

impl LocalReceiver {
    /// The next message, or `None` once the other side closed the connection.
    pub async fn next<T: DeserializeOwned>(&mut self) -> Result<Option<T>> {
        match self.0.next().await {
            Some(frame) => Ok(Some(decode(&frame?)?)),
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn local_messages_round_trip() {
        let (a, b) = UnixStream::pair().unwrap();
        let (mut tx, _keep) = Local::new(a).split();
        let (_tx, mut rx) = Local::new(b).split();
        let data = vec![0, 255, 10, 13];
        tx.send(&ExecOutput::Stdout(ByteBuf::from(data.clone()))).await.unwrap();
        tx.send(&ExecOutput::Exit(3)).await.unwrap();
        assert!(matches!(rx.next().await.unwrap(), Some(ExecOutput::Stdout(d)) if d == data));
        assert!(matches!(rx.next().await.unwrap(), Some(ExecOutput::Exit(3))));
    }

    #[test]
    fn shell_arguments_are_not_part_of_the_script() {
        let spec = ExecSpec::sh("cat \"$1\"", ["a; rm -rf b"]);
        assert_eq!(spec.argv, ["sh", "-c", "cat \"$1\"", "sh", "a; rm -rf b"]);
    }
}
