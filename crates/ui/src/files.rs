//! All files of a session, to read.
use std::rc::Rc;

use gpui_kit::component::{
    ActiveTheme as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    text::{TextView, TextViewState},
    v_flex,
};
use gpui_kit::{prelude::*, *};

use crate::{app::Robos, changes::fenced, text::Language};

#[derive(Default)]
pub struct Files {
    paths: Rc<Vec<String>>,
    /// The open file; without a text it cannot be shown.
    open: Option<(String, Option<Entity<TextViewState>>)>,
}

impl Files {
    pub fn set_paths(&mut self, paths: Vec<String>) {
        self.paths = Rc::new(paths);
    }

    pub fn path(&self) -> Option<&str> {
        self.open.as_ref().map(|(path, _)| path.as_str())
    }

    pub fn close(&mut self) {
        self.open = None;
    }

    pub fn show(&mut self, path: String, text: Option<String>, cx: &mut Context<Robos>) {
        let language = path.rsplit_once('.').map_or("", |(_, end)| end);
        let state = text.map(|text| cx.new(|cx| TextViewState::markdown(&fenced(language, text.trim_end()), cx)));
        self.open = Some((path, state));
    }

    pub fn render(&self, language: Language, cx: &mut Context<Robos>) -> AnyElement {
        if let Some((path, text)) = &self.open {
            let back = Button::new("files-back").small().ghost().label("‹").on_click(cx.listener(|this, _, _, cx| {
                this.files.close();
                cx.notify();
            }));
            let title = h_flex().p_2().gap_2().border_b_1().border_color(cx.theme().border).child(back).child(path.clone());
            let body = div().id("file").flex_1().min_h_0().w_full().p_2().overflow_y_scroll();
            return v_flex()
                .size_full()
                .child(title)
                .child(match text {
                    Some(text) => body.child(TextView::new(text).selectable(true)),
                    None => body.child(language.get("no_text")),
                })
                .into_any_element();
        }
        if self.paths.is_empty() {
            let text = div().text_color(cx.theme().muted_foreground).child(language.get("no_files"));
            return v_flex().size_full().items_center().justify_center().child(text).into_any_element();
        }
        let (paths, robos) = (self.paths.clone(), cx.entity().downgrade());
        uniform_list("files", paths.len(), move |range, _, _| {
            let row = |ix: usize| {
                let (path, robos) = (paths[ix].clone(), robos.clone());
                let button = Button::new(("file", ix)).small().ghost().selected(false).label(path.clone());
                h_flex().px_2().child(button.on_click(move |_, _, cx| {
                    _ = robos.update(cx, |this, cx| this.open_file(path.clone(), cx));
                }))
            };
            range.map(row).collect()
        })
        .size_full()
        .into_any_element()
    }
}
