//! The page of a project beside its planner: the list of tasks and the sessions.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    h_flex,
    input::{Input, InputState, Textarea, TextareaState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Call, Task, TaskState};

use crate::{
    app::{Maisbot, Pending},
    look::scaled,
    panels::length,
    platform,
    start::Start,
    tree::Sign,
};

/// The fields for a new task or for one that changes.
pub struct TasksView {
    title: Entity<InputState>,
    text: Entity<TextareaState>,
    independent: bool,
    /// Without a number it is a new one.
    open: Option<Option<i64>>,
}

impl TasksView {
    pub fn new(window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        let title = cx.new(|cx| InputState::new(window, cx));
        let text = cx.new(|cx| TextareaState::new(window, cx).auto_grow(4, 16));
        Self { title, text, independent: false, open: None }
    }

    pub fn close(&mut self) {
        self.open = None;
    }
}

impl Maisbot {
    /// The project whose page is open.
    pub fn planned_project(&self) -> Option<String> {
        self.current().filter(|info| info.planner).map(|info| info.project.clone())
    }

    fn project_tasks(&self) -> Vec<Task> {
        let Some(project) = self.planned_project() else { return Vec::new() };
        self.overview().tasks.iter().filter(|task| task.project == project).cloned().collect()
    }

    fn edit_task(&mut self, task: Option<&Task>, window: &mut Window, cx: &mut Context<Self>) {
        let (title, text) = task.map(|task| (task.title.clone(), task.text.clone())).unwrap_or_default();
        self.tasks.title.update(cx, |state, cx| {
            state.set_value(title, window, cx);
            state.focus(window, cx);
        });
        self.tasks.text.update(cx, |state, cx| state.set_value(text, window, cx));
        self.tasks.independent = task.is_some_and(|task| task.after.is_none());
        self.tasks.open = Some(task.map(|task| task.id));
        self.error = None;
        cx.notify();
    }

    fn save_task(&mut self, cx: &mut Context<Self>) {
        let (Some(project), Some(id)) = (self.planned_project(), self.tasks.open) else { return };
        let title = self.tasks.title.read(cx).value().trim().to_owned();
        let text = self.tasks.text.read(cx).value().trim().to_owned();
        self.error = None;
        self.call(Call::SaveTask { project, id, title, text, independent: self.tasks.independent }, Pending::Task);
        cx.notify();
    }

    fn start_tasks(&mut self, ids: Vec<i64>, cx: &mut Context<Self>) {
        let (Some(project), Some(ai)) = (self.planned_project(), self.chosen_ai()) else { return };
        let (ai, model) = (ai.id.clone(), self.chosen_model(ai));
        self.error = None;
        self.call(Call::StartTasks { project, ids, ai, model }, Pending::Nothing);
        cx.notify();
    }

    fn stop_tasks_button(&self, id: &'static str, cx: &mut Context<Self>) -> Button {
        let button = Button::new(id).small().danger().label(self.language.get("stop_all"));
        button.on_click(cx.listener(|this, _, _, _| {
            if let Some(project) = this.planned_project() {
                this.call(Call::StopTasks { project }, Pending::Nothing);
            }
        }))
    }

    fn start_tasks_button(&self, id: &'static str, cx: &mut Context<Self>) -> Button {
        let button = Button::new(id).small().primary().label(self.language.get("start_all")).disabled(self.send.is_none());
        button.on_click(cx.listener(|this, _, _, cx| this.start_tasks(Vec::new(), cx)))
    }

    /// Above the field for messages: how far the plan is.
    pub fn render_task_bar(&self, cx: &mut Context<Self>) -> Option<Div> {
        let text = |key| self.language.get(key);
        let tasks = self.project_tasks();
        let runs: Vec<_> = tasks.iter().filter(|task| task.state == TaskState::Running).collect();
        let open = tasks.iter().filter(|task| task.state == TaskState::Open).count();
        let label = if let Some(first) = runs.first() {
            let done = tasks.iter().filter(|task| task.state == TaskState::Done).count();
            format!("{}/{} · {} {}", done + 1, tasks.len(), first.title, text("task_running"))
        } else if open > 0 {
            format!("{open} {}", text(if open == 1 { "task_planned" } else { "tasks_planned" }))
        } else {
            return None;
        };
        let show = Button::new("tasks-show").small().ghost().label(text("show"));
        let show = show.on_click(cx.listener(|this, _, _, cx| this.show_tasks(cx)));
        let main = self.may_edit().then(|| {
            if runs.is_empty() { self.start_tasks_button("bar-start", cx) } else { self.stop_tasks_button("bar-stop", cx) }
        });
        let bar = h_flex().w_full().px_4().py_1().gap_2().border_t_1().border_color(cx.theme().border);
        Some(bar.child(div().flex_1().min_w_0().truncate().text_sm().child(label)).child(show).children(main))
    }

    /// The planner before its first message.
    pub fn render_new_plan(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let session = self.may_edit().then(|| {
            let button = Button::new("plan-session").small().label(text("new_session"));
            button.on_click(cx.listener(|this, _, window, cx| {
                if let Some(project) = this.planned_project() {
                    this.prepare(Start::Session(project), window, cx);
                }
            }))
        });
        let form = v_flex()
            .w_full()
            .max_w(scaled(560.))
            .gap_3()
            .items_center()
            .child(crate::newyear::mascot(cx))
            .child(div().text_xl().text_center().child(text("plan_title")))
            .child(self.hint(text("plan_hint"), cx).text_center())
            .children(session);
        let page = v_flex().id("new-plan").w_full().flex_1().min_h_0().p_4().overflow_y_scroll();
        page.items_center().justify_center().child(form)
    }

    fn render_task_form(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let label = |key| div().text_xs().text_color(cx.theme().muted_foreground).child(text(key));
        let save = Button::new("task-save").small().primary().label(text("save"));
        let save = save.on_click(cx.listener(|this, _, _, cx| this.save_task(cx)));
        let cancel = Button::new("task-cancel").small().ghost().label(text("cancel"));
        let cancel = cancel.on_click(cx.listener(|this, _, _, cx| {
            this.tasks.close();
            cx.notify();
        }));
        let independent = Checkbox::new("task-independent").checked(self.tasks.independent).label(text("independent"));
        let independent = independent.on_click(cx.listener(|this, on: &bool, _, cx| {
            this.tasks.independent = *on;
            cx.notify();
        }));
        let field = Textarea::new(&self.tasks.text).aria_label(text("task_text"));
        v_flex()
            .w_full()
            .p_3()
            .gap_2()
            .border_1()
            .border_color(cx.theme().primary)
            .rounded_md()
            .child(label("task_title"))
            .child(Input::new(&self.tasks.title).aria_label(text("task_title")))
            .child(label("task_text"))
            .child(field)
            .child(independent)
            .child(self.hint(text("independent_hint"), cx).text_xs())
            .child(h_flex().gap_2().child(save).child(cancel))
    }

    fn render_task(&self, first: bool, task: &Task, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let theme = cx.theme();
        let (muted, border) = (theme.muted_foreground, theme.border);
        let (color, state) = match task.state {
            TaskState::Open => (muted.opacity(0.4), "task_open"),
            TaskState::Queued => (theme.warning, "task_queued"),
            TaskState::Running => (theme.primary, "task_running"),
            TaskState::Done => (theme.success, "task_done"),
            TaskState::Failed => (theme.danger, "task_failed"),
        };
        let (id, key) = (task.id, task.id as usize);
        let waits = matches!(task.state, TaskState::Open | TaskState::Failed);
        let edits = self.may_edit();
        let watch = task.session.clone().map(|session| {
            let button = Button::new(("task-show", key)).small().ghost().label(text("show"));
            button.on_click(cx.listener(move |this, _, window, cx| this.open(session.clone(), window, cx)))
        });
        let start = (edits && waits).then(|| {
            let label = text(if task.state == TaskState::Failed { "again" } else { "start" });
            let button = Button::new(("task-start", key)).small().label(label);
            button.on_click(cx.listener(move |this, _, _, cx| this.start_tasks(vec![id], cx)))
        });
        let change = (edits && (waits || task.state == TaskState::Queued)).then(|| {
            let task = task.clone();
            let button = Button::new(("task-edit", key)).small().ghost().label(text("edit"));
            button.on_click(cx.listener(move |this, _, window, cx| this.edit_task(Some(&task), window, cx)))
        });
        let delete = (edits && task.state != TaskState::Running).then(|| {
            let project = task.project.clone();
            let button = Button::new(("task-delete", key)).small().ghost().label(text("delete"));
            button.on_click(cx.listener(move |this, _, _, _| {
                this.call(Call::DeleteTask { project: project.clone(), id }, Pending::Nothing);
            }))
        });
        let head = h_flex()
            .w_full()
            .gap_2()
            .flex_wrap()
            .child(div().flex_none().size_2().rounded_full().bg(color))
            .child(div().font_weight(FontWeight::BOLD).child(SharedString::from(task.title.clone())))
            .child(div().text_sm().text_color(muted).child(text(state)))
            .child(div().flex_1())
            .children(watch)
            .children(start)
            .children(change)
            .children(delete);
        // What is done needs less room.
        let body = (!task.text.is_empty() && task.state != TaskState::Done)
            .then(|| div().text_sm().text_color(muted).line_clamp(6).child(SharedString::from(task.text.clone())));
        let beside = (!first && task.after.is_none() && task.state != TaskState::Done)
            .then(|| div().text_xs().text_color(muted).child(text("independent")));
        v_flex().w_full().gap_1().p_3().border_1().border_color(border).rounded_md().child(head).children(body).children(beside)
    }

    pub fn render_tasks(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let tasks = self.project_tasks();
        let active = tasks.iter().any(|task| matches!(task.state, TaskState::Running | TaskState::Queued));
        let waiting = tasks.iter().any(|task| matches!(task.state, TaskState::Open | TaskState::Failed));
        let bar = self.may_edit().then(|| {
            let new = Button::new("task-new").small().label(text("new_task"));
            let new = new.on_click(cx.listener(|this, _, window, cx| this.edit_task(None, window, cx)));
            let model = waiting.then(|| self.model_button(cx)).flatten();
            h_flex()
                .w_full()
                .gap_2()
                .flex_wrap()
                .child(new)
                .child(div().flex_1())
                .children(model)
                .children(waiting.then(|| self.start_tasks_button("tasks-start", cx)))
                .children(active.then(|| self.stop_tasks_button("tasks-stop", cx)))
        });
        let mut rows = Vec::new();
        for (ix, task) in tasks.iter().enumerate() {
            rows.push(if self.tasks.open == Some(Some(task.id)) {
                self.render_task_form(cx)
            } else {
                self.render_task(ix == 0, task, cx)
            });
        }
        let new = (self.tasks.open == Some(None)).then(|| self.render_task_form(cx));
        let hint = self.hint(text(if tasks.is_empty() { "no_tasks" } else { "tasks_hint" }), cx);
        let list = v_flex().w_full().max_w(scaled(900.)).gap_3().children(bar).child(hint).children(rows).children(new);
        v_flex().id("tasks").size_full().p_4().items_start().overflow_y_scroll().child(list)
    }

    pub fn render_sessions(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let project = self.planned_project();
        let mine = |info: &&maisbot_api::SessionInfo| !info.planner && Some(&info.project) == project.as_ref();
        let (hover, muted) = (cx.theme().accent, cx.theme().muted_foreground);
        let mut sessions: Vec<_> = self.overview().sessions.iter().rev().filter(mine).collect();
        // The same order as in the side bar.
        sessions.sort_by_key(|info| std::cmp::Reverse(info.at));
        let (old, new): (Vec<_>, Vec<_>) = sessions.into_iter().partition(|info| info.archived);
        let archive = (!old.is_empty()).then(|| {
            let button = Button::new("sessions-archive").small().ghost().selected(self.archive_open);
            let button = button.label(format!("{} ({})", text("archive"), old.len()));
            button.on_click(cx.listener(|this, _, _, cx| {
                this.archive_open = !this.archive_open;
                cx.notify();
            }))
        });
        let shown = if self.archive_open { old } else { new };
        let rows = shown.into_iter().enumerate().map(|(ix, info)| {
            let away = !info.archived;
            let put = self.may_edit().then(|| {
                let id = info.id.clone();
                let label = text(if away { "to_archive" } else { "from_archive" });
                let button = Button::new(("session-archive", ix)).small().ghost().label(label);
                button.on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.archive(id.clone(), away, cx);
                }))
            });
            let id = info.id.clone();
            let state = match info.saved {
                Some(number) => format!("{} {number}", text("state")).into(),
                None => SharedString::default(),
            };
            h_flex()
                .id(("session-line", ix))
                .w_full()
                .h(scaled(34.))
                .pl_1()
                .pr_1()
                .gap_2()
                .text_sm()
                .rounded_md()
                .cursor_pointer()
                .hover(|row| row.bg(hover))
                .child(Sign::of(info, false).render(cx))
                .child(div().flex_1().min_w_0().truncate().child(info.title.clone()))
                .child(div().text_xs().text_color(muted).child(state))
                .children(info.device.clone().map(|device| div().text_xs().text_color(muted).child(device)))
                .children((info.at > 0).then(|| {
                    let age = length(((platform::now() - info.at) / 60_000).max(1));
                    div().w(scaled(44.)).flex_none().text_right().text_xs().text_color(muted).child(age)
                }))
                .children(put)
                .on_click(cx.listener(move |this, _, window, cx| this.open(id.clone(), window, cx)))
        });
        let rows: Vec<_> = rows.collect();
        let new = self.may_edit().then(|| {
            let button = Button::new("sessions-new").small().label(text("new_session"));
            button.on_click(cx.listener(|this, _, window, cx| {
                if let Some(project) = this.planned_project() {
                    this.prepare(Start::Session(project), window, cx);
                }
            }))
        });
        let list = v_flex()
            .w_full()
            .max_w(scaled(900.))
            .gap_0p5()
            .items_start()
            .child(h_flex().w_full().pb_2().gap_2().children(new).children(archive));
        let empty = rows.is_empty().then(|| self.hint(text("no_sessions"), cx));
        let page = v_flex().id("sessions").size_full().p_4().items_start().overflow_y_scroll();
        page.child(list.children(empty).children(rows))
    }
}
