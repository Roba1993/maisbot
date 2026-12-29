//! The page for AIs: logging in at providers, the user's own model servers, and which models are offered.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    h_flex,
    input::{Input, InputState},
    label::Label,
    menu::{DropdownMenu as _, PopupMenuItem},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Account, Agent, Ai, AiLogin, CLAUDE, CODEX, Call, Limit, LoginWay, Model, PROOF_NEEDED, Reply};

use crate::{
    app::{Maisbot, Pending},
    look::scaled,
    panels::{Kind, length},
    platform,
};

/// Providers with hundreds of models would fill the menu, so the user picks from more than this.
const FEW: usize = 20;
/// Enough for the instructions of Codex, and many computers can do it.
const CONTEXT: u32 = 32_768;

pub struct AisView {
    edit: Option<Edit>,
    /// The code from the page of a provider.
    pub code: Entity<InputState>,
    /// An API key for Codex, as long as its field is open.
    key: Option<Entity<InputState>>,
    /// The AI whose logout was clicked once.
    leaving: Option<String>,
    /// The AI whose login was started here; its page opens as soon as the address is known.
    opening: Option<String>,
}

struct Edit {
    ai: Ai,
    name: Entity<InputState>,
    address: Entity<InputState>,
    secret: Entity<InputState>,
    context: Entity<InputState>,
    /// Name of a model to add.
    model: Entity<InputState>,
    /// How many models the server has, after it was asked.
    found: Option<usize>,
    busy: bool,
    /// Deleting needs a second click.
    confirm: bool,
}

/// An answer that belongs to this page.
#[derive(Clone, Copy)]
pub enum Wanted {
    Closed,
    Models,
    Nothing,
}

/// What a limit is counted for, for example `5 h`.
fn limit_line(limit: &Limit) -> String {
    length(limit.minutes as i64)
}

impl AisView {
    pub fn new(window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        let code = cx.new(|cx| InputState::new(window, cx));
        Self { edit: None, code, key: None, leaving: None, opening: None }
    }

    pub fn close(&mut self) {
        (self.edit, self.key, self.leaving) = (None, None, None);
    }
}

impl Maisbot {
    /// Changes that need the passkey ask for it and are then sent again.
    fn manage(&mut self, call: Call, wanted: Wanted, cx: &mut Context<Self>) {
        self.error = None;
        self.call(call.clone(), Pending::Ais(wanted, Box::new(call)));
        cx.notify();
    }

    pub fn ais_answer(
        &mut self,
        wanted: Wanted,
        call: Call,
        result: Result<Reply, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let edit = &mut self.ais.edit;
        match (wanted, result) {
            (_, Err(error)) if error == PROOF_NEEDED => {
                self.ais_idle();
                self.call_with_passkey(call.clone(), Pending::Ais(wanted, Box::new(call)), window, cx);
            }
            (_, Err(error)) => {
                if let Some(edit) = edit {
                    (edit.busy, edit.confirm) = (false, false);
                }
                self.error = Some(self.language.get(&error));
            }
            (Wanted::Closed, Ok(_)) => *edit = None,
            (Wanted::Models, Ok(Reply::Models(names))) => {
                if let Some(edit) = edit {
                    (edit.busy, edit.found) = (false, Some(names.len()));
                    let few = names.len() <= FEW;
                    let old = std::mem::take(&mut edit.ai.models);
                    // Those that the server no longer has are of no use.
                    edit.ai.models = names
                        .into_iter()
                        .map(|name| {
                            let shown = old.iter().find(|model| model.name == name).map_or(few, |model| model.shown);
                            Model { label: name.clone(), name, shown, added: true }
                        })
                        .collect();
                    let known = |name: &String| edit.ai.models.iter().any(|model| model.name == *name);
                    if !edit.ai.standard.as_ref().is_some_and(known) {
                        edit.ai.standard = edit.ai.models.first().filter(|_| few).map(|model| model.name.clone());
                    }
                }
            }
            _ => {}
        }
        cx.notify();
    }

    pub fn ais_idle(&mut self) {
        if let Some(edit) = &mut self.ais.edit {
            edit.busy = false;
        }
    }

    fn edit_ai(&mut self, ai: Ai, window: &mut Window, cx: &mut Context<Self>) {
        let mut input =
            |text: String, hint: &'static str| cx.new(|cx| InputState::new(window, cx).default_value(text).placeholder(hint));
        let context = ai.context.map(|count| count.to_string()).unwrap_or_default();
        let edit = Edit {
            name: input(ai.name.clone(), "Ollama"),
            address: input(ai.address.clone().unwrap_or_default(), "http://host.docker.internal:11434"),
            secret: input(String::new(), ""),
            context: input(context, ""),
            model: input(String::new(), if ai.id == CLAUDE { "claude-opus-5-6" } else { "" }),
            ai,
            found: None,
            busy: false,
            confirm: false,
        };
        edit.secret.update(cx, |state, cx| state.set_masked(true, window, cx));
        self.error = None;
        self.ais.close();
        self.ais.edit = Some(edit);
        cx.notify();
    }

    fn change_ai(&mut self, change: impl FnOnce(&mut Ai), cx: &mut Context<Self>) {
        if let Some(edit) = &mut self.ais.edit {
            change(&mut edit.ai);
        }
        cx.notify();
    }

    /// Takes over what was typed. Nothing if a field is wrong.
    fn read_ai(&mut self, cx: &mut Context<Self>) -> Option<(Ai, Option<String>)> {
        let edit = self.ais.edit.as_mut()?;
        let read = |input: &Entity<InputState>| input.read(cx).value().trim().to_owned();
        if edit.ai.is_own() {
            edit.ai.name = read(&edit.name);
            edit.ai.address = Some(read(&edit.address));
            let context = read(&edit.context).replace(['.', ',', ' '], "");
            edit.ai.context = if context.is_empty() { None } else { context.parse().ok() };
            if edit.ai.context.is_none() && !context.is_empty() {
                self.error = Some(self.language.get("context_wrong"));
                cx.notify();
                return None;
            }
        }
        Some((edit.ai.clone(), Some(read(&edit.secret)).filter(|secret| !secret.is_empty())))
    }

    fn save_ai(&mut self, cx: &mut Context<Self>) {
        let Some((ai, secret)) = self.read_ai(cx) else { return };
        if let Some(edit) = &mut self.ais.edit {
            edit.busy = true;
        }
        self.manage(Call::SaveAi { ai, secret }, Wanted::Closed, cx);
    }

    fn find_models(&mut self, cx: &mut Context<Self>) {
        let Some((ai, secret)) = self.read_ai(cx) else { return };
        if let Some(edit) = &mut self.ais.edit {
            (edit.busy, edit.found) = (true, None);
        }
        self.manage(Call::FindModels { ai, secret }, Wanted::Models, cx);
    }

    fn add_model(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.ais.edit else { return };
        let name = edit.model.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        match edit.ai.models.iter_mut().find(|model| model.name == name) {
            Some(model) => model.shown = true,
            None => edit.ai.models.push(Model { label: name.clone(), name, shown: true, added: true }),
        }
        edit.model.update(cx, |state, cx| state.set_value("", window, cx));
        cx.notify();
    }

    fn delete_ai(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.ais.edit else { return };
        cx.notify();
        if std::mem::replace(&mut edit.confirm, true) {
            edit.busy = true;
            let id = edit.ai.id.clone();
            self.manage(Call::DeleteAi { id }, Wanted::Closed, cx);
        }
    }

    fn log_in_ai(&mut self, id: &str, way: LoginWay, cx: &mut Context<Self>) {
        (self.ais.key, self.ais.opening) = (None, Some(id.into()));
        self.manage(Call::LogInAi { id: id.into(), way }, Wanted::Nothing, cx);
    }

    /// Opens the page of a login that was started here. A browser may refuse; then the button does it.
    pub fn open_login_page(&mut self, cx: &mut Context<Self>) {
        let Some(id) = &self.ais.opening else { return };
        let login = self.overview().ais.iter().find(|ai| ai.id == *id).and_then(|ai| ai.login.as_ref());
        if let Some(link) = login.and_then(|login| login.link.clone()) {
            self.ais.opening = None;
            cx.open_url(&link);
        }
    }

    /// Passes the code from the provider's page on.
    pub fn send_login_code(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.ais.code.read(cx).value().trim().to_owned();
        let waits = self.overview().ais.iter().find(|ai| ai.login.as_ref().is_some_and(|login| login.input));
        let Some(id) = waits.map(|ai| ai.id.clone()).filter(|_| !text.is_empty()) else { return };
        self.ais.code.update(cx, |state, cx| state.set_value("", window, cx));
        self.manage(Call::LoginInput { id, text }, Wanted::Nothing, cx);
    }

    fn log_out_ai(&mut self, id: String, cx: &mut Context<Self>) {
        cx.notify();
        if self.ais.leaving.as_ref() == Some(&id) {
            self.ais.leaving = None;
            self.manage(Call::LogOutAi { id }, Wanted::Nothing, cx);
        } else {
            self.ais.leaving = Some(id);
        }
    }

    pub fn render_ais(&self, page: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        if let Some(edit) = &self.ais.edit {
            return self.render_ai(page, edit, cx);
        }
        let text = |key| self.language.get(key);
        let manages = self.overview().manages_ais;
        let cards: Vec<_> = self.overview().ais.iter().map(|ai| self.render_card(ai, manages, cx)).collect();
        let add = manages.then(|| {
            let new = Ai { enabled: true, context: Some(CONTEXT), ..Default::default() };
            let button = Button::new("ai-add").small().label(text("add_ai"));
            let button = button.on_click(cx.listener(move |this, _, window, cx| this.edit_ai(new.clone(), window, cx)));
            v_flex().w_full().gap_1().items_start().child(button).child(self.hint(text("add_ai_hint"), cx))
        });
        page.child(
            v_flex()
                .w_full()
                .max_w(scaled(640.))
                .gap_3()
                .child(self.hint(text(if manages { "ais_hint" } else { "ais_not_yours" }), cx))
                .children(cards)
                .children(add),
        )
    }

    /// One AI with its login and limits.
    fn render_card(&self, ai: &Ai, manages: bool, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let name = |part: &str| SharedString::from(format!("ai-{part}-{}", ai.id));
        let state = match &ai.account {
            _ if !ai.enabled => text("off").to_string(),
            Account::LoggedOut => text("not_logged_in").to_string(),
            Account::LoggedIn { name, plan } => {
                let parts = [text("logged_in").to_string(), name.clone(), plan.clone()];
                parts.into_iter().filter(|part| !part.is_empty()).collect::<Vec<_>>().join(" · ")
            }
            Account::Unknown if ai.is_own() => ai.address.clone().unwrap_or_default(),
            Account::Unknown => text("agents_starting").to_string(),
        };
        let shown = ai.models.iter().filter(|model| model.shown).count();
        let count = format!("{shown} {}", text(if shown == 1 { "models_one" } else { "models_many" }));
        let known = ai.clone();
        let edit = manages.then(|| {
            let button = Button::new(name("edit")).small().label(text("edit"));
            button.on_click(cx.listener(move |this, _, window, cx| this.edit_ai(known.clone(), window, cx)))
        });
        let leave = (manages && matches!(ai.account, Account::LoggedIn { .. }) && ai.login.is_none()).then(|| {
            let sure = self.ais.leaving.as_ref() == Some(&ai.id);
            let id = ai.id.clone();
            let button = Button::new(name("leave")).small().ghost().label(text(if sure { "logout_really" } else { "logout" }));
            button.on_click(cx.listener(move |this, _, _, cx| this.log_out_ai(id.clone(), cx)))
        });
        let head = h_flex()
            .w_full()
            .gap_2()
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().truncate().child(ai.name.clone()))
                    .child(self.hint(format!("{state} · {count}").into(), cx)),
            )
            .children(leave)
            .children(edit);
        let login = match &ai.login {
            Some(login) if manages => Some(self.render_login_steps(ai, login, cx)),
            _ if manages && ai.enabled && ai.account == Account::LoggedOut => Some(self.render_login_ways(ai, cx)),
            _ => None,
        };
        let agent = match ai.id.as_str() {
            CLAUDE => Some(Agent::Claude),
            CODEX => Some(Agent::Codex),
            _ => None,
        };
        let limits = self.overview().limits.iter().filter(|limit| Some(limit.agent) == agent && ai.is_ready());
        let limits: Vec<_> = limits.map(|limit| self.render_limit(limit, cx)).collect();
        v_flex()
            // Two logins can be open at once, and their buttons must not be taken for each other.
            .id(name("card"))
            .w_full()
            .p_3()
            .gap_3()
            .items_start()
            .border_1()
            .border_color(cx.theme().border)
            .rounded_md()
            .child(head)
            .children(login)
            .children(limits)
    }

    fn render_limit(&self, limit: &Limit, cx: &Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let theme = cx.theme();
        let left = (limit.resets - platform::now()) / 60_000;
        let resets = if left > 0 { format!("{} {}", text("resets_in"), length(left)) } else { text("resets_now").to_string() };
        let color = if limit.percent >= 90 { theme.danger } else { theme.primary };
        let bar = div().h_full().rounded_full().bg(color).w(relative(f32::from(limit.percent.min(100)) / 100.));
        v_flex()
            .w_full()
            .gap_1()
            .child(self.hint(format!("{} · {} % · {resets}", limit_line(limit), limit.percent).into(), cx))
            .child(div().w_full().h(scaled(6.)).rounded_full().bg(theme.muted).child(bar))
    }

    /// The ways to log in at the provider of an AI.
    fn render_login_ways(&self, ai: &Ai, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let way = |id: &'static str, way: LoginWay, main: bool, cx: &mut Context<Self>| {
            let ai = ai.id.clone();
            let button = Button::new(id).small().when(main, |button| button.primary()).label(text(id));
            button.on_click(cx.listener(move |this, _, _, cx| this.log_in_ai(&ai, way.clone(), cx)))
        };
        let buttons = h_flex().gap_2().flex_wrap();
        if ai.id == CLAUDE {
            return v_flex()
                .w_full()
                .gap_1()
                .child(buttons.child(way("login_claude", LoginWay::Subscription, true, cx)).child(way(
                    "login_console",
                    LoginWay::Console,
                    false,
                    cx,
                )))
                .child(self.hint(text("login_claude_hint"), cx));
        }
        let open = Button::new("login_key").small().label(text("login_key")).selected(self.ais.key.is_some());
        let open = open.on_click(cx.listener(|this, _, window, cx| {
            this.ais.key = match this.ais.key.take() {
                Some(_) => None,
                None => {
                    let input = cx.new(|cx| InputState::new(window, cx).placeholder("sk-…"));
                    input.update(cx, |state, cx| state.set_masked(true, window, cx));
                    Some(input)
                }
            };
            cx.notify();
        }));
        let field = self.ais.key.as_ref().map(|key| {
            let use_it = Button::new("login_key_use").small().primary().label(text("login_do"));
            let use_it = use_it.on_click(cx.listener(|this, _, _, cx| {
                let key = this.ais.key.as_ref().map(|key| key.read(cx).value().trim().to_owned());
                if let Some(key) = key.filter(|key| !key.is_empty()) {
                    this.log_in_ai(CODEX, LoginWay::Key(key), cx);
                }
            }));
            let input = Input::new(key).small().aria_label(text("login_key"));
            h_flex().w_full().gap_2().child(div().flex_1().min_w_0().child(input)).child(use_it)
        });
        v_flex()
            .w_full()
            .gap_2()
            .child(buttons.child(way("login_codex", LoginWay::Subscription, true, cx)).child(open))
            .children(field)
            .child(self.hint(text("login_codex_hint"), cx))
    }

    /// What the program of the provider says while somebody logs in.
    fn render_login_steps(&self, ai: &Ai, login: &AiLogin, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let mono = cx.theme().mono_font_family.clone();
        let open = login.link.clone().map(|link| {
            Button::new("login-open").small().primary().label(text("open_login")).on_click(move |_, _, cx| cx.open_url(&link))
        });
        let link = login.link.clone().map(|link| Clipboard::new("login-link").small().label(text("copy_link")).value(link));
        let code =
            login.code.clone().map(|code| {
                let copy = Clipboard::new("login-copy").small().label(text("copy_code")).value(code.clone());
                v_flex().w_full().gap_1().child(self.hint(text("login_code_there"), cx)).child(
                    h_flex().gap_2().child(Label::new(code).text_xl().font_family(mono.clone()).selectable(true)).child(copy),
                )
            });
        let input = login.input.then(|| {
            let send = Button::new("login-send").small().label(text("login_do"));
            let send = send.on_click(cx.listener(|this, _, window, cx| this.send_login_code(window, cx)));
            let field = Input::new(&self.ais.code).small().aria_label(text("login_code_here"));
            v_flex()
                .w_full()
                .gap_1()
                .child(self.hint(text("login_code_here"), cx))
                .child(h_flex().w_full().gap_2().child(div().flex_1().min_w_0().child(field)).child(send))
        });
        let said = (!login.text.trim().is_empty()).then(|| {
            div()
                .w_full()
                .p_2()
                .rounded_md()
                .bg(cx.theme().muted)
                .text_xs()
                .font_family(mono)
                .child(Label::new(login.text.trim().to_owned()).selectable(true))
        });
        let id = ai.id.clone();
        let cancel = Button::new("login-cancel").small().ghost().label(text(if login.failed { "back" } else { "cancel" }));
        let cancel = cancel.on_click(cx.listener(move |this, _, _, cx| {
            this.manage(Call::CancelLogin { id: id.clone() }, Wanted::Nothing, cx);
        }));
        let waiting = (!login.failed && login.link.is_none()).then(|| self.hint(text("login_starting"), cx));
        let failed = login.failed.then(|| div().text_color(cx.theme().danger).child(text("the login was not finished")));
        v_flex()
            .w_full()
            .gap_3()
            .children(failed)
            .when(ai.id == CLAUDE, |steps| steps.child(self.hint(text("login_program"), cx)))
            .children(said)
            .children(waiting)
            .children(code)
            .child(h_flex().gap_2().flex_wrap().children(open).children(link).child(cancel))
            .children(input)
    }

    fn render_ai(&self, page: Stateful<Div>, edit: &Edit, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let ai = &edit.ai;
        let own = ai.is_own();
        let field = |state: &Entity<InputState>, label: &'static str, hint: Option<&'static str>| {
            let input = Input::new(state).aria_label(text(label));
            let hint = hint.map(|hint| self.hint(text(hint), cx));
            v_flex().w_full().gap_1().child(text(label)).child(input).children(hint)
        };
        let title = (!own).then(|| div().text_lg().child(ai.name.clone()));
        let fields = own.then(|| {
            let key = if ai.secret { "key_kept" } else { "ai_key_hint" };
            v_flex()
                .w_full()
                .gap_4()
                .child(field(&edit.name, "name", None))
                .child(field(&edit.address, "address", Some("ai_address_hint")))
                .child(field(&edit.secret, "key", Some(key)))
                .child(field(&edit.context, "context", Some("context_hint")))
        });
        let state = [(true, "on"), (false, "off")].into_iter().enumerate().map(|(ix, (on, label))| {
            let button = Button::new(("ai-enabled", ix)).small().selected(ai.enabled == on).label(text(label));
            button.on_click(cx.listener(move |this, _, _, cx| this.change_ai(|ai| ai.enabled = on, cx)))
        });
        let state: Vec<_> = state.collect();

        let find = own.then(|| {
            let button = Button::new("ai-find").small().disabled(edit.busy).label(text("find_models"));
            button.on_click(cx.listener(|this, _, _, cx| this.find_models(cx)))
        });
        let found = edit.found.map(|count| self.hint(format!("{} {count}", text("models_found")).into(), cx));
        let models = ai.models.iter().enumerate().map(|(ix, model)| {
            let button = Button::new(("ai-model", ix)).small().selected(model.shown).label(model.label.clone());
            button.on_click(cx.listener(move |this, _, _, cx| {
                this.change_ai(
                    |ai| {
                        let model = &mut ai.models[ix];
                        model.shown = !model.shown;
                        // A typed name that nobody wants is a mistake.
                        if !model.shown && ai.standard.as_ref() == Some(&model.name) {
                            ai.standard = None;
                        }
                    },
                    cx,
                );
            }))
        });
        let models: Vec<_> = models.collect();
        let add = Button::new("ai-model-add").small().label(text("add"));
        let add = add.on_click(cx.listener(|this, _, window, cx| this.add_model(window, cx)));
        let input = Input::new(&edit.model).small().aria_label(text("add_model"));
        let models = v_flex()
            .w_full()
            .gap_2()
            .child(h_flex().gap_2().child(text("models")).children(find))
            .children(found)
            .when(models.is_empty(), |list| list.child(self.hint(text("no_models"), cx)))
            .child(h_flex().gap_2().flex_wrap().children(models))
            .child(self.hint(text("models_hint"), cx))
            .child(h_flex().w_full().gap_2().child(div().w(scaled(280.)).child(input)).child(add))
            .child(self.hint(text("add_model"), cx));

        let chosen = ai.preferred().map(|model| model.name.clone());
        let standard = ai.models.iter().filter(|model| model.shown || Some(&model.name) == chosen.as_ref()).map(|model| {
            let usual = ai.usual.as_ref() == Some(&model.name);
            let hint = if usual { format!(" ({})", text("recommended")) } else { String::new() };
            // The usual one stays the usual one, even when the provider replaces it.
            (SharedString::from(format!("{}{hint}", model.label)), model.name.clone(), (!usual).then(|| model.name.clone()))
        });
        let standard: Vec<_> = standard.collect();
        let label = ai.preferred().map_or(text("choose a model"), |model| model.label.clone().into());
        let row = |label, buttons: Vec<Button>| {
            v_flex().w_full().gap_1().child(text(label)).child(h_flex().gap_2().flex_wrap().children(buttons))
        };
        let standard = (!standard.is_empty()).then(|| {
            let maisbot = cx.entity().downgrade();
            let button = Button::new("ai-standard").small().label(label).dropdown_caret(true);
            let menu = button.dropdown_menu(move |menu, _, _| {
                let menu = menu.scrollable(true).max_h(px(320.));
                standard.iter().fold(menu, |menu, (label, name, stored)| {
                    let (maisbot, stored, checked) = (maisbot.clone(), stored.clone(), Some(name) == chosen.as_ref());
                    menu.item(PopupMenuItem::new(label.clone()).checked(checked).on_click(move |_, _, cx| {
                        _ = maisbot.update(cx, |this, cx| this.change_ai(|ai| ai.standard = stored.clone(), cx));
                    }))
                })
            });
            v_flex().w_full().items_start().gap_1().child(text("standard_model")).child(menu)
        });

        let save = Button::new("ai-save").small().primary().disabled(edit.busy).label(text("save"));
        let save = save.on_click(cx.listener(|this, _, _, cx| this.save_ai(cx)));
        let back = Button::new("ai-back").small().label(text("back")).on_click(cx.listener(|this, _, _, cx| {
            this.error = None;
            this.ais.close();
            cx.notify();
        }));
        let delete = (own && !ai.id.is_empty()).then(|| {
            let label = if edit.confirm { "delete_really" } else { "delete" };
            let button = Button::new("ai-delete").small().danger().disabled(edit.busy).label(text(label));
            button.on_click(cx.listener(|this, _, _, cx| this.delete_ai(cx)))
        });
        page.child(
            v_flex()
                .w_full()
                .max_w(scaled(640.))
                .gap_4()
                .children(title)
                .children(fields)
                .child(models)
                .children(standard)
                .child(row("state_name", state))
                .child(h_flex().w_full().gap_2().child(save).child(back).child(div().flex_1()).children(delete))
                .when(edit.busy, |page| page.child(self.hint(text("trying"), cx))),
        )
    }

    /// Says what is missing before messages can be answered, with a way to change it.
    pub fn render_missing_login(&self, ai: Option<&Ai>, cx: &mut Context<Self>) -> Option<Div> {
        let text = |key| self.language.get(key);
        let hint = match ai {
            None => text("no_ai").to_string(),
            Some(ai) if ai.account == Account::LoggedOut => text("ai_logged_out").replace("{}", &ai.name),
            Some(_) => return None,
        };
        let button = self.overview().manages_ais.then(|| {
            let button = Button::new("missing-login").small().primary().label(text("login_do"));
            button.on_click(cx.listener(|this, _, window, cx| this.open_panel(Kind::Ais, window, cx)))
        });
        Some(h_flex().gap_2().flex_wrap().child(self.hint(hint.into(), cx)).children(button))
    }
}
