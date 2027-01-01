//! Computers of the user that agents manage over SSH. Only the hub connects, with a password or with a key. Neither agents nor VMs nor the interface ever see the password or the private half of the key.
use std::{
    borrow::Cow,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use maisbot_protocol::{Clipped, ConnectorTarget, Server, ServerCheck, ServerRun, ServerSecrets, ServerState, Sudo, ToolResult};
use rmcp::model::{Tool, ToolAnnotations};
use russh::{
    ChannelMsg, MethodKind, Preferred, Sig,
    client::{self, Handle, KeyboardInteractiveAuthResponse as Answer},
    keys::{
        Algorithm, HashAlg, PrivateKey, PrivateKeyWithHashAlg, PublicKey, PublicKeyOrCertificate, decode_secret_key,
        ssh_key::{LineEnding, private::Ed25519Keypair},
    },
};
use serde_json::{Map, Value, json};
use tokio::time::timeout;

use crate::{
    ApiError, Hub,
    auth::Caller,
    bad_request,
    connectors::{Stored, failure},
};

const CONNECT: Duration = Duration::from_secs(15);
const SECONDS: u64 = 120;
/// A little less than any tool may take.
const MOST: u64 = 570;
/// The user sees the whole command before it runs, so it has to fit into the question.
const COMMAND: usize = 10_000;
/// Of the output, half from each end.
const SHOWN: usize = 30_000;
/// Commands in the log of each server, and how many the interface gets.
const KEPT: i64 = 1000;
const LISTED: i64 = 100;
/// `sudo` may explain itself before it asks. After this much it is the command that speaks.
const QUESTION: usize = 16 * 1024;
/// The two tools of a server.
const RUN: &str = "run";
pub const ROOT: &str = "run_as_root";
/// The interface then asks for it.
const LOCKED: &str = "the key has a passphrase; enter it too";
const UNKNOWN: &str = "confirm the key of this server first, under Tools";

/// Lets only the confirmed server through, and remembers which key was shown.
struct Guard {
    known: Option<PublicKey>,
    shown: Arc<Mutex<Option<PublicKey>>>,
}

impl client::Handler for Guard {
    type Error = russh::Error;

    async fn check_server_key(&mut self, key: &PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        // Certificates are not asked for, and nobody here could check who signed one.
        let PublicKeyOrCertificate::PublicKey { key, .. } = key else { return Ok(false) };
        *self.shown.lock().unwrap() = Some(key.clone());
        Ok(self.known.as_ref().is_some_and(|known| known.key_data() == key.key_data()))
    }
}

enum Door {
    Open(Handle<Guard>),
    /// The server accepts no login with the password or the key of the hub.
    Refused,
    /// The key of the server is not the confirmed one.
    Stranger,
}

fn public(text: &str) -> Result<PublicKey> {
    PublicKey::from_openssh(text).ok().context("the key of the server is not valid")
}

pub fn check(server: &Server) -> Result<()> {
    ensure!(server.parts().is_some(), "write the address as user@host or user@host:port");
    server.known.as_deref().map(public).transpose().map(drop)
}

/// A connector has one secret, so the password for `sudo` follows the login in it. Neither can contain this sign.
const BETWEEN: char = '\u{1e}';

fn split(secret: &str) -> (&str, Option<&str>) {
    secret.split_once(BETWEEN).map_or((secret, None), |(login, sudo)| (login, Some(sudo)))
}

/// What the hub gives to `sudo`.
fn for_root<'a>(server: &Server, secret: &'a str) -> Option<&'a str> {
    let (login, sudo) = split(secret);
    if !server.root() {
        return None;
    }
    if server.sudo == Sudo::Own { sudo } else { Some(login) }
}

fn no_control(text: &str) -> Result<&str> {
    ensure!(!text.contains(char::is_control), "the password contains characters that are not allowed");
    Ok(text)
}

/// Reads a private key that the user has pasted.
fn import(text: &str, passphrase: Option<&str>) -> Result<PrivateKey> {
    let text = text.lines().map(str::trim).collect::<Vec<_>>().join("\n");
    ensure!(!text.starts_with("ssh-") && !text.starts_with("ecdsa-"), "this is the public key; paste the private one");
    let passphrase = passphrase.filter(|text| !text.is_empty());
    let key = match decode_secret_key(&text, passphrase) {
        Ok(key) => key,
        Err(russh::keys::Error::KeyIsEncrypted) => bail!(LOCKED),
        Err(_) if passphrase.is_some() => bail!("the key cannot be read; is the passphrase right?"),
        Err(_) => bail!("this is no private key that Maisbot can read"),
    };
    let fine = matches!(key.algorithm(), Algorithm::Ed25519 | Algorithm::Rsa { .. } | Algorithm::Ecdsa { .. });
    ensure!(fine, "Maisbot cannot use this kind of key; take ed25519, ecdsa or rsa");
    Ok(key)
}

/// Completes what a client wants to store and returns the secret of the connector. `given` is a new password or private key,
/// and `old` is what was stored before.
pub fn prepare(server: &mut Server, given: Option<&str>, more: &ServerSecrets, old: Option<(&Server, &str)>) -> Result<String> {
    server.address = server.address.trim().into();
    if let Some((old, _)) = old {
        // What was confirmed belongs to one address.
        if old.parts().map(|(_, host, port)| (host, port)) != server.parts().map(|(_, host, port)| (host, port))
            && old.known == server.known
        {
            server.known = None;
        }
    }
    // Otherwise somebody could have a stored secret sent to another place.
    let moved = old.is_some_and(|(old, _)| old.parts() != server.parts());
    let given = given.filter(|given| !given.trim().is_empty());
    let mut key = None;
    let login = if server.password {
        (server.key, server.pasted) = (String::new(), false);
        match given {
            Some(given) => no_control(given)?.to_owned(),
            None => {
                let (_, secret) = old.filter(|(old, _)| old.password).context("enter the password")?;
                ensure!(!moved, "enter the password again, because the address has changed");
                split(secret).0.to_owned()
            }
        }
    } else if let Some(given) = given {
        server.pasted = true;
        key.insert(import(given, more.passphrase.as_deref())?).to_openssh(LineEnding::LF)?.to_string()
    } else if more.new_key {
        server.pasted = false;
        key.insert(PrivateKey::from(Ed25519Keypair::from_seed(&rand::random()))).to_openssh(LineEnding::LF)?.to_string()
    } else {
        let (old, secret) =
            old.filter(|(old, _)| !old.password).context("paste the private key, or let Maisbot make a new one")?;
        // One that the hub has made is of no use anywhere else.
        ensure!(!moved || !old.pasted, "paste the key again, because the address has changed");
        (server.key, server.pasted) = (old.key.clone(), old.pasted);
        split(secret).0.to_owned()
    };
    if let Some(key) = key {
        let mut public = key.public_key().clone();
        // The user copies it into a command, so nothing from outside belongs in there.
        public.set_comment("maisbot");
        server.key = public.to_openssh()?;
    }
    if server.sudo == Sudo::Login && !server.password {
        server.sudo = Sudo::None;
    }
    if server.sudo != Sudo::Own {
        return Ok(login);
    }
    let sudo = match more.sudo.as_deref().map(str::trim).filter(|sudo| !sudo.is_empty()) {
        Some(sudo) => no_control(sudo)?,
        None => {
            let (_, secret) = old.filter(|(old, _)| old.sudo == Sudo::Own).context("enter the password for sudo")?;
            ensure!(!moved, "enter the password for sudo again, because the address has changed");
            split(secret).1.context("enter the password for sudo")?
        }
    };
    Ok(format!("{login}{BETWEEN}{sudo}"))
}

/// Some servers ask for the password as a question. A second question would be for a code that only the user has.
async fn log_in_by_password(handle: &mut Handle<Guard>, user: &str, password: &str) -> Result<bool> {
    let client::AuthResult::Failure { remaining_methods: left, .. } = handle.authenticate_password(user, password).await? else {
        return Ok(true);
    };
    // Where passwords are accepted, this one is wrong. Trying more often could lock the hub out.
    if left.contains(&MethodKind::Password) || !left.contains(&MethodKind::KeyboardInteractive) {
        return Ok(false);
    }
    let mut answer = handle.authenticate_keyboard_interactive_start(user, None).await?;
    let mut password = Some(password);
    loop {
        let answers = match &answer {
            Answer::Success => return Ok(true),
            Answer::Failure { .. } => return Ok(false),
            Answer::InfoRequest { prompts, .. } => match (&prompts[..], password) {
                ([], _) => Vec::new(),
                ([prompt], Some(text)) if !prompt.echo => {
                    password = None;
                    vec![text.to_owned()]
                }
                _ => return Ok(false),
            },
        };
        answer = handle.authenticate_keyboard_interactive_respond(answers).await?;
    }
}

/// Connects and logs in. Also returns the key that the server has shown.
async fn open(server: &Server, secret: &str) -> Result<(Door, PublicKey)> {
    let (user, host, port) = server.parts().context("write the address as user@host or user@host:port")?;
    let known = server.known.as_deref().map(public).transpose()?;
    let mut config = client::Config::default();
    config.keepalive_interval = Some(Duration::from_secs(20));
    if let Some(known) = &known {
        // A server has several keys. Only one of the confirmed kind can be compared.
        let rsa = |algorithm: &Algorithm| matches!(algorithm, Algorithm::Rsa { .. });
        let same = |algorithm: &&Algorithm| **algorithm == known.algorithm() || rsa(algorithm) && rsa(&known.algorithm());
        let kinds: Vec<_> = Preferred::DEFAULT.key.iter().filter(same).cloned().collect();
        config.preferred = Preferred { key: Cow::Owned(kinds), ..Preferred::DEFAULT };
    }
    let shown = Arc::new(Mutex::new(None));
    let guard = Guard { known: known.clone(), shown: shown.clone() };
    let work = async {
        let connected = client::connect(Arc::new(config), (host, port), guard).await;
        let seen = shown.lock().unwrap().clone();
        let mut handle = match (connected, seen) {
            (Ok(handle), _) => handle,
            (Err(russh::Error::UnknownKey), Some(seen)) => return Ok((Door::Stranger, seen)),
            // It no longer has a key of the confirmed kind.
            (Err(russh::Error::NoCommonAlgo { .. }), _) if known.is_some() => bail!("the server has another key than before"),
            (Err(russh::Error::IO(_)), _) => bail!("the server is not reachable"),
            (Err(error), _) => return Err(error.into()),
        };
        let seen = shown.lock().unwrap().clone().context("the server has shown no key")?;
        let (login, _) = split(secret);
        let inside = if server.password {
            log_in_by_password(&mut handle, user, login).await?
        } else {
            let key = PrivateKey::from_openssh(login).ok().context("the key of the hub is not valid")?;
            // Without a hash an RSA key signs with SHA-1, which servers refuse today.
            let hash = if key.algorithm().is_rsa() { handle.best_supported_rsa_hash().await?.flatten() } else { None };
            handle.authenticate_publickey(user, PrivateKeyWithHashAlg::new(Arc::new(key), hash)).await?.success()
        };
        Ok((if inside { Door::Open(handle) } else { Door::Refused }, seen))
    };
    timeout(CONNECT, work).await.ok().context("the server is not reachable")?
}

struct Ended {
    output: Clipped,
    /// Nothing if the server did not say how it ended.
    code: Option<u32>,
    late: bool,
}

/// Waits until `sudo` asks for the password, and only then sends it.
struct Root<'a> {
    password: &'a str,
    /// What `sudo` asks with. Nobody can guess it.
    question: String,
    /// Errors so far, as the question may come in pieces.
    seen: Vec<u8>,
}

impl<'a> Root<'a> {
    fn new(password: &'a str) -> Self {
        Self { password, question: format!("[maisbot {:032x}]", rand::random::<u128>()), seen: Vec::new() }
    }

    /// The command gets no input, so it can never read the password, not even where `sudo` does not ask for one.
    fn command(&self, command: &str) -> String {
        let quoted = format!("exec </dev/null\n{command}").replace('\'', r"'\''");
        // The full path, because a user can put another `sudo` in front.
        format!("/usr/bin/sudo -k -S -p '{}' -- /bin/sh -c '{quoted}'", self.question)
    }

    /// What follows the question, once it is there.
    fn asked(&mut self, data: &[u8]) -> Option<Vec<u8>> {
        self.seen.extend_from_slice(data);
        let question = self.question.as_bytes();
        let start = self.seen.windows(question.len()).position(|part| part == question)?;
        Some(self.seen.split_off(start + question.len()))
    }
}

/// With a password, the command runs as root.
async fn run(handle: &Handle<Guard>, command: &str, time: Duration, password: Option<&str>) -> Result<Ended> {
    let mut channel = handle.channel_open_session().await?;
    let mut root = password.map(Root::new);
    match &root {
        Some(root) => channel.exec(true, root.command(command)).await?,
        None => {
            channel.exec(true, command).await?;
            // Nobody can answer a question, so programs should not wait for one.
            channel.eof().await?;
        }
    }
    let mut ended = Ended { output: Clipped::new(SHOWN / 2), code: None, late: false };
    let read = async {
        while let Some(message) = channel.wait().await {
            match message {
                ChannelMsg::ExtendedData { data, .. } if root.is_some() => {
                    let waiting = root.as_mut().expect("checked");
                    if let Some(rest) = waiting.asked(&data) {
                        channel.data_bytes(format!("{}\n", waiting.password).into_bytes()).await?;
                        // After a wrong password it finds no second one and ends.
                        channel.eof().await?;
                        ended.output.push(&rest);
                        root = None;
                    } else if waiting.seen.len() > QUESTION {
                        ended.output.push(&waiting.seen);
                        root = None;
                    }
                }
                ChannelMsg::Data { data } | ChannelMsg::ExtendedData { data, .. } => ended.output.push(&data),
                ChannelMsg::ExitStatus { exit_status } => ended.code = Some(exit_status),
                ChannelMsg::Failure => bail!("the server runs no commands for this user"),
                _ => {}
            }
        }
        Ok(())
    };
    let in_time = timeout(time, read).await;
    if let Some(waiting) = root {
        ended.output.push(&waiting.seen);
    }
    match in_time {
        Ok(result) => result?,
        Err(_) => {
            ended.late = true;
            channel.signal(Sig::TERM).await.ok();
            channel.close().await.ok();
        }
    }
    Ok(ended)
}

/// What a server offers. Root is a tool of its own, so that the user allows it separately.
pub fn tools(name: &str, server: &Server) -> Result<Vec<Tool>> {
    ensure!(server.known.is_some(), UNKNOWN);
    let about = |text: &str| text.replace("{name}", name).replace("{address}", &server.address);
    // Without a password, only the server itself decides about root.
    let root = server.root();
    let end = if root { "use the other tool, only where it is needed." } else { "use sudo -n." };
    let mut tools = vec![tool(RUN, format!("{} For root {end}", about(TOOL)))];
    if root {
        tools.push(tool(ROOT, about(AS_ROOT)));
    }
    Ok(tools)
}

fn tool(name: &'static str, about: String) -> Tool {
    let schema = json!({"type": "object", "required": ["command"], "properties": {
            "command": {"type": "string", "description": "Shell command; each call is a new shell in the home folder"},
            "timeout_seconds": {"type": "integer", "description": format!("{SECONDS} if left out, at most {MOST}")}}});
    let Value::Object(schema) = schema else { unreachable!("built as an object") };
    Tool::new(name, about, schema).with_annotations(ToolAnnotations::new().read_only(false))
}

const TOOL: &str = "Run a shell command on the server {name} ({address}) over SSH. \
This is a real computer of the user and not your machine: nothing can be undone, so look before you change something, \
and make a copy of a file before you edit it. There is no terminal and no input.";

const AS_ROOT: &str = "Run a shell command as root on the server {name} ({address}) over SSH. \
Do not write sudo; Maisbot takes care of the password. Use it only for what really needs root.";

/// The command and how many seconds it may take.
pub fn command(arguments: &Map<String, Value>) -> Result<(&str, u64)> {
    let command = arguments.get("command").and_then(Value::as_str).unwrap_or_default();
    ensure!(!command.trim().is_empty(), "command is missing");
    ensure!(command.chars().count() <= COMMAND, "the command is too long; the user has to be able to read it");
    // Some signs are invisible or turn the order of the text around, so the user would read another command.
    let hides = |c: char| {
        c.is_control() && !matches!(c, '\n' | '\t')
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}')
    };
    ensure!(!command.contains(hides), "the command contains invisible characters");
    // Models sometimes send numbers as text.
    let seconds = arguments.get("timeout_seconds").and_then(|value| value.as_u64().or_else(|| value.as_str()?.parse().ok()));
    Ok((command, seconds.unwrap_or(SECONDS).clamp(1, MOST)))
}

async fn work(hub: &Hub, stored: &Stored, session: &str, tool: &str, arguments: &Map<String, Value>) -> Result<String> {
    let (command, seconds) = command(arguments)?;
    // The user may have changed or deleted it since the turn began.
    let stored =
        hub.db.connector(&stored.user, &stored.connector.id)?.filter(|now| now.connector.target == stored.connector.target);
    let stored = stored.context("the user has changed this server; it is there again with the next message")?;
    let (ConnectorTarget::Server(server), Some(secret)) = (&stored.connector.target, &stored.secret) else { bail!(UNKNOWN) };
    let root =
        if tool == ROOT { Some(for_root(server, secret).context("there is no password for sudo on this server")?) } else { None };
    let handle = match open(server, secret).await?.0 {
        Door::Open(handle) => handle,
        Door::Refused if server.password => {
            bail!("the server does not accept the user or the password; the user has to correct this under Tools")
        }
        Door::Refused => bail!("the server does not accept the key of Maisbot; the user has to add it there"),
        Door::Stranger => {
            bail!("the server has another key than before, so nothing was sent; the user has to check this under Tools")
        }
    };
    let noted = if root.is_some() { format!("[root] {command}") } else { command.to_owned() };
    let id = hub.db.add_server_run(&stored.connector.id, session, &noted, KEPT)?;
    let ended = run(&handle, command, Duration::from_secs(seconds), root).await?;
    if let Some(code) = ended.code {
        hub.db.end_server_run(id, code)?;
    }
    let mut text = ended.output.text();
    match ended.code {
        _ if ended.late => text.push_str(&format!("\n[no end after {seconds} s; it was told to stop, but may still run]")),
        Some(0) => {}
        Some(code) => text.push_str(&format!("\n[exit code {code}]")),
        None => text.push_str("\n[the server did not say how it ended]"),
    }
    Ok(if text.is_empty() { "(no output)".into() } else { text })
}

pub async fn call(hub: &Hub, stored: &Stored, session: &str, tool: &str, arguments: &Map<String, Value>) -> ToolResult {
    match work(hub, stored, session, tool, arguments).await {
        Ok(text) => ToolResult { content: json!([{"type": "text", "text": text}]).to_string(), failed: false },
        Err(error) => failure(&format!("{error:#}")),
    }
}

impl Hub {
    fn server(&self, who: &Caller, id: &str) -> Result<(Server, String), ApiError> {
        let stored = self.db.connector(&who.user, id)?.ok_or_else(|| bad_request("this connection no longer exists"))?;
        match (stored.connector.target, stored.secret) {
            (ConnectorTarget::Server(server), Some(secret)) => Ok((server, secret)),
            _ => Err(bad_request("this is no server")),
        }
    }

    pub async fn check_server(&self, who: &Caller, id: &str) -> Result<ServerCheck, ApiError> {
        let (server, secret) = self.server(who, id)?;
        let (door, shown) = open(&server, &secret).await.map_err(|error| bad_request(&format!("{error:#}")))?;
        let state = match door {
            Door::Open(_) => ServerState::Ready,
            Door::Refused => ServerState::Refused,
            Door::Stranger if server.known.is_some() => ServerState::Changed,
            Door::Stranger => ServerState::New,
        };
        let print = shown.fingerprint(HashAlg::Sha256).to_string();
        Ok(ServerCheck { state, shown: shown.to_openssh().context("the key of the server")?, print })
    }

    pub fn server_log(&self, who: &Caller, id: &str) -> Result<Vec<ServerRun>, ApiError> {
        self.server(who, id)?;
        Ok(self.db.server_runs(id, LISTED)?)
    }
}

#[cfg(test)]
mod tests {
    use maisbot_protocol::{AccessKind, AskWhen, Connector, Permission};
    use russh::{Channel, ChannelId, server};

    use super::*;
    use crate::{
        connectors::Toolbox,
        own,
        tests::{login, start},
    };

    const PASSWORD: &str = "it's \"secret\"";

    /// Runs nothing, but answers with the command. `slow` never ends, and `sudo` asks for the password in two pieces.
    #[derive(Clone)]
    struct Fake(Arc<Mutex<Option<PublicKey>>>);

    impl server::Handler for Fake {
        type Error = russh::Error;

        async fn auth_publickey(&mut self, user: &str, key: server::VerifiedPublicKey<'_>) -> Result<server::Auth, Self::Error> {
            let known = self.0.lock().unwrap().as_ref().is_some_and(|known| known.key_data() == key.public_key.key_data());
            Ok(if known && user == "admin" { server::Auth::Accept } else { server::Auth::reject() })
        }

        async fn auth_password(&mut self, user: &str, password: &str) -> Result<server::Auth, Self::Error> {
            Ok(if user == "admin" && password == PASSWORD { server::Auth::Accept } else { server::Auth::reject() })
        }

        async fn data(&mut self, id: ChannelId, data: &[u8], session: &mut server::Session) -> Result<(), Self::Error> {
            let right = data == format!("{PASSWORD}\n").as_bytes();
            session.data(id, if right { "root did it" } else { "wrong" })?;
            session.exit_status_request(id, u32::from(!right))?;
            session.close(id)
        }

        async fn channel_open_session(
            &mut self,
            _: Channel<server::Msg>,
            reply: server::ChannelOpenHandle,
            _: &mut server::Session,
        ) -> Result<(), Self::Error> {
            reply.accept().await;
            Ok(())
        }

        async fn exec_request(&mut self, id: ChannelId, data: &[u8], session: &mut server::Session) -> Result<(), Self::Error> {
            session.channel_success(id)?;
            let text = String::from_utf8_lossy(data);
            if let Some(rest) = text.strip_prefix("/usr/bin/sudo -k -S -p '") {
                let (question, _) = rest.split_once('\'').unwrap();
                session.data(id, "welcome\n")?;
                session.extended_data(id, 1, format!("a lecture\n{}", &question[..9]))?;
                return session.extended_data(id, 1, question[9..].to_owned());
            }
            session.data(id, data.to_vec())?;
            if data != b"slow" {
                session.exit_status_request(id, u32::from(data == b"false"))?;
                session.close(id)?;
            }
            Ok(())
        }
    }

    /// Port of a server with a new key of its own. The cell holds the key that it accepts.
    async fn fake() -> (u16, Arc<Mutex<Option<PublicKey>>>) {
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (port, accepted) = (socket.local_addr().unwrap().port(), Arc::new(Mutex::new(None)));
        let mut config = server::Config::default();
        config.keys = vec![PrivateKey::from(Ed25519Keypair::from_seed(&rand::random()))];
        config.auth_rejection_time = Duration::ZERO;
        let (config, fake) = (Arc::new(config), Fake(accepted.clone()));
        tokio::spawn(async move {
            while let Ok((stream, _)) = socket.accept().await {
                let (config, fake) = (config.clone(), fake.clone());
                tokio::spawn(async move {
                    if let Ok(running) = server::run_stream(config, stream, fake).await {
                        running.await.ok();
                    }
                });
            }
        });
        (port, accepted)
    }

    fn connector(address: String) -> Connector {
        Connector {
            id: String::new(),
            name: "NAS".into(),
            project: None,
            target: ConnectorTarget::Server(Server { address, key: "from outside".into(), ..Default::default() }),
            ask: AskWhen::Never,
            enabled: true,
            secret: false,
            login: false,
        }
    }

    #[test]
    fn commands_are_shown_as_they_run() {
        let read = |value: Value| command(value.as_object().unwrap()).map(|(text, time)| (text.to_owned(), time));
        assert_eq!(read(json!({"command": "ls\n\tdf"})).unwrap(), ("ls\n\tdf".into(), SECONDS));
        assert_eq!(read(json!({"command": "ls", "timeout_seconds": "5000"})).unwrap().1, MOST);
        for bad in ["", " ", "ls \u{1b}[2K", "ls \u{202e}x", "ls\rrm", &"x".repeat(COMMAND + 1)] {
            assert!(read(json!({"command": bad})).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_confirmed_key_belongs_to_one_address() {
        let mut server = Server { address: " admin@nas ".into(), ..Default::default() };
        let made = ServerSecrets { new_key: true, ..Default::default() };
        let none = ServerSecrets::default();
        assert!(prepare(&mut server, None, &none, None).is_err());
        let secret = prepare(&mut server, None, &made, None).unwrap();
        assert!(server.key.starts_with("ssh-ed25519 ") && server.address == "admin@nas");
        server.known = Some(server.key.clone());
        check(&server).unwrap();
        let change = |address: &str| {
            let mut new = Server { address: address.into(), key: "other".into(), ..server.clone() };
            assert_eq!(prepare(&mut new, None, &none, Some((&server, &secret))).unwrap(), secret);
            assert_eq!(new.key, server.key);
            new.known.is_some()
        };
        assert!(change("admin@nas") && change("root@nas") && change("root@nas:22"));
        assert!(!change("admin@other") && !change("admin@nas:2222"));
    }

    #[test]
    fn a_password_goes_to_one_address_only() {
        let server = |address: &str, password| Server { address: address.into(), password, ..Default::default() };
        let mut first = server("admin@nas", true);
        let prepare = |server: &mut Server, given, old| prepare(server, given, &ServerSecrets::default(), old);
        assert!(prepare(&mut first, None, None).is_err() && prepare(&mut first, Some("a\nb"), None).is_err());
        assert_eq!(prepare(&mut first, Some("p"), None).unwrap(), "p");
        assert!(first.key.is_empty());
        let old = Some((&first, "p"));
        assert_eq!(prepare(&mut server("admin@nas:22", true), None, old).unwrap(), "p");
        assert_eq!(prepare(&mut server("admin@nas", true), Some("q"), old).unwrap(), "q");
        for other in ["admin@other", "root@nas", "admin@nas:23"] {
            assert!(prepare(&mut server(other, true), None, old).is_err(), "{other}");
        }
        // The other way to log in never uses what belongs to the first.
        let mut second = server("admin@nas", false);
        assert!(prepare(&mut second, None, old).is_err() && prepare(&mut second, Some("p"), old).is_err());
        let made = ServerSecrets { new_key: true, ..Default::default() };
        let key = super::prepare(&mut second, None, &made, old).unwrap();
        assert!(key.contains("PRIVATE KEY") && !second.key.is_empty());
        assert!(prepare(&mut server("admin@nas", true), None, Some((&second, &key))).is_err());
    }

    #[test]
    fn a_pasted_key_is_read_once() {
        let more = |passphrase: &str| ServerSecrets { passphrase: Some(passphrase.into()), ..Default::default() };
        let seed = PrivateKey::from(Ed25519Keypair::from_seed(&[7; 32]));
        let mut named = seed.clone();
        named.set_comment("x' y");
        let open = named.to_openssh(LineEnding::CRLF).unwrap().to_string();
        let locked = named.encrypt(&mut russh::keys::key::safe_rng(), "phrase").unwrap().to_openssh(LineEnding::LF).unwrap();
        let new = || Server { address: "admin@nas".into(), ..Default::default() };
        let mut server = new();
        let secret = prepare(&mut server, Some(&format!("  {open}\n")), &more(""), None).unwrap();
        assert!(server.pasted && server.key.ends_with(" maisbot") && server.sudo == Sudo::None, "{server:?}");
        assert_eq!(public(&server.key).unwrap().key_data(), seed.public_key().key_data());

        let error =
            |given: &str, passphrase: &str| prepare(&mut new(), Some(given), &more(passphrase), None).unwrap_err().to_string();
        assert_eq!(error(&locked, ""), LOCKED);
        assert!(error(&locked, "wrong").contains("passphrase right"));
        assert!(error(&server.key, "").contains("public key") && error("x", "").contains("no private key"));
        // The stored one needs no passphrase any more.
        let stored = prepare(&mut new(), Some(&locked), &more("phrase"), None).unwrap();
        assert!(!PrivateKey::from_openssh(&stored).unwrap().is_encrypted());

        let old = Some((&server, secret.as_str()));
        assert_eq!(prepare(&mut new(), None, &more(""), old).unwrap(), secret);
        assert!(prepare(&mut Server { address: "admin@other".into(), ..new() }, None, &more(""), old).is_err());
    }

    #[test]
    fn sudo_has_its_own_password_if_wanted() {
        let more = |sudo: &str| ServerSecrets { sudo: Some(sudo.into()), new_key: true, ..Default::default() };
        let server = |password, sudo| Server { address: "admin@nas".into(), password, sudo, ..Default::default() };
        // What was stored before there was a choice.
        let old: Server =
            serde_json::from_str(r#"{"address": "admin@nas", "known": null, "password": true, "key": ""}"#).unwrap();
        assert!(old.root() && for_root(&old, "p") == Some("p"));

        for password in [true, false] {
            let mut own = server(password, Sudo::Own);
            let given = password.then_some("login");
            assert!(prepare(&mut own, given, &more(""), None).is_err() && prepare(&mut own, given, &more("a\nb"), None).is_err());
            let secret = prepare(&mut own, given, &more("root"), None).unwrap();
            assert!(own.root() && for_root(&own, &secret) == Some("root"));
            let login = split(&secret).0;
            assert!(if password { login == "login" } else { PrivateKey::from_openssh(login).is_ok() });
            // It stays until it is taken away, and never goes to another address.
            let kept = ServerSecrets::default();
            assert_eq!(prepare(&mut own.clone(), None, &kept, Some((&own, &secret))).unwrap(), secret);
            let mut moved = Server { address: "admin@other".into(), ..own.clone() };
            assert!(prepare(&mut moved, given, &kept, Some((&own, &secret))).is_err());
            let mut less = Server { sudo: Sudo::None, ..own.clone() };
            let left = prepare(&mut less, None, &kept, Some((&own, &secret))).unwrap();
            assert!(left == login && !less.root() && for_root(&less, &left).is_none());
        }
        let mut key = server(false, Sudo::Login);
        prepare(&mut key, None, &more(""), None).unwrap();
        assert!(key.sudo == Sudo::None && !key.root());
    }

    #[test]
    fn the_password_waits_for_the_question() {
        let mut root = Root::new("p");
        let command = root.command("echo 'a b'");
        assert!(
            command.ends_with(
                r"-- /bin/sh -c 'exec </dev/null
echo '\''a b'\'''"
            ),
            "{command}"
        );
        let question = root.question.clone();
        assert!(root.asked(b"hello [maisbot 0").is_none() && root.asked(b"]").is_none());
        assert!(root.asked(&question.as_bytes()[..5]).is_none());
        assert_eq!(root.asked(format!("{}rest", &question[5..]).as_bytes()).unwrap(), b"rest");
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn root_is_a_tool_of_its_own() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let (port, _) = fake().await;
        let mut new = connector(format!("admin@127.0.0.1:{port}"));
        let target = |known, password| {
            let address = format!("admin@127.0.0.1:{port}");
            ConnectorTarget::Server(Server { address, known, password, ..Default::default() })
        };
        new.target = target(None, true);
        assert!(hub.save_connector(&who, new.clone(), None, &Default::default()).is_err());
        new.id = hub.save_connector(&who, new.clone(), Some("wrong".into()), &Default::default()).unwrap();
        let shown = hub.check_server(&who, &new.id).await.unwrap().shown;
        new.target = target(Some(shown), true);
        hub.save_connector(&who, new.clone(), None, &Default::default()).unwrap();
        assert_eq!(hub.check_server(&who, &new.id).await.unwrap().state, ServerState::Refused);
        hub.save_connector(&who, new.clone(), Some(PASSWORD.into()), &Default::default()).unwrap();
        assert_eq!(hub.check_server(&who, &new.id).await.unwrap().state, ServerState::Ready);

        let stored = hub.db.connector(&who.user, &new.id).unwrap().unwrap();
        assert!(!serde_json::to_string(&stored.connector).unwrap().contains("secret\\\""));
        let ConnectorTarget::Server(server) = &stored.connector.target else { unreachable!() };
        let names = |server: &Server| tools("NAS", server).unwrap().into_iter().map(|tool| tool.name).collect::<Vec<_>>();
        assert_eq!(names(server), [RUN, ROOT]);
        assert_eq!(names(&Server { password: false, ..server.clone() }), [RUN]);
        assert_eq!(names(&Server { sudo: Sudo::None, ..server.clone() }), [RUN]);
        assert_eq!(names(&Server { password: false, sudo: Sudo::Own, ..server.clone() }), [RUN, ROOT]);
        assert_eq!(names(&Server { address: "root@nas".into(), ..server.clone() }), [RUN]);

        let Value::Object(args) = json!({"command": "id", "timeout_seconds": 5}) else { unreachable!() };
        let result = call(&hub, &stored, "s", ROOT, &args).await;
        assert!(!result.failed && result.content.contains("welcome\\nroot did it"), "{}", result.content);
        assert!(!result.content.contains("maisbot") && !result.content.contains("secret"), "{}", result.content);
        assert!(call(&hub, &stored, "s", RUN, &args).await.content.contains(r#""id""#));
        let log: Vec<_> = hub.server_log(&who, &new.id).unwrap().into_iter().map(|run| run.command).collect();
        assert_eq!(log, ["id", "[root] id"]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn only_a_confirmed_server_gets_commands() {
        let (_, hub) = start().await;
        let (who, _) = login(&hub, AccessKind::App, None);
        let (port, accepted) = fake().await;
        let made = ServerSecrets { new_key: true, ..Default::default() };
        let id = hub.save_connector(&who, connector(format!("admin@127.0.0.1:{port}")), None, &made).unwrap();
        let stored = || hub.db.connector(&who.user, &id).unwrap().unwrap();
        let server = || match stored().connector.target {
            ConnectorTarget::Server(server) => server,
            _ => unreachable!(),
        };
        let trust = |shown: String| {
            let mut new = stored().connector;
            new.target = ConnectorTarget::Server(Server { known: Some(shown), ..server() });
            hub.save_connector(&who, new, None, &Default::default()).unwrap();
        };
        let project = own::call(&hub, &who, None, None, "create_project", &json!({"name": "a"})).await.unwrap();
        let args = json!({"project": project.rsplit(' ').next().unwrap(), "title": "t"});
        let session = own::call(&hub, &who, None, None, "create_session", &args).await.unwrap();
        let session = session.rsplit(' ').next().unwrap();
        let wish = Default::default();
        let (turn, _) = hub.db.queue_turn(session, None, ("claude", "Claude"), None, "t", &[], &[], None, wish).unwrap();
        let (_over, over) = tokio::sync::watch::channel(());
        let ask = async |command: &str, seconds: u64| {
            let (toolbox, problems) = Toolbox::open(&hub, None, session).await.unwrap();
            let args = json!({"command": command, "timeout_seconds": seconds}).to_string();
            (hub.call_tool(&toolbox, (session, turn), "nas__run", &args, over.clone()).await, problems)
        };

        // Nothing works before the user has confirmed the key of the server.
        let check = hub.check_server(&who, &id).await.unwrap();
        assert_eq!(check.state, ServerState::New);
        assert!(check.print.starts_with("SHA256:"));
        let (result, problems) = ask("ls", 5).await;
        assert!(result.failed && problems[0].contains("confirm the key"), "{problems:?}");

        trust(check.shown);
        assert_eq!(hub.check_server(&who, &id).await.unwrap().state, ServerState::Refused);
        assert!(ask("ls", 5).await.0.failed);
        assert!(hub.server_log(&who, &id).unwrap().is_empty());

        *accepted.lock().unwrap() = Some(public(&server().key).unwrap());
        assert_eq!(hub.check_server(&who, &id).await.unwrap().state, ServerState::Ready);
        let (result, _) = ask("ls -l", 5).await;
        assert!(!result.failed && result.content.contains("ls -l"), "{}", result.content);
        assert!(ask("false", 5).await.0.content.contains("[exit code 1]"));
        assert!(ask("slow", 1).await.0.content.contains("no end after 1 s"));
        let log = hub.server_log(&who, &id).unwrap();
        let log: Vec<_> = log.iter().map(|run| (run.command.as_str(), run.code, run.session.as_deref())).collect();
        assert_eq!(log, [("slow", None, Some("t")), ("false", Some(1), Some("t")), ("ls -l", Some(0), Some("t"))]);

        // A key with a password of its own for `sudo` also opens root.
        let mut with_root = stored();
        with_root.connector.target = ConnectorTarget::Server(Server { sudo: Sudo::Own, ..server() });
        with_root.secret = Some(format!("{}{BETWEEN}{PASSWORD}", with_root.secret.unwrap()));
        hub.db.set_connector(&with_root).unwrap();
        let Value::Object(args) = json!({"command": "id", "timeout_seconds": 5}) else { unreachable!() };
        let result = call(&hub, &with_root, session, ROOT, &args).await;
        assert!(!result.failed && result.content.contains("root did it"), "{}", result.content);
        let mut less = stored().connector;
        less.target = ConnectorTarget::Server(Server { sudo: Sudo::None, ..server() });
        hub.save_connector(&who, less, None, &Default::default()).unwrap();
        assert!(call(&hub, &stored(), session, ROOT, &args).await.failed);

        // With questions, a command only runs after a yes.
        let when = |ask: AskWhen| {
            hub.save_connector(&who, Connector { ask, ..stored().connector }, None, &Default::default()).unwrap();
        };
        when(AskWhen::Always);
        let server_id = id.clone();
        for (permission, runs) in [(Permission::No, 4), (Permission::Once, 5), (Permission::Session, 6)] {
            let answer = async {
                let id = loop {
                    if let Some(id) = hub.state.lock().unwrap().permissions.open.keys().next().cloned() {
                        break id;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                };
                assert_eq!(hub.server_log(&who, &server_id).unwrap().len(), runs - usize::from(permission != Permission::No));
                hub.permit(&who, session, &id, permission).unwrap();
            };
            let both = async { tokio::join!(ask("reboot", 5), answer) };
            let ((result, _), ()) = timeout(Duration::from_secs(20), both).await.unwrap();
            assert_eq!(result.failed, permission == Permission::No);
            assert_eq!(hub.server_log(&who, &id).unwrap().len(), runs);
        }
        // The last answer holds for the chat.
        assert!(!ask("uptime", 5).await.0.failed);
        when(AskWhen::Never);

        // Another computer under the same address gets nothing.
        let toolbox = Toolbox::open(&hub, None, session).await.unwrap().0;
        trust(PrivateKey::from(Ed25519Keypair::from_seed(&[1; 32])).public_key().to_openssh().unwrap());
        let old = hub.call_tool(&toolbox, (session, turn), "nas__run", r#"{"command": "ls"}"#, over.clone()).await;
        assert!(old.failed && old.content.contains("has changed this server"), "{}", old.content);
        assert_eq!(hub.check_server(&who, &id).await.unwrap().state, ServerState::Changed);
        let (result, _) = ask("secret", 5).await;
        assert!(result.failed && result.content.contains("another key"), "{}", result.content);
        assert_eq!(hub.server_log(&who, &id).unwrap().len(), 7);

        assert!(hub.db.delete_connector(&who.user, &id).unwrap());
        assert!(hub.db.server_runs(&id, 10).unwrap().is_empty());
    }

    #[test]
    fn the_log_keeps_the_newest_commands() {
        let db = crate::db::Db::memory();
        let user = db.first_user().unwrap();
        let connector = Connector { id: "c".into(), ..connector("a@b".into()) };
        db.set_connector(&Stored { connector, user, secret: None }).unwrap();
        for command in ["1", "2", "3", "4"] {
            db.add_server_run("c", "s", command, 2).unwrap();
        }
        let left: Vec<_> = db.server_runs("c", 10).unwrap().into_iter().map(|run| run.command).collect();
        assert_eq!(left, ["4", "3"]);
    }

    /// Against the real thing: a small `sshd` of its own, as the user who runs the test.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs sshd"]
    async fn works_with_openssh() {
        let folder = std::env::temp_dir().join(format!("maisbot-sshd-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let path = |name: &str| folder.join(name).to_str().unwrap().to_owned();
        for kind in ["ed25519", "rsa"] {
            let args = ["-q", "-t", kind, "-N", "", "-f", &path(kind)];
            assert!(std::process::Command::new("ssh-keygen").args(args).status().unwrap().success());
        }
        let port = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let user = std::env::var("USER").unwrap();
        let mut server = Server { address: format!("{user}@127.0.0.1:{port}"), ..Default::default() };
        let made = ServerSecrets { new_key: true, ..Default::default() };
        let secret = prepare(&mut server, None, &made, None).unwrap();
        // One that the user brings along. RSA needs a newer hash than its name says.
        let args = ["-q", "-t", "rsa", "-N", "phrase", "-f", &path("mine")];
        assert!(std::process::Command::new("ssh-keygen").args(args).status().unwrap().success());
        let mut mine = Server { address: server.address.clone(), ..Default::default() };
        let more = ServerSecrets { passphrase: Some("phrase".into()), ..Default::default() };
        let my_secret = prepare(&mut mine, Some(&std::fs::read_to_string(path("mine")).unwrap()), &more, None).unwrap();
        // As the documentation suggests it.
        let keys = format!("from=\"127.0.0.1\" {}\n{}", server.key, std::fs::read_to_string(path("mine.pub")).unwrap());
        std::fs::write(path("keys"), keys).unwrap();
        for kind in ["ed25519", "rsa"] {
            let config = format!(
                "Port {port}\nListenAddress 127.0.0.1\nHostKey {}\nAuthorizedKeysFile {}\nStrictModes no\nPidFile none\n",
                path(kind),
                path("keys")
            );
            std::fs::write(path("config"), config).unwrap();
            let mut daemon = tokio::process::Command::new("/usr/sbin/sshd");
            let mut daemon = daemon.args(["-D", "-e", "-f", &path("config")]).kill_on_drop(true).spawn().unwrap();
            tokio::time::sleep(Duration::from_secs(1)).await;
            server.known = None;
            let (door, shown) = open(&server, &secret).await.unwrap();
            assert!(matches!(door, Door::Stranger));
            server.known = Some(shown.to_openssh().unwrap());
            let (Door::Open(handle), _) = open(&server, &secret).await.unwrap() else { panic!("refused") };
            mine.known.clone_from(&server.known);
            assert!(matches!(open(&mine, &my_secret).await.unwrap().0, Door::Open(_)));
            let time = Duration::from_secs(5);
            let ended = run(&handle, "echo out; echo err >&2; cat; exit 3", time, None).await.unwrap();
            let text = ended.output.text();
            assert!(text.contains("out\n") && text.contains("err\n") && ended.code == Some(3), "{text}");
            let ended = run(&handle, "head -c 1000000 /dev/zero | tr '\\0' x", time, None).await.unwrap();
            assert!(ended.output.cut > 900_000 && ended.code == Some(0));
            // What takes too long is really stopped.
            let mark = path(&format!("{kind}-late"));
            let ended = run(&handle, &format!("sleep 2; touch {mark}"), Duration::from_millis(500), None).await.unwrap();
            assert!(ended.late);
            tokio::time::sleep(Duration::from_secs(3)).await;
            assert!(!std::path::Path::new(&mark).exists(), "{kind}");
            daemon.kill().await.unwrap();
        }
        std::fs::remove_dir_all(&folder).unwrap();
    }

    /// Against a server with a user who may use `sudo`, given as `user:password@host:port`.
    #[tokio::test(flavor = "multi_thread")]
    #[ignore = "needs a server in MAISBOT_TEST_SSH"]
    async fn works_with_a_password_and_sudo() {
        let place = std::env::var("MAISBOT_TEST_SSH").unwrap();
        let (login, place) = place.split_once('@').unwrap();
        let (user, password) = login.split_once(':').unwrap();
        let mut server = Server { address: format!("{user}@{place}"), password: true, ..Default::default() };
        server.known = Some(open(&server, password).await.unwrap().1.to_openssh().unwrap());
        assert!(matches!(open(&server, "wrong").await.unwrap().0, Door::Refused));
        let (Door::Open(handle), _) = open(&server, password).await.unwrap() else { panic!("refused") };
        let time = Duration::from_secs(10);
        let ended = run(&handle, "id -u; echo 'it'\\''s'; echo err >&2; cat; exit 4", time, Some(password)).await.unwrap();
        let text = ended.output.text();
        assert!(text.contains("0\nit's\n") && text.contains("err\n") && ended.code == Some(4), "{text}");
        assert!(!text.contains(password) && !text.contains("[maisbot"), "{text}");
        let ended = run(&handle, "id -u", time, Some("wrong")).await.unwrap();
        assert!(ended.code == Some(1) && !ended.late, "{}", ended.output.text());
        assert_ne!(run(&handle, "id -u", time, None).await.unwrap().output.text().trim(), "0");
    }
}
