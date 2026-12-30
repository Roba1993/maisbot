//! The changes of a session with comments on lines.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    diff::{Diff, DiffAnnotation, DiffFile, DiffFileStatus, DiffLinePosition, DiffLineRange, DiffMode, DiffState},
    h_flex,
    input::{Textarea, TextareaState},
    v_flex,
};
use gpui_kit::{prelude::*, *};

use crate::{
    app::Maisbot,
    chat::changed_lines,
    look::{CODE, scaled},
    text::Language,
};

/// Beyond this size colors would block the interface, because the browser computes them in the same thread.
const COLORS_UP_TO: usize = 300_000;

/// Which states are compared: from the start and up to now unless a number is given.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Range {
    pub from: Option<i64>,
    pub to: Option<i64>,
}

impl Range {
    /// One step of the start: the start of the session, then its states.
    fn step_from(self, forward: bool, last: i64) -> Self {
        let end = self.to.unwrap_or(last + 1);
        let at = self.from.unwrap_or(0) + if forward { 1 } else { -1 };
        let at = at.clamp(0, (end - 1).max(0));
        Self { from: (at > 0).then_some(at), ..self }
    }

    /// One step of the end: the states, then the newest files.
    fn step_to(self, forward: bool, last: i64) -> Self {
        let at = self.to.unwrap_or(last + 1) + if forward { 1 } else { -1 };
        let at = at.clamp(self.from.unwrap_or(0) + 1, last + 1);
        Self { to: (at <= last).then_some(at), ..self }
    }
}

pub struct Changes {
    pub range: Range,
    diff: Entity<DiffState>,
    patch: String,
    draft: Option<(DiffLineRange, Entity<TextareaState>)>,
}

fn describe(range: &DiffLineRange) -> String {
    let (first, last) = (range.start().min(range.end()), range.start().max(range.end()));
    if first == last { format!("{}:{first}", range.path()) } else { format!("{}:{first}-{last}", range.path()) }
}

/// Code of a comment as Markdown. The fence is longer than any in the code.
pub fn fenced(language: &str, code: &str) -> String {
    let longest = code.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    format!("{fence}{language}\n{code}\n{fence}")
}

impl Changes {
    pub fn new(cx: &mut Context<Maisbot>) -> Self {
        let diff = cx.new(|cx| DiffState::new(Vec::new(), cx));
        // Colors are ready later than the text.
        cx.observe(&diff, |_, _, cx| cx.notify()).detach();
        Self { range: Range::default(), diff, patch: String::new(), draft: None }
    }

    pub fn clear(&mut self, cx: &mut Context<Maisbot>) {
        self.draft = None;
        self.range = Range::default();
        self.set(String::new(), cx);
    }

    pub fn set(&mut self, patch: String, cx: &mut Context<Maisbot>) {
        if patch == self.patch {
            return;
        }
        // Git's remark about a missing last line break only distracts here, and it is always in English.
        let lines: String = patch.split_inclusive('\n').filter(|line| !line.starts_with("\\ ")).collect();
        let files = DiffFile::parse(&lines).unwrap_or_default();
        self.diff.update(cx, |diff, cx| {
            if patch.len() > COLORS_UP_TO {
                diff.set_syntax_highlighter(|_, _| Vec::new(), cx);
            } else {
                diff.clear_syntax_highlighter(cx);
            }
            diff.set_files(files, cx);
        });
        self.patch = patch;
        cx.notify();
    }

    fn start(&mut self, range: DiffLineRange, hint: SharedString, window: &mut Window, cx: &mut Context<Maisbot>) {
        let state = cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 6).placeholder(hint));
        // The diff takes the focus after a click on a line, so the field gets it one frame later.
        let field = state.clone();
        window.on_next_frame(move |window, cx| field.update(cx, |field, cx| field.focus(window, cx)));
        self.draft = Some((range, state));
        cx.notify();
    }

    /// The finished comment as a message to the agent.
    fn finish(&mut self, language: Language, cx: &mut Context<Maisbot>) -> Option<String> {
        let (range, state) = self.draft.take()?;
        cx.notify();
        let body = state.read(cx).value().trim().to_string();
        if body.is_empty() {
            return None;
        }
        self.diff.update(cx, |diff, cx| diff.set_selected_lines(Some(range.clone()), cx));
        let code = self.diff.read(cx).selected_text(cx);
        self.diff.update(cx, |diff, cx| diff.set_selected_lines(None, cx));
        Some(format!("{} `{}`: {body}\n\n{}", language.get("comment_on"), describe(&range), fenced("", &code)))
    }

    fn render_range(&self, language: Language, last: i64, cx: &mut Context<Maisbot>) -> Div {
        let range = self.range;
        let set = |button: Button, new: Range, cx: &mut Context<Maisbot>| {
            button.small().ghost().on_click(cx.listener(move |this, _, _, cx| this.show_range(new, cx)))
        };
        let choice = |button, new, cx: &mut Context<Maisbot>| set(button, new, cx).selected(new == range);
        let step = |button, new, cx: &mut Context<Maisbot>| set(button, new, cx).disabled(new == range);
        let latest = Range { from: (last > 1).then_some(last - 1), to: None };
        let whole = Button::new("range-all").label(language.get("all"));
        let answer = Button::new("range-last").label(language.get("last_answer"));
        let name = |number: Option<i64>, other: &str| number.map_or(language.get(other), |n| n.to_string().into());
        h_flex()
            .gap_1()
            .flex_wrap()
            .text_sm()
            .child(choice(whole, Range::default(), cx))
            .child(choice(answer, latest, cx))
            .child(div().pl_2().text_color(cx.theme().muted_foreground).child(language.get("from")))
            .child(step(Button::new("from-back").label("‹"), range.step_from(false, last), cx))
            .child(name(range.from, "start"))
            .child(step(Button::new("from-on").label("›"), range.step_from(true, last), cx))
            .child(div().text_color(cx.theme().muted_foreground).child(language.get("to")))
            .child(step(Button::new("to-back").label("‹"), range.step_to(false, last), cx))
            .child(name(range.to, "newest"))
            .child(step(Button::new("to-on").label("›"), range.step_to(true, last), cx))
    }

    /// `actions` bring the changes out of the session.
    pub fn render(
        &self,
        language: Language,
        last: i64,
        narrow: bool,
        actions: Option<Div>,
        cx: &mut Context<Maisbot>,
    ) -> AnyElement {
        let range = (last > 0).then(|| self.render_range(language, last, cx));
        let some = range.is_some() || actions.is_some();
        let bar = h_flex().w_full().px_2().py_1p5().gap_2().flex_wrap().border_b_1().border_color(cx.theme().border);
        let bar = bar.children(range).child(div().flex_1());
        if self.patch.is_empty() {
            let text = div().text_color(cx.theme().muted_foreground).child(language.get("no_changes"));
            let text = v_flex().flex_1().items_center().justify_center().child(text);
            return v_flex().size_full().when(some, |view| view.child(bar.children(actions))).child(text).into_any_element();
        }
        let split = !narrow && self.diff.read(cx).mode() == DiffMode::Split;
        if narrow && self.diff.read(cx).mode() == DiffMode::Split {
            self.diff.update(cx, |diff, cx| diff.set_mode(DiffMode::Unified, cx));
        }
        let annotation = |range: &DiffLineRange| {
            let at = DiffLinePosition::new(range.path().clone(), range.end_side(), range.end());
            DiffAnnotation::line("draft", at).full_width()
        };
        let draft = self.draft.as_ref().map(|(_, state)| state.clone());
        let maisbot = cx.entity().downgrade();
        let hint = language.get("comment_hint");
        let tap = (maisbot.clone(), hint.clone());
        v_flex()
            .size_full()
            .min_w_0()
            .child(
                bar.when(!narrow, |bar| {
                    let button = Button::new("split").small().ghost().label(language.get("split")).selected(split);
                    bar.child(button.on_click(cx.listener(move |this, _, _, cx| {
                        let mode = if split { DiffMode::Unified } else { DiffMode::Split };
                        this.changes.diff.update(cx, |diff, cx| diff.set_mode(mode, cx));
                        cx.notify();
                    })))
                })
                .children(actions),
            )
            .child(
                Diff::new(&self.diff)
                    // By itself it would make the size of code in the theme larger once more.
                    .text_size(scaled(CODE))
                    .flex_1()
                    .w_full()
                    .soft_wrap(narrow)
                    .render_header(move |file, _, cx| render_header(file, language, cx))
                    .annotations(self.draft.iter().map(|(range, _)| annotation(range)).collect::<Vec<_>>())
                    .render_annotation(move |_, _, _| {
                        let (send, cancel) = (maisbot.clone(), maisbot.clone());
                        v_flex()
                            .w_full()
                            .p_2()
                            .gap_2()
                            .children(draft.as_ref().map(|state| Textarea::new(state).aria_label(language.get("comment"))))
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(Button::new("comment-send").small().primary().label(language.get("send")).on_click(
                                        move |_, _, cx| {
                                            _ = send.update(cx, |this, cx| {
                                                if let Some(text) = this.changes.finish(language, cx) {
                                                    this.ask(text, cx);
                                                }
                                            })
                                        },
                                    ))
                                    .child(Button::new("comment-cancel").small().ghost().label(language.get("cancel")).on_click(
                                        move |_, _, cx| {
                                            _ = cancel.update(cx, |this, cx| {
                                                this.changes.draft = None;
                                                cx.notify();
                                            })
                                        },
                                    )),
                            )
                    })
                    .on_add_annotation(cx.listener(move |this, range: &DiffLineRange, window, cx| {
                        this.changes.start(range.clone(), hint.clone(), window, cx)
                    }))
                    // Touch screens have no hover, so a tap on a line opens the comment there.
                    .when(narrow, |diff| {
                        diff.on_line_click(move |at: &DiffLinePosition, _, window, cx| {
                            let range = DiffLineRange::new(at.path().clone(), at.side(), at.line(), at.line());
                            _ = tap.0.update(cx, |this, cx| this.changes.start(range, tap.1.clone(), window, cx));
                        })
                    }),
            )
            .into_any_element()
    }
}

/// Name of a file and how much of it is different.
fn render_header(file: &DiffFile, language: Language, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let name: SharedString = match (file.original_path(), file.modified_path()) {
        (Some(old), Some(new)) if old != new => format!("{old} → {new}").into(),
        _ => file.path().clone(),
    };
    let state = match file.status() {
        DiffFileStatus::Added => Some("file_added"),
        DiffFileStatus::Deleted => Some("file_deleted"),
        DiffFileStatus::Renamed => Some("file_renamed"),
        _ => None,
    };
    h_flex()
        .w_full()
        .min_w_0()
        .gap_2()
        .text_sm()
        .child(div().min_w_0().truncate().child(name))
        .child(changed_lines(file.additions(), file.deletions(), cx).text_xs())
        .children(state.map(|key| div().text_xs().text_color(muted).child(language.get(key))))
}

#[cfg(test)]
mod tests {
    // Not everything: GPUI has its own `test`.
    use super::{Range, fenced};

    #[test]
    fn code_cannot_leave_its_fence() {
        assert_eq!(fenced("rs", "a"), "```rs\na\n```");
        assert_eq!(fenced("", "```\nx"), "````\n```\nx\n````");
    }

    #[test]
    fn a_range_never_ends_before_it_starts() {
        let all = Range::default();
        assert_eq!(all.step_from(false, 3), all);
        assert_eq!(all.step_to(true, 3), all);
        assert_eq!(all.step_to(false, 3), Range { from: None, to: Some(3) });
        let two = all.step_from(true, 3).step_from(true, 3);
        assert_eq!(two, Range { from: Some(2), to: None });
        let narrow = two.step_to(false, 3);
        assert_eq!((narrow.step_to(false, 3), narrow.step_from(true, 3)), (narrow, narrow));
        assert_eq!(all.step_from(true, 0), all);
    }
}
