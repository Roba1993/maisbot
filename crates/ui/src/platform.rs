//! What differs between app and browser: the WebSocket, stored settings and the system's language.
use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde::{Deserialize, Serialize};

pub enum Event {
    Message(String),
    Binary(Vec<u8>),
    /// The connection could not be opened or is gone.
    Closed,
}

/// Dropping it closes the connection.
pub struct Connection {
    pub send: UnboundedSender<String>,
    pub events: UnboundedReceiver<Event>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
pub struct Settings {
    pub hub: String,
    pub code: String,
    pub language: String,
}

/// `https://host` becomes `wss://host/client`.
pub fn socket_url(hub: &str) -> String {
    let hub = hub.trim().trim_end_matches('/');
    let address = match hub.split_once("://") {
        Some(("https" | "wss", rest)) => format!("wss://{rest}"),
        Some((_, rest)) => format!("ws://{rest}"),
        None => format!("ws://{hub}"),
    };
    format!("{address}/client")
}

/// Previews have the host of the hub but their own port, so their pages cannot read this one's data.
pub fn preview_url(hub: &str, port: u16, path: &str) -> Option<String> {
    let (scheme, rest) = hub.trim().split_once("://").unwrap_or(("http", hub.trim()));
    let host = rest.split('/').next()?;
    // An IPv6 address has colons inside its brackets.
    let end = host.rfind(':').filter(|colon| host.rfind(']').is_none_or(|bracket| bracket < *colon)).unwrap_or(host.len());
    (!host[..end].is_empty()).then(|| format!("{scheme}://{}:{port}{path}", &host[..end]))
}

#[cfg(not(target_family = "wasm"))]
mod native {
    use std::{env, fs, io::Write, path::PathBuf, time::Duration};

    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::{connect_async, tungstenite::Message};

    use super::*;

    pub fn connect(url: String) -> Connection {
        let (send, mut outgoing) = unbounded::<String>();
        let (events_tx, events) = unbounded();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
            runtime.block_on(async {
                let work = async {
                    let (socket, _) = tokio::time::timeout(Duration::from_secs(10), connect_async(url)).await.ok()?.ok()?;
                    let (mut sink, mut source) = socket.split();
                    loop {
                        tokio::select! {
                            text = outgoing.next() => sink.send(Message::Text(text?.into())).await.ok()?,
                            // The hub pings, so a long silence means that the connection is dead.
                            message = tokio::time::timeout(Duration::from_secs(60), source.next()) => match message.ok()??.ok()? {
                                Message::Text(text) => events_tx.unbounded_send(Event::Message(text.to_string())).ok()?,
                                Message::Binary(data) => events_tx.unbounded_send(Event::Binary(data.to_vec())).ok()?,
                                Message::Close(_) => return None::<()>,
                                _ => {}
                            }
                        }
                    }
                };
                work.await;
            });
            events_tx.unbounded_send(Event::Closed).ok();
        });
        Connection { send, events }
    }

    fn path() -> Option<PathBuf> {
        let folder = env::var_os("ROBOS_UI_DATA").map(PathBuf::from).or_else(|| Some(env::home_dir()?.join(".robos")))?;
        Some(folder.join("ui.json"))
    }

    pub fn load() -> Settings {
        let text = path().and_then(|path| fs::read_to_string(path).ok());
        let mut settings: Settings = text.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        if settings.hub.is_empty() {
            settings.hub = "http://127.0.0.1:8470".into();
        }
        if settings.language.is_empty() {
            settings.language = env::var("LANG").unwrap_or_default();
        }
        settings
    }

    pub fn save(settings: &Settings) {
        let Some(path) = path() else { return };
        let write = || {
            fs::create_dir_all(path.parent().expect("has a folder"))?;
            let new = path.with_extension("new");
            let mut options = fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            // The code gives access to the hub, so only the user may read it.
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            options.open(&new)?.write_all(&serde_json::to_vec(settings).expect("settings serialize"))?;
            fs::rename(new, &path)
        };
        if let Err(error) = write() {
            eprintln!("settings not saved: {error}");
        }
    }
}

#[cfg(target_family = "wasm")]
mod web {
    use std::{cell::RefCell, rc::Rc};

    use futures_util::StreamExt;
    use wasm_bindgen::{JsCast, closure::Closure};
    use web_sys::{MessageEvent, WebSocket, window};

    use super::*;

    const KEY: &str = "robos";

    pub fn connect(url: String) -> Connection {
        let (send, mut outgoing) = unbounded::<String>();
        let (events_tx, events) = unbounded();
        let Ok(socket) = WebSocket::new(&url) else {
            events_tx.unbounded_send(Event::Closed).ok();
            return Connection { send, events };
        };
        socket.set_binary_type(web_sys::BinaryType::Arraybuffer);
        let (opened_tx, opened) = futures_channel::oneshot::channel::<()>();
        let opened_tx = Rc::new(RefCell::new(Some(opened_tx)));
        let on_open = Closure::<dyn FnMut()>::new(move || {
            if let Some(opened) = opened_tx.borrow_mut().take() {
                opened.send(()).ok();
            }
        });
        let tx = events_tx.clone();
        let on_message = Closure::<dyn FnMut(MessageEvent)>::new(move |event: MessageEvent| {
            if let Some(text) = event.data().as_string() {
                tx.unbounded_send(Event::Message(text)).ok();
            } else if let Ok(data) = event.data().dyn_into::<js_sys::ArrayBuffer>() {
                tx.unbounded_send(Event::Binary(js_sys::Uint8Array::new(&data).to_vec())).ok();
            }
        });
        let on_close = Closure::<dyn FnMut()>::new(move || drop(events_tx.unbounded_send(Event::Closed)));
        socket.set_onopen(Some(on_open.as_ref().unchecked_ref()));
        socket.set_onmessage(Some(on_message.as_ref().unchecked_ref()));
        socket.set_onclose(Some(on_close.as_ref().unchecked_ref()));
        wasm_bindgen_futures::spawn_local(async move {
            // The handlers live as long as this task.
            let _handlers = (on_open, on_message, on_close);
            if opened.await.is_ok() {
                while let Some(text) = outgoing.next().await {
                    if socket.send_with_str(&text).is_err() {
                        break;
                    }
                }
            } else {
                while outgoing.next().await.is_some() {}
            }
            socket.set_onclose(None);
            socket.set_onmessage(None);
            socket.set_onopen(None);
            socket.close().ok();
        });
        Connection { send, events }
    }

    pub fn load() -> Settings {
        let window = window().expect("runs in a page");
        let stored = window.local_storage().ok().flatten().and_then(|storage| storage.get_item(KEY).ok().flatten());
        let mut settings: Settings = stored.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        // The page always talks to the hub that it came from.
        settings.hub = window.location().origin().unwrap_or_default();
        if settings.language.is_empty() {
            settings.language = window.navigator().language().unwrap_or_default();
        }
        settings
    }

    pub fn save(settings: &Settings) {
        let storage = window().and_then(|window| window.local_storage().ok().flatten());
        if let Some(storage) = storage {
            storage.set_item(KEY, &serde_json::to_string(settings).expect("settings serialize")).ok();
        }
    }
}

/// Milliseconds since 1970.
pub fn now() -> i64 {
    #[cfg(target_family = "wasm")]
    return js_sys::Date::now() as i64;
    #[cfg(not(target_family = "wasm"))]
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

#[cfg(not(target_family = "wasm"))]
pub use native::{connect, load, save};
#[cfg(target_family = "wasm")]
pub use web::{connect, load, save};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_become_socket_addresses() {
        assert_eq!(socket_url("https://a.b/"), "wss://a.b/client");
        assert_eq!(socket_url("http://a:1"), "ws://a:1/client");
        assert_eq!(socket_url("a:1"), "ws://a:1/client");
    }

    #[test]
    fn previews_open_on_their_own_port() {
        let url = |hub| preview_url(hub, 8471, "/x");
        assert_eq!(url("http://a.b:8470/").as_deref(), Some("http://a.b:8471/x"));
        assert_eq!(url("https://a.b").as_deref(), Some("https://a.b:8471/x"));
        assert_eq!(url("http://[::1]:8470").as_deref(), Some("http://[::1]:8471/x"));
        assert_eq!(url("http://"), None);
    }
}
