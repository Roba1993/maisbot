//! The page with the work that begins by itself, in all projects.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState, Textarea, TextareaState},
    menu::{DropdownMenu as _, PopupMenuItem},
    switch::Switch,
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Automation, Call, ProjectInfo, Role, Trigger};

use crate::{
    access::ago,
    app::{Maisbot, Pending},
    look::scaled,
    platform,
    text::Language,
};

const DAY: i64 = 24 * 60 * 60 * 1000;
const DAYS: [&str; 7] = ["day_1", "day_2", "day_3", "day_4", "day_5", "day_6", "day_7"];
/// Days that are often wanted together.
const SPANS: [(&str, &[u8]); 3] = [("daily", &[1, 2, 3, 4, 5, 6, 7]), ("workdays", &[1, 2, 3, 4, 5]), ("weekend", &[6, 7])];
/// Pauses to choose from, in hours.
const PAUSES: [u32; 10] = [1, 2, 3, 4, 6, 8, 12, 24, 48, 168];

/// What begins the work.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rhythm {
    Time,
    Every,
    Event,
}

const RHYTHMS: [(Rhythm, &str); 3] = [(Rhythm::Time, "when_time"), (Rhythm::Every, "when_every"), (Rhythm::Event, "when_event")];

/// The fields for a new automation or for one that changes.
pub struct AutomationsView {
    name: Entity<InputState>,
    text: Entity<TextareaState>,
    project: String,
    rhythm: Rhythm,
    /// Minutes since midnight.
    at: u16,
    days: Vec<u8>,
    hours: u32,
    event: Trigger,
    /// Without one every run gets a new VM.
    vm: Option<String>,
    ai: Option<String>,
    model: Option<String>,
    /// 0 for a new one.
    open: Option<i64>,
    /// The one whose deletion waits for a second click.
    confirm: Option<i64>,
}

fn clock(at: u16) -> String {
    format!("{:02}:{:02}", at / 60, at % 60)
}

fn when(trigger: &Trigger, language: Language) -> String {
    let text = |key| language.get(key);
    match trigger {
        Trigger::Time { at, days, .. } => {
            let known = SPANS.iter().find(|(_, span)| span == days).map(|(key, _)| text(key).to_string());
            let names = || (1..=7).filter(|day| days.contains(day)).map(|day| text(DAYS[day as usize - 1])).collect::<Vec<_>>();
            text("at_time").replacen("{}", &known.unwrap_or_else(|| names().join(", ")), 1).replacen("{}", &clock(*at), 1)
        }
        Trigger::Every { hours } => every(*hours, language),
        Trigger::TaskDone => text("after_task").to_string(),
        Trigger::ServiceFailed => text("after_crash").to_string(),
    }
}

fn every(hours: u32, language: Language) -> String {
    let (key, number) = match hours {
        1 => ("each_hour", 1),
        24 => ("each_day", 1),
        hours if hours % 24 == 0 => ("each_days", hours / 24),
        hours => ("each_hours", hours),
    };
    language.get(key).replace("{}", &number.to_string())
}

/// A time that is at most a week away. The days count from 1 for Monday.
fn soon(away: i64, (day, at): (u8, u16), today: u8, language: Language) -> String {
    let name = match (day + 7 - today) % 7 {
        0 if away < DAY => "today",
        1 => "tomorrow",
        _ => DAYS[usize::from(day - 1)],
    };
    format!("{} {}", language.get(name), clock(at))
}

impl AutomationsView {
    pub fn new(window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        Self {
            name: cx.new(|cx| InputState::new(window, cx)),
            text: cx.new(|cx| TextareaState::new(window, cx).auto_grow(3, 16)),
            project: String::new(),
            rhythm: Rhythm::Time,
            at: 0,
            days: Vec::new(),
            hours: 1,
            event: Trigger::TaskDone,
            vm: None,
            ai: None,
            model: None,
            open: None,
            confirm: None,
        }
    }

    pub fn close(&mut self) {
        (self.open, self.confirm) = (None, None);
    }

    fn trigger(&self) -> Trigger {
        match self.rhythm {
            Rhythm::Time => Trigger::Time { at: self.at, days: self.days.clone(), zone: platform::zone() },
            Rhythm::Every => Trigger::Every { hours: self.hours },
            Rhythm::Event => self.event.clone(),
        }
    }
}

impl Maisbot {
    /// Those in which the user may change something.
    fn editable_projects(&self) -> Vec<&ProjectInfo> {
        self.projects().iter().filter(|project| !project.chats && project.role >= Role::Editor).collect()
    }

    fn edit_automation(&mut self, one: Option<&Automation>, window: &mut Window, cx: &mut Context<Self>) {
        // Most likely it is for the project that the user comes from.
        let here = self.current().map(|info| info.project.clone());
        let projects = self.editable_projects();
        let project = projects.iter().find(|project| Some(&project.id) == here.as_ref()).or(projects.first());
        let project = one.map(|one| one.project.clone()).or(project.map(|project| project.id.clone()));
        let Some(project) = project else { return };
        let ai = one.map(|one| one.ai.clone()).or_else(|| self.chosen_ai().map(|ai| ai.id.clone()));
        let model = match one {
            Some(one) => one.model.clone(),
            None => self.chosen_ai().and_then(|ai| self.chosen_model(ai)),
        };
        let view = &mut self.automations;
        (view.project, view.ai, view.model) = (project, ai, model);
        (view.rhythm, view.at, view.hours, view.event) = (Rhythm::Time, 8 * 60, 6, Trigger::TaskDone);
        view.days = SPANS[0].1.into();
        match one.map(|one| &one.trigger) {
            Some(Trigger::Time { at, days, .. }) => (view.at, view.days) = (*at, days.clone()),
            Some(Trigger::Every { hours }) => (view.rhythm, view.hours) = (Rhythm::Every, *hours),
            Some(event) => (view.rhythm, view.event) = (Rhythm::Event, event.clone()),
            None => {}
        }
        view.vm = one.and_then(|one| one.vm.clone());
        let (name, text) = one.map(|one| (one.name.clone(), one.text.clone())).unwrap_or_default();
        view.name.update(cx, |state, cx| {
            state.set_value(name, window, cx);
            state.focus(window, cx);
        });
        view.text.update(cx, |state, cx| state.set_value(text, window, cx));
        (view.open, view.confirm) = (Some(one.map_or(0, |one| one.id)), None);
        self.error = None;
        cx.notify();
    }

    fn save_automation(&mut self, cx: &mut Context<Self>) {
        let view = &self.automations;
        let (Some(id), Some(ai)) = (view.open, view.ai.clone()) else { return };
        let name = view.name.read(cx).value().trim().to_owned();
        let text = view.text.read(cx).value().trim().to_owned();
        let (project, trigger, vm, model) = (view.project.clone(), view.trigger(), view.vm.clone(), view.model.clone());
        cx.notify();
        let missing = if name.is_empty() || text.is_empty() {
            Some("name_and_text")
        } else if view.rhythm == Rhythm::Time && view.days.is_empty() {
            Some("days_missing")
        } else {
            None
        };
        self.error = missing.map(|key| self.language.get(key));
        if missing.is_some() {
            return;
        }
        let enabled = self.overview().automations.iter().find(|one| one.id == id).is_none_or(|one| one.enabled);
        let vm = vm.filter(|_| !trigger.is_event());
        let new = Automation {
            id,
            project,
            name,
            text,
            trigger,
            ai,
            model,
            enabled,
            next: None,
            last: None,
            vm,
            session: None,
            chat: None,
        };
        self.call(Call::SaveAutomation(new), Pending::Automation);
    }

    fn change_automation(&mut self, change: impl FnOnce(&mut AutomationsView), cx: &mut Context<Self>) {
        change(&mut self.automations);
        cx.notify();
    }

    /// A button that opens a list of which one is chosen.
    fn choice<T: Clone + PartialEq + 'static>(
        &self,
        id: &'static str,
        all: Vec<(T, SharedString)>,
        chosen: T,
        choose: fn(&mut AutomationsView, T),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<T> {
        let name = all.iter().find(|(one, _)| *one == chosen).map(|(_, name)| name.clone()).unwrap_or_default();
        let maisbot = cx.entity().downgrade();
        Button::new(id).small().label(name).dropdown_caret(true).dropdown_menu(move |menu, _, _| {
            all.iter().fold(menu.scrollable(true).max_h(px(320.)), |menu, (one, name)| {
                let (maisbot, one, checked) = (maisbot.clone(), one.clone(), *one == chosen);
                menu.item(PopupMenuItem::new(name.clone()).checked(checked).on_click(move |_, _, cx| {
                    _ = maisbot.update(cx, |this, cx| this.change_automation(|view| choose(view, one.clone()), cx));
                }))
            })
        })
    }

    fn render_rhythm(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let view = &self.automations;
        let kinds = RHYTHMS.map(|(rhythm, key)| {
            let button = Button::new(key).small().label(text(key)).selected(view.rhythm == rhythm);
            button.on_click(cx.listener(move |this, _, _, cx| this.change_automation(|view| view.rhythm = rhythm, cx)))
        });
        let row = || h_flex().gap_1().flex_wrap();
        let details = match view.rhythm {
            Rhythm::Time => {
                let spans = SPANS.map(|(key, span)| {
                    let button = Button::new(key).small().ghost().label(text(key)).selected(view.days == span);
                    button.on_click(cx.listener(move |this, _, _, cx| this.change_automation(|view| view.days = span.into(), cx)))
                });
                let days = DAYS.iter().zip(1_u8..).map(|(key, day)| {
                    let on = view.days.contains(&day);
                    let button = Button::new(*key).small().compact().min_w(scaled(44.)).label(text(key)).selected(on);
                    let button = if on { button.primary() } else { button };
                    button.on_click(cx.listener(move |this, _, _, cx| {
                        let change = |view: &mut AutomationsView| {
                            if on {
                                view.days.retain(|known| *known != day);
                            } else {
                                view.days.push(day);
                                view.days.sort_unstable();
                            }
                        };
                        this.change_automation(change, cx);
                    }))
                });
                let days: Vec<_> = days.collect();
                let two = |number: u16| (number, SharedString::from(format!("{number:02}")));
                let mut minutes: Vec<_> = (0..60).step_by(5).collect();
                // One from before may be between them.
                minutes.push(view.at % 60);
                minutes.sort_unstable();
                minutes.dedup();
                let hour = |view: &mut AutomationsView, hour| view.at = hour * 60 + view.at % 60;
                let minute = |view: &mut AutomationsView, minute| view.at = view.at / 60 * 60 + minute;
                let hour = self.choice("at-hour", (0..24).map(two).collect(), view.at / 60, hour, cx);
                let minute = self.choice("at-minute", minutes.into_iter().map(two).collect(), view.at % 60, minute, cx);
                v_flex()
                    .gap_2()
                    .items_start()
                    .child(row().children(days).child(div().w_2()).children(spans))
                    .child(row().text_sm().child(div().pr_1().child(text("at_clock"))).child(hour).child(":").child(minute))
            }
            Rhythm::Every => {
                let mut hours = PAUSES.to_vec();
                hours.push(view.hours);
                hours.sort_unstable();
                hours.dedup();
                let hours = hours.into_iter().map(|hours| (hours, every(hours, self.language).into())).collect();
                row().child(self.choice("pause", hours, view.hours, |view, hours| view.hours = hours, cx))
            }
            Rhythm::Event => {
                let events = [(Trigger::TaskDone, "when_task"), (Trigger::ServiceFailed, "when_service")];
                let hint = if view.event == Trigger::TaskDone { "when_task_hint" } else { "when_service_hint" };
                let events = events.map(|(event, key)| {
                    let button = Button::new(key).small().label(text(key)).selected(view.event == event);
                    button.on_click(cx.listener(move |this, _, _, cx| {
                        this.change_automation(|view| view.event = event.clone(), cx);
                    }))
                });
                v_flex().gap_1().items_start().child(row().children(events)).child(self.hint(text(hint), cx))
            }
        };
        v_flex().w_full().gap_2().items_start().child(row().children(kinds)).child(details)
    }

    /// The project, and in it the choice of the VM or what else tells where it works.
    fn render_where(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let view = &self.automations;
        let muted = cx.theme().muted_foreground;
        let field = |key, menu: AnyElement| {
            v_flex().gap_1().items_start().child(div().text_xs().text_color(muted).child(text(key))).child(menu)
        };
        let all = self.editable_projects().into_iter().map(|one| (one.id.clone(), one.name.clone().into())).collect();
        let choose = |view: &mut AutomationsView, project| {
            if view.project != project {
                (view.project, view.vm) = (project, None);
            }
        };
        let project = self.choice("automation-project", all, view.project.clone(), choose, cx).into_any_element();
        let row = h_flex().gap_4().flex_wrap().items_start().child(field("project", project));
        let page = v_flex().w_full().gap_1().items_start();
        if view.rhythm == Rhythm::Event {
            return page.child(row).child(self.hint(self.place(&view.trigger(), None, &view.project).into(), cx));
        }
        if !self.has_machine(&view.project) {
            return page.child(row).child(self.hint(text("in_new_chat"), cx));
        }
        let mut all = vec![(None, text("vm_each_time"))];
        all.extend(self.vms_of(&view.project).into_iter().map(|info| (Some(info.id.clone()), info.title.clone().into())));
        if let Some(vm) = view.vm.as_ref().filter(|vm| !all.iter().any(|(id, _)| id.as_ref() == Some(vm))) {
            all.push((Some(vm.clone()), self.vm_name(vm).into()));
        }
        let menu = self.choice("automation-vm", all, view.vm.clone(), |view, vm| view.vm = vm, cx);
        let hint = text(if view.vm.is_some() { "vm_known_hint" } else { "vm_each_time_hint" });
        page.child(row.child(field("vm", menu.into_any_element()))).child(self.hint(hint, cx))
    }

    fn vm_name(&self, id: &str) -> String {
        let vm = self.overview().sessions.iter().find(|info| info.id == id);
        let archived = |on: bool| if on { format!(" ({})", self.language.get("archive")) } else { String::new() };
        vm.map_or_else(|| "?".into(), |info| format!("{}{}", info.title, archived(info.archived)))
    }

    /// Where the work is done, as part of a sentence.
    fn place(&self, trigger: &Trigger, vm: Option<&str>, project: &str) -> String {
        let text = |key| self.language.get(key).to_string();
        match (trigger, vm) {
            (Trigger::TaskDone, _) => text("in_task_vm"),
            (Trigger::ServiceFailed, _) => text("in_service_vm"),
            (_, Some(vm)) => text("in_vm").replace("{}", &self.vm_name(vm)),
            _ if self.has_machine(project) => text("in_new_vm"),
            _ => text("in_new_chat"),
        }
    }

    fn render_automation_form(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let view = &self.automations;
        let muted = cx.theme().muted_foreground;
        let field = |key, child: AnyElement| {
            v_flex().w_full().gap_1().items_start().child(div().text_xs().text_color(muted).child(text(key))).child(child)
        };
        let save = Button::new("automation-save").small().primary().disabled(self.send.is_none()).label(text("save"));
        let save = save.on_click(cx.listener(|this, _, _, cx| this.save_automation(cx)));
        let cancel = Button::new("automation-cancel").small().ghost().label(text("cancel"));
        let cancel = cancel.on_click(cx.listener(|this, _, _, cx| {
            this.error = None;
            this.change_automation(AutomationsView::close, cx);
        }));
        let choose = |this: &mut Self, ai, model| (this.automations.ai, this.automations.model) = (Some(ai), model);
        let model = self.model_menu("automation-model", view.ai.as_deref(), view.model.clone(), false, choose, cx);
        let trigger = view.trigger();
        let complete = view.rhythm != Rhythm::Time || !view.days.is_empty();
        let summary = complete.then(|| {
            let place = self.place(&trigger, view.vm.as_deref(), &view.project);
            let project = self.projects().iter().find(|project| project.id == view.project);
            let project = project.map(|project| format!(" · {}", project.name)).unwrap_or_default();
            let summary = format!("{}, {place}{project}", when(&trigger, self.language));
            div().flex_1().min_w_0().text_sm().text_color(muted).child(summary)
        });
        v_flex()
            .w_full()
            .p_4()
            .gap_4()
            .border_1()
            .border_color(cx.theme().primary)
            .rounded_md()
            .child(field("task_title", Input::new(&view.name).aria_label(text("task_title")).into_any_element()))
            .child(field("automation_text", Textarea::new(&view.text).aria_label(text("automation_text")).into_any_element()))
            .child(field("when", self.render_rhythm(cx).into_any_element()))
            .child(self.render_where(cx))
            .children(model.map(|model| field("who_works", model.into_any_element())))
            .child(h_flex().w_full().gap_2().flex_wrap().child(save).child(cancel).children(summary))
    }

    fn render_automation(&self, one: &Automation, edits: bool, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let (muted, border) = (cx.theme().muted_foreground, cx.theme().border);
        let key = one.id as usize;
        let known = self.overview().ais.iter().find(|ai| ai.id == one.ai);
        let ai = known.map_or_else(|| text("ai_missing").to_string(), |ai| ai.name.clone());
        let place = self.place(&one.trigger, one.vm.as_deref(), &one.project);
        let what = format!("{}, {place} · {ai}", when(&one.trigger, self.language));
        let now = platform::now();
        let next = match one.next {
            _ if !one.enabled => Some(text("switched_off").to_string()),
            Some(next) => {
                let next = if next <= now {
                    text("right_now").into()
                } else {
                    soon(next - now, platform::local(next), platform::local(now).0, self.language)
                };
                Some(format!("{}: {next}", text("next_run")))
            }
            None => None,
        };
        let last = one.last.map(|last| format!("{} {}", text("last_run"), ago(last, self.language)));
        let times = [next, last].into_iter().flatten().collect::<Vec<_>>().join(" · ");
        let there = one.session.clone().filter(|id| self.overview().sessions.iter().any(|info| info.id == *id));
        let watch = there.map(|session| {
            let chat = one.chat.filter(|chat| self.overview().chats.iter().any(|info| info.id == *chat));
            let button = Button::new(("automation-show", key)).small().ghost().label(text("show_last_run"));
            button.on_click(cx.listener(move |this, _, window, cx| match chat {
                Some(chat) => this.open_chat(session.clone(), chat, window, cx),
                None => this.open(session.clone(), window, cx),
            }))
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
            let sure = self.automations.confirm == Some(id);
            let label = text(if sure { "delete_really" } else { "delete" });
            let button = Button::new(("automation-delete", key)).small().label(label);
            let button = if sure { button.danger() } else { button.ghost() };
            button.on_click(cx.listener(move |this, _, _, cx| {
                if sure {
                    this.call(Call::DeleteAutomation { project: project.clone(), id }, Pending::Nothing);
                }
                this.change_automation(|view| view.confirm = (!sure).then_some(id), cx);
            }))
        });
        let switch = {
            let one = one.clone();
            let switch = Switch::new(("automation-on", key)).checked(one.enabled).disabled(!edits || self.send.is_none());
            switch.on_click(cx.listener(move |this, on: &bool, _, _| {
                this.call(Call::SaveAutomation(Automation { enabled: *on, ..one.clone() }), Pending::Nothing);
            }))
        };
        let name = div().flex_1().min_w_0().truncate().font_weight(FontWeight::BOLD).child(SharedString::from(one.name.clone()));
        let head = h_flex().w_full().gap_2().child(name).child(switch);
        let body = div().w_full().text_sm().text_color(muted).line_clamp(2).child(SharedString::from(one.text.clone()));
        let times = (!times.is_empty()).then(|| div().text_sm().text_color(muted).child(times));
        let buttons =
            h_flex().ml(scaled(-8.)).gap_1().flex_wrap().children(watch).children(run).children(change).children(delete);
        let row = v_flex().w_full().gap_1().px_3().pt_3().pb_2().border_1().border_color(border).rounded_md();
        row.child(head).child(div().text_sm().child(what)).children(times).child(body).child(buttons)
    }

    pub fn render_automations(&self, page: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let edits = !self.editable_projects().is_empty();
        let open = self.automations.open;
        let new = (edits && open != Some(0)).then(|| {
            let button = Button::new("automation-new").small().primary().label(text("new_automation"));
            button.on_click(cx.listener(|this, _, window, cx| this.edit_automation(None, window, cx)))
        });
        let form = (open == Some(0)).then(|| self.render_automation_form(cx));
        let mut groups = Vec::new();
        for project in self.projects() {
            let mine: Vec<_> = self.overview().automations.iter().filter(|one| one.project == project.id).collect();
            if mine.is_empty() {
                continue;
            }
            let mut group = v_flex().w_full().gap_2().child(div().pt_2().child(SharedString::from(project.name.clone())));
            for one in mine {
                group = group.child(if open == Some(one.id) {
                    self.render_automation_form(cx)
                } else {
                    self.render_automation(one, project.role >= Role::Editor, cx)
                });
            }
            groups.push(group);
        }
        let hint = self.hint(text(if edits { "automations_hint" } else { "no_projects" }), cx);
        page.child(
            v_flex().w_full().max_w(scaled(760.)).gap_3().items_start().child(hint).children(new).children(form).children(groups),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::{DAY, Language, Trigger, soon, when};

    #[test]
    fn times_are_told_as_people_do() {
        let german = Language::find("de");
        let time = |days: &[u8]| when(&Trigger::Time { at: 360, days: days.into(), zone: String::new() }, german);
        assert_eq!(time(&[1, 2, 3, 4, 5, 6, 7]), "Täglich um 06:00");
        assert_eq!(time(&[1, 2, 3, 4, 5]), "Werktags um 06:00");
        assert_eq!(time(&[1, 3]), "Mo, Mi um 06:00");
        let every = |hours| when(&Trigger::Every { hours }, german);
        assert_eq!([1, 6, 24, 48].map(every), ["Jede Stunde", "Alle 6 Stunden", "Einmal am Tag", "Alle 2 Tage"]);
    }

    #[test]
    fn the_next_run_is_named_by_its_day() {
        let german = Language::find("de");
        let next = |away, day| soon(away, (day, 485), 7, german);
        assert_eq!(
            [next(1, 7), next(DAY, 1), next(2 * DAY, 2), next(7 * DAY, 7)],
            ["heute 08:05", "morgen 08:05", "Di 08:05", "So 08:05"]
        );
    }
}
