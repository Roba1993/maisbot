//! What the interface and the hub say to each other. Plain data, so it also builds for the browser.
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Codex,
}

/// Body of the hub's `/api/turn`, answered with `TurnStarted`. The turn runs without the client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRequest {
    pub session: String,
    pub agent: Agent,
    pub model: Option<String>,
    pub prompt: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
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
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Created {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewProject {
    pub name: String,
}

/// Body of the hub's `/api/sessions`. A session stays on its device, because its VM is there.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSession {
    pub project: String,
    pub title: String,
    /// Id of a device; without one the hub chooses.
    pub device: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub online: bool,
}

/// Everything that the side bar shows.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overview {
    pub projects: Vec<ProjectInfo>,
    pub sessions: Vec<SessionInfo>,
    pub devices: Vec<DeviceInfo>,
    /// Whether the agents are ready on the hub.
    pub agents: bool,
}

/// Raise it with every change that an older interface would not understand.
pub const API_VERSION: u32 = 1;

/// First message of a client.
#[derive(Debug, Serialize, Deserialize)]
pub struct Login {
    pub version: u32,
    pub code: String,
}

/// `id` is chosen by the client and comes back with the answer.
#[derive(Debug, Serialize, Deserialize)]
pub struct ClientMessage {
    pub id: u64,
    pub call: Call,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Call {
    CreateProject(NewProject),
    CreateSession(NewSession),
    Send(TurnRequest),
    Stop {
        session: String,
    },
    /// Sends the history after a number and then every new entry. Replaces the session followed before.
    Follow {
        session: String,
        after: i64,
    },
    /// Changes between two states as a patch: from the start of the session if `from` is missing, up to
    /// the newest files if `to` is missing.
    Diff {
        session: String,
        from: Option<i64>,
        to: Option<i64>,
    },
    /// Paths of all files of the session.
    Files {
        session: String,
    },
    File {
        session: String,
        path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    Nothing,
    Created(String),
    Started(TurnStarted),
    Diff(String),
    Files(Vec<String>),
    /// Nothing if the file is no text or too large to show.
    File(Option<String>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerMessage {
    /// The login or the connection was refused for good.
    Refused(String),
    Answer {
        id: u64,
        result: Result<Reply, String>,
    },
    Overview(Overview),
    Records {
        session: String,
        records: Vec<Record>,
    },
    /// The hub has newer files of the followed session.
    FilesChanged {
        session: String,
    },
}
