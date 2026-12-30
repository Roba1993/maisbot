//! The side bar with projects and sessions, and how the lines of a tree look.
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{ProjectInfo, Role, SessionInfo};

use crate::{
    app::Maisbot,
    look::scaled,
    panels::{Kind, length},
    platform,
    start::Start,
    text::Language,
};

const ROW: f32 = 28.;
/// The hover of a line shows its buttons.
const GROUP: &str = "row";

/// What stands before a name, always at the same place.
#[derive(Clone, PartialEq)]
pub enum Sign {
    None,
    Icon(IconName),
    Works,
    Waits,
    /// The user has to answer.
    Asks,
    /// Something new that the user has not seen.
    Fresh,
    Failed,
}

impl Sign {
    pub fn of(info: &SessionInfo, fresh: bool) -> Self {
        if info.asks {
            Self::Asks
        } else if info.working {
            Self::Works
        } else if info.waiting > 0 {
            Self::Waits
        } else if info.failed {
            Self::Failed
        } else if fresh {
            Self::Fresh
        } else {
            Self::None
        }
    }

    /// For those who cannot see it.
    fn name(&self, language: Language) -> Option<SharedString> {
        let key = match self {
            Self::None | Self::Icon(_) => return None,
            Self::Works => "sign_works",
            Self::Waits => "sign_waits",
            Self::Asks => "sign_asks",
            Self::Fresh => "sign_fresh",
            Self::Failed => "sign_failed",
        };
        Some(language.get(key))
    }

    pub fn render(&self, cx: &App) -> Div {
        let theme = cx.theme();
        let dot = |color| div().size(scaled(7.)).rounded_full().bg(color).into_any_element();
        let sign = match self {
            Self::None => None,
            Self::Icon(icon) => Some(Icon::new(*icon).small().text_color(theme.muted_foreground).into_any_element()),
            Self::Works => Some(Spinner::new().xsmall().color(theme.muted_foreground).into_any_element()),
            Self::Waits => {
                Some(div().size(scaled(7.)).rounded_full().border_1().border_color(theme.muted_foreground).into_any_element())
            }
            Self::Asks => Some(dot(theme.yellow)),
            Self::Fresh => Some(dot(theme.primary)),
            Self::Failed => Some(Icon::new(IconName::X).xsmall().text_color(theme.danger).into_any_element()),
        };
        h_flex().w(scaled(16.)).flex_none().justify_center().children(sign)
    }
}

/// How a line of the tree looks.
pub struct Row {
    pub sign: Sign,
    pub label: SharedString,
    pub indent: f32,
    pub selected: bool,
    pub quiet: bool,
    /// Stands at the end until the buttons take its place.
    pub side: Option<AnyElement>,
    pub buttons: Vec<Button>,
    /// Whether the buttons are there without a mouse on the line.
    pub open: bool,
}

impl Row {
    pub fn new(sign: Sign, label: impl Into<SharedString>, indent: f32) -> Self {
        Self { sign, label: label.into(), indent, selected: false, quiet: false, side: None, buttons: Vec::new(), open: false }
    }

    /// The button for the name fills the line, so that it can be hit easily.
    pub fn render(self, button: Button, cx: &App) -> Div {
        let Self { sign, label, indent, selected, quiet, side, buttons, open } = self;
        let theme = cx.theme();
        // A button centers its own label, so the name comes as a child of full width.
        let name = h_flex().w_full().min_w_0().gap_1p5().child(sign.render(cx));
        let name =
            name.child(div().flex_1().min_w_0().truncate().when(quiet, |n| n.text_color(theme.muted_foreground)).child(label));
        let (active, hover) = (theme.sidebar_accent, theme.accent);
        let open = open || selected;
        let end = (side.is_some() || !buttons.is_empty()).then(|| {
            let side = side.map(|side| {
                let side = div().text_xs().text_color(theme.muted_foreground).pr_1().child(side);
                side.when(!buttons.is_empty(), |side| {
                    side.when(open, |side| side.invisible()).group_hover(GROUP, |side| side.invisible())
                })
            });
            let width = scaled(24. * buttons.len() as f32);
            let buttons = h_flex().absolute().right_0().top_0().h_full().children(buttons);
            let buttons = buttons.when(!open, |all| all.invisible().group_hover(GROUP, |all| all.visible()));
            h_flex().relative().flex_none().h_full().min_w(width).justify_end().children(side).child(buttons)
        });
        let line = h_flex()
            .group(GROUP)
            .size_full()
            .pl(scaled(4. + indent))
            .pr_1()
            .rounded(theme.radius)
            .when(selected, |row| row.bg(active))
            .when(!selected, |row| row.hover(|row| row.bg(hover)))
            .child(div().flex_1().min_w_0().child(button.small().compact().text().w_full().child(name)))
            .children(end);
        // In a long list the lines would otherwise share the height of the window.
        div().w_full().h(scaled(ROW)).flex_none().px_1p5().py(px(0.5)).child(line)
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

    fn project_row(&self, ix: usize, project: &ProjectInfo, touch: bool, cx: &mut Context<Self>) -> Div {
        // With the name, because screen readers only have this text.
        let hint = |key| format!("{}: {}", self.language.get(key), project.name);
        let open = self.unfolded.contains(&project.id);
        let id = project.id.clone();
        let fold = Button::new(("project-fold", ix)).xsmall().ghost();
        let fold = fold.icon(Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight }));
        let fold = fold.tooltip(hint(if open { "fold" } else { "unfold" }));
        let fold = fold.on_click(cx.listener(move |this, _, _, cx| this.fold(&id, cx)));
        // The planner has no line of its own, and a folded project speaks for its sessions too.
        let mine = |info: &&SessionInfo| info.project == project.id && !info.archived && (info.planner || !open);
        let signs = self.overview().sessions.iter().filter(mine).map(|info| Sign::of(info, self.unseen.contains(&info.id)));
        let signs: Vec<_> = signs.collect();
        let order = [Sign::Asks, Sign::Works, Sign::Waits, Sign::Fresh];
        let sign = order.into_iter().find(|sign| signs.contains(sign));
        let state = sign.as_ref().and_then(|sign| sign.name(self.language));
        let id = project.id.clone();
        let button = Button::new(("project", ix)).accessibility_label(labelled(&project.name, state));
        let button = button.on_click(cx.listener(move |this, _, window, cx| this.click_project(id.clone(), window, cx)));
        let new = (project.role >= Role::Editor).then(|| {
            let id = project.id.clone();
            let new =
                Button::new(("project-new", ix)).small().ghost().icon(Icon::new(IconName::Plus)).tooltip(hint("new_session"));
            new.on_click(cx.listener(move |this, _, window, cx| this.prepare(Start::Session(id.clone()), window, cx)))
        });
        let kind = Kind::Project(project.id.clone());
        let settings = self.panel.as_ref().is_some_and(|panel| panel.kind == kind);
        let more =
            Button::new(("project-more", ix)).small().ghost().icon(Icon::new(IconName::Ellipsis)).tooltip(hint("settings"));
        let more = more.on_click(cx.listener(move |this, _, window, cx| this.open_panel(kind.clone(), window, cx)));
        let shown = self.shows_project(&project.id);
        let selected = settings || shown || self.starting() == Some(Start::Session(project.id.clone()));
        let side = sign.map(|sign| sign.render(cx).into_any_element());
        let buttons = std::iter::once(more).chain(new).collect();
        let look = Row { selected, side, buttons, open: touch, quiet: true, ..Row::new(Sign::None, project.name.clone(), 0.) };
        let row = look.render(button, cx);
        let fold = div().absolute().left(scaled(8.)).top(scaled(4.)).child(fold);
        div().w_full().flex_none().relative().pt_2().child(div().w_full().relative().child(row).child(fold))
    }

    fn session_row(&self, ix: usize, info: &SessionInfo, touch: bool, cx: &mut Context<Self>) -> Div {
        let kind = Kind::Session(info.id.clone());
        let settings = self.panel.as_ref().is_some_and(|panel| panel.kind == kind);
        let covered = self.panel.is_some() || self.picker.is_some() || self.starting().is_some();
        let shown = self.chat.as_ref().is_some_and(|chat| chat.session == info.id);
        let sign = Sign::of(info, self.unseen.contains(&info.id));
        let id = info.id.clone();
        let button = Button::new(("session", ix)).accessibility_label(labelled(&info.title, sign.name(self.language)));
        let button = button.on_click(cx.listener(move |this, _, window, cx| this.open(id.clone(), window, cx)));
        let hint = format!("{}: {}", self.language.get("settings"), info.title);
        let more = Button::new(("session-more", ix)).small().ghost().icon(Icon::new(IconName::Ellipsis)).tooltip(hint);
        let more = more.on_click(cx.listener(move |this, _, window, cx| this.open_panel(kind.clone(), window, cx)));
        let age = (info.at > 0).then(|| length(((platform::now() - info.at) / 60_000).max(1)).into_any_element());
        let look = Row {
            selected: settings || (shown && !covered),
            side: age,
            // On a phone it comes with the open session.
            buttons: if touch && !shown { Vec::new() } else { vec![more] },
            quiet: sign == Sign::None && !shown,
            ..Row::new(sign, info.title.clone(), 0.)
        };
        look.render(button, cx)
    }

    /// `touch` if there is no mouse that could show more.
    pub fn render_sidebar(&self, touch: bool, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let look = |icon, key, selected| Row { selected, ..Row::new(Sign::Icon(icon), text(key), 0.) };
        let chat = Button::new("new-chat").accessibility_label(text("new_chat"));
        let chat = chat.on_click(cx.listener(|this, _, window, cx| this.prepare(Start::Chat, window, cx)));
        let chat = look(IconName::SquarePen, "new_chat", self.starting() == Some(Start::Chat)).render(chat, cx);
        let new = Button::new("new-project").accessibility_label(text("new_project"));
        let new = new.on_click(cx.listener(|this, _, window, cx| this.open_picker(window, cx)));
        let new = look(IconName::FolderPlus, "new_project", self.picker.is_some()).render(new, cx);

        let finds = self.panel.as_ref().is_some_and(|panel| panel.kind == Kind::Find);
        let find = Button::new("find").accessibility_label(text("find"));
        let find = find.on_click(cx.listener(|this, _, window, cx| this.open_search(window, cx)));
        let keys = if platform::is_mac() { "⌘K".into() } else { text("ctrl_k") };
        let keys = (!touch).then(|| keys.into_any_element());
        let find = Row { side: keys, ..look(IconName::Search, "find", finds) }.render(find, cx);

        // Who was used last stands first.
        let mut sessions: Vec<_> = self.overview().sessions.iter().enumerate().collect();
        sessions.sort_by_key(|(ix, info)| std::cmp::Reverse((info.at, *ix)));
        let mut rows = Vec::new();
        for (ix, project) in self.projects().iter().enumerate().filter(|(_, project)| !project.chats) {
            rows.push(self.project_row(ix, project, touch, cx));
            if self.unfolded.contains(&project.id) {
                let mine = sessions.iter().filter(|(_, info)| info.project == project.id && !info.planner && !info.archived);
                rows.extend(mine.map(|(ix, info)| self.session_row(*ix, info, touch, cx)));
            }
        }
        let chatty = |info: &SessionInfo| self.projects().iter().any(|project| project.chats && project.id == info.project);
        let talks = sessions.iter().filter(|(_, info)| chatty(info));
        let (old, talks): (Vec<_>, Vec<_>) = talks.partition(|(_, info)| info.archived);
        let mut talks: Vec<_> = talks.into_iter().map(|(ix, info)| self.session_row(ix, info, touch, cx)).collect();
        if !old.is_empty() {
            let icon = if self.archive_open { IconName::ChevronDown } else { IconName::ChevronRight };
            let label = format!("{} ({})", text("archive"), old.len());
            let button = Button::new("archive").accessibility_label(label.clone()).on_click(cx.listener(|this, _, _, cx| {
                this.archive_open = !this.archive_open;
                cx.notify();
            }));
            talks.push(Row { quiet: true, ..Row::new(Sign::Icon(icon), label, 0.) }.render(button, cx));
            if self.archive_open {
                talks.extend(old.into_iter().map(|(ix, info)| self.session_row(ix, info, touch, cx)));
            }
        }
        let chats = self.hint(text("chats"), cx).flex_none().pl(scaled(10.)).pt_4().pb_1();
        let head = h_flex().flex_none().h(scaled(crate::app::BAR)).pl(scaled(8.)).gap(scaled(4.));
        let head = head.child(crate::logo::small(cx)).child(div().text_sm().child("Maisbot"));
        let list = v_flex()
            .id("projects")
            .flex_1()
            .min_h_0()
            .w_full()
            .pb_2()
            .overflow_y_scroll()
            .child(chat)
            .child(new)
            .child(find)
            .when(rows.is_empty(), |list| list.child(self.hint(text("no_projects"), cx).pl(scaled(10.)).pt_4()))
            .children(rows)
            .when(!talks.is_empty(), |list| list.child(chats).children(talks));
        v_flex().size_full().bg(cx.theme().sidebar).child(head).child(list).child(self.render_foot(cx))
    }
}

fn labelled(name: &str, state: Option<SharedString>) -> SharedString {
    match state {
        Some(state) => format!("{name}, {state}").into(),
        None => name.to_owned().into(),
    }
}
