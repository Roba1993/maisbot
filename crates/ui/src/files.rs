//! All files of a session as a tree, to read.
use std::{cmp::Ordering, collections::HashSet, rc::Rc};

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};

use crate::{
    app::Maisbot,
    changes::fenced,
    look::scaled,
    text::Language,
    tree::{Row, Sign},
};

const WIDTH: f32 = 260.;
const INDENT: f32 = 14.;

/// A line of the tree that is not hidden in a closed folder.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    path: String,
    depth: usize,
    /// Whether it is open, if it is a folder.
    folder: Option<bool>,
}

#[derive(Default)]
pub struct Files {
    /// In the order of the tree.
    paths: Vec<String>,
    unfolded: HashSet<String>,
    lines: Rc<Vec<Line>>,
    /// The open file; without a text it cannot be shown.
    open: Option<(String, Option<Entity<TextViewState>>)>,
}

/// Folders come before files, both by name.
fn order(a: &str, b: &str) -> Ordering {
    let (mut left, mut right) = (a.split('/').peekable(), b.split('/').peekable());
    loop {
        let (Some(one), Some(two)) = (left.next(), right.next()) else { return a.cmp(b) };
        if one != two || left.peek().is_some() != right.peek().is_some() {
            let folders = right.peek().is_some().cmp(&left.peek().is_some());
            return folders.then_with(|| one.to_lowercase().cmp(&two.to_lowercase())).then_with(|| one.cmp(two));
        }
    }
}

fn lines(paths: &[String], unfolded: &HashSet<String>) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut last = "";
    for path in paths {
        let mut shown = true;
        let ends = path.match_indices('/').map(|(end, _)| end);
        for (depth, end) in ends.enumerate() {
            let folder = &path[..end];
            let open = unfolded.contains(folder);
            // The files of a folder follow each other.
            let known = last.strip_prefix(folder).is_some_and(|rest| rest.starts_with('/'));
            if shown && !known {
                lines.push(Line { path: folder.into(), depth, folder: Some(open) });
            }
            shown &= open;
        }
        if shown {
            lines.push(Line { path: path.clone(), depth: path.matches('/').count(), folder: None });
        }
        last = path;
    }
    lines
}

impl Files {
    pub fn set_paths(&mut self, mut paths: Vec<String>) {
        paths.sort_by(|a, b| order(a, b));
        self.paths = paths;
        self.arrange();
    }

    fn arrange(&mut self) {
        self.lines = Rc::new(lines(&self.paths, &self.unfolded));
    }

    fn fold(&mut self, folder: &str) {
        if !self.unfolded.remove(folder) {
            self.unfolded.insert(folder.into());
        }
        self.arrange();
    }

    pub fn path(&self) -> Option<&str> {
        self.open.as_ref().map(|(path, _)| path.as_str())
    }

    pub fn close(&mut self) {
        self.open = None;
    }

    pub fn show(&mut self, path: String, text: Option<String>, cx: &mut Context<Maisbot>) {
        let language = path.rsplit_once('.').map_or("", |(_, end)| end);
        let state = text.map(|text| cx.new(|cx| TextViewState::markdown(&fenced(language, text.trim_end()), cx)));
        self.open = Some((path, state));
    }

    /// The tree beside the open file. In a narrow window they take turns.
    pub fn render(&self, language: Language, narrow: bool, cx: &mut Context<Maisbot>) -> AnyElement {
        let hint = |text: SharedString| {
            let text = div().text_color(cx.theme().muted_foreground).child(text);
            v_flex().size_full().items_center().justify_center().child(text)
        };
        if self.lines.is_empty() && self.open.is_none() {
            return hint(language.get("no_files")).into_any_element();
        }
        if narrow {
            return if self.open.is_some() { self.render_file(language, true, cx) } else { self.render_tree(cx) };
        }
        let empty = self.open.is_none().then(|| hint(language.get("pick_file")).into_any_element());
        let file = empty.unwrap_or_else(|| self.render_file(language, false, cx));
        let tree = div().w(scaled(WIDTH)).h_full().flex_none().border_r_1().border_color(cx.theme().border);
        h_flex()
            .size_full()
            .items_start()
            .child(tree.child(self.render_tree(cx)))
            .child(div().flex_1().min_w_0().h_full().child(file))
            .into_any_element()
    }

    fn render_file(&self, language: Language, back: bool, cx: &mut Context<Maisbot>) -> AnyElement {
        let Some((path, text)) = &self.open else { return div().into_any_element() };
        let back = back.then(|| {
            Button::new("files-back").small().ghost().label("‹").on_click(cx.listener(|this, _, _, cx| {
                this.files.close();
                cx.notify();
            }))
        });
        let title = h_flex().w_full().px_3().py_1().gap_2().border_b_1().border_color(cx.theme().border).children(back);
        let title = title.child(div().flex_1().min_w_0().truncate().text_sm().child(path.clone()));
        let body = div().id("file").flex_1().min_h_0().w_full().p_2().overflow_y_scroll();
        let body = match text {
            Some(text) => body.child(TextView::new(text).selectable(true)),
            None => body.child(language.get("no_text")),
        };
        v_flex().size_full().child(title).child(body).into_any_element()
    }

    fn render_tree(&self, cx: &mut Context<Maisbot>) -> AnyElement {
        let (lines, maisbot, open) = (self.lines.clone(), cx.entity().downgrade(), self.path().map(str::to_owned));
        uniform_list("files", lines.len(), move |range, _, cx| {
            let row = |ix: usize| {
                let (line, maisbot) = (lines[ix].clone(), maisbot.clone());
                let icon = match line.folder {
                    Some(true) => IconName::FolderOpen,
                    Some(false) => IconName::Folder,
                    None => IconName::File,
                };
                let name = line.path.rsplit('/').next().unwrap_or_default().to_owned();
                let selected = line.folder.is_none() && open.as_ref() == Some(&line.path);
                let look = Row { selected, ..Row::new(Sign::Icon(icon), name, 8. + INDENT * line.depth as f32) };
                let button = Button::new(("file", ix)).on_click(move |_, _, cx| {
                    _ = maisbot.update(cx, |this, cx| {
                        match line.folder {
                            Some(_) => this.files.fold(&line.path),
                            None => this.open_file(line.path.clone(), cx),
                        }
                        cx.notify();
                    });
                });
                look.render(button, cx)
            };
            range.map(row).collect()
        })
        .size_full()
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    // Not everything: GPUI has its own `test`.
    use super::Files;

    #[test]
    fn files_become_a_tree() {
        let mut files = Files::default();
        files.set_paths(["b.txt", "src/ui/app.rs", "A.md", "src-old/x", "src/main.rs", "src/ui/Bar.rs"].map(Into::into).into());
        let shown = |files: &Files| {
            let line = |line: &super::Line| format!("{}{}", " ".repeat(line.depth), line.path);
            files.lines.iter().map(line).collect::<Vec<_>>()
        };
        assert_eq!(shown(&files), ["src", "src-old", "A.md", "b.txt"]);
        files.fold("src/ui");
        assert_eq!(shown(&files).len(), 4);
        files.fold("src");
        let all = ["src", " src/ui", "  src/ui/app.rs", "  src/ui/Bar.rs", " src/main.rs", "src-old", "A.md", "b.txt"];
        assert_eq!(shown(&files), all);
        files.fold("src");
        assert_eq!(shown(&files).len(), 4);
    }
}
