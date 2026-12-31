//! What differs between app and browser: the WebSocket, stored settings and the system's language.
use base64::{Engine as _, prelude::BASE64_STANDARD};
use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use serde::{Deserialize, Serialize};

use crate::look::SIZES;

/// Name and data of a chosen file. Without data it cannot be read or is too large.
pub type File = (String, Option<Vec<u8>>);

pub enum Event {
    Message(String),
    Binary(Vec<u8>),
    /// The connection could not be opened or is gone.
    Closed,
}

/// Whether this is a browser, which logs in with a passkey. The app gets its own key instead.
pub const WEB: bool = cfg!(target_family = "wasm");

/// How far the app is with getting its key.
#[cfg_attr(target_family = "wasm", expect(dead_code, reason = "browsers log in with a passkey"))]
pub enum Paired {
    Code { code: String, link: String },
    Key(String),
    Failed(String),
}

/// Dropping it closes the connection.
pub struct Connection {
    pub send: UnboundedSender<String>,
    pub events: UnboundedReceiver<Event>,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub hub: String,
    /// Only in the app; browsers have a cookie that no script can read.
    pub key: String,
    pub language: String,
    /// See `look::LOOKS`.
    pub look: String,
    /// Of the text, in percent; see `look::SIZES`.
    pub size: u16,
    /// No messages of the system about other sessions.
    pub quiet: bool,
}

impl Settings {
    /// 100 percent for anything that cannot be chosen, also if nothing is stored yet.
    pub fn size(&self) -> u16 {
        if SIZES.contains(&self.size) { self.size } else { 100 }
    }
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

#[cfg(not(target_family = "wasm"))]
mod native {
    use std::{env, fs, path::PathBuf, time::Duration};

    use futures_util::{SinkExt, StreamExt};
    use maisbot_api::{AccessKind, Document, MESSAGE_LIMIT, PairRequest};
    use tokio_tungstenite::{
        connect_async_with_config,
        tungstenite::{Message, protocol::WebSocketConfig},
    };

    use super::*;

    pub fn connect(url: String) -> Connection {
        let (send, mut outgoing) = unbounded::<String>();
        let (events_tx, events) = unbounded();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
            runtime.block_on(async {
                let work = async {
                    let config = WebSocketConfig::default().max_frame_size(Some(MESSAGE_LIMIT));
                    let connect = connect_async_with_config(url, Some(config), false);
                    let (socket, _) = tokio::time::timeout(Duration::from_secs(10), connect).await.ok()?.ok()?;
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

    pub async fn page(_: &str, _: Vec<Option<String>>) -> Result<serde_json::Value, String> {
        Err("only_browser".into())
    }

    /// Without its data if the file cannot be read or is too large.
    pub fn read(path: &std::path::Path) -> File {
        let fits = fs::metadata(path).is_ok_and(|info| info.is_file() && info.len() <= Document::LIMIT as u64);
        let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
        (name, fits.then(|| fs::read(path).ok()).flatten())
    }

    pub fn write(path: &std::path::Path, data: &[u8]) -> bool {
        fs::write(path, data).is_ok()
    }

    /// Where the user expects saved files.
    pub fn downloads() -> PathBuf {
        let home = env::home_dir().unwrap_or_default();
        Some(home.join("Downloads")).filter(|folder| folder.is_dir()).unwrap_or(home)
    }

    pub fn pair(hub: &str) -> UnboundedReceiver<Paired> {
        let (send, steps) = unbounded();
        let (hub, name) = (hub.to_owned(), format!("Maisbot, {}", gethostname::gethostname().to_string_lossy()));
        std::thread::spawn(move || {
            let request = PairRequest { kind: AccessKind::App, name, device: None };
            let show = |code: &str, link: &str| {
                drop(send.unbounded_send(Paired::Code { code: code.into(), link: link.into() }));
            };
            let result = maisbot_pair::pair(&hub, &request, show);
            let result = result.map_or_else(|error| Paired::Failed(format!("{error:#}")), |login| Paired::Key(login.key));
            send.unbounded_send(result).ok();
        });
        steps
    }

    pub fn linked_code() -> Option<String> {
        None
    }

    fn path() -> Option<PathBuf> {
        let folder = maisbot_pair::setting("UI_DATA").map(PathBuf::from).or_else(|| maisbot_pair::data_folder().ok())?;
        Some(folder.join("ui.json"))
    }

    pub fn load() -> Settings {
        let text = path().and_then(|path| fs::read_to_string(path).ok());
        let mut settings: Settings = text.and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default();
        if settings.hub.is_empty() {
            settings.hub = "http://localhost:8470".into();
        }
        if settings.language.is_empty() {
            settings.language = env::var("LANG").unwrap_or_default();
        }
        settings
    }

    pub fn save(settings: &Settings) {
        let Some(path) = path() else { return };
        let data = serde_json::to_vec(settings).expect("settings serialize");
        if let Err(error) = maisbot_pair::save_private(&path, &data) {
            eprintln!("settings not saved: {error:#}");
        }
    }
}

#[cfg(target_family = "wasm")]
mod web {
    use std::{cell::RefCell, rc::Rc};

    use futures_util::StreamExt;
    use wasm_bindgen::{JsCast, JsValue, closure::Closure};
    use web_sys::{MessageEvent, WebSocket, window};

    use super::*;

    const KEY: &str = "maisbot";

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

    /// Runs a function of the page, which speaks JSON; see `index.html`.
    pub async fn page(action: &str, values: Vec<Option<String>>) -> Result<serde_json::Value, String> {
        let run = async || {
            let functions = js_sys::Reflect::get(&window().expect("runs in a page"), &"maisbot".into())?;
            let function: js_sys::Function = js_sys::Reflect::get(&functions, &action.into())?.dyn_into()?;
            let values: js_sys::Array = values.into_iter().map(|value| value.map_or(JsValue::NULL, Into::into)).collect();
            let promise: js_sys::Promise = function.apply(&JsValue::NULL, &values)?.dyn_into()?;
            wasm_bindgen_futures::JsFuture::from(promise).await
        };
        let answer = run().await.map_err(|error| error.as_string().unwrap_or_else(|| format!("{error:?}")))?;
        serde_json::from_str(&answer.as_string().unwrap_or_default()).map_err(|error| error.to_string())
    }

    /// The code in the address if a program sent the user here. It is gone after a reload.
    pub fn linked_code() -> Option<String> {
        let location = window()?.location();
        let code = location.hash().ok()?.strip_prefix("#confirm=")?.to_owned();
        location.set_hash("").ok();
        Some(code)
    }

    /// A page sees no files of the computer.
    pub fn read(_: &std::path::Path) -> File {
        Default::default()
    }

    /// Here the page saves files itself.
    pub fn write(_: &std::path::Path, _: &[u8]) -> bool {
        false
    }

    pub fn downloads() -> std::path::PathBuf {
        Default::default()
    }

    pub fn pair(_: &str) -> UnboundedReceiver<Paired> {
        unbounded().1
    }

    pub fn load() -> Settings {
        let window = window().expect("runs in a page");
        let storage = window.local_storage().ok().flatten();
        let stored = storage.and_then(|storage| storage.get_item(KEY).ok().flatten());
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

/// Files that the page has read, with their data in Base64.
pub fn files(answer: &serde_json::Value) -> Vec<File> {
    let file = |file: &serde_json::Value| {
        let data = file["data"].as_str().and_then(|text| BASE64_STANDARD.decode(text).ok());
        (file["name"].as_str().unwrap_or_default().to_owned(), data)
    };
    answer.as_array().into_iter().flatten().map(file).collect()
}

/// Milliseconds since 1970.
pub fn now() -> i64 {
    #[cfg(target_family = "wasm")]
    return js_sys::Date::now() as i64;
    #[cfg(not(target_family = "wasm"))]
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |time| time.as_millis() as i64)
}

/// Whether shortcuts go with the command key.
pub fn is_mac() -> bool {
    #[cfg(target_family = "wasm")]
    return web_sys::window().and_then(|window| window.navigator().platform().ok()).is_some_and(|name| name.starts_with("Mac"));
    #[cfg(not(target_family = "wasm"))]
    cfg!(target_os = "macos")
}

/// Whether the user has asked the system for less motion.
pub fn less_motion() -> bool {
    #[cfg(target_family = "wasm")]
    {
        let query = web_sys::window().and_then(|window| window.match_media("(prefers-reduced-motion: reduce)").ok().flatten());
        query.is_some_and(|query| query.matches())
    }
    #[cfg(target_os = "macos")]
    {
        let ask =
            std::process::Command::new("/usr/bin/defaults").args(["read", "com.apple.universalaccess", "reduceMotion"]).output();
        ask.is_ok_and(|answer| answer.stdout.trim_ascii() == b"1")
    }
    #[cfg(not(any(target_family = "wasm", target_os = "macos")))]
    false
}

/// Shows a message of the system. Nobody waits for it, and not every system can.
pub fn notify(title: String, text: String) {
    #[cfg(target_family = "wasm")]
    wasm_bindgen_futures::spawn_local(async move { drop(page("news", vec![Some(title), Some(text)]).await) });
    #[cfg(not(target_family = "wasm"))]
    std::thread::spawn(move || notify_rust::Notification::new().appname("Maisbot").summary(&title).body(&text).show().is_ok());
}

/// Name of the time zone where the user is.
pub fn zone() -> String {
    #[cfg(target_family = "wasm")]
    let name = {
        let format = js_sys::Intl::DateTimeFormat::new(&js_sys::Array::new(), &js_sys::Object::new());
        js_sys::Reflect::get(&format.resolved_options(), &"timeZone".into()).ok().and_then(|name| name.as_string())
    };
    #[cfg(not(target_family = "wasm"))]
    let name = jiff::tz::TimeZone::system().iana_name().map(Into::into);
    name.unwrap_or_else(|| "UTC".into())
}

/// Day of the week from 1 for Monday, and minutes since midnight, where the user is.
pub fn local(at: i64) -> (u8, u16) {
    #[cfg(target_family = "wasm")]
    {
        let time = js_sys::Date::new(&(at as f64).into());
        // There Sunday is 0.
        ((time.get_day() as u8 + 6) % 7 + 1, (time.get_hours() * 60 + time.get_minutes()) as u16)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let time = jiff::Timestamp::from_millisecond(at).unwrap_or_default().to_zoned_datetime(jiff::tz::TimeZone::system());
        (time.weekday().to_monday_one_offset() as u8, time.hour() as u16 * 60 + time.minute() as u16)
    }
}

/// Month and day where the user is.
pub fn today() -> (u8, u8) {
    #[cfg(target_family = "wasm")]
    {
        let now = js_sys::Date::new_0();
        (now.get_month() as u8 + 1, now.get_date() as u8)
    }
    #[cfg(not(target_family = "wasm"))]
    {
        let now = jiff::ZonedDateTime::now();
        (now.month() as u8, now.day() as u8)
    }
}

#[cfg(not(target_family = "wasm"))]
pub use native::{connect, downloads, linked_code, load, page, pair, read, save, write};
#[cfg(target_family = "wasm")]
pub use web::{connect, downloads, linked_code, load, page, pair, read, save, write};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_sizes_become_normal() {
        let size = |text: &str| serde_json::from_str::<Settings>(text).unwrap().size();
        assert_eq!((size("{}"), size(r#"{"size":130}"#), size(r#"{"size":9000}"#)), (100, 130, 100));
    }

    #[test]
    fn addresses_become_socket_addresses() {
        assert_eq!(socket_url("https://a.b/"), "wss://a.b/client");
        assert_eq!(socket_url("http://a:1"), "ws://a:1/client");
        assert_eq!(socket_url("a:1"), "ws://a:1/client");
    }
}
