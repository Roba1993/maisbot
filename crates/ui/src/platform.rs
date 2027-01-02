//! What differs between app and browser: the WebSocket, stored settings and the system's language.
use base64::{Engine as _, prelude::BASE64_STANDARD};
#[cfg(not(target_os = "macos"))]
use std::{cell::Cell, rc::Rc};

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use gpui_kit::{App, IntoElement, Window};
#[cfg(not(target_os = "macos"))]
use gpui_kit::{Bounds, DispatchPhase, MouseDownEvent, Pixels};
use serde::{Deserialize, Serialize};

use crate::{look::SIZES, text::Language};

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

/// What is wrong with an address of the hub: the key of a text, and the address.
pub type Problem = (String, String);

/// `https://host` and `/client` become `wss://host/client`.
pub fn socket_url(hub: &str, path: &str) -> String {
    let hub = hub.trim().trim_end_matches('/');
    let address = match hub.split_once("://") {
        Some(("https" | "wss", rest)) => format!("wss://{rest}"),
        Some((_, rest)) => format!("ws://{rest}"),
        None => format!("ws://{hub}"),
    };
    format!("{address}{path}")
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

    pub async fn check(hub: String) -> Option<Vec<Problem>> {
        let (send, found) = futures_channel::oneshot::channel();
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().expect("runtime");
            send.send(runtime.block_on(crate::check::run(&hub))).ok();
        });
        found.await.ok()?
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

    pub fn was_in_settings() -> bool {
        false
    }

    fn path() -> Option<PathBuf> {
        let folder = maisbot_pair::setting("UI_DATA").map(PathBuf::from).or_else(|| maisbot_pair::data_folder().ok())?;
        Some(folder.join("ui.json"))
    }

    /// For the web view of the system.
    pub fn page_options(language: Language, links: UnboundedSender<String>) -> maisbot_webview::Options {
        let text = |key| language.get(key).to_string();
        let data = path()
            .and_then(|path| Some(path.parent()?.join("webview")))
            .unwrap_or_else(|| env::temp_dir().join("maisbot-webview"));
        let (from_page, no_more) = (text("page_says"), text("page_no_more"));
        let words = maisbot_webview::Words { from_page, ok: text("ok"), cancel: text("cancel"), no_more };
        maisbot_webview::Options { data, words, open: Box::new(move |url| drop(links.unbounded_send(url))) }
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

    /// Whether both addresses of the hub lead to it. Nothing if that is not known.
    pub async fn check(_: String) -> Option<Vec<Problem>> {
        serde_json::from_value(page("check", Vec::new()).await.ok()?).ok()
    }

    /// The code in the address if a program sent the user here. It is gone after a reload.
    pub fn linked_code() -> Option<String> {
        let location = window()?.location();
        let code = location.hash().ok()?.strip_prefix("#confirm=")?.to_owned();
        location.set_hash("").ok();
        Some(code)
    }

    /// Whether the page had to load again while it checked the addresses in the settings.
    pub fn was_in_settings() -> bool {
        let storage = window().and_then(|window| window.session_storage().ok().flatten());
        let mark = |storage: &web_sys::Storage| storage.get_item("maisbot:check").ok().flatten();
        storage.is_some_and(|storage| mark(&storage).is_some() && storage.remove_item("maisbot:check").is_ok())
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

/// The page of a web server in the VM, inside the window of the app.
#[cfg(target_os = "macos")]
pub struct Page(maisbot_webview::Page);

#[cfg(target_os = "macos")]
impl Page {
    pub fn new(language: Language, links: UnboundedSender<String>, window: &mut Window, cx: &mut App) -> Option<Self> {
        maisbot_webview::Page::new(native::page_options(language, links), window, cx).map(Self)
    }

    pub fn load(&self, url: &str) {
        self.0.load(url);
    }

    /// The system hides the page by itself when it is not drawn.
    pub fn begin(&self, _: &mut Window) {}

    /// Menus lie over the page anyway.
    pub fn element(&self, _: bool) -> impl IntoElement + use<> {
        self.0.view.clone()
    }
}

/// The page lies over everything that the interface draws, so it is moved with its place and hidden when something covers it.
#[cfg(not(target_os = "macos"))]
pub struct Page {
    page: Rc<Floating>,
    drawn: Rc<Cell<bool>>,
}

#[cfg(all(not(target_os = "macos"), not(target_family = "wasm")))]
use maisbot_webview::Page as Floating;

#[cfg(not(target_os = "macos"))]
impl Page {
    pub fn new(language: Language, links: UnboundedSender<String>, window: &mut Window, cx: &mut App) -> Option<Self> {
        #[cfg(target_family = "wasm")]
        let page = {
            // A browser opens such links itself.
            let _ = (language, links, window, cx);
            Floating::new()?
        };
        #[cfg(not(target_family = "wasm"))]
        let page = Floating::new(native::page_options(language, links), window, cx)?;
        Some(Self { page: Rc::new(page), drawn: Default::default() })
    }

    pub fn load(&self, url: &str) {
        self.page.load(url);
    }

    /// Before the interface is drawn: the page goes away if it is not drawn with it.
    pub fn begin(&self, window: &mut Window) {
        self.drawn.set(false);
        let (page, drawn) = (self.page.clone(), self.drawn.clone());
        window.on_next_frame(move |window, _| {
            if !drawn.get() {
                page.place(None, window.scale_factor());
            }
        });
    }

    pub fn element(&self, covered: bool) -> impl IntoElement + use<> {
        use gpui_kit::Styled as _;
        let (page, drawn) = (self.page.clone(), self.drawn.clone());
        let place = move |bounds: Bounds<Pixels>, window: &mut Window, _: &mut App| {
            drawn.set(true);
            page.place((!covered).then_some(bounds), window.scale_factor());
        };
        let page = self.page.clone();
        // Clicks into the page do not come here, so every click that does is meant for the interface.
        let leave = move |_, (), window: &mut Window, _: &mut App| {
            window.on_mouse_event(move |_: &MouseDownEvent, phase, _, _| {
                if phase == DispatchPhase::Capture {
                    page.leave();
                }
            });
        };
        gpui_kit::canvas(place, leave).size_full()
    }
}

/// A frame of the page.
#[cfg(target_family = "wasm")]
struct Floating(web_sys::HtmlIFrameElement);

#[cfg(target_family = "wasm")]
impl Floating {
    fn new() -> Option<Self> {
        use wasm_bindgen::JsCast as _;
        let document = web_sys::window()?.document()?;
        let frame: web_sys::HtmlIFrameElement = document.create_element("iframe").ok()?.dyn_into().ok()?;
        // It comes from another origin than the interface. It may do what pages do, but not lead away from Maisbot.
        let may = "allow-downloads allow-forms allow-modals allow-popups allow-popups-to-escape-sandbox allow-same-origin \
                   allow-scripts";
        frame.set_attribute("sandbox", may).ok()?;
        frame.style().set_css_text("position:fixed;border:0;background:#fff;display:none");
        document.body()?.append_child(&frame).ok()?;
        Some(Self(frame))
    }

    fn load(&self, url: &str) {
        self.0.set_src(url);
    }

    fn place(&self, bounds: Option<Bounds<Pixels>>, _: f32) {
        let style = self.0.style();
        if let Some(Bounds { origin: at, size }) = bounds {
            for (name, value) in [("left", at.x), ("top", at.y), ("width", size.width), ("height", size.height)] {
                style.set_property(name, &format!("{}px", f32::from(value))).ok();
            }
        }
        style.set_property("display", if bounds.is_some() { "block" } else { "none" }).ok();
    }

    /// The browser does this by itself.
    fn leave(&self) {}
}
#[cfg(target_family = "wasm")]
impl Drop for Floating {
    fn drop(&mut self) {
        self.0.remove();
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

/// Whether the system shows messages of the app. macOS asks the user the first time.
pub async fn allow_news() -> bool {
    #[cfg(target_os = "macos")]
    {
        use objc2_user_notifications::{UNAuthorizationOptions, UNUserNotificationCenter};

        // Outside of an app folder macOS would end the program.
        if objc2_foundation::NSBundle::mainBundle().bundleIdentifier().is_none() {
            return false;
        }
        let (send, answer) = futures_channel::oneshot::channel();
        let send = std::sync::Mutex::new(Some(send));
        // The system can take its time.
        std::thread::spawn(move || {
            let done = block2::RcBlock::new(move |allowed: objc2::runtime::Bool, _| {
                if let Some(send) = send.lock().unwrap().take() {
                    send.send(allowed.as_bool()).ok();
                }
            });
            UNUserNotificationCenter::currentNotificationCenter().requestAuthorizationWithOptions_completionHandler(
                UNAuthorizationOptions::Alert | UNAuthorizationOptions::Sound,
                &done,
            );
        });
        answer.await.unwrap_or(false)
    }
    #[cfg(not(target_os = "macos"))]
    true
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
pub use native::{check, connect, downloads, linked_code, load, page, pair, read, save, was_in_settings, write};
#[cfg(target_family = "wasm")]
pub use web::{check, connect, downloads, linked_code, load, page, pair, read, save, was_in_settings, write};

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
        assert_eq!(socket_url("https://a.b/", "/client"), "wss://a.b/client");
        assert_eq!(socket_url("http://a:1", "/client"), "ws://a:1/client");
        assert_eq!(socket_url("a:1", "/client"), "ws://a:1/client");
    }
}
