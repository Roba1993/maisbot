//! The skills of a project, on its page.
use gpui_kit::component::{ActiveTheme as _, h_flex, text::TextView, v_flex};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Call, Reply, Skill};

use crate::{
    app::{Maisbot, Pending},
    look::scaled,
};

#[derive(Default)]
pub struct SkillsView {
    project: String,
    list: Option<Vec<Skill>>,
    /// Path of the open one, and its text once it is here.
    open: Option<(String, Option<String>)>,
}

/// Without the lines for the AI at the start, which the page shows already.
fn body(text: &str) -> &str {
    let rest = text.strip_prefix("---").and_then(|rest| rest.split_once("\n---"));
    rest.map_or(text, |(_, rest)| rest.trim_start_matches('-').trim_start())
}

impl Maisbot {
    /// Loads the list each time the page opens, because files change.
    pub fn ask_skills(&mut self) {
        let Some(project) = self.planned_project() else { return };
        if self.skills.project != project {
            self.skills = SkillsView { project: project.clone(), ..SkillsView::default() };
        }
        self.call(Call::Skills { project: project.clone() }, Pending::Skills { project, path: None });
    }

    pub fn skills_answer(&mut self, project: &str, path: Option<String>, result: Result<Reply, String>) {
        if self.skills.project != project {
            return;
        }
        match (path, result) {
            (None, Ok(Reply::Skills(list))) => self.skills.list = Some(list),
            (Some(path), Ok(Reply::File(text))) => {
                if let Some(open) = self.skills.open.as_mut().filter(|open| open.0 == path) {
                    open.1 = Some(text.unwrap_or_default());
                }
            }
            (path, Err(error)) => {
                if path.is_none() {
                    self.skills.list.get_or_insert_default();
                }
                self.error = Some(self.language.get(&error));
            }
            _ => {}
        }
    }

    pub fn render_skills(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let (border, hover, muted) = (cx.theme().border, cx.theme().accent, cx.theme().muted_foreground);
        let rows = self.skills.list.iter().flatten().enumerate().map(|(ix, skill)| {
            let open = self.skills.open.as_ref().filter(|(path, _)| *path == skill.path);
            let path = skill.path.clone();
            let head = v_flex()
                .id(("skill", ix))
                .w_full()
                .p_3()
                .gap_1()
                .cursor_pointer()
                .hover(|head| head.bg(hover))
                .child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .child(div().flex_1().min_w_0().font_weight(FontWeight::BOLD).child(skill.name.clone()))
                        .child(div().text_sm().text_color(muted).truncate().child(skill.path.clone())),
                )
                .child(div().text_color(muted).child(skill.about.clone()))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.skills.open.take_if(|(open, _)| *open == path).is_none() {
                        this.skills.open = Some((path.clone(), None));
                        let project = this.skills.project.clone();
                        let call = Call::Skill { project: project.clone(), path: path.clone() };
                        this.call(call, Pending::Skills { project, path: Some(path.clone()) });
                    }
                    cx.notify();
                }));
            let shown = open.map(|(_, body_text)| {
                let content = match body_text {
                    Some(full) => {
                        TextView::markdown(("skill-text", ix), body(full).to_owned()).selectable(true).into_any_element()
                    }
                    None => div().child(text("loading")).into_any_element(),
                };
                div().w_full().p_3().border_t_1().border_color(border).child(content)
            });
            v_flex().w_full().border_1().border_color(border).rounded_md().child(head).children(shown)
        });
        let rows: Vec<_> = rows.collect();
        let state = match &self.skills.list {
            None => Some(self.hint(text("loading"), cx)),
            Some(list) if list.is_empty() => Some(self.hint(text("no_skills"), cx)),
            _ => None,
        };
        let page = v_flex().id("skills").size_full().p_4().gap_3().items_start().overflow_y_scroll();
        page.child(self.hint(text("skills_hint"), cx).max_w(scaled(900.)))
            .children(state)
            .child(v_flex().w_full().max_w(scaled(900.)).gap_2().children(rows))
    }
}

#[cfg(test)]
mod tests {
    use super::body;

    #[test]
    fn the_head_is_not_shown_twice() {
        assert_eq!(body("---\nname: a\n---\n\n# Titel\n---\nx"), "# Titel\n---\nx");
        assert_eq!(body("# Titel"), "# Titel");
    }
}
