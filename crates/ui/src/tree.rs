//! The side bar with projects, their VMs and the chats in them, and how the lines of a tree look.
use gpui_kit::component::{
    ActiveTheme as _, Icon, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    spinner::Spinner,
    v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{ChatInfo, ProjectInfo, Role, SessionInfo, Task, TaskState};

use crate::{
    app::Maisbot,
    look::scaled,
    panels::{Kind, Part, TABS, length},
    platform,
    start::Start,
    tasks::is_idle,
    text::Language,
};

const ROW: f32 = 28.;
/// How far a line stands behind the one it belongs to.
const STEP: f32 = 14.;
/// So many chats of a VM stand in the side bar before the user asks for all.
const CHATS: usize = 5;
/// The hover of a line shows its buttons.
const GROUP: &str = "row";

/// What stands before a name, always at the same place.
#[derive(Clone, PartialEq)]
pub enum Sign {
    None,
    Icon(IconName),
    /// A VM, and whether it runs.
    Vm(bool),
    /// A task that has not begun.
    Planned,
    Works,
    Waits,
    /// The user has to answer.
    Asks,
    /// Something new that the user has not seen.
    Fresh,
    Failed,
}

impl Sign {
    pub fn of(info: &ChatInfo, fresh: bool) -> Self {
        Self::find(info.asks, info.working, info.waiting > 0, info.failed, fresh)
    }

    /// What a session has to tell for all its chats.
    pub fn of_vm(info: &SessionInfo, fresh: bool) -> Self {
        Self::find(info.asks, info.working, info.waiting > 0, info.failed, fresh)
    }

    fn find(asks: bool, works: bool, waits: bool, failed: bool, fresh: bool) -> Self {
        if asks {
            Self::Asks
        } else if works {
            Self::Works
        } else if waits {
            Self::Waits
        } else if failed {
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
            Self::Vm(true) => "vm_runs",
            Self::Vm(false) => "vm_stopped",
            Self::Planned => "task_open",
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
            Self::Vm(true) => Some(runs_dot(cx).into_any_element()),
            Self::Vm(false) => {
                Some(div().size(scaled(7.)).rounded_full().border_1().border_color(theme.muted_foreground).into_any_element())
            }
            Self::Planned => {
                Some(Icon::new(IconName::CircleDashed).xsmall().text_color(theme.muted_foreground).into_any_element())
            }
            Self::Works => Some(Spinner::new().xsmall().color(theme.muted_foreground).into_any_element()),
            Self::Waits => Some(Icon::new(IconName::Clock).xsmall().text_color(theme.muted_foreground).into_any_element()),
            Self::Asks => Some(dot(theme.yellow)),
            Self::Fresh => Some(dot(theme.primary)),
            Self::Failed => Some(Icon::new(IconName::X).xsmall().text_color(theme.danger).into_any_element()),
        };
        h_flex().w(scaled(16.)).flex_none().justify_center().children(sign)
    }
}

/// The green point of a VM that runs.
pub fn runs_dot(cx: &App) -> Div {
    div().flex_none().size(scaled(6.)).rounded_full().bg(cx.theme().success)
}

/// How a line of the tree looks.
pub struct Row {
    pub sign: Sign,
    pub label: SharedString,
    pub indent: f32,
    pub selected: bool,
    pub quiet: bool,
    /// Another color for the name.
    pub tint: Option<Hsla>,
    /// Shows and hides the lines that belong to this one.
    pub fold: Option<Button>,
    /// Stands at the end until the buttons take its place.
    pub side: Option<AnyElement>,
    pub buttons: Vec<Button>,
    /// Whether the buttons are there without a mouse on the line.
    pub open: bool,
}

impl Row {
    pub fn new(sign: Sign, label: impl Into<SharedString>, indent: f32) -> Self {
        let label = label.into();
        Self {
            sign,
            label,
            indent,
            selected: false,
            quiet: false,
            tint: None,
            fold: None,
            side: None,
            buttons: Vec::new(),
            open: false,
        }
    }

    /// The button for the name fills the line, so that it can be hit easily.
    pub fn render(self, button: Button, cx: &App) -> Div {
        let Self { sign, label, indent, selected, quiet, tint, fold, side, buttons, open } = self;
        let theme = cx.theme();
        // A button centers its own label, so the name comes as a child of full width.
        let name = h_flex().w_full().min_w_0().gap_1p5();
        // A line that only folds needs no sign.
        let name = if fold.is_some() && sign == Sign::None { name } else { name.child(sign.render(cx)) };
        let name = name.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .when(quiet, |n| n.text_color(theme.muted_foreground))
                .when_some(tint, Styled::text_color)
                .child(label),
        );
        let (active, hover) = (theme.sidebar_accent, theme.accent);
        let open = open || selected;
        let end = (side.is_some() || !buttons.is_empty()).then(|| {
            let side = side.map(|side| {
                let side = div().text_xs().text_color(theme.muted_foreground).px_1().child(side);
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
            .children(fold.map(|fold| h_flex().w(scaled(18.)).flex_none().justify_center().child(fold)))
            .child(div().flex_1().min_w_0().child(button.small().compact().text().w_full().child(name)))
            .children(end);
        // In a long list the lines would otherwise share the height of the window.
        div().w_full().h(scaled(ROW)).flex_none().px_1p5().py(px(0.5)).child(line)
    }
}

/// The chats that stand in the side bar: what goes on, what is open and the newest others. The order stays.
fn shown_chats<'a>(chats: &[&'a ChatInfo], open: Option<i64>, all: bool) -> Vec<&'a ChatInfo> {
    let busy = |chat: &ChatInfo| chat.working || chat.waiting > 0 || chat.asks || Some(chat.id) == open;
    let mut left = CHATS;
    // An empty chat is only of interest to who is in it.
    let used = chats.iter().copied().filter(|chat| chat.turns > 0 || Some(chat.id) == open);
    let fits = used.filter(|chat| {
        let fits = all || left > 0;
        left = left.saturating_sub(1);
        fits || busy(chat)
    });
    fits.collect()
}

fn age(at: i64) -> Option<AnyElement> {
    (at > 0).then(|| length(((platform::now() - at) / 60_000).max(1)).into_any_element())
}

impl Maisbot {
    fn fold(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.unfolded.remove(id) {
            self.unfolded.insert(id.into());
        }
        cx.notify();
    }

    fn fold_button(&self, id: impl Into<ElementId>, line: &str, name: &str, cx: &mut Context<Self>) -> Button {
        let open = self.unfolded.contains(line);
        let hint = format!("{}: {name}", self.language.get(if open { "fold" } else { "unfold" }));
        let icon = Icon::new(if open { IconName::ChevronDown } else { IconName::ChevronRight });
        let line = line.to_owned();
        let fold = Button::new(id).xsmall().ghost().icon(icon).tooltip(hint);
        fold.on_click(cx.listener(move |this, _, _, cx| this.fold(&line, cx)))
    }

    /// `project` is empty for the chats without one.
    pub fn toggle_archive(&mut self, project: &str, cx: &mut Context<Self>) {
        if !self.archives.remove(project) {
            self.archives.insert(project.into());
        }
        cx.notify();
    }

    /// Whether something lies over the open chat.
    fn is_covered(&self) -> bool {
        self.panel.is_some() || self.picker.is_some() || self.starting().is_some()
    }

    fn shows_panel(&self, kind: &Kind) -> bool {
        self.panel.as_ref().is_some_and(|panel| panel.kind == *kind)
    }

    fn is_fresh(&self, session: &str) -> bool {
        self.overview().chats.iter().any(|chat| chat.session == session && self.unseen.contains(&chat.id))
    }

    pub fn edits(&self, project: &str) -> bool {
        self.projects().iter().any(|info| info.id == project && info.role >= Role::Editor)
    }

    fn more_button(&self, id: impl Into<ElementId>, kind: Kind, name: &str, cx: &mut Context<Self>) -> Button {
        let hint = format!("{}: {name}", self.language.get("settings"));
        let more = Button::new(id).small().ghost().icon(Icon::new(IconName::Ellipsis)).tooltip(hint);
        more.on_click(cx.listener(move |this, _, window, cx| this.open_panel(kind.clone(), window, cx)))
    }

    fn project_row(&self, ix: usize, project: &ProjectInfo, touch: bool, cx: &mut Context<Self>) -> Div {
        let open = self.unfolded.contains(&project.id);
        // A folded project speaks for everything in it.
        let mine = |info: &&SessionInfo| !open && info.project == project.id && !info.archived;
        let sessions: Vec<_> = self.overview().sessions.iter().filter(mine).collect();
        let signs: Vec<_> = sessions.iter().map(|info| Sign::of_vm(info, self.is_fresh(&info.id))).collect();
        let order = [Sign::Asks, Sign::Works, Sign::Waits, Sign::Fresh];
        let sign = order.into_iter().find(|sign| signs.contains(sign));
        let sign = sign.or_else(|| sessions.iter().any(|info| info.runs).then_some(Sign::Vm(true)));
        let state = sign.as_ref().and_then(|sign| sign.name(self.language));
        let id = project.id.clone();
        let button = Button::new(("project", ix)).accessibility_label(labelled(&project.name, state));
        let button = button.on_click(cx.listener(move |this, _, window, cx| {
            // A second click folds it.
            if this.shows_panel(&Kind::Project(id.clone())) {
                return this.fold(&id, cx);
            }
            this.open_project(&id, Part::Sessions, window, cx);
        }));
        let new = (project.role >= Role::Editor).then(|| {
            let id = project.id.clone();
            // With the name, because screen readers only have this text.
            let hint = self.language.get(if project.machine { "new_vm" } else { "new_chat" });
            let hint = format!("{hint}: {}", project.name);
            let new = Button::new(("project-new", ix)).small().ghost().icon(Icon::new(IconName::Plus)).tooltip(hint);
            new.on_click(cx.listener(move |this, _, window, cx| this.prepare(Start::Session(id.clone()), window, cx)))
        });
        let kind = Kind::Project(project.id.clone());
        let selected = self.shows_panel(&kind) || self.starting() == Some(Start::Session(project.id.clone()));
        let more = self.more_button(("project-more", ix), kind, &project.name, cx);
        let look = Row {
            selected,
            fold: Some(self.fold_button(("project-fold", ix), &project.id, &project.name, cx)),
            side: sign.map(|sign| sign.render(cx).into_any_element()),
            buttons: std::iter::once(more).chain(new).collect(),
            open: touch,
            quiet: true,
            ..Row::new(Sign::None, project.name.clone(), 0.)
        };
        div().w_full().flex_none().pt_2().child(look.render(button, cx))
    }

    /// What is in a project: its planner, its VMs with what belongs to them, and its archive.
    fn project_lines(&self, project: &ProjectInfo, touch: bool, cx: &mut Context<Self>) -> Vec<Div> {
        let mut sessions: Vec<_> = self.overview().sessions.iter().enumerate().collect();
        sessions.retain(|(_, info)| info.project == project.id);
        // VMs keep their place, so that they are found by name. Chats without one come like all chats, the last one first.
        match project.machine {
            true => sessions.sort_by_cached_key(|(ix, info)| (!info.planner, name_key(&info.title), *ix)),
            false => sessions.sort_by_key(|(ix, info)| std::cmp::Reverse((info.planner, info.at, *ix))),
        }
        let (old, now): (Vec<_>, Vec<_>) = sessions.into_iter().partition(|(_, info)| info.archived);
        let mut rows = Vec::new();
        let line = |rows: &mut Vec<Div>, ix: usize, info: &SessionInfo, cx: &mut Context<Self>| {
            if info.planner || project.machine {
                rows.push(self.vm_row(ix, info, touch, cx));
                if self.unfolded.contains(&info.id) {
                    rows.extend(self.vm_lines(ix, info, touch, cx));
                }
            } else {
                rows.push(self.talk_row(ix, info, STEP, touch, cx));
            }
        };
        for (ix, info) in now {
            line(&mut rows, ix, info, cx);
        }
        // Without a VM a task has its place here until it begins.
        let known = |task: &Task| project.machine && task.session.is_some();
        let tasks = self.overview().tasks.iter().filter(|task| task.project == project.id && !known(task));
        rows.extend(tasks.filter(|task| is_planned(task)).map(|task| self.task_row(task, STEP, touch, cx)));
        if !old.is_empty() {
            rows.push(self.archive_row(&project.id, old.len(), STEP, cx));
            if self.archives.contains(&project.id) {
                for (ix, info) in old {
                    line(&mut rows, ix, info, cx);
                }
            }
        }
        rows
    }

    fn archive_row(&self, project: &str, count: usize, indent: f32, cx: &mut Context<Self>) -> Div {
        let icon = if self.archives.contains(project) { IconName::ChevronDown } else { IconName::ChevronRight };
        let label = format!("{} ({count})", self.language.get("archive"));
        let id = project.to_owned();
        let button = Button::new(SharedString::from(format!("archive-{project}"))).accessibility_label(label.clone());
        let button = button.on_click(cx.listener(move |this, _, _, cx| this.toggle_archive(&id, cx)));
        Row { quiet: true, ..Row::new(Sign::Icon(icon), label, indent) }.render(button, cx)
    }

    /// A VM, or the planner of a project, which looks alike.
    fn vm_row(&self, ix: usize, info: &SessionInfo, touch: bool, cx: &mut Context<Self>) -> Div {
        let kind = Kind::Session(info.id.clone());
        let open = self.unfolded.contains(&info.id);
        let shown = !self.is_covered() && self.chat.as_ref().is_some_and(|chat| chat.session == info.id);
        let name = if info.planner { self.language.get("planner") } else { info.title.clone().into() };
        let used = self.overview().chats.iter().filter(|chat| chat.session == info.id && chat.turns > 0).count();
        let news = Sign::of_vm(info, self.is_fresh(&info.id));
        // An old failure is only of interest at its chat.
        let news = (!open && !matches!(news, Sign::None | Sign::Failed)).then_some(news);
        let sign = if info.planner {
            Sign::Icon(IconName::ListTodo)
        } else if info.archived {
            Sign::Icon(IconName::Archive)
        } else {
            Sign::Vm(info.runs)
        };
        let state: Vec<_> = [Some(&sign), news.as_ref()].into_iter().flatten().filter_map(|s| s.name(self.language)).collect();
        let state = (!state.is_empty()).then(|| state.join(", ").into());
        let id = info.id.clone();
        let button = Button::new(("session", ix)).accessibility_label(labelled(&name, state));
        let button = button.on_click(cx.listener(move |this, _, window, cx| {
            // A second click folds it.
            let shown = !this.is_covered() && this.chat.as_ref().is_some_and(|chat| chat.session == id);
            if shown {
                return this.fold(&id, cx);
            }
            this.unfolded.insert(id.clone());
            this.open(id.clone(), window, cx);
        }));
        // An empty one has nothing to show, but its name stays in line with the others.
        let planned = self.overview().tasks.iter().any(|task| task.session.as_ref() == Some(&info.id) && is_planned(task));
        let fold = self.fold_button(("session-fold", ix), &info.id, &name, cx);
        let fold = if used == 0 && !planned && !shown { fold.invisible() } else { fold };
        let edits = self.edits(&info.project);
        let mut buttons = Vec::new();
        if !info.planner {
            buttons.extend(self.power_button("session-power", info, true, cx));
            buttons.push(self.more_button(("session-more", ix), kind.clone(), &name, cx));
        }
        let look = Row {
            // An open VM shows which of its chats is on the screen.
            selected: self.shows_panel(&kind) || (shown && !open),
            fold: Some(fold),
            side: news.map(|sign| sign.render(cx).into_any_element()),
            buttons,
            open: touch,
            quiet: used == 0 && !shown,
            ..Row::new(sign, name.clone(), STEP)
        };
        let row = look.render(button, cx);
        if !edits || info.archived {
            return row;
        }
        let hint = format!("{}: {name}", self.language.get("new_chat"));
        let new = Button::new(("session-new", ix)).small().ghost().icon(Icon::new(IconName::Plus)).tooltip(hint);
        let session = info.id.clone();
        let new = new.on_click(cx.listener(move |this, _, _, cx| this.new_chat(session.clone(), cx)));
        h_flex().w_full().flex_none().child(div().flex_1().min_w_0().child(row)).child(div().flex_none().pr_2().child(new))
    }

    /// The tasks and chats of a VM.
    fn vm_lines(&self, ix: usize, info: &SessionInfo, touch: bool, cx: &mut Context<Self>) -> Vec<Div> {
        let indent = 2.5 * STEP;
        let mut rows = Vec::new();
        if is_idle(info) && self.edits(&info.project) {
            let days = (platform::now() - info.at) / (24 * 60 * 60 * 1000);
            let text = |key| self.language.get(key);
            let unused = format!("{days} {} {}", text("days"), text("unused"));
            let label = format!("{}?", text("to_archive"));
            let kind = Kind::Session(info.id.clone());
            let button = Button::new(("session-idle", ix)).accessibility_label(format!("{unused}. {label}"));
            let button = button.on_click(cx.listener(move |this, _, window, cx| this.open_panel(kind.clone(), window, cx)));
            let side = Some(format!("{days} {}", text("days")).into_any_element());
            rows.push(Row { quiet: true, side, ..Row::new(Sign::Icon(IconName::Archive), label, indent) }.render(button, cx));
        }
        let chats = self.chats_of(&info.id);
        let open = self.chat.as_ref().filter(|chat| chat.session == info.id).map(|chat| chat.id);
        let all = self.all_chats.contains(&info.id);
        let shown = shown_chats(&chats, open, all);
        let (busy, calm): (Vec<_>, Vec<_>) = shown.iter().partition(|chat| chat.working || chat.waiting > 0);
        rows.extend(busy.into_iter().map(|chat| self.chat_row(chat, indent, touch, cx)));
        let tasks = self.overview().tasks.iter();
        let tasks = tasks.filter(|task| task.session.as_ref() == Some(&info.id) && is_planned(task));
        rows.extend(tasks.map(|task| self.task_row(task, indent, touch, cx)));
        rows.extend(calm.into_iter().map(|chat| self.chat_row(chat, indent, touch, cx)));
        let count = chats.iter().filter(|chat| chat.turns > 0).count();
        if shown_chats(&chats, open, false).len() < shown_chats(&chats, open, true).len() {
            let text = |key| self.language.get(key);
            let label = if all { text("fewer_chats") } else { format!("{} {count} {}", text("all_of"), text("chats")).into() };
            let id = info.id.clone();
            let button = Button::new(("session-all", ix)).accessibility_label(label.clone());
            let button = button.on_click(cx.listener(move |this, _, _, cx| {
                if !this.all_chats.remove(&id) {
                    this.all_chats.insert(id.clone());
                }
                cx.notify();
            }));
            rows.push(Row { quiet: true, ..Row::new(Sign::None, label, indent) }.render(button, cx));
        }
        rows
    }

    fn chat_row(&self, chat: &ChatInfo, indent: f32, touch: bool, cx: &mut Context<Self>) -> Div {
        let kind = Kind::Chat(chat.session.clone(), chat.id);
        let shown = !self.is_covered() && self.chat.as_ref().is_some_and(|open| open.id == chat.id);
        let task = self.overview().tasks.iter().find(|task| task.chat == Some(chat.id));
        let name = self.chat_name(chat);
        let mut sign = Sign::of(chat, self.unseen.contains(&chat.id));
        let state = sign.name(self.language);
        let quiet = sign == Sign::None && !shown;
        if sign == Sign::None {
            let done = task.is_some_and(|task| task.state == TaskState::Done);
            sign = Sign::Icon(if done { IconName::Check } else { IconName::MessageSquare });
        }
        let side = if chat.working {
            Some(self.language.get("task_running").into_any_element())
        } else if chat.waiting > 0 {
            Some(self.language.get("task_open").into_any_element())
        } else {
            age(chat.at).filter(|_| chat.turns > 0)
        };
        let key = chat.id as usize;
        let (session, id) = (chat.session.clone(), chat.id);
        let button = Button::new(("chat", key)).accessibility_label(labelled(&name, state));
        let button = button.on_click(cx.listener(move |this, _, window, cx| this.open_chat(session.clone(), id, window, cx)));
        let more = self.edits_session(&chat.session).then(|| self.more_button(("chat-more", key), kind.clone(), &name, cx));
        let look = Row {
            selected: self.shows_panel(&kind) || shown,
            side,
            // On a phone they come with the open chat.
            buttons: if touch && !shown { Vec::new() } else { more.into_iter().collect() },
            quiet,
            ..Row::new(sign, name, indent)
        };
        look.render(button, cx)
    }

    fn edits_session(&self, session: &str) -> bool {
        self.overview().sessions.iter().any(|info| info.id == session && self.edits(&info.project))
    }

    /// A task that has not begun. Later its chat stands here.
    fn task_row(&self, task: &Task, indent: f32, touch: bool, cx: &mut Context<Self>) -> Div {
        let edits = self.edits(&task.project);
        let (sign, state) = match task.state {
            TaskState::Failed => (Sign::Failed, "task_failed"),
            TaskState::Queued => (Sign::Waits, "task_open"),
            _ => (Sign::Planned, "task_open"),
        };
        let state = self.language.get(state);
        let key = task.id as usize;
        let button = Button::new(("task", key)).accessibility_label(labelled(&task.title, Some(state.clone())));
        let own = task.clone();
        let button = button.on_click(cx.listener(move |this, _, window, cx| {
            if edits {
                return this.show_task(&own.project, Some(&own), window, cx);
            }
            this.open_project(&own.project, Part::Tasks, window, cx);
        }));
        let start = (edits && task.state != TaskState::Queued && self.chosen_ai().is_some()).then(|| {
            let hint = format!("{}: {}", self.language.get("start"), task.title);
            let (project, id) = (task.project.clone(), task.id);
            let start = Button::new(("task-play", key)).small().ghost().icon(Icon::new(IconName::Play)).tooltip(hint);
            start.on_click(cx.listener(move |this, _, _, cx| this.start_tasks(project.clone(), vec![id], cx)))
        });
        let look = Row {
            side: Some(state.into_any_element()),
            buttons: if touch { Vec::new() } else { start.into_iter().collect() },
            quiet: true,
            ..Row::new(sign, task.title.clone(), indent)
        };
        look.render(button, cx)
    }

    /// A chat without a VM, which is all there is in its session.
    fn talk_row(&self, ix: usize, info: &SessionInfo, indent: f32, touch: bool, cx: &mut Context<Self>) -> Div {
        let kind = Kind::Session(info.id.clone());
        let shown = !self.is_covered() && self.chat.as_ref().is_some_and(|chat| chat.session == info.id);
        let sign = Sign::of_vm(info, self.is_fresh(&info.id));
        let id = info.id.clone();
        let button = Button::new(("session", ix)).accessibility_label(labelled(&info.title, sign.name(self.language)));
        let button = button.on_click(cx.listener(move |this, _, window, cx| this.open(id.clone(), window, cx)));
        let more = self.more_button(("session-more", ix), kind.clone(), &info.title, cx);
        let quiet = sign == Sign::None && !shown;
        let look = Row {
            selected: self.shows_panel(&kind) || shown,
            side: age(info.at),
            // On a phone it comes with the open chat.
            buttons: if touch && !shown { Vec::new() } else { vec![more] },
            quiet,
            ..Row::new(if sign == Sign::None { Sign::Icon(IconName::MessageSquare) } else { sign }, info.title.clone(), indent)
        };
        look.render(button, cx)
    }

    /// `touch` if there is no mouse that could show more.
    pub fn render_sidebar(&self, touch: bool, window: &Window, cx: &mut Context<Self>) -> Div {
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

        let automations = Button::new("automations").accessibility_label(text("automations"));
        let automations = automations.on_click(cx.listener(|this, _, window, cx| this.open_panel(Kind::Automations, window, cx)));
        let automations =
            look(IconName::CalendarClock, "automations", self.shows_panel(&Kind::Automations)).render(automations, cx);

        let mut rows = Vec::new();
        for (ix, project) in self.projects().iter().enumerate().filter(|(_, project)| !project.chats) {
            rows.push(self.project_row(ix, project, touch, cx));
            if self.unfolded.contains(&project.id) {
                rows.extend(self.project_lines(project, touch, cx));
            }
        }
        let chatty = |info: &SessionInfo| self.projects().iter().any(|project| project.chats && project.id == info.project);
        let mut talks: Vec<_> = self.overview().sessions.iter().enumerate().filter(|(_, info)| chatty(info)).collect();
        // Who was used last stands first.
        talks.sort_by_key(|(ix, info)| std::cmp::Reverse((info.at, *ix)));
        let (old, talks): (Vec<_>, Vec<_>) = talks.into_iter().partition(|(_, info)| info.archived);
        let mut talks: Vec<_> = talks.into_iter().map(|(ix, info)| self.talk_row(ix, info, 0., touch, cx)).collect();
        if !old.is_empty() {
            talks.push(self.archive_row("", old.len(), 0., cx));
            if self.archives.contains("") {
                talks.extend(old.into_iter().map(|(ix, info)| self.talk_row(ix, info, 0., touch, cx)));
            }
        }
        let chats = self.hint(text("chats_alone"), cx).flex_none().pl(scaled(10.)).pt_4().pb_1();
        let room = crate::frame::room(window);
        let head = h_flex().flex_none().h(scaled(crate::app::BAR)).gap(scaled(4.));
        let head = self.moves_window(head, cx).map(|head| if room > px(0.) { head.pl(room) } else { head.pl(scaled(8.)) });
        let open = self.panel.as_ref().is_some_and(|panel| TABS.iter().any(|(kind, _)| *kind == panel.kind));
        let settings = Button::new("settings").small().ghost().icon(IconName::Settings).tooltip(text("settings"));
        let settings =
            settings.selected(open).on_click(cx.listener(|this, _, window, cx| this.open_panel(Kind::Settings, window, cx)));
        // Beside the buttons of the window it stands in the middle, otherwise in line with the list below.
        let name = h_flex().flex_1().gap(scaled(4.)).when(room > px(0.), |name| name.justify_center());
        let name = name.child(crate::logo::small(cx)).child(div().text_sm().child("Maisbot"));
        let head = head.child(name).child(settings).pr_1p5();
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
            .child(automations)
            .when(rows.is_empty(), |list| list.child(self.hint(text("no_projects"), cx).pl(scaled(10.)).pt_4()))
            .children(rows)
            .when(!talks.is_empty(), |list| list.child(chats).children(talks));
        v_flex().size_full().bg(cx.theme().sidebar).child(head).child(list).child(self.render_foot(cx))
    }
}

/// What names are sorted by: without upper case, and 2 before 10.
pub fn name_key(name: &str) -> Vec<(u64, String)> {
    let name = name.trim().to_lowercase();
    let mut key = vec![(0_u64, String::new())];
    let mut digits = false;
    for c in name.chars() {
        match c.to_digit(10) {
            Some(digit) => {
                if !digits {
                    key.push((0, String::new()));
                }
                let number = &mut key.last_mut().expect("never empty").0;
                *number = number.saturating_mul(10).saturating_add(digit.into());
            }
            None => key.last_mut().expect("never empty").1.push(c),
        }
        digits = c.is_ascii_digit();
    }
    key
}

fn labelled(name: &str, state: Option<SharedString>) -> SharedString {
    match state {
        Some(state) => format!("{name}, {state}").into(),
        None => name.to_owned().into(),
    }
}

/// Whether the task has no chat yet that could stand for it.
fn is_planned(task: &Task) -> bool {
    task.chat.is_none() && !matches!(task.state, TaskState::Running | TaskState::Done)
}

#[cfg(test)]
mod tests {
    use super::{CHATS, ChatInfo, name_key, shown_chats};

    #[test]
    fn names_are_sorted_as_people_do() {
        let mut names = ["VM 10", "zebra", "vm 2", "Alpha", "VM", "build-3b", "build-3a", "2 first"];
        names.sort_by_cached_key(|name| name_key(name));
        assert_eq!(names, ["2 first", "Alpha", "build-3a", "build-3b", "VM", "vm 2", "VM 10", "zebra"]);
    }

    #[test]
    fn only_the_newest_chats_and_what_goes_on_are_shown() {
        let chat = |id: i64| ChatInfo { id, turns: 1, ..Default::default() };
        let mut chats: Vec<_> = (1..=8).map(chat).collect();
        chats[7].waiting = 1;
        chats.push(ChatInfo { id: 9, ..Default::default() });
        let chats: Vec<_> = chats.iter().collect();
        let ids = |open, all| shown_chats(&chats, open, all).iter().map(|chat| chat.id).collect::<Vec<_>>();
        assert_eq!(ids(None, false), [1, 2, 3, 4, 5, 8]);
        assert_eq!(ids(Some(7), false), [1, 2, 3, 4, 5, 7, 8]);
        // An empty one is only there for who is in it.
        assert_eq!((ids(None, true).len(), ids(Some(9), true).len(), CHATS), (8, 9, 5));
    }
}
