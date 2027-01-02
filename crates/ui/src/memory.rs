//! What the AIs keep for later sessions: a line in the chat, and the lists on the page of a project and in the settings.
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Textarea, TextareaState},
    v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{Call, MEMORY, Memory, Role};

use crate::{
    access::ago,
    app::{Maisbot, Pending},
    look::scaled,
    panels::Kind,
    text::Language,
};

/// About as many characters as one token has.
const TOKEN: usize = 4;

pub struct MemoryView {
    text: Entity<TextareaState>,
    /// The project and the number of the note that is written. A new one has no number.
    open: Option<(Option<String>, Option<i64>)>,
}

impl MemoryView {
    pub fn new(window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        Self { text: cx.new(|cx| TextareaState::new(window, cx).auto_grow(2, 6)), open: None }
    }

    pub fn close(&mut self) {
        self.open = None;
    }
}

/// What an AI did with a note, as the chat shows it.
#[derive(Clone)]
pub struct Change {
    pub id: i64,
    pub user: bool,
    pub text: Option<String>,
    pub old: Option<String>,
}

impl Change {
    /// Whether it still holds: nobody has changed the note since or undone it.
    fn holds(&self, project: &str, known: &[Memory]) -> bool {
        let here = |note: &&Memory| if self.user { note.project.is_none() } else { note.project.as_deref() == Some(project) };
        let mut notes = known.iter().filter(here);
        match &self.text {
            Some(text) => notes.any(|note| note.id == self.id && note.text == *text),
            None => self.old.as_ref().is_some_and(|old| notes.all(|note| note.text != *old)),
        }
    }

    fn undo(&self, project: &str) -> Call {
        let project = (!self.user).then(|| project.to_owned());
        match (&self.text, &self.old) {
            (Some(_), Some(old)) => Call::SaveMemory { project, id: Some(self.id), text: old.clone() },
            (None, Some(old)) => Call::SaveMemory { project, id: None, text: old.clone() },
            _ => Call::DeleteMemory { id: self.id },
        }
    }

    /// The line in the chat. `known` are all notes, or nothing if the user may not change them.
    pub fn render(
        &self,
        ix: usize,
        (project, known): (&str, Option<&[Memory]>),
        language: Language,
        maisbot: &WeakEntity<Maisbot>,
        cx: &App,
    ) -> Div {
        let muted = cx.theme().muted_foreground;
        let holds = known.is_none_or(|known| self.holds(project, known));
        let key = match (&self.text, self.user) {
            _ if !holds => "memory_undone",
            (Some(_), true) => "remembered_user",
            (Some(_), false) => "remembered",
            (None, _) => "forgotten",
        };
        let text = self.text.as_ref().or(self.old.as_ref()).cloned().unwrap_or_default();
        let buttons = (holds && known.is_some()).then(|| {
            let change = self.text.is_some().then(|| {
                let (maisbot, place, id) = (maisbot.clone(), (!self.user).then(|| project.to_owned()), self.id);
                let button = Button::new(("memory-change", ix)).xsmall().ghost().label(language.get("change"));
                button.on_click(move |_, window, cx| {
                    _ = maisbot.update(cx, |this, cx| {
                        this.open_panel(Kind::Memory, window, cx);
                        this.edit_memory(place.clone(), Some(id), window, cx);
                    });
                })
            });
            let (maisbot, call) = (maisbot.clone(), self.undo(project));
            let undo = Button::new(("memory-undo", ix)).xsmall().ghost().label(language.get("memory_undo"));
            let undo = undo.on_click(move |_, _, cx| {
                _ = maisbot.update(cx, |this, _| this.call(call.clone(), Pending::Nothing));
            });
            h_flex().flex_none().gap_1().children(change).child(undo)
        });
        h_flex()
            .w_full()
            .gap_2()
            .flex_wrap()
            .text_sm()
            .text_color(muted)
            .child(Icon::new(IconName::Bookmark).xsmall())
            .child(div().flex_1().min_w(scaled(200.)).child(format!("{}: {text}", language.get(key))))
            .children(buttons)
    }
}

impl Maisbot {
    pub fn edit_memory(&mut self, project: Option<String>, id: Option<i64>, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.overview().memories.iter().find(|note| Some(note.id) == id).map(|note| note.text.clone());
        self.memory.text.update(cx, |state, cx| {
            state.set_value(text.unwrap_or_default(), window, cx);
            state.focus(window, cx);
        });
        self.memory.open = Some((project, id));
        self.error = None;
        cx.notify();
    }

    fn save_memory(&mut self, cx: &mut Context<Self>) {
        let Some((project, id)) = self.memory.open.clone() else { return };
        let text = self.memory.text.read(cx).value().trim().to_owned();
        let same = self.overview().memories.iter().any(|note| Some(note.id) == id && note.text == text);
        if same || text.is_empty() {
            self.memory.close();
        } else {
            self.call(Call::SaveMemory { project, id, text }, Pending::Memory);
        }
        cx.notify();
    }

    fn render_memory_form(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let save = Button::new("memory-save").small().primary().label(text("save"));
        let cancel = Button::new("memory-cancel").small().ghost().label(text("cancel"));
        let buttons = h_flex().gap_2().child(save.on_click(cx.listener(|this, _, _, cx| this.save_memory(cx)))).child(
            cancel.on_click(cx.listener(|this, _, _, cx| {
                this.memory.close();
                cx.notify();
            })),
        );
        v_flex().w_full().p_3().gap_2().child(Textarea::new(&self.memory.text).aria_label(text("memory_new"))).child(buttons)
    }

    /// The notes about one project or about the user.
    fn render_notes(&self, project: Option<&str>, title: SharedString, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let (border, muted) = (cx.theme().border, cx.theme().muted_foreground);
        let role = |id: &str| self.projects().iter().find(|known| known.id == id).map(|known| known.role);
        let may = project.is_none_or(|id| role(id) >= Some(Role::Editor));
        let notes: Vec<_> = self.overview().memories.iter().filter(|note| note.project.as_deref() == project).collect();
        let open = self.memory.open.as_ref().filter(|(place, _)| place.as_deref() == project).map(|(_, id)| *id);
        let size = notes.iter().map(|note| note.text.chars().count()).sum::<usize>().div_ceil(TOKEN);
        let rows =
            notes.iter().map(|note| {
                let row = v_flex().w_full().border_t_1().border_color(border);
                if open == Some(Some(note.id)) {
                    return row.child(self.render_memory_form(cx));
                }
                let mut about = vec![text(if note.ai { "memory_ai" } else { "memory_you" })];
                about.extend(note.from.as_ref().filter(|_| note.ai).map(|title| text("quoted").replace("{}", title).into()));
                about.push(ago(note.at, self.language));
                let id = note.id;
                let buttons =
                    may.then(|| {
                        let place = project.map(str::to_owned);
                        let change = Button::new(("note-change", id as usize)).small().ghost().label(text("change"));
                        let delete = Button::new(("note-delete", id as usize)).small().ghost().icon(Icon::new(IconName::X));
                        h_flex()
                            .flex_none()
                            .gap_1()
                            .child(change.on_click(
                                cx.listener(move |this, _, window, cx| this.edit_memory(place.clone(), Some(id), window, cx)),
                            ))
                            .child(delete.tooltip(text("delete")).on_click(
                                cx.listener(move |this, _, _, _| this.call(Call::DeleteMemory { id }, Pending::Nothing)),
                            ))
                    });
                let words = v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(note.text.clone())
                    .child(div().text_sm().text_color(muted).child(about.join(" · ")));
                row.child(h_flex().w_full().p_3().gap_2().child(words).children(buttons))
            });
        let rows: Vec<_> = rows.collect();
        let count = match notes.len() {
            0 => text("memory_none"),
            count => text("memory_size").replacen("{}", &count.to_string(), 1).replacen("{}", &size.to_string(), 1).into(),
        };
        let place = project.map(str::to_owned);
        let add = (may && open != Some(None)).then(|| {
            let button = Button::new(SharedString::from(format!("note-add-{}", project.unwrap_or_default())));
            let button = button.small().icon(Icon::new(IconName::Plus)).label(text("memory_new"));
            button.on_click(cx.listener(move |this, _, window, cx| this.edit_memory(place.clone(), None, window, cx)))
        });
        let new =
            (open == Some(None)).then(|| div().w_full().border_t_1().border_color(border).child(self.render_memory_form(cx)));
        let head = h_flex()
            .w_full()
            .p_3()
            .gap_2()
            .flex_wrap()
            .child(v_flex().flex_1().min_w(scaled(180.)).child(title).child(div().text_sm().text_color(muted).child(count)));
        v_flex()
            .w_full()
            .max_w(scaled(900.))
            .border_1()
            .border_color(border)
            .rounded_md()
            .child(head.children(add))
            .children(new)
            .children(rows)
    }

    /// On the page of a project.
    pub fn render_memory(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let page = v_flex().id("memory").size_full().p_4().gap_4().items_start().overflow_y_scroll();
        let page = page.child(self.hint(self.language.get("memory_hint"), cx).max_w(scaled(900.)));
        let project = self.planned_project();
        page.children(project.map(|project| self.render_notes(Some(&project), self.language.get("memory_project"), cx)))
            .child(self.render_notes(None, self.language.get("memory_user"), cx))
    }

    /// The part of the settings, with the notes of all projects.
    pub fn render_all_memory(&self, page: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let switch = self.usual_switch("open", MEMORY, cx).map(IntoElement::into_any_element);
        let switch = self.setting(text("memory"), Some(text("memory_hint")), switch, cx);
        let switch = self.group(None, vec![switch], cx).max_w(scaled(900.));
        let has_notes = |id: &str| self.overview().memories.iter().any(|note| note.project.as_deref() == Some(id));
        let projects: Vec<_> = self.projects().iter().filter(|project| has_notes(&project.id)).collect();
        let projects = projects.into_iter().map(|project| self.render_notes(Some(&project.id), project.name.clone().into(), cx));
        let projects: Vec<_> = projects.collect();
        page.child(switch).child(self.render_notes(None, text("memory_user"), cx)).children(projects)
    }
}

#[cfg(test)]
mod tests {
    use maisbot_api::{Call, Memory};

    use super::Change;

    fn note(id: i64, project: Option<&str>, text: &str) -> Memory {
        Memory { id, project: project.map(Into::into), text: text.into(), from: None, ai: true, at: 0 }
    }

    #[test]
    fn a_change_can_be_undone_as_long_as_it_holds() {
        let change = |text: Option<&str>, old: Option<&str>| Change {
            id: 1,
            user: false,
            text: text.map(Into::into),
            old: old.map(Into::into),
        };
        let new = change(Some("b"), Some("a"));
        assert!(new.holds("p", &[note(1, Some("p"), "b")]));
        assert!(!new.holds("p", &[note(1, Some("p"), "c")]) && !new.holds("p", &[]));
        assert_eq!(new.undo("p"), Call::SaveMemory { project: Some("p".into()), id: Some(1), text: "a".into() });
        assert_eq!(change(Some("b"), None).undo("p"), Call::DeleteMemory { id: 1 });

        let gone = change(None, Some("a"));
        // The same words about another project are something else.
        assert!(gone.holds("p", &[note(2, Some("q"), "a")]) && !gone.holds("p", &[note(2, Some("p"), "a")]));
        assert_eq!(gone.undo("p"), Call::SaveMemory { project: Some("p".into()), id: None, text: "a".into() });
    }
}
