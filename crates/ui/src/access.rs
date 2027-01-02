//! Logging in, and who else may use the hub.
use futures_util::StreamExt;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    h_flex,
    input::{Input, InputState},
    label::Label,
    v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{Access, AccessKind, Call, KeyInfo, PairInfo, Reply};
use serde_json::Value;

use crate::{
    app::{Maisbot, Pending, State},
    entries::{Details, Entry, Page},
    look::scaled,
    panels::{Kind, length},
    platform::{self, Paired, Problem, WEB},
    text::Language,
};

/// The hub forgets a code after this many milliseconds.
const PROOF_LIFE: i64 = 10 * 60 * 1000;

/// What the page without a login shows.
#[derive(Default, Clone, PartialEq, Eq)]
pub enum Step {
    /// A passkey in browsers, the address of the hub in the app.
    #[default]
    Ask,
    /// The setup code or a recovery code, for a new passkey.
    Code { setup: bool },
    /// The app waits until somebody confirms it in a browser, with the link or the code.
    Pairing { code: SharedString, link: SharedString },
    /// Shown only once, right after the first passkey.
    Recovery(Vec<String>),
}

/// What the app does once the user has confirmed it in a browser.
pub struct Proof {
    pub code: SharedString,
    pub link: String,
    asked: i64,
    call: Call,
    pending: Pending,
}

/// What is known about the addresses of the hub.
enum Checked {
    Runs,
    Found(Vec<Problem>),
    Failed,
}

/// What the page for the access is divided into.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Area {
    #[default]
    Devices,
    Passkeys,
    Programs,
    Events,
}

pub struct AccessView {
    pub step: Step,
    pub area: Area,
    /// Whether a narrow window shows the area instead of the list.
    pub details: bool,
    pub busy: bool,
    pub data: Option<Access>,
    pub code: Entity<InputState>,
    name: Entity<InputState>,
    /// The program that shows the typed code.
    pub found: Option<(String, PairInfo)>,
    /// A code from the address of the page, typed in after the login.
    pub linked: Option<String>,
    /// Another program was just confirmed here.
    pub confirmed: bool,
    /// The app waits for a confirmation in a browser.
    pub proof: Option<Proof>,
    /// New recovery codes.
    pub codes: Option<Vec<String>>,
    /// Name for a new key of another program.
    program: Entity<InputState>,
    /// That key, as long as the page is open.
    pub key: Option<Entity<InputState>>,
    task: Task<()>,
    /// Whether the addresses of the hub work.
    checked: Checked,
    check: Task<()>,
}

impl AccessView {
    pub fn new(window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        let code = cx.new(|cx| InputState::new(window, cx));
        let name = cx.new(|cx| InputState::new(window, cx).default_value("Passkey"));
        let program = cx.new(|cx| InputState::new(window, cx));
        let (step, task) = (Step::Ask, Task::ready(()));
        Self {
            step,
            area: Area::default(),
            details: false,
            busy: false,
            data: None,
            code,
            name,
            found: None,
            codes: None,
            program,
            key: None,
            task,
            checked: Checked::Runs,
            check: Task::ready(()),
            linked: platform::linked_code(),
            confirmed: false,
            proof: None,
        }
    }

    /// Forgets what belongs to a login.
    pub fn clear(&mut self) {
        (self.busy, self.data, self.found, self.codes, self.key) = (false, None, None, None, None);
        (self.confirmed, self.proof) = (false, None);
        self.step = Step::Ask;
        (self.area, self.details) = (Area::default(), false);
    }
}

fn codes(answer: &Value) -> Option<Vec<String>> {
    serde_json::from_value(answer["recovery"].clone()).ok()
}

impl Maisbot {
    /// Does something of the page, such as using a passkey, and goes on with its answer.
    fn page(
        &mut self,
        action: &'static str,
        values: Vec<Option<String>>,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Value, &mut Window, &mut Context<Self>) + 'static,
    ) {
        self.access.busy = true;
        self.fail(None);
        cx.notify();
        self.access.task = cx.spawn_in(window, async move |this, cx| {
            let result = platform::page(action, values).await;
            this.update_in(cx, |this, window, cx| {
                this.access.busy = false;
                match result {
                    Ok(answer) => then(this, answer, window, cx),
                    Err(error) => this.fail(Some(error)),
                }
                cx.notify();
            })
            .ok();
        });
    }

    fn fail(&mut self, error: Option<String>) {
        let error = error.map(|error| self.language.get(&error));
        match &mut self.state {
            State::LoggedOut(reason) => *reason = error,
            _ => self.error = error,
        }
    }

    /// Goes on with an old login or finds out which one is needed.
    pub fn begin(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !WEB {
            if !self.settings.key.is_empty() {
                self.connect(window, cx);
            }
            return;
        }
        self.page("state", Vec::new(), window, cx, |this, state, window, cx| {
            if state["user"] == true {
                this.connect(window, cx);
            } else if state["setup"] == true {
                this.access.step = Step::Code { setup: true };
                this.check_addresses(cx);
            }
        });
    }

    /// Finds out whether both addresses of the hub work. Nobody has to wait for it.
    pub fn check_addresses(&mut self, cx: &mut Context<Self>) {
        self.access.checked = Checked::Runs;
        let check = platform::check(self.settings.hub.clone());
        self.access.check = cx.spawn(async move |this, cx| {
            let found = check.await;
            this.update(cx, |this, cx| {
                this.access.checked = found.map_or(Checked::Failed, Checked::Found);
                cx.notify();
            })
            .ok();
        });
        cx.notify();
    }

    fn render_problems(&self, problems: &[Problem], cx: &mut Context<Self>) -> Div {
        let warning = cx.theme().warning;
        let problem = |(key, address): &Problem| {
            let text = SharedString::from(self.language.get(key).replace("{}", address));
            div().w_full().pl_2().border_l_2().border_color(warning).child(text)
        };
        v_flex()
            .w_full()
            .gap_2()
            .items_start()
            .children(problems.iter().map(problem))
            .child(self.hint(self.language.get("check_hint"), cx))
            .child(self.check_button(cx))
    }

    fn check_button(&self, cx: &mut Context<Self>) -> Button {
        let button = Button::new("check-again").small().label(self.language.get("check_again"));
        button.on_click(cx.listener(|this, _, _, cx| this.check_addresses(cx)))
    }

    /// For the settings. Before the first login only problems are shown.
    pub fn render_addresses(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let state = match &self.access.checked {
            Checked::Runs => "check_running",
            Checked::Found(problems) if !problems.is_empty() => {
                return self.group(Some(text("check_title")), vec![self.render_problems(problems, cx)], cx);
            }
            Checked::Found(_) => "check_good",
            Checked::Failed => "check_failed",
        };
        let check = self.check_button(cx).disabled(matches!(self.access.checked, Checked::Runs)).into_any_element();
        let row = self.setting(self.settings.hub.clone(), Some(text(state)), Some(check), cx);
        self.group(Some(text("check_title")), vec![row], cx)
    }

    pub fn log_in(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if WEB {
            return self.page("login", Vec::new(), window, cx, |this, _, window, cx| this.connect(window, cx));
        }
        self.settings.hub = self.hub.read(cx).value().trim().into();
        let mut paired = platform::pair(&self.settings.hub);
        self.access.busy = true;
        self.fail(None);
        cx.notify();
        self.access.task = cx.spawn_in(window, async move |this, cx| {
            while let Some(step) = paired.next().await {
                let going = this.update_in(cx, |this, window, cx| {
                    match step {
                        Paired::Code { code, link } => {
                            cx.open_url(&link);
                            this.access.step = Step::Pairing { code: code.into(), link: link.into() };
                        }
                        Paired::Key(key) => {
                            this.settings.key = key;
                            this.connect(window, cx);
                        }
                        Paired::Failed(error) => {
                            this.access.clear();
                            this.fail(Some(error));
                        }
                    }
                    cx.notify();
                });
                if going.is_err() {
                    return;
                }
            }
        });
    }

    /// Creates a passkey with a code, or without one in a browser that is logged in.
    fn register(&mut self, code: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.access.name.read(cx).value().trim().to_owned();
        self.page("register", vec![code, Some(name)], window, cx, |this, answer, window, cx| {
            this.access.code.update(cx, |state, cx| state.set_value("", window, cx));
            match codes(&answer) {
                Some(codes) => this.access.step = Step::Recovery(codes),
                None if matches!(this.state, State::LoggedOut(_)) => this.connect(window, cx),
                None => this.call(Call::Access, Pending::Access),
            }
        });
    }

    pub fn submit_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let code = self.access.code.read(cx).value().trim().to_owned();
        if code.is_empty() || self.access.busy {
            return;
        }
        if matches!(self.state, State::LoggedOut(_)) {
            return self.register(Some(code), window, cx);
        }
        (self.error, self.access.found, self.access.confirmed) = (None, None, false);
        self.call(Call::FindPair { code: code.clone() }, Pending::Pair { code });
        cx.notify();
    }

    /// Calls that let somebody in need the passkey right before them. The app has none and asks for it in a browser.
    pub fn call_with_passkey(&mut self, call: Call, pending: Pending, window: &mut Window, cx: &mut Context<Self>) {
        if WEB {
            return self.page("login", Vec::new(), window, cx, |this, _, _, _| this.call(call, pending));
        }
        (self.error, self.access.busy) = (None, true);
        self.call(Call::AskProof, Pending::AskProof(Box::new((call, pending))));
        cx.notify();
    }

    pub fn proof_asked(&mut self, reply: Reply, call: Call, pending: Pending, cx: &mut Context<Self>) {
        let Reply::Proof { code, link } = reply else {
            // The last confirmation is still fresh.
            self.access.busy = false;
            return self.call(call, pending);
        };
        cx.open_url(&link);
        self.access.proof = Some(Proof { code: code.into(), link, asked: platform::now(), call, pending });
        self.call(Call::AwaitProof, Pending::AwaitProof);
    }

    pub fn proof_came(&mut self, came: bool) {
        let Some(proof) = &self.access.proof else { return };
        if !came && platform::now() - proof.asked < PROOF_LIFE {
            return self.call(Call::AwaitProof, Pending::AwaitProof);
        }
        if let Some(proof) = self.access.proof.take().filter(|_| came) {
            self.access.busy = false;
            self.call(proof.call, proof.pending);
        } else {
            self.drop_proof();
            self.error = Some(self.language.get("confirm_late"));
        }
    }

    /// Gives up a change that waits for its confirmation.
    pub fn drop_proof(&mut self) {
        (self.access.proof, self.access.busy) = (None, false);
        self.ais_idle();
        self.search.busy = false;
        if let Some(panel) = &mut self.panel {
            panel.busy = false;
        }
    }

    pub fn render_proof(&self, proof: &Proof, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let link = proof.link.clone();
        let open = Button::new("proof-open").small().label(text("open_again")).on_click(move |_, _, cx| cx.open_url(&link));
        let copy = Clipboard::new("proof-link").label(text("copy_link")).value(proof.link.clone()).small();
        let cancel = Button::new("proof-cancel").small().ghost().label(text("cancel"));
        let cancel = cancel.on_click(cx.listener(|this, _, _, cx| {
            this.drop_proof();
            cx.notify();
        }));
        h_flex()
            .w_full()
            .p_2()
            .gap_2()
            .flex_wrap()
            .border_t_1()
            .border_color(cx.theme().border)
            .child(text("confirm_waiting"))
            .child(div().font_weight(FontWeight::BOLD).child(proof.code.clone()))
            .child(div().flex_1())
            .child(open)
            .child(copy)
            .child(cancel)
    }

    /// Goes on with the code that the page was opened with.
    pub fn use_linked_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(code) = self.access.linked.take() else { return };
        self.open_panel(Kind::Access, window, cx);
        (self.access.area, self.access.details) = (Area::Devices, true);
        self.access.code.update(cx, |state, cx| state.set_value(code, window, cx));
        self.submit_code(window, cx);
    }

    pub fn leave(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if WEB {
            return self.page("logout", Vec::new(), window, cx, |this, _, _, cx| this.log_out(None, cx));
        }
        // The hub ends the connection, and with it the login here.
        self.call(Call::LogOut, Pending::Nothing);
    }

    pub fn render_login(&self, reason: Option<SharedString>, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let busy = self.access.busy;
        let problems = match &self.access.checked {
            Checked::Found(problems) if matches!(self.access.step, Step::Code { setup: true }) && !problems.is_empty() => {
                Some(self.render_problems(problems, cx))
            }
            _ => None,
        };
        let field =
            |state, label| v_flex().gap_1().child(Input::new(state).aria_label(text(label))).child(self.hint(text(label), cx));
        let form = v_flex().w(scaled(340.)).max_w_full().p_4().gap_3();
        let form =
            form.child(v_flex().items_center().gap_1().child(crate::logo::large(cx)).child(div().text_xl().child("Maisbot")));
        let main = |id: &'static str, label| Button::new(id).primary().disabled(busy).label(text(label));
        let form = match &self.access.step {
            Step::Ask if WEB => {
                form.child(main("login", "login_passkey").on_click(cx.listener(|this, _, window, cx| this.log_in(window, cx))))
            }
            Step::Ask => form
                .child(field(&self.hub, "hub"))
                .child(main("connect", "connect").on_click(cx.listener(|this, _, window, cx| this.log_in(window, cx)))),
            Step::Code { setup } => form
                .children(problems)
                .child(self.hint(text(if *setup { "setup_hint" } else { "code_hint" }), cx))
                .child(field(&self.access.code, "code"))
                .child(field(&self.access.name, "passkey_name"))
                .child(
                    main("register", "create_passkey").on_click(cx.listener(|this, _, window, cx| this.submit_code(window, cx))),
                ),
            Step::Pairing { code, link } => {
                let open = link.clone();
                let open =
                    Button::new("pairing-open").primary().label(text("open_again")).on_click(move |_, _, cx| cx.open_url(&open));
                let copy = |id: &'static str, label, value: &SharedString| {
                    Clipboard::new(id).label(text(label)).value(value.clone()).small()
                };
                form.child(self.hint(text("pairing_hint"), cx))
                    .child(open)
                    .child(Label::new(code.clone()).text_xl().font_weight(FontWeight::BOLD).selectable(true))
                    .child(h_flex().gap_2().flex_wrap().child(copy("pairing-link", "copy_link", link)).child(copy(
                        "pairing-code",
                        "copy_code",
                        code,
                    )))
            }
            Step::Recovery(codes) => form
                .child(self.render_codes(codes, cx))
                .child(main("recovery-kept", "codes_kept").on_click(cx.listener(|this, _, window, cx| this.connect(window, cx)))),
        };
        let switch = match &self.access.step {
            Step::Ask if WEB => Some(("use_code", Step::Code { setup: false })),
            Step::Code { setup: false } => Some(("back", Step::Ask)),
            Step::Pairing { .. } => Some(("cancel", Step::Ask)),
            _ => None,
        };
        let switch = switch.map(|(label, step)| {
            Button::new("login-switch").ghost().small().label(text(label)).on_click(cx.listener(move |this, _, _, cx| {
                this.access.clear();
                this.access.task = Task::ready(());
                this.access.step = step.clone();
                this.fail(None);
                cx.notify();
            }))
        });
        let page = v_flex().w_full().min_h_full().items_center().justify_center().child(
            form.children(reason.map(|reason| div().text_color(cx.theme().danger).child(reason)))
                .child(h_flex().gap_2().children(switch).child(self.language_button(cx))),
        );
        // Several problems do not fit on a phone.
        div().size_full().child(div().id("login-page").size_full().overflow_y_scroll().child(page))
    }

    fn render_codes(&self, codes: &[String], cx: &mut Context<Self>) -> Div {
        let all = codes.join("\n");
        v_flex()
            .gap_2()
            .items_start()
            .child(self.hint(self.language.get("codes_hint"), cx))
            .child(v_flex().font_family(cx.theme().mono_font_family.clone()).children(codes.iter().cloned()))
            .child(Clipboard::new("copy-codes").small().label(self.language.get("copy")).value(all))
    }

    pub fn render_access(&self, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let text = |key| self.language.get(key);
        let Some(access) = &self.access.data else {
            return div().p_4().child(self.hint(text("loading"), cx)).into_any_element();
        };
        let count = |kinds: &[AccessKind]| access.keys.iter().filter(|key| kinds.contains(&key.kind)).count();
        let programs = count(&[AccessKind::Mcp]);
        let codes = format!("{} · {}: {}", access.passkeys.len(), text("recovery_codes"), access.recovery);
        let devices = format!("{}: {}", text("logged_in"), count(&[AccessKind::Browser, AccessKind::App]));
        let keys = format!("{}: {programs}", text("key"));
        let last = access.events.first().map_or_else(SharedString::default, |event| ago(event.at, self.language));
        let areas = [
            (Area::Devices, IconName::MonitorSmartphone, "access_devices", devices.into()),
            (Area::Passkeys, IconName::KeyRound, "passkeys", codes.into()),
            (Area::Programs, IconName::Terminal, "programs", keys.into()),
            (Area::Events, IconName::Clock, "recent_logins", last),
        ];
        let open = self.access.area;
        let name = areas.iter().find(|(area, ..)| *area == open).map(|(_, _, key, _)| text(key)).unwrap_or_default();
        let entries = areas.map(|(area, icon, key, about)| {
            let selected = !narrow && area == open;
            let entry = Entry { icon, name: text(key), about, selected, changed: false, side: None };
            let click = move |this: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                (this.access.area, this.access.details) = (area, true);
            };
            self.render_entry(key, entry, click, cx)
        });
        let body = match open {
            Area::Devices => self.render_devices(access, cx),
            Area::Passkeys => self.render_passkeys(access, cx),
            Area::Programs => self.render_programs(access, cx),
            Area::Events => self.render_events(access, cx),
        };
        let page = Page {
            name: text("access"),
            add: None,
            entries: entries.into(),
            hint: None,
            details: Some(Details { name, about: None, side: Vec::new(), body: body.into_any_element() }),
            back: self.access.details.then_some(|this| this.access.details = false),
        };
        self.render_page(page, narrow, cx)
    }

    /// Who is logged in with a key, and the button that ends this.
    fn render_key(&self, ix: usize, key: &KeyInfo, cx: &mut Context<Self>) -> Div {
        let (language, text) = (self.language, |key| self.language.get(key));
        let (id, busy) = (key.id.clone(), self.access.busy);
        let name = if key.name.is_empty() { kind(key.kind, language).to_string() } else { key.name.clone() };
        let seen = if key.current { text("this_one") } else { ago(key.seen, language) };
        let detail = about([&kind(key.kind, language), &key.address, &seen]);
        let button = if key.current {
            let leave = Button::new("logout").small().label(text("logout")).disabled(busy);
            leave.on_click(cx.listener(|this, _, window, cx| this.leave(window, cx)))
        } else {
            let block = Button::new(("block", ix)).small().ghost().disabled(busy).label(text("block"));
            block.on_click(cx.listener(move |this, _, window, cx| {
                let call = Call::Revoke { id: id.clone() };
                if WEB {
                    this.call(call, Pending::AccessChanged);
                } else {
                    this.call_with_passkey(call, Pending::AccessChanged, window, cx);
                }
                cx.notify();
            }))
        };
        self.setting(name, Some(detail), Some(button.into_any_element()), cx)
    }

    /// A field with its button, for the end of a line.
    fn field_with(&self, state: &Entity<InputState>, label: &str, button: Button) -> AnyElement {
        let field = Input::new(state).small().aria_label(self.language.get(label));
        h_flex().gap_2().child(div().w(scaled(180.)).child(field)).child(button).into_any_element()
    }

    /// The field for a code, and the question whether the one that shows it may come in.
    pub fn render_pair(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let busy = self.access.busy;
        let proof = self.access.confirmed || self.access.found.as_ref().is_some_and(|(_, info)| info.proof);
        let pair = match &self.access.found {
            Some((code, info)) => {
                let shown = code.clone();
                let code = code.clone();
                let detail = about([&kind(info.kind, self.language), &info.address]);
                let allow = Button::new("pair-allow").small().primary().disabled(busy);
                let allow = allow.label(text(if info.proof { "confirm" } else { "allow" }));
                let allow = allow.on_click(cx.listener(move |this, _, window, cx| {
                    let call = Call::AllowPair { code: code.clone() };
                    this.call_with_passkey(call, Pending::AccessChanged, window, cx);
                }));
                let cancel = Button::new("pair-cancel").small().ghost().label(text("cancel"));
                let cancel = cancel.on_click(cx.listener(|this, _, _, cx| {
                    this.access.found = None;
                    cx.notify();
                }));
                v_flex()
                    .w_full()
                    .gap_2()
                    .child(self.setting(info.name.clone(), Some(detail), None, cx))
                    .when(info.proof, |pair| pair.child(div().font_weight(FontWeight::BOLD).child(shown)))
                    .child(self.hint(text(if info.proof { "confirm_hint" } else { "allow_hint" }), cx))
                    .child(h_flex().gap_2().child(allow).child(cancel))
            }
            None if self.access.confirmed => div().child(text("confirmed")),
            None => {
                let next = Button::new("pair-find").small().label(text("next"));
                let next = next.on_click(cx.listener(|this, _, window, cx| this.submit_code(window, cx)));
                let field = self.field_with(&self.access.code, "code", next);
                self.setting(text("code"), Some(text("connect_device_hint")), Some(field), cx)
            }
        };
        self.group(Some(text(if proof { "confirm_change" } else { "connect_device" })), vec![pair], cx)
    }

    /// Browsers and apps, and the way to let another one in. Runners have a page of their own.
    fn render_devices(&self, access: &Access, cx: &mut Context<Self>) -> Div {
        let keys = access.keys.iter().enumerate().filter(|(_, key)| matches!(key.kind, AccessKind::Browser | AccessKind::App));
        let keys = keys.map(|(ix, key)| self.render_key(ix, key, cx)).collect();
        v_flex().w_full().gap_5().child(self.render_pair(cx)).child(self.group(Some(self.language.get("logged_in")), keys, cx))
    }

    fn render_passkeys(&self, access: &Access, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let busy = self.access.busy;
        let more = access.passkeys.len() > 1;
        let passkeys = access.passkeys.iter().enumerate().map(|(ix, passkey)| {
            let id = passkey.id.clone();
            let detail = format!("{}: {}", text("last_used"), ago(passkey.used, self.language));
            let remove = Button::new(("passkey-remove", ix)).small().ghost().disabled(busy).label(text("remove"));
            let remove = remove.on_click(cx.listener(move |this, _, window, cx| {
                this.call_with_passkey(Call::RemovePasskey { id: id.clone() }, Pending::AccessChanged, window, cx);
            }));
            self.setting(passkey.name.clone(), Some(detail.into()), more.then(|| remove.into_any_element()), cx)
        });
        let mut passkeys: Vec<_> = passkeys.collect();
        passkeys.push(if WEB {
            let add = Button::new("passkey-add").small().disabled(busy).label(text("add_passkey"));
            let add = add.on_click(cx.listener(|this, _, window, cx| {
                this.page("login", Vec::new(), window, cx, |this, _, window, cx| this.register(None, window, cx));
            }));
            self.setting(text("new_passkey"), None, Some(self.field_with(&self.access.name, "passkey_name", add)), cx)
        } else {
            self.hint(text("passkey_browser"), cx)
        });
        let new = Button::new("codes-new").small().disabled(busy).label(text("new_codes"));
        let new = new
            .on_click(cx.listener(|this, _, window, cx| this.call_with_passkey(Call::NewRecovery, Pending::Access, window, cx)));
        let left = format!("{}: {}", text("codes_left"), access.recovery);
        let mut recovery = vec![self.setting(left, None, Some(new.into_any_element()), cx)];
        recovery.extend(self.access.codes.as_ref().map(|codes| self.render_codes(codes, cx)));
        let passkeys = self.group(None, passkeys, cx);
        v_flex().w_full().gap_5().child(passkeys).child(self.group(Some(text("recovery_codes")), recovery, cx))
    }

    /// Programs that use Maisbot as an MCP server.
    fn render_programs(&self, access: &Access, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let address = format!("{}/mcp", self.settings.hub.trim_end_matches('/'));
        let keys = access.keys.iter().enumerate().filter(|(_, key)| key.kind == AccessKind::Mcp);
        let mut rows: Vec<_> = keys.map(|(ix, key)| self.render_key(ix, key, cx)).collect();
        rows.extend(self.access.key.as_ref().map(|key| {
            v_flex()
                .w_full()
                .gap_1()
                .items_start()
                .child(Input::new(key).aria_label(text("key")))
                .child(Clipboard::new("key-copy").small().label(text("copy")).value(key.read(cx).value()))
                .child(self.hint(text("key_once"), cx))
        }));
        let create = Button::new("key-new").small().disabled(self.access.busy).label(text("new_key"));
        let create = create.on_click(cx.listener(|this, _, window, cx| {
            let name = this.access.program.read(cx).value().trim().to_owned();
            if !name.is_empty() {
                this.call_with_passkey(Call::NewKey { name }, Pending::Access, window, cx);
            }
        }));
        let field = self.field_with(&self.access.program, "program_name", create);
        rows.push(self.setting(text("program_name"), None, Some(field), cx));
        let hint = self.hint(text("programs_hint").replace("{}", &address).into(), cx);
        v_flex().w_full().gap_3().child(hint).child(self.group(None, rows, cx))
    }

    fn render_events(&self, access: &Access, cx: &mut Context<Self>) -> Div {
        let events = access.events.iter().map(|event| {
            let what = self.language.get(&format!("event_{}", event.what));
            let at = self.hint(ago(event.at, self.language), cx).into_any_element();
            self.setting(what, Some(about([&event.name, &event.address])), Some(at), cx)
        });
        self.group(None, events.collect(), cx)
    }
}

/// The parts that are known, in one line.
pub fn about<const N: usize>(parts: [&str; N]) -> SharedString {
    parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ").into()
}

fn kind(kind: AccessKind, language: Language) -> SharedString {
    language.get(match kind {
        AccessKind::Browser => "kind_browser",
        AccessKind::App => "kind_app",
        AccessKind::Runner => "kind_runner",
        AccessKind::Mcp => "kind_mcp",
    })
}

pub fn ago(time: i64, language: Language) -> SharedString {
    let minutes = (platform::now() - time) / 60_000;
    language.get("ago").replace("{}", &length(minutes)).into()
}
