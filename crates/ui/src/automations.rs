//! The page of a project with the work that begins by itself.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState, Textarea, TextareaState},
    switch::Switch,
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Automation, Call, Trigger};

use crate::{
    access::ago,
    app::{Maisbot, Pending},
    look::scaled,
    platform,
    text::Language,
};

/// The key of each choice.
const KINDS: [&str; 4] = ["when_time", "when_every", "when_task", "when_service"];
const DAYS: [&str; 7] = ["day_1", "day_2", "day_3", "day_4", "day_5", "day_6", "day_7"];

/// The fields for a new automation or for one that changes.
pub struct AutomationsView {
    name: Entity<InputState>,
    text: Entity<TextareaState>,
    time: Entity<InputState>,
    hours: Entity<InputState>,
    kind: usize,
    days: Vec<u8>,
    open: Option<i64>,
}

fn kind(trigger: &Trigger) -> usize {
    match trigger {
        Trigger::Time { .. } => 0,
        Trigger::Every { .. } => 1,
        Trigger::TaskDone => 2,
        Trigger::ServiceFailed => 3,
    }
}

/// Minutes since midnight of a time like `6`, `6:30` or `06.30`.
fn minutes(text: &str) -> Option<u16> {
    let (hour, minute) = text.trim().split_once([':', '.']).unwrap_or((text.trim(), "0"));
    let (hour, minute): (u16, u16) = (hour.trim().parse().ok()?, minute.trim().parse().ok()?);
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

fn clock(at: u16) -> String {
    format!("{:02}:{:02}", at / 60, at % 60)
}

fn when(trigger: &Trigger, language: Language) -> String {
    let text = |key| language.get(key);
    match trigger {
        Trigger::Time { at, days, .. } => {
            let names: Vec<_> = (1..=7).filter(|day| days.contains(day)).map(|day| text(DAYS[day as usize - 1])).collect();
            let days = if names.len() == 7 { text("daily").to_string() } else { names.join(", ") };
            format!("{days} {}", clock(*at))
        }
        Trigger::Every { hours: 1 } => text("each_hour").to_string(),
        Trigger::Every { hours } => text("each_hours").replace("{}", &hours.to_string()),
        Trigger::TaskDone => text("when_task").to_string(),
        Trigger::ServiceFailed => text("when_service").to_string(),
    }
}

impl AutomationsView {
    pub fn new(window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        Self {
            name: cx.new(|cx| InputState::new(window, cx)),
            text: cx.new(|cx| TextareaState::new(window, cx).auto_grow(4, 16)),
            time: cx.new(|cx| InputState::new(window, cx)),
            hours: cx.new(|cx| InputState::new(window, cx)),
            kind: 0,
            days: Vec::new(),
            open: None,
        }
    }

    pub fn close(&mut self) {
        self.open = None;
    }

    /// The key of what is missing if it cannot be saved yet.
    fn read(&self, cx: &App) -> Result<Trigger, &'static str> {
        match self.kind {
            0 if self.days.is_empty() => Err("days_missing"),
            0 => {
                let at = minutes(&self.time.read(cx).value()).ok_or("time_wrong")?;
                Ok(Trigger::Time { at, days: self.days.clone(), zone: platform::zone() })
            }
            1 => {
                let hours = self.hours.read(cx).value().trim().parse().ok().filter(|hours| (1..=168).contains(hours));
                Ok(Trigger::Every { hours: hours.ok_or("hours_wrong")? })
            }
            2 => Ok(Trigger::TaskDone),
            _ => Ok(Trigger::ServiceFailed),
        }
    }
}

impl Maisbot {
    fn project_automations(&self) -> Vec<Automation> {
        let Some(project) = self.planned_project() else { return Vec::new() };
        self.overview().automations.iter().filter(|one| one.project == project).cloned().collect()
    }

    fn edit_automation(&mut self, one: Option<&Automation>, window: &mut Window, cx: &mut Context<Self>) {
        let view = &mut self.automations;
        let (mut time, mut hours) = (360, 6);
        view.days = (1..=7).collect();
        view.kind = one.map_or(0, |one| kind(&one.trigger));
        match one.map(|one| &one.trigger) {
            Some(Trigger::Time { at, days, .. }) => (time, view.days) = (*at, days.clone()),
            Some(Trigger::Every { hours: every }) => hours = *every,
            _ => {}
        }
        let (name, text) = one.map(|one| (one.name.clone(), one.text.clone())).unwrap_or_default();
        view.name.update(cx, |state, cx| {
            state.set_value(name, window, cx);
            state.focus(window, cx);
        });
        view.text.update(cx, |state, cx| state.set_value(text, window, cx));
        view.time.update(cx, |state, cx| state.set_value(clock(time), window, cx));
        view.hours.update(cx, |state, cx| state.set_value(hours.to_string(), window, cx));
        view.open = Some(one.map_or(0, |one| one.id));
        if let Some(one) = one {
            self.choose_ai(one.ai.clone(), one.model.clone());
        }
        self.error = None;
        cx.notify();
    }

    fn save_automation(&mut self, cx: &mut Context<Self>) {
        let (Some(project), Some(id)) = (self.planned_project(), self.automations.open) else { return };
        let name = self.automations.name.read(cx).value().trim().to_owned();
        let text = self.automations.text.read(cx).value().trim().to_owned();
        let trigger = self.automations.read(cx);
        cx.notify();
        let missing = if name.is_empty() || text.is_empty() { Some("name_and_text") } else { trigger.as_ref().err().copied() };
        let (Ok(trigger), None) = (trigger, missing) else {
            self.error = missing.map(|key| self.language.get(key));
            return;
        };
        let Some(ai) = self.chosen_ai() else { return };
        let (ai, model) = (ai.id.clone(), self.chosen_model(ai));
        let enabled = self.project_automations().iter().find(|one| one.id == id).is_none_or(|one| one.enabled);
        let new = Automation { id, project, name, text, trigger, ai, model, enabled, next: None, last: None, session: None };
        self.error = None;
        self.call(Call::SaveAutomation(new), Pending::Automation);
    }

    fn render_automation_form(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let view = &self.automations;
        let muted = cx.theme().muted_foreground;
        let label = |key| div().text_xs().text_color(muted).child(text(key));
        let kinds = KINDS.iter().enumerate().map(|(ix, key)| {
            let button = Button::new(*key).small().label(text(key)).selected(view.kind == ix);
            button.on_click(cx.listener(move |this, _, _, cx| {
                this.automations.kind = ix;
                cx.notify();
            }))
        });
        let kinds = h_flex().gap_1().flex_wrap().children(kinds.collect::<Vec<_>>());
        let details = match view.kind {
            0 => {
                let days = DAYS.iter().enumerate().map(|(ix, key)| {
                    let day = ix as u8 + 1;
                    let button = Button::new(*key).small().label(text(key)).selected(view.days.contains(&day));
                    button.on_click(cx.listener(move |this, _, _, cx| {
                        let days = &mut this.automations.days;
                        match days.iter().position(|known| *known == day) {
                            Some(ix) => _ = days.remove(ix),
                            None => days.push(day),
                        }
                        days.sort_unstable();
                        cx.notify();
                    }))
                });
                let days: Vec<_> = days.collect();
                let time = div().w(scaled(90.)).child(Input::new(&view.time).aria_label(text("when_time")));
                h_flex().gap_2().flex_wrap().child(time).child(h_flex().gap_1().flex_wrap().children(days))
            }
            1 => {
                let hours = div().w(scaled(90.)).child(Input::new(&view.hours).aria_label(text("when_every")));
                h_flex().gap_2().child(hours).child(self.hint(text("hours"), cx))
            }
            2 => div().child(self.hint(text("when_task_hint"), cx)),
            _ => div().child(self.hint(text("when_service_hint"), cx)),
        };
        let save = Button::new("automation-save").small().primary().label(text("save"));
        let save = save.on_click(cx.listener(|this, _, _, cx| this.save_automation(cx)));
        let cancel = Button::new("automation-cancel").small().ghost().label(text("cancel"));
        let cancel = cancel.on_click(cx.listener(|this, _, _, cx| {
            this.automations.close();
            cx.notify();
        }));
        let model = self.model_button(cx);
        v_flex()
            .w_full()
            .p_3()
            .gap_2()
            .border_1()
            .border_color(cx.theme().primary)
            .rounded_md()
            .child(label("task_title"))
            .child(Input::new(&view.name).aria_label(text("task_title")))
            .child(label("when"))
            .child(kinds)
            .child(details)
            .child(label("automation_text"))
            .child(Textarea::new(&view.text).aria_label(text("automation_text")))
            .child(h_flex().gap_2().flex_wrap().child(save).child(cancel).child(div().flex_1()).children(model))
    }

    fn render_automation(&self, one: &Automation, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let (key, edits) = (one.id as usize, self.may_edit());
        let known = self.overview().ais.iter().find(|ai| ai.id == one.ai);
        let ai = known.map_or_else(|| text("ai_missing").to_string(), |ai| ai.name.clone());
        let last = one.last.map(|last| format!(" · {} {}", text("last_run"), ago(last, self.language))).unwrap_or_default();
        let line = format!("{} · {ai}{last}", when(&one.trigger, self.language));
        let watch = one.session.clone().map(|session| {
            let button = Button::new(("automation-show", key)).small().ghost().label(text("show"));
            button.on_click(cx.listener(move |this, _, window, cx| this.open(session.clone(), window, cx)))
        });
        let run = (edits && one.trigger != Trigger::ServiceFailed).then(|| {
            let (project, id) = (one.project.clone(), one.id);
            let button =
                Button::new(("automation-run", key)).small().ghost().label(text("run_now")).disabled(self.send.is_none());
            button.on_click(cx.listener(move |this, _, _, cx| {
                this.error = None;
                this.call(Call::RunAutomation { project: project.clone(), id }, Pending::Nothing);
                cx.notify();
            }))
        });
        let change = edits.then(|| {
            let one = one.clone();
            let button = Button::new(("automation-edit", key)).small().ghost().label(text("edit"));
            button.on_click(cx.listener(move |this, _, window, cx| this.edit_automation(Some(&one), window, cx)))
        });
        let delete = edits.then(|| {
            let (project, id) = (one.project.clone(), one.id);
            let button = Button::new(("automation-delete", key)).small().ghost().label(text("delete"));
            button.on_click(cx.listener(move |this, _, _, _| {
                this.call(Call::DeleteAutomation { project: project.clone(), id }, Pending::Nothing);
            }))
        });
        let switch = {
            let one = one.clone();
            let switch = Switch::new(("automation-on", key)).checked(one.enabled).disabled(!edits || self.send.is_none());
            switch.on_click(cx.listener(move |this, on: &bool, _, _| {
                this.call(Call::SaveAutomation(Automation { enabled: *on, ..one.clone() }), Pending::Nothing);
            }))
        };
        let head = h_flex()
            .w_full()
            .gap_2()
            .flex_wrap()
            .child(switch)
            .child(div().font_weight(FontWeight::BOLD).child(SharedString::from(one.name.clone())))
            .child(div().flex_1())
            .children(watch)
            .children(run)
            .children(change)
            .children(delete);
        let body = div().text_sm().text_color(muted).line_clamp(4).child(SharedString::from(one.text.clone()));
        let row = v_flex().w_full().gap_1().p_3().border_1().border_color(border).rounded_md();
        row.child(head).child(div().text_sm().child(line)).child(body)
    }

    pub fn render_automations(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let new = self.may_edit().then(|| {
            let button = Button::new("automation-new").small().label(text("new_automation"));
            button.on_click(cx.listener(|this, _, window, cx| this.edit_automation(None, window, cx)))
        });
        let mut rows = Vec::new();
        for one in self.project_automations() {
            let open = self.automations.open == Some(one.id);
            rows.push(if open { self.render_automation_form(cx) } else { self.render_automation(&one, cx) });
        }
        let form = (self.automations.open == Some(0)).then(|| self.render_automation_form(cx));
        let hint = self.hint(text("automations_hint"), cx);
        let list = v_flex().w_full().max_w(scaled(900.)).gap_3().items_start().children(new).child(hint);
        let page = v_flex().id("automations").size_full().p_4().items_start().overflow_y_scroll();
        page.child(list.children(form).children(rows))
    }
}

#[cfg(test)]
mod tests {
    use super::{Language, Trigger, minutes, when};

    #[test]
    fn times_are_read_and_shown() {
        assert_eq!(["6", "06:30", " 6.05 ", "23:59"].map(minutes), [Some(360), Some(390), Some(365), Some(1439)]);
        assert!(["", "24:00", "6:60", "x"].iter().all(|text| minutes(text).is_none()));
        let german = Language::find("de");
        let time = |days: &[u8]| Trigger::Time { at: 360, days: days.into(), zone: String::new() };
        assert_eq!(when(&time(&[1, 2, 3, 4, 5, 6, 7]), german), "Täglich 06:00");
        assert_eq!(when(&time(&[1, 3]), german), "Mo, Mi 06:00");
    }
}
