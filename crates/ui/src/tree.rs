//! The side bar with projects and sessions, and how the lines of a tree look.
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{ProjectInfo, Role, SessionInfo};

use crate::{app::Maisbot, look::scaled, panels::Kind, start::Start};

pub const ROW: f32 = 28.;

/// How a line of the tree looks.
pub struct Row {
    pub icon: Option<IconName>,
    pub label: SharedString,
    pub indent: f32,
    pub selected: bool,
    /// Something new that the user has not seen.
    pub fresh: bool,
}

impl Row {
    pub fn new(icon: Option<IconName>, label: impl Into<SharedString>, indent: f32) -> Self {
        Self { icon, label: label.into(), indent, selected: false, fresh: false }
    }

    /// The button for the name fills the line, so that it can be hit easily.
    pub fn render(self, button: Button, cx: &App) -> Div {
        let Self { icon, label, indent, selected, fresh } = self;
        // A button centers its own label, so the name comes as a child of full width.
        let name = h_flex().w_full().min_w_0().gap_1p5().children(icon.map(|icon| Icon::new(icon).small()));
        let name = name.child(div().flex_1().min_w_0().truncate().child(label.clone()));
        let name = name.when(fresh, |name| {
            let dot = div().flex_none().size(scaled(7.)).rounded_full().bg(cx.theme().primary);
            name.font_weight(FontWeight::BOLD).child(dot)
        });
        let button = button.accessibility_label(label).child(name);
        let theme = cx.theme();
        let (active, hover) = (theme.sidebar_accent, theme.accent);
        h_flex()
            .w_full()
            .h(scaled(ROW))
            .pl(scaled(indent))
            .pr_1()
            .when(selected, |row| row.bg(active))
            .when(!selected, |row| row.hover(|row| row.bg(hover)))
            .child(div().flex_1().min_w_0().child(button.small().text().w_full()))
    }
}

pub fn sign(info: &SessionInfo) -> &'static str {
    if info.asks {
        "? "
    } else if info.working {
        "● "
    } else if info.waiting > 0 {
        "… "
    } else if info.failed {
        "! "
    } else {
        ""
    }
}

impl Maisbot {
    fn fold(&mut self, project: &str, cx: &mut Context<Self>) {
        if !self.unfolded.remove(project) {
            self.unfolded.insert(project.into());
        }
        cx.notify();
    }

    /// Shows the page of a project and its sessions. A second click only folds them.
    fn click_project(&mut self, project: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.shows_project(&project) {
            return self.fold(&project, cx);
        }
        self.open_project(&project, window, cx);
    }

    fn shows_project(&self, project: &str) -> bool {
        let covered = self.panel.is_some() || self.picker.is_some() || self.starting().is_some();
        !covered && self.current().is_some_and(|info| info.planner && info.project == project)
    }

    fn project_row(&self, ix: usize, project: &ProjectInfo, cx: &mut Context<Self>) -> Div {
        // With the name, because screen readers only have this text.
        let hint = |key| format!("{}: {}", self.language.get(key), project.name);
        let open = self.unfolded.contains(&project.id);
        let id = project.id.clone();
        let fold = Button::new(("project-fold", ix)).xsmall().ghost();
        let fold = fold.icon(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }));
        let fold = fold.tooltip(hint(if open { "fold" } else { "unfold" }));
        let fold = fold.on_click(cx.listener(move |this, _, _, cx| this.fold(&id, cx)));
        // The project itself has no sign, so the one of its planner stands here.
        let planner = self.overview().sessions.iter().find(|info| info.planner && info.project == project.id);
        let label = format!("{}{}", planner.map_or("", sign), project.name);
        let id = project.id.clone();
        let button = Button::new(("project", ix));
        let button = button.on_click(cx.listener(move |this, _, window, cx| this.click_project(id.clone(), window, cx)));
        let new = (project.role >= Role::Editor).then(|| {
            let id = project.id.clone();
            let new =
                Button::new(("project-new", ix)).small().ghost().icon(Icon::new(IconName::Plus)).tooltip(hint("new_session"));
            new.on_click(cx.listener(move |this, _, window, cx| this.prepare(Start::Session(id.clone()), window, cx)))
        });
        let kind = Kind::Project(project.id.clone());
        let settings = self.panel.as_ref().is_some_and(|panel| panel.kind == kind);
        let shown = self.shows_project(&project.id);
        let more = (shown || settings).then(|| {
            let more =
                Button::new(("project-more", ix)).small().ghost().icon(Icon::new(IconName::Ellipsis)).tooltip(hint("settings"));
            more.on_click(cx.listener(move |this, _, window, cx| this.open_panel(kind.clone(), window, cx)))
        });
        // A folded project speaks for its sessions.
        let mine = |info: &&SessionInfo| info.project == project.id && (info.planner || !open);
        let fresh = self.overview().sessions.iter().filter(mine).any(|info| self.unseen.contains(&info.id));
        let selected = settings || shown || self.starting() == Some(Start::Session(project.id.clone()));
        let row = Row { selected, fresh, ..Row::new(None, label, 24.) }.render(button, cx).children(more).children(new);
        div().w_full().relative().child(row).child(div().absolute().left_1().top(scaled(4.)).child(fold))
    }

    fn session_row(&self, ix: usize, info: &SessionInfo, indent: f32, cx: &mut Context<Self>) -> Div {
        let kind = Kind::Session(info.id.clone());
        let settings = self.panel.as_ref().is_some_and(|panel| panel.kind == kind);
        let covered = self.panel.is_some() || self.picker.is_some() || self.starting().is_some();
        let shown = self.chat.as_ref().is_some_and(|chat| chat.session == info.id);
        let id = info.id.clone();
        let button = Button::new(("session", ix));
        let button = button.on_click(cx.listener(move |this, _, window, cx| this.open(id.clone(), window, cx)));
        let more = (shown || settings).then(|| {
            let hint = format!("{}: {}", self.language.get("settings"), info.title);
            let more = Button::new(("session-more", ix)).small().ghost().icon(Icon::new(IconName::Ellipsis)).tooltip(hint);
            more.on_click(cx.listener(move |this, _, window, cx| this.open_panel(kind.clone(), window, cx)))
        });
        let label = format!("{}{}", sign(info), info.title);
        let look = Row {
            selected: settings || (shown && !covered),
            fresh: self.unseen.contains(&info.id),
            ..Row::new(None, label, indent)
        };
        look.render(button, cx).children(more)
    }

    pub fn render_sidebar(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let look = |icon, key, selected| Row { selected, ..Row::new(Some(icon), text(key), 8.) };
        let chat = Button::new("new-chat").on_click(cx.listener(|this, _, window, cx| this.prepare(Start::Chat, window, cx)));
        let chat = look(IconName::SquarePen, "new_chat", self.starting() == Some(Start::Chat)).render(chat, cx);
        let new = Button::new("new-project").on_click(cx.listener(|this, _, window, cx| this.open_picker(window, cx)));
        let new = look(IconName::FolderPlus, "new_project", self.picker.is_some()).render(new, cx);

        let finds = self.panel.as_ref().is_some_and(|panel| panel.kind == Kind::Find);
        let find = Button::new("find").on_click(cx.listener(|this, _, window, cx| this.open_search(window, cx)));
        let find = look(IconName::Search, "find", finds).render(find, cx);

        let title = |key| self.hint(text(key), cx).px_3().pt_4().pb_1().text_xs();
        let (projects, chats) = (title("projects"), title("chats"));
        let mut rows = Vec::new();
        for (ix, project) in self.projects().iter().enumerate().filter(|(_, project)| !project.chats) {
            rows.push(self.project_row(ix, project, cx));
            if self.unfolded.contains(&project.id) {
                let sessions = self
                    .overview()
                    .sessions
                    .iter()
                    .enumerate()
                    .filter(|(_, info)| info.project == project.id && !info.planner && !info.archived);
                rows.extend(sessions.map(|(ix, info)| self.session_row(ix, info, 28., cx)));
            }
        }
        let chatty = |info: &SessionInfo| self.projects().iter().any(|project| project.chats && project.id == info.project);
        // The newest are the ones that somebody looks for.
        let talks = self.overview().sessions.iter().enumerate().rev().filter(|(_, info)| chatty(info));
        let (old, talks): (Vec<_>, Vec<_>) = talks.partition(|(_, info)| info.archived);
        let mut talks: Vec<_> = talks.into_iter().map(|(ix, info)| self.session_row(ix, info, 8., cx)).collect();
        if !old.is_empty() {
            let icon = if self.archive_open { IconName::ChevronDown } else { IconName::ChevronRight };
            let button = Button::new("archive").on_click(cx.listener(|this, _, _, cx| {
                this.archive_open = !this.archive_open;
                cx.notify();
            }));
            talks.push(Row::new(Some(icon), format!("{} ({})", text("archive"), old.len()), 8.).render(button, cx));
            if self.archive_open {
                talks.extend(old.into_iter().map(|(ix, info)| self.session_row(ix, info, 28., cx)));
            }
        }
        let head = self.bar(cx).px_3().gap_2().child(crate::logo::small(cx)).child(self.hint("Maisbot".into(), cx));
        v_flex().size_full().bg(cx.theme().sidebar).child(head).child(
            v_flex()
                .id("projects")
                .flex_1()
                .min_h_0()
                .py_1()
                .items_start()
                .overflow_y_scroll()
                .child(find)
                .child(chat)
                .child(new)
                .child(projects)
                .when(rows.is_empty(), |list| list.child(self.hint(text("no_projects"), cx).px_3().py_1()))
                .children(rows)
                .when(!talks.is_empty(), |list| list.child(chats).children(talks)),
        )
    }
}
