//! The tools of every agent for the files and the shell of the session's VM.
use std::{path::PathBuf, time::Duration};

use crate::exec::{Output, run};
use anyhow::{Context, Result, bail};
use base64::{Engine, prelude::BASE64_STANDARD};
use maisbot_api::picture;
use maisbot_protocol::{ExecSpec, REPO_DIR};
use serde_json::{Value, json};

/// Programs of Maisbot in every VM.
const COMMANDS: [&str; 3] = ["browser", "maisbot", "screen"];

const SHOWN: usize = 30_000;
const MAX_FILE: usize = 20 * 1024 * 1024;

/// Replaces the file only after all bytes arrived, and keeps its permissions.
const WRITE: &str = r#"set -e
new=$(mktemp)
trap 'rm -f -- "$new"' EXIT
cat > "$new"
[ "$(wc -c < "$new")" -eq "$2" ] || { echo "the file did not arrive completely" >&2; exit 1; }
mkdir -p -- "$(dirname -- "$1")"
cat -- "$new" > "$1""#;

const RUN: &str = include_str!("run.py");

pub struct Vm {
    pub socket: PathBuf,
    pub token: String,
}

impl Vm {
    async fn run(&self, spec: ExecSpec, stdin: &[u8], limit: usize) -> Result<Output> {
        run(&self.socket, &self.token, spec, stdin, limit).await
    }

    async fn read_file(&self, path: &str) -> Result<Vec<u8>> {
        let out = self.run(ExecSpec::new(["cat", "--", path]), b"", MAX_FILE).await?;
        if out.code != 0 {
            bail!("{}", out.stderr.text().trim());
        }
        out.stdout.whole().context("the file is too large; use Bash to read parts of it")
    }

    async fn write_file(&self, path: &str, data: &[u8]) -> Result<()> {
        let size = data.len().to_string();
        let out = self.run(ExecSpec::sh(WRITE, [path, &size]), data, SHOWN).await?;
        if out.code != 0 {
            bail!("{}", out.stderr.text().trim());
        }
        Ok(())
    }
}

fn text<'a>(args: &'a Value, name: &str) -> Result<&'a str> {
    args[name].as_str().with_context(|| format!("{name} is missing"))
}

fn number(args: &Value, name: &str, default: u64) -> u64 {
    // Models sometimes send numbers as text.
    args[name].as_u64().or_else(|| args[name].as_str()?.parse().ok()).unwrap_or(default)
}

fn numbered(content: &str, offset: usize, limit: usize) -> String {
    let start = offset.max(1);
    let lines = content.lines().enumerate().skip(start - 1).take(limit);
    let mut shown = String::new();
    for (index, line) in lines {
        if shown.len() + line.len() > SHOWN {
            shown.push_str(&format!("[cut before line {}; continue with offset]\n", index + 1));
            break;
        }
        shown.push_str(&format!("{:6}\t{line}\n", index + 1));
    }
    if shown.is_empty() { "(nothing to show)".into() } else { shown }
}

fn replace(content: &str, old: &str, new: &str, all: bool) -> Result<(String, usize)> {
    let count = if old.is_empty() { 0 } else { content.matches(old).count() };
    match count {
        0 => bail!("old_string was not found in the file"),
        1 => {}
        _ if all => {}
        _ => bail!("old_string occurs {count} times; add context or set replace_all"),
    }
    Ok((content.replace(old, new), count))
}

/// Runs a tool. The answer are content blocks as MCP defines them.
pub async fn call(vm: &Vm, name: &str, args: &Value) -> Result<Value> {
    let text = |text: String| json!([{"type": "text", "text": text}]);
    if name == "Read" {
        let path = self::text(args, "file_path")?;
        let data = vm.read_file(path).await?;
        if picture::kind(&data).is_some() {
            // Large ones take a moment.
            let (kind, data) = tokio::task::spawn_blocking(move || picture::fit(data)).await??;
            return Ok(json!([{"type": "image", "mimeType": kind, "data": BASE64_STANDARD.encode(data)}]));
        }
        let content = String::from_utf8_lossy(&data);
        return Ok(text(numbered(&content, number(args, "offset", 1) as usize, number(args, "limit", 2000) as usize)));
    }
    write_or_run(vm, name, args).await.map(text)
}

async fn write_or_run(vm: &Vm, name: &str, args: &Value) -> Result<String> {
    match name {
        "Bash" => {
            let seconds = number(args, "timeout_seconds", 120).clamp(1, 600);
            let limit = seconds.to_string();
            let spec = ExecSpec::new(["python3", "-c", RUN, "timeout", "-k", "5", &limit, "bash", "-c", text(args, "command")?]);
            let out = tokio::time::timeout(Duration::from_secs(seconds + 20), vm.run(spec, b"", SHOWN))
                .await
                .context("the machine did not answer in time")??;
            let mut shown = out.stdout.text() + &out.stderr.text();
            match out.code {
                0 => {}
                124 | 137 => shown.push_str(&format!("\n[stopped after {seconds} s]")),
                code => shown.push_str(&format!("\n[exit code {code}]")),
            }
            Ok(if shown.is_empty() { "(no output)".into() } else { shown })
        }
        "Write" => {
            let path = text(args, "file_path")?;
            vm.write_file(path, text(args, "content")?.as_bytes()).await?;
            Ok(format!("Wrote {path}"))
        }
        "Edit" => {
            let path = text(args, "file_path")?;
            let content = String::from_utf8(vm.read_file(path).await?).context("the file is not UTF-8 text; use Bash")?;
            let all = args["replace_all"].as_bool().unwrap_or(false);
            let (content, count) = replace(&content, text(args, "old_string")?, text(args, "new_string")?, all)?;
            vm.write_file(path, content.as_bytes()).await?;
            Ok(format!("Edited {path} ({count} replaced)"))
        }
        _ => bail!("unknown tool"),
    }
}

fn tool(name: &str, description: &str, required: &[&str], properties: Value) -> Value {
    json!({"name": name, "description": description, "inputSchema":
        {"type": "object", "properties": properties, "required": required, "additionalProperties": false}})
}

/// Whether it is a tool for the VM.
pub fn is_known(name: &str) -> bool {
    matches!(name, "Bash" | "Read" | "Write" | "Edit")
}

/// The command that a model meant when it called a program of the VM like a tool. Small models do that often.
pub fn as_command(name: &str, input: &Value) -> Option<Value> {
    if !COMMANDS.contains(&name) {
        return None;
    }
    let words =
        input["command"].as_str().or_else(|| input.as_object()?.values().find_map(Value::as_str)).unwrap_or("help").trim();
    let command = if words.split_whitespace().next() == Some(name) { words.into() } else { format!("{name} {words}") };
    Some(json!({"command": command}))
}

pub fn tools() -> Vec<Value> {
    let (s, i, b) = (json!({"type": "string"}), json!({"type": "integer"}), json!({"type": "boolean"}));
    let bash = format!(
        "Run a bash command in the project machine. Starts in {REPO_DIR}; each call is a new shell. \
         Programs in the background (with &) keep running after the call. \
         Use it for tests, git, and searching with rg."
    );
    vec![
        tool("Bash", &bash, &["command"], json!({"command": s, "timeout_seconds": i})),
        tool(
            "Read",
            "Read a file with line numbers. offset is the first line, counted from 1. Shows you pictures (PNG, JPEG, WebP, GIF).",
            &["file_path"],
            json!({"file_path": s, "offset": i, "limit": i}),
        ),
        tool(
            "Write",
            "Create or overwrite a file with the given content.",
            &["file_path", "content"],
            json!({"file_path": s, "content": s}),
        ),
        tool(
            "Edit",
            "Replace an exact string in a file. old_string must be unique unless replace_all is true. \
            Do not include the line numbers that Read shows.",
            &["file_path", "old_string", "new_string"],
            json!({"file_path": s, "old_string": s, "new_string": s, "replace_all": b}),
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn programs_called_like_tools_become_commands() {
        let command = |input| as_command("screen", &input).unwrap()["command"].as_str().unwrap().to_owned();
        assert_eq!(command(json!({"command": "click 1 2"})), "screen click 1 2");
        assert_eq!(command(json!({"command": "screen stop"})), "screen stop");
        assert_eq!(command(json!({"action": "windows"})), "screen windows");
        assert_eq!(command(json!({})), "screen help");
        assert!(as_command("publish", &json!({})).is_none());
    }

    #[test]
    fn edits_must_be_unique() {
        assert_eq!(replace("a b", "a", "c", false).unwrap(), ("c b".into(), 1));
        assert_eq!(replace("a a", "a", "c", true).unwrap(), ("c c".into(), 2));
        assert!(replace("a a", "a", "c", false).is_err());
        assert!(replace("a", "x", "c", true).is_err());
        assert!(replace("a", "", "c", true).is_err());
    }

    #[test]
    fn reading_can_continue_after_a_cut() {
        assert_eq!(numbered("a\nb\nc", 2, 1), "     2\tb\n");
        let long = "x".repeat(20_000);
        let shown = numbered(&format!("{long}\n{long}\nend"), 1, 2000);
        assert!(shown.ends_with("[cut before line 2; continue with offset]\n"));
    }
}
