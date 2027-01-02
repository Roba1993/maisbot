//! What the interface and the hub say to each other. Plain data, so it also builds for the browser.
use std::collections::BTreeMap;

#[cfg(feature = "pictures")]
pub mod picture;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    Claude,
    Codex,
}

/// Body of the hub's `/api/turn`, answered with `TurnStarted`. The turn runs without the client.
/// How long an AI thinks before it answers. Without it, it does as usual.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    High,
    Max,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRequest {
    pub session: String,
    /// A chat of the session. Without it, the one that somebody wrote in last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat: Option<i64>,
    /// Id or name of an `Ai`.
    #[serde(alias = "agent")]
    pub ai: String,
    pub model: Option<String>,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pictures: Vec<Picture>,
    /// Ids that `Call::AddDocument` gave.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub documents: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<Effort>,
    /// The AI shows a plan first and changes nothing.
    #[serde(default)]
    pub plan: bool,
    /// The AI only sums up its chat to make room. The prompt may say what matters. Only for own models.
    #[serde(default)]
    pub summarize: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnStarted {
    pub turn: i64,
    /// Number of the stored message; the turn's events follow after it.
    pub seq: i64,
}

/// A picture that belongs to a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Picture {
    /// Such as `image/png`.
    pub kind: String,
    /// In Base64.
    pub data: String,
}

impl Picture {
    /// What all pictures of a message may have together, in Base64. The connection takes no more.
    pub const LIMIT: usize = 6_000_000;
    pub const KINDS: [&str; 2] = ["image/png", "image/jpeg"];
}

/// A file that belongs to a message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Document {
    pub id: String,
    pub name: String,
    /// In bytes.
    pub size: u64,
    /// Otherwise it is only of use as a file on the machine.
    pub readable: bool,
}

impl Document {
    /// Bytes of one file.
    pub const LIMIT: usize = 20 * 1024 * 1024;
}

/// Largest message between interface and hub: a document in Base64.
pub const MESSAGE_LIMIT: usize = Document::LIMIT / 3 * 4 + 1024 * 1024;

/// Tokens of one turn.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Including what came from the provider's cache.
    pub input: u64,
    pub output: u64,
}

/// Tokens of a chat, and how many the model can keep in mind.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fill {
    pub used: u64,
    pub size: u64,
}

/// How much of a subscription is used up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limit {
    pub agent: Agent,
    /// Length of the window in minutes.
    pub minutes: u64,
    pub percent: u8,
    /// Milliseconds since 1970.
    pub resets: i64,
}

/// Whether somebody is logged in at the provider of an AI.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Account {
    /// Not known yet, or there are no accounts.
    #[default]
    Unknown,
    LoggedOut,
    LoggedIn {
        /// Usually the mail address; empty if the account has no name.
        name: String,
        plan: String,
    },
}

/// How to log in at the provider of an AI.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum LoginWay {
    Subscription,
    /// The provider's page for developers, paid by use. Only for Claude.
    Console,
    /// An API key, paid by use. Only for Codex.
    Key(String),
}

impl std::fmt::Debug for LoginWay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Subscription => "Subscription",
            Self::Console => "Console",
            Self::Key(_) => "Key",
        })
    }
}

/// A login that has started. The agent's own program does it; this is what it says.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiLogin {
    pub text: String,
    /// Page of the provider that the user has to open.
    pub link: Option<String>,
    /// To be typed in on that page.
    pub code: Option<String>,
    /// Whether the program waits for a code from that page.
    pub input: bool,
    /// It has ended without a login.
    pub failed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Model {
    pub name: String,
    /// How the provider calls it, for people to read.
    pub label: String,
    /// Whether it is offered for messages.
    pub shown: bool,
    /// Added by the user instead of reported by the agent.
    pub added: bool,
}

/// Ids of the AIs that every hub has.
pub const CLAUDE: &str = "claude";
pub const CODEX: &str = "codex";

/// An AI that can work in sessions: Claude Code, Codex, or a model server of the user with Maisbot's own agent.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ai {
    /// Empty for a new one.
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// Where the server's OpenAI interface is, only for own servers.
    pub address: Option<String>,
    /// Whether the hub has a key for that server. The key itself never leaves the hub.
    pub secret: bool,
    /// How many tokens of a chat its models get at most. The hub asks the server how many it has.
    pub context: Option<u32>,
    pub models: Vec<Model>,
    /// The user's choice for messages without a model.
    pub standard: Option<String>,
    /// What the agent takes by itself, as far as it is known.
    pub usual: Option<String>,
    pub account: Account,
    pub login: Option<AiLogin>,
}

impl Ai {
    /// Whether it was added by the user.
    pub fn is_own(&self) -> bool {
        self.id != CLAUDE && self.id != CODEX
    }

    /// The model for messages without one. An own server cannot choose by itself.
    pub fn preferred(&self) -> Option<&Model> {
        let mut shown = self.models.iter().filter(|model| model.shown);
        let named = |name: &Option<String>| self.models.iter().find(|model| Some(&model.name) == name.as_ref());
        let usual = named(&self.usual).filter(|model| model.shown);
        // Somebody who hides the usual model does not want it to be used.
        named(&self.standard).or(usual).or_else(|| shown.next().filter(|_| self.usual.is_some()))
    }

    /// Whether messages to it can be answered, as far as the hub knows.
    pub fn is_ready(&self) -> bool {
        self.enabled && self.account != Account::LoggedOut
    }
}

/// Tokens of one AI in one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageRow {
    pub project: String,
    /// Name of the AI.
    pub ai: String,
    pub turns: u64,
    pub usage: Usage,
}

/// How much a session has changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Total {
    pub files: usize,
    /// Lines; those of binary files do not count.
    pub added: usize,
    pub removed: usize,
}

/// A point in the history of a session's files.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Point {
    /// When the session began.
    Start,
    /// A numbered state.
    State(i64),
    /// The id of a commit.
    Commit(String),
    /// The newest commit, whichever that is. Without one the same as `Start`.
    Head,
    #[default]
    Now,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum MomentKind {
    Start,
    Commit,
    Message,
}

/// Something that the files can be compared with.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Moment {
    pub kind: MomentKind,
    /// The title of the commit or the beginning of the message.
    pub name: String,
    /// Milliseconds since 1970.
    pub at: i64,
    /// The files before the answer to a message. The same as `after` for all others.
    pub before: Point,
    pub after: Point,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileChange {
    Added,
    Changed,
    Removed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangedFile {
    pub path: String,
    pub change: FileChange,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Written {
    Saved,
    /// Somebody else has changed the file meanwhile, so nothing was written. Its text now, if there is one.
    Differs(Option<String>),
}

/// One line of a session's history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Entry {
    /// The user's message, stored before anything else happens.
    User {
        /// Name of the AI.
        #[serde(alias = "agent")]
        ai: String,
        text: String,
        /// Ids for `Call::Picture`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pictures: Vec<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        documents: Vec<Document>,
        /// What wrote it if nobody typed it, for example `plan`. `summary`: the user only wants the chat summed up.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        by: Option<String>,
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
        /// What it does, in one line.
        detail: String,
        /// Connects it with its `Output`. Empty in older entries.
        #[serde(default)]
        id: String,
        /// The same whole, if one line is not enough. Changes to a file have + and - in front of the lines.
        #[serde(default)]
        more: String,
    },
    /// What a tool answered, without the middle if it is long.
    Output {
        id: String,
        text: String,
        failed: bool,
    },
    /// The VM recorded a new state of the files.
    Saved {
        number: i64,
        files: usize,
        /// Since the start of the session. Missing in older entries.
        #[serde(default)]
        total: Option<Total>,
    },
    Note {
        text: String,
    },
    /// A tool of a connector waits for the user's answer.
    Ask {
        id: String,
        tool: String,
        detail: String,
    },
    Answered {
        id: String,
        allowed: bool,
    },
    /// The agent wants to know something. The next message is the answer.
    Question {
        text: String,
        options: Vec<String>,
        /// Whether the text is a plan that the user can agree to.
        #[serde(default)]
        plan: bool,
    },
    /// What the agent wants to do one after another. It is at the step with the number `current`, starting
    /// with 1; a larger number than there are steps means that all is done.
    Steps {
        steps: Vec<String>,
        current: usize,
    },
    /// The agent keeps a note for later sessions, or has removed it if there is no text.
    Memory {
        id: i64,
        /// Whether it is about the user and not about the project.
        user: bool,
        text: Option<String>,
        old: Option<String>,
    },
    /// The older part of the chat, as the AI knows it from now on. For people the chat stays as it is.
    Summary {
        text: String,
        /// Tokens of the AI's chat before and after. Both 0 if it is about what others did before.
        before: u64,
        after: u64,
    },
    /// The user went back before the message with this number. It and what followed no longer count.
    Back {
        to: i64,
    },
    Done {
        usage: Usage,
        /// Only for own models.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<Fill>,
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

/// What the VMs of a project reach. The device's own loopback addresses are always out of reach.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Network {
    pub internet: Internet,
    /// Whether they also reach the private network of their device. The device itself stays out of reach.
    #[serde(default)]
    pub local: bool,
}

/// Which sites on the internet.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Internet {
    #[default]
    All,
    None,
    /// Names such as `example.com`, or `*.example.com` for everything below it.
    Only(Vec<String>),
}

impl Internet {
    pub const MAX_HOSTS: usize = 50;

    /// Reads a list as people write it, separated by spaces, commas or lines.
    pub fn only(text: &str) -> Self {
        let hosts = text.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';')).filter(|host| !host.is_empty());
        let mut list: Vec<String> = Vec::new();
        for host in hosts.map(str::to_lowercase) {
            if !list.contains(&host) {
                list.push(host);
            }
        }
        Self::Only(list)
    }

    /// Whether all hosts are names on the internet. Addresses are not, because they could be local.
    pub fn is_valid(&self) -> bool {
        let label = |label: &str| {
            let fine = label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
            fine && (1..=63).contains(&label.len()) && !label.starts_with('-') && !label.ends_with('-')
        };
        let host = |host: &String| {
            let labels: Vec<_> = host.strip_prefix("*.").unwrap_or(host).split('.').collect();
            let end = labels.last().is_some_and(|end| end.starts_with(|c: char| c.is_ascii_lowercase()));
            host.len() <= 253 && labels.len() >= 2 && end && labels.into_iter().all(label)
        };
        match self {
            Self::Only(hosts) => (1..=Self::MAX_HOSTS).contains(&hosts.len()) && hosts.iter().all(host),
            Self::All | Self::None => true,
        }
    }
}

/// What a VM may use at most. What is missing comes from the project, and then from the default of the device.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Size {
    pub cpus: Option<u32>,
    /// In GB, like the disk.
    pub memory: Option<u32>,
    /// It only grows. A smaller number changes nothing in a VM that is already there.
    pub disk: Option<u32>,
}

impl Size {
    pub const MAX_CPUS: u32 = 64;
    pub const MAX_MEMORY: u32 = 256;
    /// The programs that every VM has need some room.
    pub const MIN_DISK: u32 = 4;
    pub const MAX_DISK: u32 = 1000;

    /// Takes what is missing from `other`.
    pub fn or(self, other: Self) -> Self {
        Self { cpus: self.cpus.or(other.cpus), memory: self.memory.or(other.memory), disk: self.disk.or(other.disk) }
    }

    pub fn is_valid(&self) -> bool {
        let fits = |value: Option<u32>, min, max| value.is_none_or(|value| (min..=max).contains(&value));
        fits(self.cpus, 1, Self::MAX_CPUS)
            && fits(self.memory, 1, Self::MAX_MEMORY)
            && fits(self.disk, Self::MIN_DISK, Self::MAX_DISK)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    pub role: Role,
    pub folder: Option<FolderPlace>,
    /// Of its VMs that have no network of their own.
    pub network: Network,
    /// Whether sessions have files and a VM. Without them they are only chats and need no device.
    pub machine: bool,
    /// Of its VMs that have no size of their own.
    #[serde(default)]
    pub size: Size,
    /// Where its work is published.
    #[serde(default)]
    pub git: Option<String>,
    /// Whether it holds the chats that belong to no project.
    pub chats: bool,
    /// What differs from the usual state of the tools, by their id.
    #[serde(default)]
    pub tools: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub project: String,
    pub title: String,
    /// Name of the device that holds the session's VM.
    pub device: Option<String>,
    pub device_id: Option<String>,
    pub waiting: i64,
    pub working: bool,
    /// Whether the agent waits for the user's permission.
    pub asks: bool,
    /// Whether its VM is running.
    #[serde(default)]
    pub runs: bool,
    pub turns: i64,
    /// The chat of the project in which its work is planned. Every project has one.
    #[serde(default)]
    pub planner: bool,
    /// Out of sight until somebody writes there again.
    #[serde(default)]
    pub archived: bool,
    /// Whether the last turn failed or was cut off.
    pub failed: bool,
    /// Number of the newest stored state of the files.
    pub saved: Option<i64>,
    /// Whether changes were written to the folder and can be taken back.
    pub applied: bool,
    /// Whether the newest files are neither in the folder nor on a Git server.
    #[serde(default)]
    pub unpublished: bool,
    /// When somebody last wrote there, or when it was made. Milliseconds since 1970.
    #[serde(default)]
    pub at: i64,
    /// What differs from the project, by the id of the tool.
    #[serde(default)]
    pub tools: BTreeMap<String, bool>,
    /// What its VM reaches, if that differs from the project.
    #[serde(default)]
    pub network: Option<Network>,
    /// The size of its VM, if that differs from the project.
    #[serde(default)]
    pub size: Option<Size>,
}

/// A chat of a session. All chats of a session share its VM, so an AI works in only one of them at a time.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatInfo {
    pub id: i64,
    pub session: String,
    /// Empty until the first message.
    pub title: String,
    pub working: bool,
    /// Messages that wait, for example until another chat of the session is done.
    pub waiting: i64,
    pub asks: bool,
    pub failed: bool,
    pub turns: i64,
    /// When somebody last wrote there, or when it was made. Milliseconds since 1970.
    pub at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    /// Only planned.
    Open,
    /// Starts as soon as the tasks before it in the same VM are done.
    Queued,
    Running,
    Done,
    Failed,
}

/// Something that an AI is to do in a chat of its own.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    pub id: i64,
    pub project: String,
    pub title: String,
    pub text: String,
    /// Chosen when it starts.
    pub ai: Option<String>,
    pub model: Option<String>,
    pub state: TaskState,
    /// Where it runs. Without one it gets a new one when it starts.
    pub session: Option<String>,
    /// Its chat, as soon as it has started.
    #[serde(default)]
    pub chat: Option<i64>,
}

/// Which VM a task runs in.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskVm {
    /// The one that was used last, or a new one if there is none.
    #[default]
    Last,
    /// Id of a session.
    Known(String),
    /// A new one with this name.
    New(String),
}

/// A message or an answer that was found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
    pub session: String,
    /// Missing if the name of the session was found.
    #[serde(default)]
    pub chat: Option<i64>,
    /// Number of the entry; 0 if only a title was found.
    pub seq: i64,
    pub at: i64,
    /// The part around the first word.
    pub text: String,
    /// Whether the user wrote it.
    pub mine: bool,
}

/// What an automation waits for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Trigger {
    /// `at` counts minutes since midnight in the time zone of the user, `days` from 1 for Monday to 7.
    Time {
        at: u16,
        days: Vec<u8>,
        zone: String,
    },
    Every {
        hours: u32,
    },
    /// A task of the project is done.
    TaskDone,
    /// A service in one of the project's sessions has crashed. The AI then works there.
    ServiceFailed,
}

impl Trigger {
    /// Whether it waits for something that happens in a VM and not for the time.
    pub fn is_event(&self) -> bool {
        matches!(self, Self::TaskDone | Self::ServiceFailed)
    }
}

/// Work that an AI begins by itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Automation {
    /// 0 for a new one.
    pub id: i64,
    pub project: String,
    pub name: String,
    pub text: String,
    pub trigger: Trigger,
    pub ai: String,
    pub model: Option<String>,
    pub enabled: bool,
    /// Milliseconds since 1970, as is `last`.
    pub next: Option<i64>,
    pub last: Option<i64>,
    /// The VM it works in, each time in a new chat. Without one it gets a new VM each time. What waits for an event works
    /// where that happened.
    #[serde(default)]
    pub vm: Option<String>,
    /// Where it worked last.
    pub session: Option<String>,
    #[serde(default)]
    pub chat: Option<i64>,
}

/// Answer to a request that created something.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Created {
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewProject {
    pub name: String,
    #[serde(default)]
    pub folder: Option<FolderPlace>,
    #[serde(default)]
    pub network: Network,
    /// See `ProjectInfo::machine`.
    #[serde(default = "yes")]
    pub machine: bool,
}

impl NewProject {
    /// An empty project with the usual settings.
    pub fn named(name: impl Into<String>) -> Self {
        Self { name: name.into(), folder: None, network: Network::default(), machine: true }
    }
}

fn yes() -> bool {
    true
}

/// A folder on a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderPlace {
    pub device: String,
    pub path: String,
}

/// The title of a session that begins with this message.
pub fn title_of(message: &str) -> String {
    const LENGTH: usize = 50;
    let line = message.lines().map(str::trim).find(|line| !line.is_empty()).unwrap_or_default();
    let line: String = line.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    if line.chars().count() <= LENGTH {
        return line;
    }
    let start: String = line.chars().take(LENGTH).collect();
    // Half a word looks like a mistake, unless there is only one.
    let end = start.rfind(' ').filter(|end| *end > 0).unwrap_or(start.len());
    format!("{}…", start[..end].trim_end())
}

/// Body of the hub's `/api/sessions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NewSession {
    /// Without a project it is only a chat.
    pub project: Option<String>,
    pub title: String,
    /// Id of a device; without one the hub chooses.
    pub device: Option<String>,
    /// Tools that differ from the project, by their id.
    #[serde(default)]
    pub tools: BTreeMap<String, bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
    pub online: bool,
    /// How many VMs may run there at the same time, as long as it is connected.
    pub max_vms: Option<u32>,
    /// What it has, as long as it is connected. The memory is in GB.
    #[serde(default)]
    pub cpus: Option<u32>,
    #[serde(default)]
    pub memory: Option<u32>,
    /// What its VMs get where nobody has chosen, as long as it is connected.
    #[serde(default)]
    pub usual: Option<Size>,
    /// Variables on the device decide about that, so it cannot be changed from here.
    #[serde(default)]
    pub usual_fixed: bool,
}

/// What an own key was given to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AccessKind {
    /// A browser after a login with a passkey.
    Browser,
    /// The app or the command line.
    App,
    Runner,
    /// Another program that may only use the tools of the hub.
    Mcp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PasskeyInfo {
    pub id: String,
    pub name: String,
    pub created: i64,
    pub used: i64,
}

/// Somebody or something that is logged in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyInfo {
    pub id: String,
    pub kind: AccessKind,
    pub name: String,
    pub address: String,
    pub created: i64,
    pub seen: i64,
    /// The one that asks.
    pub current: bool,
    /// The device that it belongs to, if it is the key of a runner.
    #[serde(default)]
    pub device: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginEvent {
    pub at: i64,
    /// A short name such as `login`.
    pub what: String,
    pub name: String,
    pub address: String,
}

/// Who can reach the hub in the name of the user.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Access {
    pub passkeys: Vec<PasskeyInfo>,
    pub keys: Vec<KeyInfo>,
    /// Newest first.
    pub events: Vec<LoginEvent>,
    /// Unused recovery codes.
    pub recovery: usize,
}

/// First message on `/pair`, from a program that wants its own key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequest {
    pub kind: AccessKind,
    pub name: String,
    /// The permanent id of a runner's device.
    pub device: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PairAnswer {
    /// The user opens the link in a browser that is logged in, or types the code there.
    Code {
        code: String,
        link: String,
    },
    /// The key. Whoever has it can use the hub, so it is stored like a password.
    Key(String),
    Refused(String),
}

/// Who waits behind a code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairInfo {
    pub kind: AccessKind,
    pub name: String,
    pub address: String,
    /// It already has a key and asks to confirm sensitive changes, see `Call::AskProof`.
    pub proof: bool,
}

/// Why a connection is refused that has no valid login.
pub const LOGIN_NEEDED: &str = "log in first";

/// The answer to a call that needs a passkey right before it.
pub const PROOF_NEEDED: &str = "confirm this with your passkey";

/// Where the tools of a connector come from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectorTarget {
    /// Address of an MCP server that the hub talks to.
    Http(String),
    /// Command that starts an MCP server in the VM of the session.
    Command(String),
    /// The hub's own tools: the agent manages projects and other sessions.
    Hub,
    /// Source of a plugin in ExS.
    Plugin(String),
    /// A computer on which agents run commands over SSH.
    Server(Server),
}

/// A computer that only the hub reaches, with a password or a key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Server {
    /// As in `admin@nas.lan` or `admin@nas.lan:2222`.
    pub address: String,
    /// The key of the server that the user has confirmed, as OpenSSH writes it. Without it no command is sent.
    pub known: Option<String>,
    /// The hub logs in with a password, which is the secret of the connector, and not with a key.
    #[serde(default)]
    pub password: bool,
    #[serde(default)]
    pub sudo: Sudo,
    /// The public half of the key that the hub uses there. Only the hub sets it; empty with a password.
    pub key: String,
    /// The user has brought the key along, and the hub has not made it. Only the hub sets it.
    #[serde(default)]
    pub pasted: bool,
}

/// Which password the hub gives to `sudo` on a server. Without one, agents get no tool for root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Sudo {
    None,
    /// The one of the login, if there is one.
    #[default]
    Login,
    /// One of its own, which the hub keeps next to the login.
    Own,
}

/// What a client sends only for a server, next to its password or private key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerSecrets {
    /// A new password of its own for `sudo`.
    #[serde(default)]
    pub sudo: Option<String>,
    /// Opens the private key that comes along. The hub does not keep it.
    #[serde(default)]
    pub passphrase: Option<String>,
    /// The hub makes a new key.
    #[serde(default)]
    pub new_key: bool,
}

impl Server {
    /// User, host and port.
    pub fn parts(&self) -> Option<(&str, &str, u16)> {
        let (user, place) = self.address.trim().rsplit_once('@')?;
        let (host, port) = match place.strip_prefix('[') {
            // An IPv6 address has colons of its own.
            Some(rest) => {
                let (host, port) = rest.split_once(']')?;
                (host, if port.is_empty() { None } else { Some(port.strip_prefix(':')?) })
            }
            None => place.split_once(':').map_or((place, None), |(host, port)| (host, Some(port))),
        };
        let port = port.map_or(Some(22), |port| port.parse().ok().filter(|port| *port != 0))?;
        let fine = |text: &str| !text.is_empty() && !text.contains(|c: char| c.is_whitespace() || c.is_control() || c == '/');
        (fine(user) && fine(host)).then_some((user, host, port))
    }

    /// Whether agents get a tool for root.
    pub fn root(&self) -> bool {
        let password = match self.sudo {
            Sudo::None => false,
            Sudo::Login => self.password,
            Sudo::Own => true,
        };
        password && self.parts().is_some_and(|(user, ..)| user != "root")
    }

    /// What the user runs on the server so that it accepts the hub.
    pub fn invitation(&self) -> String {
        format!(
            "mkdir -p ~/.ssh && chmod 700 ~/.ssh && echo '{}' >> ~/.ssh/authorized_keys && chmod 600 ~/.ssh/authorized_keys",
            self.key
        )
    }
}

/// What the hub found at a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerCheck {
    pub state: ServerState,
    /// The key that the server has shown, as OpenSSH writes it, and its fingerprint.
    pub shown: String,
    pub print: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ServerState {
    /// The user has not confirmed the key of the server yet.
    New,
    /// It is another key than the confirmed one.
    Changed,
    /// The server does not accept the password or the key of the hub.
    Refused,
    Ready,
}

/// A command that an agent ran on a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerRun {
    pub at: i64,
    /// Title of the session; nothing if it is deleted.
    pub session: Option<String>,
    pub command: String,
    /// Nothing while it runs, or if nobody knows how it ended.
    pub code: Option<u32>,
}

/// When the user is asked before a tool of a connector runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AskWhen {
    Always,
    /// Unless the server says that the tool only reads.
    Changes,
    Never,
}

/// Tools for agents beyond the VM.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Connector {
    /// Empty for a new one.
    pub id: String,
    pub name: String,
    /// Nothing means all projects of the user.
    pub project: Option<String>,
    pub target: ConnectorTarget,
    pub ask: AskWhen,
    pub enabled: bool,
    /// Whether the hub has a secret for it. The secret itself never leaves the hub.
    pub secret: bool,
    /// Whether the user has logged in at the server in the browser.
    #[serde(default)]
    pub login: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolInfo {
    pub name: String,
    pub description: String,
    /// Whether the user is asked before it runs.
    pub asks: bool,
}

/// Searching the web and reading pages. It is always there and has no connector.
pub const WEB: &str = "web";

/// Who searches the web. It is the same for all AIs of the hub.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SearchWith {
    /// An installation of SearXNG, which the hub asks itself.
    #[default]
    Searxng,
    /// The search of a provider, used by its agent in a small task of its own.
    Claude,
    Codex,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearch {
    pub with: SearchWith,
    /// Of SearXNG. It stays while somebody else searches.
    pub address: Option<String>,
    /// Whether there is a key for SearXNG.
    pub secret: bool,
}

/// What AIs keep for later sessions. It is switched like a tool.
pub const MEMORY: &str = "memory";

/// A note that every AI hears in later sessions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Memory {
    pub id: i64,
    /// Nothing means that it is about the user.
    pub project: Option<String>,
    pub text: String,
    /// Title of the session that it comes from.
    pub from: Option<String>,
    /// Whether an AI wrote it.
    pub ai: bool,
    pub at: i64,
}

/// Something that can be switched on and off for the user, a project or a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tool {
    /// `WEB`, `MEMORY` or the id of a connector.
    pub id: String,
    pub name: String,
    /// Nothing means all projects of the user.
    pub project: Option<String>,
    /// Where nothing else is chosen.
    pub on: bool,
}

impl Tool {
    /// Whether agents can have it at all. `network` is that of the VM, if it has its own.
    pub fn fits(&self, project: &ProjectInfo, network: Option<&Network>) -> bool {
        let there = self.project.as_ref().is_none_or(|id| *id == project.id);
        // A VM that may not reach the whole internet must not get around that.
        there && (self.id != WEB || network.unwrap_or(&project.network).internet == Internet::All)
    }

    /// Whether agents have it: what the session says counts first, then the project.
    pub fn is_on(&self, project: &ProjectInfo, network: Option<&Network>, session: Option<&BTreeMap<String, bool>>) -> bool {
        let chosen = session.and_then(|tools| tools.get(&self.id)).or(project.tools.get(&self.id));
        self.fits(project, network) && *chosen.unwrap_or(&self.on)
    }
}

/// Where a tool is switched.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    /// Everywhere, unless a project or session differs.
    Usual,
    Project(String),
    Session(String),
}

/// What a plugin wrote or why it failed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LogLine {
    pub at: i64,
    pub text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Permission {
    Once,
    /// For this tool until the session ends or the hub restarts.
    Session,
    No,
}

/// What a device or a VM uses right now. Sizes are in bytes.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Load {
    /// Percent of all its processors together.
    pub cpu: u8,
    pub cpus: u32,
    pub memory: u64,
    pub memory_total: u64,
    pub disk: u64,
    pub disk_total: u64,
    /// Bytes per second.
    pub received: u64,
    pub sent: u64,
    /// Seconds since the start.
    pub uptime: u64,
}

/// A program that goes on running in a VM.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Service {
    /// `#` and the number of the process if nobody started it as a service.
    pub name: String,
    pub command: String,
    pub folder: String,
    pub runs: bool,
    pub ports: Vec<u16>,
    /// Milliseconds since 1970; 0 if unknown.
    pub started: i64,
    pub ended: Option<i64>,
    /// How it ended by itself.
    pub code: Option<i32>,
    /// Somebody stopped it, or the VM did.
    pub stopped: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Services {
    /// Whether the VM runs.
    pub machine: bool,
    pub all: Vec<Service>,
}

/// An earlier measurement, in percent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadPoint {
    /// Milliseconds since 1970.
    pub at: i64,
    pub cpu: u8,
    pub memory: u8,
}

/// How long measurements are kept, in milliseconds.
pub const LOAD_SPAN: i64 = 10 * 60 * 1000;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoadHistory {
    pub now: Load,
    /// Oldest first, up to `LOAD_SPAN`.
    pub points: Vec<LoadPoint>,
}

/// A connected device with the VMs that run on it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceLoad {
    pub id: String,
    pub name: String,
    pub max_vms: u32,
    /// Only for devices of the user, not for those of other members.
    pub load: Option<LoadHistory>,
    /// By session, only those that the user can see.
    pub vms: Vec<(String, LoadHistory)>,
}

/// Everything that the side bar shows.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Overview {
    pub projects: Vec<ProjectInfo>,
    pub sessions: Vec<SessionInfo>,
    /// Of all sessions, the oldest first.
    #[serde(default)]
    pub chats: Vec<ChatInfo>,
    pub devices: Vec<DeviceInfo>,
    /// Whether the agents are ready on the hub.
    pub agents: bool,
    /// How many agents may work at the same time.
    pub max_agents: usize,
    pub ais: Vec<Ai>,
    /// Whether the user may change the AIs.
    pub manages_ais: bool,
    /// Only for who may change it.
    #[serde(default)]
    pub search: Option<WebSearch>,
    pub limits: Vec<Limit>,
    /// What agents may use besides the VM, `WEB` first.
    #[serde(default)]
    pub tools: Vec<Tool>,
    #[serde(default)]
    pub tasks: Vec<Task>,
    #[serde(default)]
    pub automations: Vec<Automation>,
    /// The user's logins for Git servers, without their keys.
    #[serde(default)]
    pub git: Vec<GitLogin>,
    #[serde(default)]
    pub memories: Vec<Memory>,
}

/// Instructions for certain work that a project brings along.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Skill {
    pub name: String,
    /// When an AI should use it.
    pub about: String,
    pub path: String,
}

/// Who commits and pushes on a Git server.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitLogin {
    pub host: String,
    pub name: String,
    pub email: String,
}

/// What a push would bring to the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishPlan {
    pub address: String,
    pub branch: String,
    /// Of the new commit.
    pub message: String,
    /// The main branch of the server; nothing if the repository is empty.
    pub main: Option<String>,
    pub commit: String,
    /// The first lines of the new commits, newest first.
    pub commits: Vec<String>,
    pub files: Vec<FolderFile>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequest {
    pub title: String,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Published {
    pub branch: String,
    pub link: Option<String>,
    /// Whether the link leads to a pull request.
    pub pull: bool,
    /// Why there is no pull request, although it was wanted.
    pub problem: Option<String>,
}

/// Raise it with every change that an older interface would not understand.
pub const API_VERSION: u32 = 38;

/// First message of a client. A browser leaves the key empty, because its cookie shows who it is.
#[derive(Debug, Serialize, Deserialize)]
pub struct Login {
    pub version: u32,
    pub key: String,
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
    /// Ends the work in a chat and what waits there, or in the whole session.
    Stop {
        session: String,
        #[serde(default)]
        chat: Option<i64>,
    },
    /// Sends the history of a chat after a number and then every new entry. Replaces the chat followed before.
    Follow {
        session: String,
        chat: i64,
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
        #[serde(default)]
        at: Point,
    },
    /// Shows the screen of the session's VM; see `FRAME`. Replaces the one shown before.
    OpenScreen {
        session: String,
    },
    Screen(ScreenInput),
    CloseScreen,
    /// Starts a shell in the session's VM; see `CONSOLE`. Replaces the one with the same number, which is below `MAX_CONSOLES`.
    OpenConsole {
        session: String,
        number: u8,
        columns: u16,
        rows: u16,
    },
    Console {
        number: u8,
        input: ConsoleInput,
    },
    CloseConsole {
        number: u8,
    },
    ChangeProject {
        project: String,
        name: String,
        network: Network,
        machine: bool,
        size: Size,
    },
    /// The size of the VMs on an own device where nobody has chosen. They change with their next start.
    ChangeDevice {
        device: String,
        size: Size,
    },
    /// Forgets an own device that has no key any more. Its VMs begin anew on another one, with the files that the hub has.
    RemoveDevice {
        device: String,
    },
    /// What the VM has of its own. Without it, it follows the project. A running VM changes with its next start.
    ChangeVm {
        session: String,
        network: Option<Network>,
        size: Option<Size>,
    },
    RenameSession {
        session: String,
        title: String,
    },
    /// Gives the session a VM on another device and deletes the old one. Only the files that the hub has come along,
    /// so ignored files and running programs stay behind.
    MoveSession {
        session: String,
        device: String,
    },
    /// Deletes history, files and VM for good. The folder of the project stays as it is.
    DeleteSession {
        session: String,
    },
    DeleteProject {
        project: String,
    },
    Access,
    /// Finds the program that shows this code.
    FindPair {
        code: String,
    },
    /// Gives it a key. Needs a fresh passkey, like all calls that let somebody in.
    AllowPair {
        code: String,
    },
    /// Programs without passkeys ask this way for the confirmation that a call needs. The user gives it in a browser.
    /// The answer is `Reply::Proof`, or nothing if the last confirmation is still fresh.
    AskProof,
    /// Waits a while for that confirmation. The program asks again until it has one.
    AwaitProof,
    /// What the hub otherwise sends by itself on an open connection.
    Overview,
    /// Gives the own key back.
    LogOut,
    /// Takes a key away. Other programs than browsers need a confirmation for keys that are not their own.
    Revoke {
        id: String,
    },
    RemovePasskey {
        id: String,
    },
    PluginLog {
        id: String,
    },
    /// Creates a key for another program that uses the hub's tools.
    NewKey {
        name: String,
    },
    /// Replaces all recovery codes.
    NewRecovery,
    /// Tokens since a time in milliseconds since 1970.
    Usage {
        since: i64,
    },
    /// What devices and VMs use, with the measurements since a time in milliseconds since 1970.
    Load {
        after: i64,
    },
    /// Folders that the user can make a project of.
    Folders {
        device: String,
        path: Option<String>,
    },
    ScanFolder(FolderPlace),
    /// Brings the changes into the project's folder. `commit` comes from an earlier answer; without it this
    /// only tells what would happen.
    Apply {
        session: String,
        commit: Option<String>,
    },
    /// The skills in the files of the project.
    Skills {
        project: String,
    },
    /// The text of one of them. Answered with `File`.
    Skill {
        project: String,
        path: String,
    },
    /// The address of the project's repository on a Git server. Empty for none.
    SetGit {
        project: String,
        address: String,
    },
    /// Needs the passkey. Name and e-mail may be empty for GitHub, which knows them.
    SaveGitLogin {
        login: GitLogin,
        secret: String,
    },
    DeleteGitLogin {
        host: String,
    },
    /// Makes a commit of the files and tells what a push would bring to the server.
    PreparePush {
        session: String,
        branch: Option<String>,
        message: Option<String>,
    },
    /// Pushes the commit from the answer to `PreparePush`.
    Push {
        session: String,
        branch: String,
        commit: String,
        pull: Option<PullRequest>,
    },
    /// Takes back the last `Apply` that wrote something.
    Undo {
        session: String,
    },
    /// What there is to see in the VM right now. Does not start it.
    InVm {
        session: String,
    },
    /// Adds a task at the end of the list, or changes one that has not run yet.
    SaveTask {
        project: String,
        id: Option<i64>,
        title: String,
        text: String,
        vm: TaskVm,
    },
    DeleteTask {
        project: String,
        id: i64,
    },
    /// Starts these tasks, or all if there are none. Those in the same VM run one after another.
    StartTasks {
        project: String,
        ids: Vec<i64>,
        ai: String,
        model: Option<String>,
    },
    /// Stops all tasks that run or wait.
    StopTasks {
        project: String,
    },
    /// Its VM is deleted; chats and files stay in the hub. With the next message it comes back with a new VM.
    ArchiveSession {
        session: String,
        archived: bool,
    },
    /// Ends the work of the AI and stops the VM with everything in it. Its files stay, and it starts when it is needed.
    StopSession {
        session: String,
    },
    /// Starts the VM without work for an AI. Answered as soon as it runs.
    StartSession {
        session: String,
    },
    /// Both, one after the other.
    RestartSession {
        session: String,
    },
    /// A chat in the same VM, in which the AIs know nothing of the others. Answered by `Reply::Chat`.
    NewChat {
        session: String,
    },
    RenameChat {
        session: String,
        chat: i64,
        title: String,
    },
    /// Deletes what was said. The files stay as they are.
    DeleteChat {
        session: String,
        chat: i64,
    },
    /// Finds messages and answers with all the words, in one session or everywhere.
    Search {
        text: String,
        session: Option<String>,
    },
    /// A new note, or another text for the one with this number. Without a project it is about the user.
    SaveMemory {
        project: Option<String>,
        id: Option<i64>,
        text: String,
    },
    DeleteMemory {
        id: i64,
    },
    SaveAutomation(Automation),
    DeleteAutomation {
        project: String,
        id: i64,
    },
    RunAutomation {
        project: String,
        id: i64,
    },
    /// Programs that go on running in the VM. Does not start the VM.
    Services {
        session: String,
    },
    /// Replaces a service with the same name. Without a folder it starts in the project's.
    StartService {
        session: String,
        name: String,
        command: String,
        folder: Option<String>,
    },
    StopService {
        session: String,
        name: String,
        /// It also leaves the list, with its output.
        forget: bool,
    },
    /// The end of what a service printed.
    ServiceLog {
        session: String,
        name: String,
    },
    /// Makes a port of the VM reachable through the hub, for the view of the interface and for the user's own browser.
    Preview {
        session: String,
        port: u16,
    },
    File {
        session: String,
        path: String,
        #[serde(default)]
        at: Point,
    },
    /// Writes a file of the session. `known` is the text that the user started from, missing for a new file.
    SaveFile {
        session: String,
        path: String,
        text: String,
        known: Option<String>,
    },
    /// What the files can be compared with, the newest first.
    Moments {
        session: String,
    },
    /// Which files differ between two points.
    Changed {
        session: String,
        from: Point,
        to: Point,
    },
    /// A picture of a message.
    Picture {
        session: String,
        id: String,
    },
    /// Reads a file, in Base64, so that it can go along with a message. Answered by `Reply::Document`.
    AddDocument {
        name: String,
        data: String,
    },
    /// The original file of a message. Answered by `Reply::Data`.
    Document {
        session: String,
        id: String,
    },
    /// Forgets the message with the number `to` and everything after it. With `files`, the files also become what they were.
    GoBack {
        session: String,
        to: i64,
        files: bool,
    },
    /// Makes a new session that goes on with a chat, or as it was before the message `to`. Answered by `Reply::Created`.
    Fork {
        session: String,
        chat: i64,
        to: Option<i64>,
    },
    /// Answers an `Entry::Ask`.
    Permit {
        session: String,
        id: String,
        permission: Permission,
    },
    /// Without `on`, the place follows the next larger one again.
    Switch {
        scope: Scope,
        tool: String,
        on: Option<bool>,
    },
    Connectors,
    /// `secret` replaces the stored one; an empty text removes it.
    SaveConnector {
        connector: Connector,
        secret: Option<String>,
        #[serde(default)]
        server: ServerSecrets,
    },
    DeleteConnector {
        id: String,
    },
    /// Connects and lists the tools. Only for servers that the hub talks to itself.
    TestConnector {
        id: String,
    },
    /// Looks whether the hub can work on a server.
    CheckServer {
        id: String,
    },
    /// The newest commands that ran on a server.
    ServerLog {
        id: String,
    },
    /// Starts a login at an MCP server. The answer is the page that the user has to open.
    LogInConnector {
        id: String,
    },
    /// Answers when that login has ended.
    AwaitLogin {
        id: String,
    },
    /// Stores settings of an AI. `secret` replaces the stored key; an empty text removes it.
    SaveAi {
        ai: Ai,
        secret: Option<String>,
    },
    DeleteAi {
        id: String,
    },
    /// Asks an own server for its models. Like `SaveAi`, but nothing is stored.
    FindModels {
        ai: Ai,
        secret: Option<String>,
    },
    /// `secret` replaces the stored key; an empty text removes it.
    SaveSearch {
        search: WebSearch,
        secret: Option<String>,
    },
    /// Searches with SearXNG for a try. Like `SaveSearch`, but nothing is stored. Answered by `Reply::Searched`.
    TestSearch {
        search: WebSearch,
        secret: Option<String>,
    },
    /// Starts a login at the provider of an AI; `Ai::login` shows how it goes on.
    LogInAi {
        id: String,
        way: LoginWay,
    },
    /// Passes a code on to the program that logs in.
    LoginInput {
        id: String,
        text: String,
    },
    CancelLogin {
        id: String,
    },
    LogOutAi {
        id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderEntry {
    pub name: String,
    pub path: String,
    pub git: bool,
}

/// Folders of a device. Without a path these are the ones that its owner has allowed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderList {
    pub path: Option<String>,
    /// Missing at an allowed folder itself.
    pub parent: Option<String>,
    pub folders: Vec<FolderEntry>,
}

/// What would be copied from a folder.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderInfo {
    pub files: u64,
    pub bytes: u64,
    pub git: bool,
    /// Where the repository comes from, without a login.
    #[serde(default)]
    pub origin: Option<String>,
    /// Left out because they look like secrets.
    pub secrets: Vec<String>,
    /// Look like secrets, but are part of the Git history and are copied with it.
    pub known_secrets: Vec<String>,
    /// Left out because they are Git repositories of their own or cannot be read.
    pub skipped: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FileState {
    New,
    Changed,
    Deleted,
    /// Changed in the session and in the folder, in different places.
    Merged,
    /// The folder already has it.
    Same,
    /// Changed in the folder too; nothing is written.
    Conflict,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderFile {
    pub path: String,
    pub state: FileState,
}

/// What writing to the folder does or did. With a conflict nothing is written at all.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderPlan {
    pub files: Vec<FolderFile>,
    pub written: bool,
}

/// First byte of a binary message: the rest is a picture of the screen as JPEG.
pub const FRAME: u8 = 0;
/// First byte of a binary message: after the number of the console comes its output.
pub const CONSOLE: u8 = 1;
/// How many consoles one connection can have at the same time.
pub const MAX_CONSOLES: u8 = 16;

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InVm {
    /// With a web server.
    pub ports: Vec<u16>,
    /// Whether a program is on the screen.
    pub screen: bool,
    /// Whether the session has services, also stopped ones.
    pub services: bool,
}

/// For the screen, where programs with windows run. Positions are in its pixels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScreenInput {
    /// Starts this command.
    Run {
        command: String,
    },
    /// Ends the program.
    Stop,
    Move {
        x: i32,
        y: i32,
    },
    Button {
        x: i32,
        y: i32,
        down: bool,
        right: bool,
    },
    Wheel {
        x: i32,
        y: i32,
        dx: i32,
        dy: i32,
    },
    /// A key by the name that browsers give it, for example `Enter`, or a letter or digit, with the bits Alt 1, Ctrl 2, Meta 4, Shift 8.
    Key {
        key: String,
        modifiers: u32,
    },
    Text {
        text: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ConsoleInput {
    Text(String),
    Size { columns: u16, rows: u16 },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Reply {
    Nothing,
    Created(String),
    Chat(i64),
    Started(TurnStarted),
    Diff(String),
    Files(Vec<String>),
    InVm(InVm),
    Found(Vec<Hit>),
    Services(Services),
    ServiceLog(String),
    /// Nothing if the file is no text or too large to show.
    File(Option<String>),
    Written(Written),
    Moments(Vec<Moment>),
    Changed(Vec<ChangedFile>),
    Picture(Picture),
    Document(Document),
    /// In Base64.
    Data(String),
    Folders(FolderList),
    Folder(FolderInfo),
    Plan {
        plan: FolderPlan,
        commit: String,
    },
    Undone(FolderPlan),
    Skills(Vec<Skill>),
    Publish(PublishPlan),
    Published(Published),
    Usage(Vec<UsageRow>),
    Load(Vec<DeviceLoad>),
    Access(Access),
    Pair(PairInfo),
    /// The page for the confirmation and the code that it shows.
    Proof {
        code: String,
        link: String,
    },
    /// Whether the confirmation has come.
    Proven(bool),
    Overview(Overview),
    Recovery(Vec<String>),
    /// Shown once; the hub does not keep it.
    Key(String),
    PluginLog(Vec<LogLine>),
    Connectors(Vec<Connector>),
    Link(String),
    Models(Vec<String>),
    /// How many pages were found.
    Searched(usize),
    Tools(Vec<ToolInfo>),
    Server(ServerCheck),
    ServerLog(Vec<ServerRun>),
    /// The address that opens the preview. The path on the server can be added to it.
    Preview(String),
}

/// The name of a key that types nothing.
pub fn special_key(key: &str) -> Option<&'static str> {
    Some(match key {
        "enter" => "Enter",
        "tab" => "Tab",
        "escape" => "Escape",
        "backspace" => "Backspace",
        "delete" => "Delete",
        "left" => "ArrowLeft",
        "up" => "ArrowUp",
        "right" => "ArrowRight",
        "down" => "ArrowDown",
        "home" => "Home",
        "end" => "End",
        "pageup" => "PageUp",
        "pagedown" => "PageDown",
        _ => return None,
    })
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
        chat: i64,
        records: Vec<Record>,
    },
    /// What the AI is writing in the followed chat. The whole text comes later as an entry.
    Draft {
        chat: i64,
        /// Tells drafts apart. A new number starts an empty one.
        number: u64,
        /// Goes to the end of what came before.
        text: String,
    },
    /// Whether the AI sums up the followed chat at the moment.
    SummingUp {
        chat: i64,
        now: bool,
    },
    /// The hub has newer files of the followed session.
    FilesChanged {
        session: String,
    },
    /// The screen shows a program with this command; nothing if it shows none.
    Program {
        command: String,
    },
    ScreenClosed {
        reason: String,
    },
    ConsoleClosed {
        number: u8,
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_short_and_end_with_a_word() {
        assert_eq!(title_of("\n  Fix the login \nand more"), "Fix the login");
        assert_eq!(title_of(&"word ".repeat(20)), format!("{}…", ["word"; 10].join(" ")));
        assert_eq!(title_of(&"ä".repeat(60)), format!("{}…", "ä".repeat(50)));
        assert_eq!(title_of(" \n"), "");
    }

    #[test]
    fn a_hidden_model_is_only_used_if_somebody_chose_it() {
        let model = |name: &str, shown| Model { name: name.into(), label: name.into(), shown, added: false };
        let mut ai = Ai { models: vec![model("a", false), model("b", true)], ..Default::default() };
        let preferred = |ai: &Ai| ai.preferred().map(|model| model.name.clone());
        assert_eq!(preferred(&ai), None);
        ai.usual = Some("a".into());
        assert_eq!(preferred(&ai).as_deref(), Some("b"));
        ai.models[0].shown = true;
        assert_eq!(preferred(&ai).as_deref(), Some("a"));
        ai.standard = Some("b".into());
        assert_eq!(preferred(&ai).as_deref(), Some("b"));
    }

    #[test]
    fn only_names_on_the_internet_can_be_allowed() {
        let list = Internet::only(" GitHub.com, *.npmjs.org\nxn--bcher-kva.example;github.com ");
        assert_eq!(list, Internet::Only(vec!["github.com".into(), "*.npmjs.org".into(), "xn--bcher-kva.example".into()]));
        assert!(list.is_valid() && Internet::All.is_valid() && Internet::None.is_valid());
        for bad in [
            "",
            "localhost",
            "*.com",
            "192.168.1.1",
            "10.0.0.0/8",
            "::1",
            "0x7f.1",
            "a.b:80",
            "https://a.example",
            "*",
            "a.*.example",
            "-a.example",
            "a..example",
            "public",
            "dns",
            "suffix=a.example",
            "a.example@b",
        ] {
            assert!(!Internet::only(bad).is_valid(), "{bad}");
        }
        assert!(!Internet::Only(vec!["a.example,allow@private".into()]).is_valid());
        assert!(!Internet::Only((0..=Internet::MAX_HOSTS).map(|n| format!("a{n}.example")).collect()).is_valid());
    }
}
