//! What an AI missed in a session while others worked there, or before it started a new chat.
use maisbot_protocol::Entry;

use crate::{connectors::cut, documents::READ};

/// About 10,000 tokens, so it also fits into small models. The newest messages matter most.
const LIMIT: usize = 40_000;
const MESSAGE_LIMIT: usize = 8_000;
const DETAIL_LIMIT: usize = 200;

/// The message for the AI, with what it missed in front.
pub fn with_missed(missed: Vec<Entry>, prompt: &str) -> String {
    let mut name = String::new();
    let mut lines = Vec::new();
    for entry in missed {
        lines.push(match entry {
            Entry::User { ai, text, pictures, documents, .. } => {
                name = ai;
                let mut with = if pictures.is_empty() { String::new() } else { format!(" (with {} pictures)", pictures.len()) };
                if !documents.is_empty() {
                    let names: Vec<_> = documents.iter().map(|document| document.name.as_str()).collect();
                    with.push_str(&format!(" (attached: {}; {READ} shows them)", names.join(", ")));
                }
                format!("User to {name}{with}:\n{}", cut(&text, MESSAGE_LIMIT))
            }
            Entry::Text { text } => format!("{name}:\n{}", cut(&text, MESSAGE_LIMIT)),
            Entry::Tool { name: tool, detail, .. } => format!("{name} used {tool}: {}", cut(&detail, DETAIL_LIMIT)),
            Entry::Question { text, options, .. } => {
                let options = if options.is_empty() { String::new() } else { format!("\nOptions: {}", options.join("; ")) };
                format!("{name} asked the user:\n{}{options}", cut(&text, MESSAGE_LIMIT))
            }
            Entry::Failed { .. } | Entry::Stopped | Entry::Interrupted => format!("({name} did not finish this)"),
            _ => continue,
        });
    }
    if lines.is_empty() {
        return prompt.into();
    }
    let mut size = 0;
    let fitting = lines.iter().rev().take_while(|line| {
        size += line.chars().count();
        size <= LIMIT
    });
    let first = lines.len() - fitting.count();
    let left_out = if first > 0 { format!("[{first} older entries are left out]\n\n") } else { String::new() };
    format!(
        "This session went on without you. Here is what you missed, only so that you know it: do not answer it or carry it \
         out again. The new message of the user follows after it.\n\n<missed>\n{left_out}{}\n</missed>\n\n{prompt}",
        lines[first..].join("\n\n")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: impl Into<String>) -> Entry {
        Entry::Text { text: text.into() }
    }

    #[test]
    fn nothing_missed_changes_nothing() {
        assert_eq!(with_missed(Vec::new(), "hi"), "hi");
        assert_eq!(with_missed(vec![Entry::Note { text: "x".into() }], "hi"), "hi");
    }

    #[test]
    fn tells_who_said_what() {
        let user = Entry::User {
            ai: "Claude".into(),
            text: "what is 2+2?".into(),
            pictures: Vec::new(),
            documents: Vec::new(),
            by: None,
        };
        let tool = Entry::Tool { name: "Bash".into(), detail: "ls".into(), id: String::new(), more: String::new() };
        let all = with_missed(vec![user, tool, text("4"), Entry::Stopped], "and 3+3?");
        let expected =
            "User to Claude:\nwhat is 2+2?\n\nClaude used Bash: ls\n\nClaude:\n4\n\n(Claude did not finish this)\n</missed>";
        assert!(all.contains(expected) && all.ends_with("\n\nand 3+3?"), "{all}");
    }

    #[test]
    fn keeps_the_newest_of_a_long_history() {
        let long = (0..20).map(|number| text(format!("start{number} {}", "ü".repeat(9_000)))).collect();
        let all = with_missed(long, "go on");
        assert!(all.chars().count() < LIMIT + 1_000);
        assert!(all.contains("start19 ") && !all.contains("start0 ") && all.contains("[16 older entries are left out]"), "{all}");
    }
}
