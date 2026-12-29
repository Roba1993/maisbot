//! How a program gets its own key for a hub, and where it keeps it.
use std::{
    env,
    ffi::OsString,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, bail};
use maisbot_api::{PairAnswer, PairRequest};
use serde::{Deserialize, Serialize};
use tungstenite::{Message, stream::MaybeTlsStream};

/// The hub pings, so a longer silence means that the connection is dead.
const SILENCE: Duration = Duration::from_secs(60);

/// The address of a hub and the key for it.
#[derive(Clone, Serialize, Deserialize)]
pub struct Login {
    pub hub: String,
    pub key: String,
}

impl Login {
    pub fn load(path: &Path) -> Result<Self> {
        let text = fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
        serde_json::from_slice(&text).with_context(|| format!("cannot understand {}", path.display()))
    }

    /// Only the user may read the file, because the key gives access to the hub.
    pub fn save(&self, path: &Path) -> Result<()> {
        save_private(path, &serde_json::to_vec(self)?)
    }
}

/// The variable `MAISBOT_…`.
pub fn setting(name: &str) -> Option<OsString> {
    env::var_os(format!("MAISBOT_{name}"))
}

/// Where programs keep their data in the user's home folder.
pub fn data_folder() -> Result<PathBuf> {
    Ok(env::home_dir().context("no home folder")?.join(".maisbot"))
}

/// Replaces a file as a whole, so that it is never half written or readable for others.
pub fn save_private(path: &Path, data: &[u8]) -> Result<()> {
    let folder = path.parent().context("no folder")?;
    fs::create_dir_all(folder)?;
    let new = path.with_extension("new");
    match fs::remove_file(&new) {
        Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
        _ => {}
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(&new)?.write_all(data)?;
    Ok(fs::rename(&new, path)?)
}

/// `https://host` and `/client` become `wss://host/client`.
pub fn socket_url(hub: &str, path: &str) -> String {
    let hub = hub.trim().trim_end_matches('/');
    match hub.split_once("://") {
        Some(("https" | "wss", rest)) => format!("wss://{rest}{path}"),
        Some((_, rest)) => format!("ws://{rest}{path}"),
        None => format!("ws://{hub}{path}"),
    }
}

/// Tells the user in a terminal how to go on.
pub fn show(code: &str, link: &str) {
    println!("Open this page where you are logged in to Maisbot and allow it there:\n\n  {link}\n");
    println!("Or go to Settings, Access and enter the code {code}");
}

/// Asks the hub for a key. `show` gets the code and the page that takes it, for a browser that is logged in.
pub fn pair(hub: &str, request: &PairRequest, show: impl Fn(&str, &str)) -> Result<Login> {
    let (mut socket, _) = tungstenite::connect(socket_url(hub, "/pair")).context("the hub does not answer")?;
    match socket.get_ref() {
        MaybeTlsStream::Plain(stream) => stream.set_read_timeout(Some(SILENCE))?,
        MaybeTlsStream::Rustls(stream) => stream.sock.set_read_timeout(Some(SILENCE))?,
        _ => {}
    }
    socket.send(Message::Text(serde_json::to_string(request)?.into()))?;
    loop {
        let message = socket.read().context("the connection to the hub is gone")?;
        let Message::Text(text) = message else {
            if message.is_close() {
                bail!("the hub closed the connection");
            }
            continue;
        };
        match serde_json::from_str(&text)? {
            PairAnswer::Code { code, link } => show(&code, &link),
            PairAnswer::Key(key) => {
                socket.close(None).ok();
                return Ok(Login { hub: hub.trim().trim_end_matches('/').into(), key });
            }
            PairAnswer::Refused(reason) => bail!("the hub refused: {reason}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_become_socket_addresses() {
        assert_eq!(socket_url("https://a.b/", "/client"), "wss://a.b/client");
        assert_eq!(socket_url("http://a:1", "/pair"), "ws://a:1/pair");
        assert_eq!(socket_url("a:1", "/runner"), "ws://a:1/runner");
    }

    #[cfg(unix)]
    #[test]
    fn a_key_is_stored_for_the_user_only() {
        use std::os::unix::fs::PermissionsExt;
        let path = std::env::temp_dir().join(format!("maisbot-pair-{}/login.json", std::process::id()));
        for key in ["a", "b"] {
            Login { hub: "h".into(), key: key.into() }.save(&path).unwrap();
        }
        assert_eq!(Login::load(&path).unwrap().key, "b");
        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
