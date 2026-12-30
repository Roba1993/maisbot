//! An open connection to the hub, for the console and the browser of a VM and for calls that wait long.
use std::{
    io::{Read, Write, stdout},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use crossterm::terminal;
use futures_util::{SinkExt, StreamExt};
use maisbot_pair::socket_url;
use maisbot_protocol::{
    API_VERSION, BrowserInput, CONSOLE, Call, ClientMessage, ConsoleInput, FRAME, Live as What, Login, Reply, ServerMessage,
    special_key,
};
use tokio::{
    net::TcpStream,
    sync::mpsc,
    time::{interval, timeout},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

use crate::hub::Hub;

/// The hub pings, so a longer silence means that the connection is dead.
const SILENCE: Duration = Duration::from_secs(60);
/// Ctrl+] leaves the console, as in telnet.
const LEAVE: u8 = 0x1d;
/// The page counts as finished once its picture stays the same for this long.
const STILL: Duration = Duration::from_millis(1500);
/// Some pages never stand still.
const MOVING: Duration = Duration::from_secs(8);
/// A VM may have to start first.
const START: Duration = Duration::from_secs(120);

struct Live {
    socket: WebSocketStream<MaybeTlsStream<TcpStream>>,
    id: u64,
}

#[expect(clippy::large_enum_variant, reason = "each one is used at once")]
enum Event {
    Message(ServerMessage),
    Binary(Vec<u8>),
}

impl Live {
    async fn open(hub: &Hub) -> Result<Self> {
        let (mut socket, _) = connect_async(socket_url(&hub.url, "/client")).await.context("the hub does not answer")?;
        let login = Login { version: API_VERSION, key: hub.key.clone() };
        socket.send(Message::Text(serde_json::to_string(&login)?.into())).await?;
        Ok(Self { socket, id: 0 })
    }

    async fn send(&mut self, call: Call) -> Result<u64> {
        self.id += 1;
        let message = ClientMessage { id: self.id, call };
        self.socket.send(Message::Text(serde_json::to_string(&message)?.into())).await?;
        Ok(self.id)
    }

    /// The next message. Loses nothing when it is dropped.
    async fn next(&mut self) -> Result<Event> {
        loop {
            let message =
                timeout(SILENCE, self.socket.next()).await.ok().flatten().context("the connection to the hub is gone")??;
            match message {
                Message::Text(text) => match serde_json::from_str(&text).context("unreadable message of the hub")? {
                    ServerMessage::Refused(reason) => bail!("hub: {reason}"),
                    ServerMessage::Answer { result: Err(reason), .. } => bail!("hub: {reason}"),
                    message => return Ok(Event::Message(message)),
                },
                Message::Binary(data) => return Ok(Event::Binary(data.into())),
                Message::Close(_) => bail!("the hub closed the connection"),
                _ => {}
            }
        }
    }
}

fn run<T>(work: impl Future<Output = Result<T>>) -> Result<T> {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
    let result = runtime.block_on(work);
    // A thread may still wait for the keyboard.
    runtime.shutdown_background();
    result
}

/// For calls that may take longer than proxies let a request wait.
pub fn call(hub: &Hub, call: Call) -> Result<Reply> {
    run(async {
        let mut live = Live::open(hub).await?;
        let wanted = live.send(call).await?;
        loop {
            if let Event::Message(ServerMessage::Answer { id, result: Ok(reply) }) = live.next().await?
                && id == wanted
            {
                return Ok(reply);
            }
        }
    })
}

/// Gives the terminal back as it was, also after an error.
struct Raw;

impl Raw {
    fn new() -> Result<Self> {
        terminal::enable_raw_mode().context("the console needs a terminal; for single commands use: maisbot exec")?;
        Ok(Self)
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        terminal::disable_raw_mode().ok();
    }
}

/// Cuts complete text off the front. Bytes that are no text at all are replaced.
fn take_text(buffer: &mut Vec<u8>) -> String {
    let end = match std::str::from_utf8(buffer) {
        Err(error) if error.error_len().is_none() => error.valid_up_to(),
        _ => buffer.len(),
    };
    let rest = buffer.split_off(end);
    String::from_utf8_lossy(&std::mem::replace(buffer, rest)).into_owned()
}

/// A shell in the VM, with this terminal as its screen.
pub fn console(hub: &Hub, session: String) -> Result<()> {
    let raw = Raw::new()?;
    let (keys, mut typed) = mpsc::channel::<Vec<u8>>(16);
    std::thread::spawn(move || {
        let mut buffer = [0; 4096];
        while let Ok(count @ 1..) = std::io::stdin().read(&mut buffer) {
            if keys.blocking_send(buffer[..count].to_vec()).is_err() {
                return;
            }
        }
    });
    let reason = run(async {
        let mut live = Live::open(hub).await?;
        let mut size = terminal::size().unwrap_or((80, 24));
        print!("Ctrl+] leaves the console\r\n");
        stdout().flush()?;
        live.send(Call::OpenConsole { session, columns: size.0, rows: size.1 }).await?;
        let mut look = interval(Duration::from_millis(300));
        let mut buffer = Vec::new();
        loop {
            tokio::select! {
                event = live.next() => match event? {
                    Event::Binary(data) if data.first() == Some(&CONSOLE) => {
                        let mut out = stdout().lock();
                        out.write_all(&data[1..])?;
                        out.flush()?;
                    }
                    Event::Message(ServerMessage::ConsoleClosed { reason }) => return Ok(reason),
                    _ => {}
                },
                data = typed.recv() => {
                    let Some(data) = data else { return Ok(String::new()) };
                    let leave = data.iter().position(|byte| *byte == LEAVE);
                    buffer.extend_from_slice(&data[..leave.unwrap_or(data.len())]);
                    let text = take_text(&mut buffer);
                    if !text.is_empty() {
                        live.send(Call::Console(ConsoleInput::Text(text))).await?;
                    }
                    if leave.is_some() {
                        return Ok(String::new());
                    }
                }
                _ = look.tick() => {
                    let now = terminal::size().unwrap_or(size);
                    if now != size {
                        size = now;
                        live.send(Call::Console(ConsoleInput::Size { columns: size.0, rows: size.1 })).await?;
                    }
                }
            }
        }
    });
    drop(raw);
    println!();
    match reason? {
        reason if reason.is_empty() => Ok(()),
        reason => bail!(reason),
    }
}

pub struct Steps {
    /// Inputs that belong together go out at once.
    inputs: Vec<Vec<BrowserInput>>,
    picture: Option<String>,
}

const STEPS: &str = "open <address or command>, back, forward, reload, stop, click <x> <y>, type <text>, key <name>, scroll <pixels>, picture <file>";

/// Reads steps such as `open example.com click 10 20 picture page.jpg`.
pub fn steps(words: &[String]) -> Result<Steps> {
    let mut steps = Steps { inputs: Vec::new(), picture: None };
    let mut words = words.iter();
    while let Some(word) = words.next() {
        let mut value = || words.next().with_context(|| format!("a value is missing after {word}"));
        let number = |text: &String| text.parse::<i32>().with_context(|| format!("{text} is not a number"));
        let input = match word.as_str() {
            "open" => BrowserInput::Open { url: value()?.clone() },
            "back" => BrowserInput::Back,
            "forward" => BrowserInput::Forward,
            "reload" => BrowserInput::Reload,
            "stop" => BrowserInput::Stop,
            "click" => {
                let (x, y) = (number(value()?)?, number(value()?)?);
                let button = |down| BrowserInput::Button { x, y, down, clicks: 1, right: false };
                steps.inputs.push(vec![BrowserInput::Move { x, y, pressed: false }, button(true), button(false)]);
                continue;
            }
            "type" => BrowserInput::Text { text: value()?.clone() },
            "key" => {
                let name = value()?;
                let (key, code) = special_key(&name.to_lowercase()).with_context(|| format!("there is no key {name}"))?;
                BrowserInput::Key { key: key.into(), code, modifiers: 0 }
            }
            "scroll" => BrowserInput::Wheel { x: WIDTH as i32 / 2, y: HEIGHT as i32 / 2, dx: 0, dy: number(value()?)? },
            "picture" => {
                steps.picture = Some(value()?.clone());
                continue;
            }
            _ => bail!("unknown step {word}; possible are: {STEPS}"),
        };
        steps.inputs.push(vec![input]);
    }
    Ok(steps)
}

/// The size of the page, in which positions are given.
const WIDTH: u32 = 1280;
const HEIGHT: u32 = 800;

/// Uses the browser or the screen of the VM and tells which page or program it shows in the end.
pub fn view(hub: &Hub, session: String, what: What, steps: Steps) -> Result<()> {
    let (mut address, mut picture) = (String::new(), Vec::new());
    let Steps { inputs, picture: file } = steps;
    run(async {
        let mut live = Live::open(hub).await?;
        live.send(Call::OpenBrowser { session, live: what, width: WIDTH, height: HEIGHT }).await?;
        // The first picture shows that the browser is there. Each step then gets the time that its page needs.
        let mut steps = inputs.into_iter();
        let mut limit = Instant::now() + START;
        let mut still = START;
        loop {
            match timeout(still.min(limit.saturating_duration_since(Instant::now())), live.next()).await {
                Ok(event) => match event? {
                    Event::Binary(data) if data.first() == Some(&FRAME) => {
                        picture = data;
                        if still == START {
                            (still, limit) = (STILL, Instant::now() + MOVING);
                        }
                    }
                    Event::Message(ServerMessage::Page { url }) => address = url,
                    Event::Message(ServerMessage::BrowserClosed { reason }) => bail!(reason),
                    _ => {}
                },
                // Without a program the screen is empty, but it takes a command.
                Err(_) if picture.is_empty() && (what != What::Screen || steps.len() == 0) => {
                    bail!(if what == What::Screen { "nothing is on the screen" } else { "the browser does not answer" })
                }
                Err(_) => match steps.next() {
                    Some(step) => {
                        for input in step {
                            live.send(Call::Browser(input)).await?;
                        }
                        limit = Instant::now() + MOVING;
                    }
                    None => return Ok(()),
                },
            }
        }
    })?;
    if let Some(file) = file {
        std::fs::write(&file, &picture[1..]).with_context(|| format!("cannot write {file}"))?;
    }
    println!("{}", crate::words::plain(&address));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn letters_are_not_cut_in_half() {
        let mut buffer = "aä".as_bytes()[..2].to_vec();
        assert_eq!(take_text(&mut buffer), "a");
        buffer.push("ä".as_bytes()[1]);
        assert_eq!(take_text(&mut buffer), "ä");
        let mut buffer = vec![b'a', 0xff, b'b'];
        assert_eq!((take_text(&mut buffer).as_str(), buffer.len()), ("a\u{fffd}b", 0));
    }

    #[test]
    fn steps_of_the_browser_are_read() {
        let read = |text: &str| steps(&text.split(' ').map(Into::into).collect::<Vec<_>>());
        let good = read("open a.b click 10 20 key Enter scroll -300 picture x.jpg").unwrap();
        assert_eq!((good.inputs.len(), good.picture.as_deref()), (4, Some("x.jpg")));
        assert_eq!(good.inputs[0], [BrowserInput::Open { url: "a.b".into() }]);
        for bad in ["open", "click 1", "click a b", "key x", "dance"] {
            assert!(read(bad).is_err(), "{bad}");
        }
    }
}
