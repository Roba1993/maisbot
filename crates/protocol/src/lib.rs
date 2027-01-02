//! Messages between hub, runner and agent bridge.
use anyhow::{Context, Result};
pub use maisbot_api::*;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_bytes::ByteBuf;

mod clipped;
pub use clipped::Clipped;

/// Only the server has such a socket, and it always runs on Linux. The runner also has to work on Windows.
#[cfg(unix)]
mod local;
#[cfg(unix)]
pub use local::{Local, LocalReceiver, LocalSender};

/// Raised on every incompatible change; the hub refuses other versions.
pub const VERSION: u32 = 20;
/// Where the project lives inside every VM.
pub const REPO_DIR: &str = "/work/repo";
/// Largest data chunk in one message.
pub const CHUNK: usize = 32 * 1024;
/// A turn carries its pictures.
#[cfg(unix)]
const MAX_FRAME: usize = 16 * 1024 * 1024;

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

/// The only things that the hub can do outside of VMs. The device allows them in chosen folders only.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum FolderCall {
    /// Prints a `FolderList`.
    List { path: Option<String> },
    /// Prints a `FolderInfo`.
    Scan { path: String },
    /// Prints a `FolderState` in one line, then a Git pack without what `known` reaches.
    Read { path: String, known: Vec<String>, last: Option<LastState> },
    /// Reads a list of `Change` in one line, then a Git pack with their contents. Prints a `FolderPlan`.
    Apply { path: String, id: String, write: bool },
    /// Takes back an `Apply` with the same id. Prints a `FolderPlan`.
    Undo { path: String, id: String, write: bool },
}

/// What the hub got from the folder last time. The commit is used again if nothing changed.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LastState {
    pub commit: String,
    pub head: String,
    pub tree: String,
}

/// The files of a folder as a Git commit, with the history that belongs to it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FolderState {
    pub commit: String,
    pub head: String,
    pub branch: String,
    /// Id and name of branches and tags.
    pub refs: Vec<(String, String)>,
    pub info: FolderInfo,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blob {
    /// As in Git: 100644, 100755 or 120000.
    pub mode: String,
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Change {
    pub path: String,
    pub old: Option<Blob>,
    pub new: Option<Blob>,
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

/// A VM of the device, for the menu that the runner shows there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceVm {
    pub session: String,
    pub title: String,
    pub project: String,
    pub runs: bool,
    /// An AI works in it.
    pub working: bool,
    /// What was chosen for this VM.
    pub size: Size,
    /// What it gets for the rest.
    pub usual: Size,
}

/// The size of the VMs where nobody has chosen.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usual {
    pub size: Size,
    /// Variables of the runner decide about it.
    pub fixed: bool,
}

/// What the user wants from a VM on the device itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum VmAction {
    Start,
    /// Also ends the work of the AI.
    Stop,
    Restart,
    /// Chats and files stay in the hub.
    Delete,
    /// Counts from the next start, which can follow at once if it runs.
    Resize {
        size: Size,
        restart: bool,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ToRunner {
    Welcome,
    /// All VMs of the device, sent after every change.
    Vms(Vec<DeviceVm>),
    /// Answered by `Usual`.
    SetUsual(Size),
    /// The answer to `FromRunner::Ask`.
    Asked {
        session: String,
        result: Result<(), String>,
    },
    Refused(String),
    /// Create, start or wake the session's VM. Answered by `VmReady`.
    EnsureVm {
        request: u32,
        session: String,
        network: Network,
        size: Size,
    },
    /// Deletes the VM of a deleted session. Answered by `VmRemoved`.
    RemoveVm {
        session: String,
    },
    /// Stops the VM but keeps it. Not answered.
    StopVm {
        session: String,
    },
    Open {
        stream: u32,
        session: String,
        spec: ExecSpec,
    },
    /// Works on a folder of the device itself. Answered like a command.
    Folder {
        stream: u32,
        call: FolderCall,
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
        max_vms: u32,
        cpus: u32,
        /// In GB.
        memory: u32,
        usual: Usual,
    },
    /// After a change, on the device or from the hub.
    Usual(Usual),
    /// Whether the VM is new, or why it could not start.
    VmReady {
        request: u32,
        result: Result<bool, VmError>,
    },
    VmRemoved {
        session: String,
    },
    /// The user wants this on the device. Only for VMs of this device. Answered by `Asked`.
    Ask {
        session: String,
        action: VmAction,
    },
    /// What the device and its running VMs use, sent every few seconds.
    Load {
        device: Load,
        vms: Vec<(String, Load)>,
    },
    Output {
        stream: u32,
        output: ExecOutput,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum VmError {
    /// All VMs of the device are working.
    Full,
    Other(String),
}

/// A model server of the user, for turns of Codex.
#[derive(Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModelServer {
    pub name: String,
    pub address: String,
    pub key: Option<String>,
    pub context: Option<u32>,
}

impl std::fmt::Debug for ModelServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

/// One message for an agent. `token` opens commands in this session's VM only, until the turn ends.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Turn {
    pub id: i64,
    pub session: String,
    pub token: String,
    pub agent: Agent,
    /// Whether there is a VM to work in. Otherwise it is only a chat.
    pub machine: bool,
    /// Instead of the provider of the agent.
    pub server: Option<ModelServer>,
    pub model: Option<String>,
    /// The agent's own chat id from an earlier turn.
    pub thread: Option<String>,
    pub prompt: String,
    /// What the user attached to the message.
    #[serde(default)]
    pub pictures: Vec<Picture>,
    /// What the hub and the project's own files tell every agent.
    pub rules: Option<String>,
    /// Set if the hub offers further tools. Another value means that the list is another one.
    pub tools: Option<String>,
    /// Whether the agent may search the web and read pages, both without a VM.
    #[serde(default)]
    pub web: bool,
    /// Who searches, if it may.
    #[serde(default)]
    pub search: SearchWith,
    pub effort: Option<Effort>,
    /// The agent only makes a plan, so it may not change files.
    pub plan: bool,
    /// The agent only sums up its chat. The prompt then says what matters, if the user said so.
    pub summarize: bool,
    /// Only for own models: what happened before `prompt`, which has no room for it.
    pub earlier: Option<Earlier>,
}

/// What an agent missed and what is too long to be told whole.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Earlier {
    pub summary: Option<String>,
    /// What came after the summary.
    pub lines: Vec<String>,
}

/// A tool that the hub offers to agents, for example from an MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON schema of the arguments, as text.
    pub schema: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResult {
    /// JSON list of content blocks as MCP defines them.
    pub content: String,
    pub failed: bool,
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
    /// The next part of a text that is still being written. The whole one follows as `Text`.
    Delta {
        text: String,
    },
    /// See `Entry::Tool`.
    Tool {
        id: String,
        name: String,
        detail: String,
        more: String,
    },
    /// What the tool with this id answered.
    Output {
        id: String,
        text: String,
        failed: bool,
    },
    Note {
        text: String,
    },
    /// It sums up its chat, which can take minutes. Holds until the next event.
    SummingUp,
    /// See `Entry::Summary`.
    Summary {
        text: String,
        before: u64,
        after: u64,
    },
    /// How full the chat of the agent is, told before the end of the turn.
    Fill {
        fill: Fill,
    },
    Done {
        usage: Usage,
    },
    Limits {
        limits: Vec<Limit>,
    },
    /// What the user can choose from. Belongs to no turn.
    Models {
        agent: Agent,
        models: Vec<Model>,
        /// The one that the agent takes by itself.
        usual: Option<String>,
    },
    /// Who is logged in at the provider. Belongs to no turn.
    Account {
        agent: Agent,
        account: Account,
    },
    /// How a login goes on; nothing if there is none. Belongs to no turn.
    Login {
        agent: Agent,
        login: Option<AiLogin>,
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
    /// Answered by a list of `ToolSpec`.
    Tools {
        token: String,
    },
    /// Answered by a `ToolResult`, possibly only after the user has allowed it.
    CallTool {
        token: String,
        name: String,
        /// JSON object.
        arguments: String,
    },
    /// Searches the web with SearXNG. Answered by a `ToolResult`.
    Search {
        token: String,
        query: String,
    },
}

#[derive(Debug, Serialize, Deserialize)]
pub enum ToBridge {
    Turn(Box<Turn>),
    Cancel { turn: i64 },
    LogIn { agent: Agent, way: LoginWay },
    LoginInput { agent: Agent, text: String },
    CancelLogin { agent: Agent },
    LogOut { agent: Agent },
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_arguments_are_not_part_of_the_script() {
        let spec = ExecSpec::sh("cat \"$1\"", ["a; rm -rf b"]);
        assert_eq!(spec.argv, ["sh", "-c", "cat \"$1\"", "sh", "a; rm -rf b"]);
    }
}
