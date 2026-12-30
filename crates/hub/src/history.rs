//! What an AI missed in a session while others worked there, or before it started a new chat.
use maisbot_protocol::{Earlier, Entry};

use crate::{ais::SUMMARY, connectors::cut, documents::READ};

/// Characters that an AI is told at most, about 10,000 tokens. The newest messages matter most.
pub const LIMIT: usize = 40_000;
const MESSAGE_LIMIT: usize = 8_000;
const DETAIL_LIMIT: usize = 200;
/// Characters of older messages that an own model sums up before it answers.
const OLDER_LIMIT: usize = 300_000;

/// The message for the AI with what it missed in front, in at most `limit` characters. What is older is told by the last
/// summary; `sums_up` says that the AI can carry that on itself, and then it also gets what the summary does not have.
pub fn with_missed(missed: Vec<Entry>, prompt: &str, limit: usize, sums_up: bool) -> (String, Option<Earlier>) {
    let mut name = String::new();
    // With little room, the newest message must not fill all of it.
    let most = MESSAGE_LIMIT.min(limit / 3);
    let mut lines = Vec::new();
    // Its text, and how many lines came before it.
    let mut summary = None;
    for entry in missed {
        lines.push(match entry {
            Entry::User { by: Some(by), .. } if by == SUMMARY => continue,
            Entry::Summary { text, .. } => {
                summary = Some((text, lines.len()));
                continue;
            }
            Entry::User { ai, text, pictures, documents, .. } => {
                name = ai;
                let mut with = if pictures.is_empty() { String::new() } else { format!(" (with {} pictures)", pictures.len()) };
                if !documents.is_empty() {
                    let names: Vec<_> = documents.iter().map(|document| document.name.as_str()).collect();
                    with.push_str(&format!(" (attached: {}; {READ} shows them)", names.join(", ")));
                }
                format!("User to {name}{with}:\n{}", cut(&text, most))
            }
            Entry::Text { text } => format!("{name}:\n{}", cut(&text, most)),
            Entry::Tool { name: tool, detail, .. } => format!("{name} used {tool}: {}", cut(&detail, DETAIL_LIMIT)),
            Entry::Question { text, options, .. } => {
                let options = if options.is_empty() { String::new() } else { format!("\nOptions: {}", options.join("; ")) };
                format!("{name} asked the user:\n{}{options}", cut(&text, most))
            }
            Entry::Failed { .. } | Entry::Stopped | Entry::Interrupted => format!("({name} did not finish this)"),
            _ => continue,
        });
    }
    if lines.is_empty() {
        return (prompt.into(), None);
    }
    let mut size = 0;
    let fitting = lines.iter().rev().take_while(|line| {
        size += line.chars().count();
        size <= limit
    });
    let first = lines.len() - fitting.count();
    // The summary may be older than what still has room.
    let (summary, told) = summary.filter(|_| first > 0).map_or((None, 0), |(text, told)| (Some(text), told.min(first)));
    let news = lines.split_off(first);
    let mut older = lines.split_off(told);
    let mut earlier = None;
    let mut start = String::new();
    if sums_up && !older.is_empty() {
        let mut size = 0;
        let fitting = older.iter().rev().take_while(|line| {
            size += line.chars().count();
            size <= OLDER_LIMIT
        });
        older.drain(..older.len() - fitting.count());
        earlier = Some(Earlier { summary, lines: older });
    } else {
        if let Some(summary) = summary {
            start = format!("[Summary of what came first]\n{summary}\n\n[What came after it]\n\n");
        }
        if !older.is_empty() {
            start.push_str(&format!("[{} older entries are left out]\n\n", older.len()));
        }
    }
    let prompt = format!(
        "This session went on without you. Here is what you missed, only so that you know it: do not answer it or carry it \
         out again. The new message of the user follows after it.\n\n<missed>\n{start}{}\n</missed>\n\n{prompt}",
        news.join("\n\n")
    );
    (prompt, earlier)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(text: impl Into<String>) -> Entry {
        Entry::Text { text: text.into() }
    }

    #[test]
    fn nothing_missed_changes_nothing() {
        assert_eq!(with_missed(Vec::new(), "hi", LIMIT, true), ("hi".into(), None));
        assert_eq!(with_missed(vec![Entry::Note { text: "x".into() }], "hi", LIMIT, true), ("hi".into(), None));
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
        let (all, _) = with_missed(vec![user, tool, text("4"), Entry::Stopped], "and 3+3?", LIMIT, true);
        let expected =
            "User to Claude:\nwhat is 2+2?\n\nClaude used Bash: ls\n\nClaude:\n4\n\n(Claude did not finish this)\n</missed>";
        assert!(all.contains(expected) && all.ends_with("\n\nand 3+3?"), "{all}");
    }

    #[test]
    fn keeps_the_newest_of_a_long_history() {
        let long = (0..20).map(|number| text(format!("start{number} {}", "ü".repeat(9_000)))).collect();
        let (all, earlier) = with_missed(long, "go on", LIMIT, false);
        assert_eq!(earlier, None);
        assert!(all.chars().count() < LIMIT + 1_000);
        assert!(all.contains("start19 ") && !all.contains("start0 ") && all.contains("[16 older entries are left out]"), "{all}");
    }

    #[test]
    fn a_summary_tells_what_has_no_room() {
        let mut chat: Vec<_> = ["a0", "a1", "a2", "b0", "b1", "b2"].map(text).into();
        chat.insert(3, Entry::Summary { text: "SUM".into(), before: 0, after: 0 });
        // Every line has 4 characters.
        let told = |limit, sums_up| with_missed(chat.clone(), "go on", limit, sums_up);
        let (all, earlier) = told(9, false);
        assert!(all.contains("SUM") && all.contains("[1 older entries are left out]") && !all.contains("b0"), "{all}");
        assert_eq!(earlier, None);
        let (all, earlier) = told(9, true);
        assert!(!all.contains("SUM") && !all.contains("b0") && all.contains("b1"), "{all}");
        assert_eq!(earlier, Some(Earlier { summary: Some("SUM".into()), lines: vec![":\nb0".into()] }));
        // All that is left out is in the summary.
        let (all, earlier) = told(13, true);
        assert!(all.contains("SUM") && all.contains("b0") && !all.contains("a2") && earlier.is_none(), "{all}");
        // Nothing is left out, so nobody needs it.
        assert!(!told(LIMIT, true).0.contains("SUM"));
    }
}
