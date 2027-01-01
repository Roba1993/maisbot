//! Live views into a session's VM: its screen and a console. Everything that comes from the VM is
//! untrusted; it is only passed on as pictures, text and terminal output.
use std::{collections::VecDeque, sync::Arc};

use anyhow::{Context, Result, bail};
use axum::extract::ws::Message;
use base64::{Engine, engine::general_purpose::STANDARD as BASE64};
use maisbot_protocol::{CONSOLE, ConsoleInput, ExecInput, ExecOutput, ExecSpec, FRAME, ScreenInput, ServerMessage};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::{
    Hub,
    client::text,
    runner_link::{Exec, Input, Link},
};

/// One message of the screen, mainly a picture.
const MAX_LINE: usize = 16 * 1024 * 1024;
/// Console output that waits for a slow client; older output is dropped.
const MAX_BACKLOG: usize = 512 * 1024;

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
                bail!("the screen sent too much at once");
            }
            match self.exec.next().await {
                ExecOutput::Stdout(data) => self.buffer.extend_from_slice(&data),
                ExecOutput::Stderr(data) => {
                    self.errors.push_str(&String::from_utf8_lossy(&data[..data.len().min(500)]));
                    self.errors.truncate(self.errors.floor_char_boundary(2000));
                }
                ExecOutput::Exit(_) if self.errors.is_empty() => bail!("the screen was closed"),
                ExecOutput::Exit(_) => bail!("{}", self.errors.trim()),
                ExecOutput::Failed(error) => bail!(error),
            }
        }
    }
}

/// The message for `screen pipe` that carries out an input.
fn command(input: ScreenInput) -> Value {
    match input {
        ScreenInput::Run { command } => json!(["run", command]),
        ScreenInput::Stop => json!(["stop"]),
        ScreenInput::Move { x, y } => json!(["move", x.max(0), y.max(0)]),
        ScreenInput::Button { x, y, down, right } => json!(["button", x.max(0), y.max(0), down, right]),
        ScreenInput::Wheel { x, y, dx, dy } => json!(["wheel", x.max(0), y.max(0), dx, dy]),
        ScreenInput::Key { key, modifiers } => json!(["key", key, modifiers]),
        ScreenInput::Text { text } => json!(["text", text]),
    }
}

/// Runs until the client closes the view or the screen goes away.
pub async fn view(hub: Arc<Hub>, session: String, mut inputs: mpsc::Receiver<ScreenInput>, client: Client) {
    if let Err(error) = screen(&hub, &session, &mut inputs, &client).await {
        client.send(text(&ServerMessage::ScreenClosed { reason: format!("{error:#}") })).await.ok();
    }
}

async fn screen(hub: &Hub, session: &str, inputs: &mut mpsc::Receiver<ScreenInput>, client: &Client) -> Result<()> {
    let link = hub.machine_now(session).await?;
    let exec = link.open(session, ExecSpec::new(["screen", "pipe"])).await?;
    let to = exec.input();
    let mut lines = Lines { exec, buffer: Vec::new(), errors: String::new() };
    loop {
        let line = tokio::select! {
            line = lines.next() => line?,
            input = inputs.recv() => {
                let Some(input) = input else { return Ok(()) };
                write(&to, &command(input)).await?;
                continue;
            }
        };
        let message: Value = serde_json::from_slice(&line).context("unreadable answer of the screen")?;
        if let Some(command) = message["command"].as_str() {
            client.send(text(&ServerMessage::Program { command: command.chars().take(2000).collect() })).await?;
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

pub async fn console(
    hub: Arc<Hub>,
    session: String,
    number: u8,
    size: (u16, u16),
    mut inputs: mpsc::Receiver<ConsoleInput>,
    client: Client,
) {
    let shell = async {
        let link = hub.machine_now(&session).await?;
        // What people do in the console counts like the work of an agent.
        tokio::select! {
            result = shell(&link, &session, number, size, &mut inputs, &client) => result,
            () = hub.follow_files(&link, &session) => Ok(()),
        }
    };
    let reason = match shell.await {
        Ok(()) => String::new(),
        Err(error) => format!("{error:#}"),
    };
    client.send(text(&ServerMessage::ConsoleClosed { number, reason })).await.ok();
}

async fn shell(
    link: &Arc<Link>,
    session: &str,
    number: u8,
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
                    client.send(output_message(number, &mut backlog)).await?;
                    return Ok(());
                }
                ExecOutput::Failed(error) => bail!(error),
            },
            place = client.reserve(), if !backlog.is_empty() => place?.send(output_message(number, &mut backlog)),
            input = inputs.recv() => match input {
                None => return Ok(()),
                Some(ConsoleInput::Text(text)) => write(&to, &json!({"input": BASE64.encode(text)})).await?,
                Some(ConsoleInput::Size { columns, rows }) => write(&to, &size(columns, rows)).await?,
            }
        }
    }
}

fn output_message(number: u8, backlog: &mut VecDeque<u8>) -> Message {
    let mut data = vec![CONSOLE, number];
    data.extend(backlog.drain(..));
    Message::Binary(data.into())
}
