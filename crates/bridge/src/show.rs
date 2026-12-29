//! How the use of a tool looks in the history, the same for all agents.
use maisbot_protocol::AgentEvent;
use serde_json::Value;

/// Characters of an input or output that the history keeps.
const KEPT: usize = 6_000;

/// First line, at most 160 characters.
pub fn short(text: &str) -> String {
    let mut lines = text.lines();
    let mut line: String = lines.next().unwrap_or_default().chars().take(160).collect();
    if line.len() < text.trim_end().len() {
        line.push('…');
    }
    line
}

/// Keeps the start and the end, because errors usually stand at the end.
pub fn middle_cut(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.into();
    }
    let (head, tail) = (limit / 3, limit - limit / 3);
    let start: String = text.chars().take(head).collect();
    let end: String = text.chars().skip(count - tail).collect();
    format!("{start}\n[… {} characters …]\n{end}", count - limit)
}

fn marked(text: &str, sign: char) -> impl Iterator<Item = String> {
    text.lines().map(move |line| format!("{sign}{line}"))
}

/// What a tool is about to do: in one line, and whole.
pub fn tool(id: &str, name: &str, input: &Value) -> AgentEvent {
    let name = name.trim_start_matches("mcp__vm__").trim_start_matches("mcp__hub__");
    let text = |key: &str| input[key].as_str();
    let main = ["command", "file_path", "query", "url"].into_iter().find_map(text);
    let all = if input.as_object().is_some_and(|input| !input.is_empty()) { input.to_string() } else { String::new() };
    let more = match name {
        "Edit" => {
            let lines =
                marked(text("old_string").unwrap_or_default(), '-').chain(marked(text("new_string").unwrap_or_default(), '+'));
            lines.collect::<Vec<_>>().join("\n")
        }
        "Write" => marked(text("content").unwrap_or_default(), '+').collect::<Vec<_>>().join("\n"),
        _ => {
            let whole = main.unwrap_or(&all);
            // One line says it all already.
            if short(whole) == whole { String::new() } else { whole.to_owned() }
        }
    };
    let detail = short(main.unwrap_or(&all));
    AgentEvent::Tool { id: id.into(), name: name.into(), detail, more: kept(&more) }
}

/// A text at the length that the history keeps.
pub fn kept(text: &str) -> String {
    middle_cut(text, KEPT)
}

pub fn output(id: &str, text: &str, failed: bool) -> AgentEvent {
    AgentEvent::Output { id: id.into(), text: kept(text.trim_end()), failed }
}

/// The text in content blocks as MCP defines them.
pub fn text_of(content: &Value) -> String {
    if let Some(text) = content.as_str() {
        return text.into();
    }
    let blocks = content.as_array().map(Vec::as_slice).unwrap_or_default();
    let parts = blocks.iter().map(|block| match block["type"].as_str() {
        Some("image") => "[picture]",
        _ => block["text"].as_str().unwrap_or_default(),
    });
    parts.collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn edits_look_like_a_change() {
        let edit = json!({"file_path": "a.rs", "old_string": "a\nb", "new_string": "c"});
        let AgentEvent::Tool { name, detail, more, .. } = tool("1", "mcp__vm__Edit", &edit) else { panic!() };
        assert_eq!((name.as_str(), detail.as_str(), more.as_str()), ("Edit", "a.rs", "-a\n-b\n+c"));
        let AgentEvent::Tool { detail, more, .. } = tool("1", "Bash", &json!({"command": "a\nb"})) else { panic!() };
        assert_eq!((detail.as_str(), more.as_str()), ("a…", "a\nb"));
        let AgentEvent::Tool { detail, more, .. } = tool("1", "Bash", &json!({"command": "ls"})) else { panic!() };
        assert_eq!((detail.as_str(), more.as_str()), ("ls", ""));
    }

    #[test]
    fn long_texts_lose_their_middle() {
        assert_eq!(middle_cut("abcdef", 6), "abcdef");
        assert_eq!(middle_cut("abcdefghi", 6), "ab\n[… 3 characters …]\nfghi");
    }
}
