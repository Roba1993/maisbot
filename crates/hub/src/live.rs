//! Live views into a session's VM: its browsers, its screen and a console. Everything that comes from the VM is
//! untrusted; it is only passed on as pictures, text and terminal output.
use std::{collections::VecDeque, sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};
use axum::extract::ws::Message;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use maisbot_protocol::{
    BROWSERS, BrowserInput, CONSOLE, ConsoleInput, ExecInput, ExecOutput, ExecSpec, FRAME, Live, ServerMessage,
};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::Instant};

use crate::{
    Hub,
    client::text,
    runner_link::{Exec, Input, Link},
};

/// One message of the browser, mainly a picture.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// Console output that waits for a slow client; older output is dropped.
const MAX_BACKLOG: usize = 512 * 1024;
const MAX_SIDE: u32 = 4096;
/// A window that is being resized changes many times.
const QUIET: Duration = Duration::from_millis(250);

type Client = mpsc::Sender<Message>;

async fn write(input: &Input, message: &Value) -> Result<()> {
    let line = format!("{message}\n").into_bytes();
    for part in line.chunks(maisbot_protocol::CHUNK) {
        input.send(ExecInput::Data(serde_bytes::ByteBuf::from(part))).await?;
    }
    Ok(())
}

/// The output of a command, line by line.
struct Lines {
    exec: Exec,
    buffer: Vec<u8>,
    errors: String,
}

impl Lines {
    async fn next(&mut self) -> Result<Vec<u8>> {
        let mut searched = 0;
        loop {
            if let Some(end) = self.buffer[searched..].iter().position(|b| *b == b'\n') {
                let rest = self.buffer.split_off(searched + end + 1);
                return Ok(std::mem::replace(&mut self.buffer, rest));
            }
            searched = self.buffer.len();
            if searched > MAX_LINE {
                bail!("the browser sent too much at once");
            }
            match self.exec.next().await {
                ExecOutput::Stdout(data) => self.buffer.extend_from_slice(&data),
                ExecOutput::Stderr(data) => {
                    self.errors.push_str(&String::from_utf8_lossy(&data[..data.len().min(500)]));
                    self.errors.truncate(self.errors.floor_char_boundary(2000));
                }
                ExecOutput::Exit(_) if self.errors.is_empty() => bail!("the browser was closed"),
                ExecOutput::Exit(_) => bail!("{}", self.errors.trim()),
                ExecOutput::Failed(error) => bail!(error),
            }
        }
    }
}

/// The messages for the browser that carry out an input.
fn commands(input: BrowserInput) -> Vec<(&'static str, Value)> {
    let mouse = |kind: &str, x: i32, y: i32, button: &str, clicks: u32| {
        let buttons = u32::from(button == "left" && kind != "mouseReleased");
        json!({"type": kind, "x": x, "y": y, "button": button, "buttons": buttons, "clickCount": clicks})
    };
    let script = |code: &str| vec![("Runtime.evaluate", json!({"expression": code, "userGesture": true}))];
    match input {
        BrowserInput::Open { url } => {
            let url = url.trim();
            let known = ["http://", "https://", "about:", "data:"].iter().any(|start| url.starts_with(start));
            let url = if known { url.to_owned() } else { format!("http://{url}") };
            vec![("Page.navigate", json!({"url": url}))]
        }
        BrowserInput::Back => script("history.back()"),
        BrowserInput::Forward => script("history.forward()"),
        BrowserInput::Reload => vec![("Page.reload", json!({}))],
        BrowserInput::Move { x, y, pressed } => {
            vec![("Input.dispatchMouseEvent", mouse("mouseMoved", x, y, if pressed { "left" } else { "none" }, 0))]
        }
        BrowserInput::Button { x, y, down, clicks, right } => {
            let kind = if down { "mousePressed" } else { "mouseReleased" };
            vec![("Input.dispatchMouseEvent", mouse(kind, x, y, if right { "right" } else { "left" }, clicks.clamp(1, 3)))]
        }
        BrowserInput::Wheel { x, y, dx, dy } => {
            vec![("Input.dispatchMouseEvent", json!({"type": "mouseWheel", "x": x, "y": y, "deltaX": dx, "deltaY": dy}))]
        }
        BrowserInput::Key { key, code, modifiers } => {
            let mut down =
                json!({"type": "keyDown", "key": key, "code": key, "windowsVirtualKeyCode": code, "modifiers": modifiers});
            if key == "Enter" {
                down["text"] = "\r".into();
            }
            let up = json!({"type": "keyUp", "key": key, "code": key, "windowsVirtualKeyCode": code, "modifiers": modifiers});
            vec![("Input.dispatchKeyEvent", down), ("Input.dispatchKeyEvent", up)]
        }
        BrowserInput::Text { text } => vec![("Input.insertText", json!({"text": text}))],
        BrowserInput::Size { .. } | BrowserInput::Stop => Vec::new(),
    }
}

/// The message for `screen pipe` that carries out an input.
fn screen_command(input: BrowserInput) -> Option<Value> {
    Some(match input {
        BrowserInput::Open { url } => json!(["run", url]),
        BrowserInput::Stop => json!(["stop"]),
        BrowserInput::Move { x, y, .. } => json!(["move", x.max(0), y.max(0)]),
        BrowserInput::Button { x, y, down, right, .. } => json!(["button", x.max(0), y.max(0), down, right]),
        BrowserInput::Wheel { x, y, dx, dy } => json!(["wheel", x.max(0), y.max(0), dx, dy]),
        BrowserInput::Key { key, modifiers, .. } if key.chars().all(|c| c.is_ascii_alphanumeric()) => {
            json!(["key", key, modifiers])
        }
        BrowserInput::Text { text } => json!(["text", text]),
        _ => return None,
    })
}

/// Runs until the client closes the view or what it shows goes away.
pub async fn view(
    hub: Arc<Hub>,
    session: String,
    live: Live,
    (width, height): (u32, u32),
    mut inputs: mpsc::Receiver<BrowserInput>,
    client: Client,
) {
    let result = match live {
        Live::Browser(number) => browser(&hub, &session, number, (width, height), &mut inputs, &client).await,
        Live::Screen => screen(&hub, &session, &mut inputs, &client).await,
    };
    let error = match result {
        Ok(()) => return,
        Err(error) => format!("{error:#}"),
    };
    client.send(text(&ServerMessage::BrowserClosed { reason: error })).await.ok();
}

async fn screen(hub: &Hub, session: &str, inputs: &mut mpsc::Receiver<BrowserInput>, client: &Client) -> Result<()> {
    let link = hub.machine_now(session).await?;
    let exec = link.open(session, ExecSpec::new(["screen", "pipe"])).await?;
    let to = exec.input();
    let mut lines = Lines { exec, buffer: Vec::new(), errors: String::new() };
    loop {
        let line = tokio::select! {
            line = lines.next() => line?,
            input = inputs.recv() => {
                let Some(input) = input else { return Ok(()) };
                if let Some(message) = screen_command(input) {
                    write(&to, &message).await?;
                }
                continue;
            }
        };
        let message: Value = serde_json::from_slice(&line).context("unreadable answer of the screen")?;
        if let Some(command) = message["command"].as_str() {
            client.send(text(&ServerMessage::Page { url: command.chars().take(2000).collect() })).await?;
        } else if let Some(picture) = message["picture"].as_str() {
            let mut frame = vec![FRAME];
            BASE64.decode_vec(picture, &mut frame).context("unreadable picture")?;
            client.send(Message::Binary(frame.into())).await?;
            // The next picture comes after this, so a slow client gets fewer instead of late ones.
            write(&to, &json!(["next"])).await?;
        } else if let Some(problem) = message["problem"].as_str() {
            bail!("{}", problem.chars().take(3000).collect::<String>());
        }
    }
}

async fn browser(
    hub: &Hub,
    session: &str,
    number: u8,
    size: (u32, u32),
    inputs: &mut mpsc::Receiver<BrowserInput>,
    client: &Client,
) -> Result<()> {
    let link = hub.machine_now(session).await?;
    let exec = link.open(session, ExecSpec::new(["browser", &number.clamp(1, BROWSERS).to_string(), "pipe"])).await?;
    let to = exec.input();
    let mut lines = Lines { exec, buffer: Vec::new(), errors: String::new() };
    // Only answers that are needed have a known number.
    const WINDOW: u64 = 1;
    const ADDRESS: u64 = 2;
    let mut next = 100;
    let mut call = async |method: &str, params: Value| {
        next += 1;
        write(&to, &json!({"id": next, "method": method, "params": params})).await
    };
    let mut window = None;
    let mut wanted = Some(size);
    write(&to, &json!({"id": WINDOW, "method": "Browser.getWindowForTarget", "params": {}})).await?;
    write(&to, &json!({"id": ADDRESS, "method": "Runtime.evaluate", "params": {"expression": "location.href"}})).await?;
    call("Page.enable", json!({})).await?;
    let start = json!({"format": "jpeg", "quality": 70, "maxWidth": MAX_SIDE, "maxHeight": MAX_SIDE});
    call("Page.startScreencast", start.clone()).await?;
    let mut fresh = None;
    loop {
        if let (Some(window), Some((width, height))) = (&window, wanted) {
            let (width, height) = (width.clamp(200, MAX_SIDE), height.clamp(200, MAX_SIDE));
            call("Browser.setContentsSize", json!({"windowId": window, "width": width, "height": height})).await?;
            wanted = None;
        }
        // `next` keeps what it has read when it is dropped here.
        let line = tokio::select! {
            line = lines.next() => line?,
            () = tokio::time::sleep_until(fresh.unwrap_or_else(Instant::now)), if fresh.is_some() => {
                fresh = None;
                call("Page.stopScreencast", json!({})).await?;
                call("Page.startScreencast", start.clone()).await?;
                continue;
            }
            input = inputs.recv() => {
                match input {
                    None => return Ok(()),
                    Some(BrowserInput::Size { width, height }) => wanted = Some((width, height)),
                    Some(input) => for (method, params) in commands(input) {
                        call(method, params).await?;
                    }
                }
                continue;
            }
        };
        let mut message: Value = serde_json::from_slice(&line).context("unreadable answer of the browser")?;
        match (message["id"].as_u64(), message["method"].as_str()) {
            (Some(WINDOW), _) => window = message["result"]["windowId"].as_i64(),
            (Some(ADDRESS), _) => {
                if let Some(url) = message["result"]["result"]["value"].as_str() {
                    client.send(text(&ServerMessage::Page { url: url.chars().take(2000).collect() })).await?;
                }
            }
            (_, Some("Page.screencastFrame")) => {
                let params = message["params"].take();
                let mut frame = vec![FRAME];
                BASE64.decode_vec(params["data"].as_str().unwrap_or_default(), &mut frame).context("unreadable picture")?;
                client.send(Message::Binary(frame.into())).await?;
                // The next picture comes after this, so a slow client gets fewer instead of late ones.
                call("Page.screencastFrameAck", json!({"sessionId": params["sessionId"]})).await?;
            }
            // Perhaps somebody else who looks at the page has changed its size. A page on which nothing moves would not send a
            // picture of that.
            (_, Some("Page.frameResized")) => fresh = Some(Instant::now() + QUIET),
            (_, Some("Page.frameNavigated")) if message["params"]["frame"]["parentId"].is_null() => {
                // Not the name of an error page; the address that failed is of more use.
                if let Some(url) = message["params"]["frame"]["url"].as_str().filter(|url| !url.starts_with("chrome-error:")) {
                    client.send(text(&ServerMessage::Page { url: url.chars().take(2000).collect() })).await?;
                }
            }
            _ => {}
        }
    }
}

pub async fn console(hub: Arc<Hub>, session: String, size: (u16, u16), mut inputs: mpsc::Receiver<ConsoleInput>, client: Client) {
    let shell = async {
        let link = hub.machine_now(&session).await?;
        // What people do in the console counts like the work of an agent.
        tokio::select! {
            result = shell(&link, &session, size, &mut inputs, &client) => result,
            () = hub.follow_files(&link, &session) => Ok(()),
        }
    };
    let reason = match shell.await {
        Ok(()) => String::new(),
        Err(error) => format!("{error:#}"),
    };
    client.send(text(&ServerMessage::ConsoleClosed { reason })).await.ok();
}

async fn shell(
    link: &Arc<Link>,
    session: &str,
    (columns, rows): (u16, u16),
    inputs: &mut mpsc::Receiver<ConsoleInput>,
    client: &Client,
) -> Result<()> {
    let size = |columns: u16, rows: u16| json!({"size": [columns.clamp(10, 500), rows.clamp(2, 300)]});
    let mut exec = link.open(session, ExecSpec::sh("exec maisbot-console", [""; 0])).await?;
    let to = exec.input();
    write(&to, &size(columns, rows)).await?;
    let mut backlog = VecDeque::new();
    loop {
        tokio::select! {
            output = exec.next() => match output {
                ExecOutput::Stdout(data) | ExecOutput::Stderr(data) => {
                    backlog.extend(data.iter());
                    let extra = backlog.len().saturating_sub(MAX_BACKLOG);
                    backlog.drain(..extra);
                }
                ExecOutput::Exit(_) => {
                    client.send(output_message(&mut backlog)).await?;
                    return Ok(());
                }
                ExecOutput::Failed(error) => bail!(error),
            },
            place = client.reserve(), if !backlog.is_empty() => place?.send(output_message(&mut backlog)),
            input = inputs.recv() => match input {
                None => return Ok(()),
                Some(ConsoleInput::Text(text)) => write(&to, &json!({"input": BASE64.encode(text)})).await?,
                Some(ConsoleInput::Size { columns, rows }) => write(&to, &size(columns, rows)).await?,
            }
        }
    }
}

fn output_message(backlog: &mut VecDeque<u8>) -> Message {
    let mut data = vec![CONSOLE];
    data.extend(backlog.drain(..));
    Message::Binary(data.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_get_a_scheme_and_no_other_kind_opens() {
        let url = |url: &str| commands(BrowserInput::Open { url: url.into() })[0].1["url"].as_str().unwrap().to_owned();
        assert_eq!(url(" localhost:3000 "), "http://localhost:3000");
        assert_eq!(url("https://a.b"), "https://a.b");
        assert_eq!(url("javascript:alert(1)"), "http://javascript:alert(1)");
    }
}
