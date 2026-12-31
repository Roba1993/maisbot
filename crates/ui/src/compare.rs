//! What differs between two texts, line by line.
use std::{collections::HashMap, ops::Range};

use maisbot_api::{ChangedFile, FileChange};
use similar::{Algorithm, DiffOp, capture_diff_slices};

/// A place where the texts differ, in lines of the old and of the new one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub old: Range<usize>,
    pub new: Range<usize>,
}

impl Hunk {
    pub fn change(&self) -> FileChange {
        if self.old.is_empty() {
            FileChange::Added
        } else if self.new.is_empty() {
            FileChange::Removed
        } else {
            FileChange::Changed
        }
    }

    /// Whether a click beside this line means it. Where lines are gone, the mark stands between two others.
    pub fn is_at(&self, line: usize) -> bool {
        self.new.contains(&line) || (self.new.is_empty() && (self.new.start == line || self.new.start == line + 1))
    }
}

pub fn hunks(old: &str, new: &str) -> Vec<Hunk> {
    let (old, new): (Vec<_>, Vec<_>) = (old.split_inclusive('\n').collect(), new.split_inclusive('\n').collect());
    let mut hunks: Vec<Hunk> = Vec::new();
    for op in capture_diff_slices(Algorithm::Myers, &old, &new) {
        if matches!(op, DiffOp::Equal { .. }) {
            continue;
        }
        let (old, new) = (op.old_range(), op.new_range());
        // Neighbours are one change for the reader.
        match hunks.last_mut().filter(|last| last.old.end == old.start && last.new.end == new.start) {
            Some(last) => (last.old.end, last.new.end) = (old.end, new.end),
            None => hunks.push(Hunk { old, new }),
        }
    }
    hunks
}

/// The bytes of these lines.
pub fn bytes(text: &str, lines: &Range<usize>) -> Range<usize> {
    let mut starts = std::iter::once(0).chain(text.match_indices('\n').map(|(at, _)| at + 1));
    let start = starts.nth(lines.start).unwrap_or(text.len());
    if lines.is_empty() {
        return start..start;
    }
    start..starts.nth(lines.len() - 1).unwrap_or(text.len())
}

/// The smallest edit that makes one text of the other, so that the cursor and the place on the screen stay.
pub fn edit<'a>(old: &str, new: &'a str) -> (Range<usize>, &'a str) {
    let same = |pairs: &mut dyn Iterator<Item = (char, char)>| -> usize {
        pairs.take_while(|(a, b)| a == b).map(|(a, _)| a.len_utf8()).sum()
    };
    let start = same(&mut old.chars().zip(new.chars()));
    let end = same(&mut old[start..].chars().rev().zip(new[start..].chars().rev()));
    (start..old.len() - end, &new[start..new.len() - end])
}

/// The changes by path. Folders have one too: that of their files, if it is the same for all of them.
pub fn marks(files: &[ChangedFile]) -> HashMap<String, FileChange> {
    let mut marks: HashMap<String, FileChange> = HashMap::new();
    for file in files {
        let ends = file.path.match_indices('/').map(|(end, _)| &file.path[..end]);
        for name in ends {
            let mark = marks.entry(name.into()).or_insert(file.change);
            if *mark != file.change {
                *mark = FileChange::Changed;
            }
        }
        marks.insert(file.path.clone(), file.change);
    }
    marks
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn changed_lines_are_found_and_can_be_taken_back() {
        let old = "a\nb\nc\nd\ne\n";
        let new = "a\nB\nc\ne\nf";
        let found = hunks(old, new);
        let kinds: Vec<_> = found.iter().map(|hunk| (hunk.change(), hunk.new.clone())).collect();
        assert_eq!(kinds, [(FileChange::Changed, 1..2), (FileChange::Removed, 3..3), (FileChange::Added, 4..5)]);
        assert!(found[1].is_at(2) && found[1].is_at(3) && !found[1].is_at(4));
        let mut text = new.to_owned();
        for hunk in found.iter().rev() {
            text.replace_range(bytes(&text, &hunk.new), &old[bytes(old, &hunk.old)]);
        }
        assert_eq!(text, old);
        assert_eq!(hunks("", "x\ny\n"), [Hunk { old: 0..0, new: 0..2 }]);
        assert!(hunks("", "").is_empty());
    }

    #[test]
    fn lines_have_their_bytes() {
        assert_eq!((bytes("ä\nb\n", &(0..1)), bytes("ä\nb\n", &(1..2)), bytes("ä\nb", &(1..9))), (0..3, 3..5, 3..4));
        assert_eq!((bytes("a\nb\n", &(2..2)), bytes("", &(0..1)), bytes("a\nb", &(1..1))), (4..4, 0..0, 2..2));
    }

    #[test]
    fn an_edit_is_as_small_as_possible() {
        for (old, new, wanted) in [
            ("abc", "axc", (1..2, "x")),
            ("aa", "aaa", (2..2, "a")),
            ("ä", "ö", (0..2, "ö")),
            ("ab", "", (0..2, "")),
            ("a", "a", (1..1, "")),
        ] {
            assert_eq!(edit(old, new), wanted, "{old} {new}");
        }
    }

    #[test]
    fn folders_take_the_color_of_their_files() {
        let file = |path: &str, change| ChangedFile { path: path.into(), change };
        let marks = marks(&[file("a/b/x", FileChange::Added), file("a/c/y", FileChange::Removed), file("z", FileChange::Added)]);
        let expected =
            [("a", FileChange::Changed), ("a/b", FileChange::Added), ("a/c", FileChange::Removed), ("z", FileChange::Added)];
        for (path, change) in expected {
            assert_eq!(marks.get(path), Some(&change), "{path}");
        }
    }
}
