//! Removes Markdown from an answer.

use super::patterns::{group, regex, replace};

regex!(CODE_BLOCK, r"```[\s\S]*?(```|\z)");
regex!(IMAGE, r"!\[[^\]]*\]\([^)]*\)");
regex!(LINK, r"\[([^\]]*)\]\([^)]*\)");
// The heading, the line below it and the rows.
regex!(TABLE, r"(?m)^(.*\|.*)\n[ \t]*\|?[ \t]*:?-+:?[ \t]*(?:\|[ \t]*:?-+:?[ \t]*)*\|?[ \t]*((?:\n.*\|.*)*)");
regex!(TABLE_RULE, r"(?m)^\s*\|?[\s:|\-]+\|?\s*$");
regex!(LINE_MARK, r"(?m)^\s*(#{1,6}|>|[-*+]|[0-9]+\.)\s+");
regex!(MARKS, r"(\*\*|__|~~|`)");
regex!(EMPHASIS, r"(\A|\s)[*_](\S[^*_]*)[*_]");
regex!(LINE_END, r"([^.!?:,;\s])\s*\n+");
regex!(SPACES, r"\s+");
regex!(UNDERSCORE, r"(?<=[\p{L}0-9])_+(?=[\p{L}0-9])");

/// The cells of a table row.
fn cells(row: &str) -> impl Iterator<Item = &str> {
    let row = row.trim();
    let row = row.strip_prefix('|').unwrap_or(row);
    row.strip_suffix('|').unwrap_or(row).split('|').map(str::trim)
}

/// Writes a table as sentences: its headings, then "Task: System tasks, Records 3." for each row.
fn sentences(heading: &str, rows: &str) -> String {
    let headings: Vec<_> = cells(heading).collect();
    let mut text = headings.join(", ");
    for row in rows.lines().filter(|row| !row.trim().is_empty()) {
        let mut said = 0;
        text.push_str(".\n");
        for (i, cell) in cells(row).enumerate() {
            if !cell.contains(char::is_alphanumeric) {
                continue;
            }
            text.push_str(["", ": ", ", "][said.min(2)]);
            said += 1;
            // A number alone says nothing.
            let bare = !cell.contains(char::is_alphabetic);
            if let Some(heading) = headings.get(i).filter(|_| bare) {
                text.push_str(heading);
                text.push(' ');
            }
            text.push_str(cell.trim_end_matches(['.', ',', ':', ';']));
        }
    }
    text.push_str(".\n");
    text
}

/// The plain text of a Markdown answer. Code blocks are not read aloud and disappear.
pub fn plain(markdown: &str) -> String {
    let t = replace(markdown, &CODE_BLOCK, |_| " ".into());
    let t = replace(&t, &IMAGE, |_| " ".into());
    let t = replace(&t, &LINK, |m| group(m, 1).into());
    let t = replace(&t, &TABLE, |m| sentences(group(m, 1), group(m, 2)));
    let t = replace(&t, &TABLE_RULE, |_| String::new());
    let t = replace(&t, &LINE_MARK, |_| String::new());
    let t = t.replace('|', ", ");
    let t = replace(&t, &MARKS, |_| String::new());
    let t = replace(&t, &EMPHASIS, |m| format!("{}{}", group(m, 1), group(m, 2)));
    // access_rights
    let t = replace(&t, &UNDERSCORE, |_| " ".into());
    let t = replace(&t, &LINE_END, |m| format!("{}. ", group(m, 1)));
    replace(&t, &SPACES, |_| " ".into()).trim().to_owned()
}
