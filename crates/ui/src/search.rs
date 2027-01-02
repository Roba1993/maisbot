//! Who searches the web for all AIs: SearXNG, Claude or Codex. It belongs to the whole hub, so only its owner sees this.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Account, CLAUDE, CODEX, Call, PROOF_NEEDED, Reply, SearchWith, WebSearch};

use crate::app::{Maisbot, Pending};

const WITH: [(SearchWith, &str); 3] =
    [(SearchWith::Searxng, "SearXNG"), (SearchWith::Claude, "Claude"), (SearchWith::Codex, "Codex")];

pub struct SearchView {
    address: Entity<InputState>,
    secret: Entity<InputState>,
    /// SearXNG was clicked, but it has no address yet, so nothing is stored.
    wanted: bool,
    pub busy: bool,
    /// How many pages a try has found.
    found: Option<usize>,
}

impl SearchView {
    pub fn new(window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("https://searxng.example.com"));
        let secret = cx.new(|cx| InputState::new(window, cx));
        secret.update(cx, |state, cx| state.set_masked(true, window, cx));
        Self { address, secret, wanted: false, busy: false, found: None }
    }
}

impl Maisbot {
    pub fn fill_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let address = self.overview().search.as_ref().and_then(|search| search.address.clone()).unwrap_or_default();
        self.search.address.update(cx, |state, cx| state.set_value(address, window, cx));
        self.search.secret.update(cx, |state, cx| state.set_value("", window, cx));
        (self.search.wanted, self.search.busy, self.search.found) = (false, false, None);
    }

    /// Changes that need the passkey ask for it and are then sent again.
    fn send_search(&mut self, call: Call, cx: &mut Context<Self>) {
        (self.error, self.search.busy, self.search.found) = (None, true, None);
        self.call(call.clone(), Pending::WebSearch(Box::new(call)));
        cx.notify();
    }

    /// What is in the fields, for SearXNG.
    fn read_search(&self, cx: &App) -> (WebSearch, Option<String>) {
        let read = |input: &Entity<InputState>| Some(input.read(cx).value().trim().to_owned()).filter(|text| !text.is_empty());
        (WebSearch { address: read(&self.search.address), ..Default::default() }, read(&self.search.secret))
    }

    fn choose_search(&mut self, with: SearchWith, cx: &mut Context<Self>) {
        let Some(known) = self.overview().search.clone() else { return };
        self.search.wanted = with == SearchWith::Searxng && known.address.is_none();
        if self.search.wanted {
            return cx.notify();
        }
        self.send_search(Call::SaveSearch { search: WebSearch { with, ..known }, secret: None }, cx);
    }

    pub fn search_answer(&mut self, call: Call, result: Result<Reply, String>, window: &mut Window, cx: &mut Context<Self>) {
        self.search.busy = false;
        match (result, call) {
            (Err(error), call) if error == PROOF_NEEDED => {
                self.call_with_passkey(call.clone(), Pending::WebSearch(Box::new(call)), window, cx);
            }
            (Err(error), _) => self.error = Some(self.language.get(&error)),
            (Ok(Reply::Searched(count)), _) => self.search.found = Some(count),
            (Ok(_), Call::SaveSearch { search, .. }) => {
                self.search.wanted = false;
                self.search.secret.update(cx, |state, cx| state.set_value("", window, cx));
                // The user sees right away whether it works.
                if search.with == SearchWith::Searxng {
                    self.send_search(Call::TestSearch { search, secret: None }, cx);
                }
            }
            _ => {}
        }
        cx.notify();
    }

    /// Who searches, for the list of tools.
    pub fn search_name(&self) -> SharedString {
        let with = self.overview().search.as_ref().map(|search| search.with);
        let name = WITH.iter().find(|(choice, _)| Some(*choice) == with).map(|(_, name)| (*name).into());
        name.unwrap_or_else(|| self.language.get("all_projects"))
    }

    /// Nothing for users who may not change it.
    pub fn render_search(&self, cx: &mut Context<Self>) -> Option<Div> {
        let text = |key| self.language.get(key);
        let (known, view) = (self.overview().search.as_ref()?, &self.search);
        let with = if view.wanted { SearchWith::Searxng } else { known.with };
        let choices = WITH.iter().enumerate().map(|(ix, (choice, name))| {
            let button = Button::new(("search-with", ix)).small().selected(with == *choice).disabled(view.busy).label(*name);
            button.on_click(cx.listener(|this, _, _, cx| this.choose_search(*choice, cx)))
        });
        let choices: Vec<_> = choices.collect();
        let part = v_flex().w_full().gap_2().child(text("search_with")).child(h_flex().gap_2().flex_wrap().children(choices));
        if with != SearchWith::Searxng {
            let id = if with == SearchWith::Claude { CLAUDE } else { CODEX };
            let out = self.overview().ais.iter().any(|ai| ai.id == id && ai.account == Account::LoggedOut);
            let warning = out.then(|| div().text_color(cx.theme().danger).child(text("search_logged_out")));
            return Some(part.child(self.hint(text("search_provider_hint"), cx)).children(warning));
        }
        let field = |state: &Entity<InputState>, label: &'static str, hint: &'static str| {
            v_flex()
                .w_full()
                .gap_1()
                .child(text(label))
                .child(Input::new(state).aria_label(text(label)))
                .child(self.hint(text(hint), cx))
        };
        let (wanted, secret) = self.read_search(cx);
        let changed = known.with != with || known.address != wanted.address || secret.is_some();
        let save = Button::new("search-save").small().primary().disabled(view.busy || !changed).label(text("save"));
        let save = save.on_click(cx.listener(|this, _, _, cx| {
            let (search, secret) = this.read_search(cx);
            this.send_search(Call::SaveSearch { search, secret }, cx);
        }));
        let test = Button::new("search-test").small().disabled(view.busy).label(text("server_check"));
        let test = test.on_click(cx.listener(|this, _, _, cx| {
            let (search, secret) = this.read_search(cx);
            this.send_search(Call::TestSearch { search, secret }, cx);
        }));
        let remove = known.secret.then(|| {
            let button = Button::new("search-no-key").small().disabled(view.busy).label(text("search_no_key"));
            button.on_click(cx.listener(|this, _, _, cx| {
                let (search, _) = this.read_search(cx);
                this.send_search(Call::SaveSearch { search, secret: Some(String::new()) }, cx);
            }))
        });
        let state = match view.found {
            _ if view.busy => Some(text("trying")),
            Some(count) => Some(format!("{} {}", text("search_works"), self.language.count("search_pages", count)).into()),
            None => None,
        };
        Some(
            v_flex()
                .w_full()
                .gap_5()
                .child(part.child(self.hint(text("search_searxng_hint"), cx)))
                .child(field(&view.address, "address", "search_address_hint"))
                .child(field(&view.secret, "key", if known.secret { "key_kept" } else { "search_key_hint" }))
                .child(h_flex().gap_2().flex_wrap().child(save).child(test).children(remove))
                .children(state.map(|state| self.hint(state, cx))),
        )
    }
}
