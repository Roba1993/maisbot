//! The web servers of the session's VM. The hub passes them on, and this device draws their pages itself: in the app the web
//! view of the system, in a browser a frame of the page. The browser of the VM has nothing to do with it; only the AI uses it.
use std::collections::BTreeMap;

use futures_channel::mpsc::{UnboundedSender, unbounded};
use futures_util::StreamExt as _;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::Button,
    h_flex,
    input::{Input, InputEvent, InputState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::Call;

use crate::{
    app::{Maisbot, Pending},
    platform::Page,
    views::View,
};

/// What the hub answers, and the key of the text for it.
const NO_ADDRESS: &str = "no_web_address";

/// The browser tabs of the open session, by their numbers.
#[derive(Default)]
pub struct Web {
    pub tabs: BTreeMap<u8, WebTab>,
    /// Whether a menu is open. In a browser the page would cover it.
    pub covered: bool,
    /// Links that want a window of their own, which becomes a tab.
    links: Option<UnboundedSender<String>>,
}

pub struct WebTab {
    /// What the page shows. Nothing until somebody looks at a server.
    open: Option<Open>,
    address: Entity<InputState>,
    page: Option<Page>,
    /// Why there is no page, as a key of the texts.
    missing: Option<&'static str>,
}

#[derive(Clone, PartialEq)]
enum Open {
    Port(u16),
    Internet,
}

/// Port and path of an address in the VM, such as `localhost:3000/a` or `3000/a`. Nothing for servers elsewhere.
pub fn in_machine(address: &str) -> Option<(u16, String)> {
    let address = address.trim();
    let (usual, rest) = match address.split_once("://") {
        Some(("http", rest)) => (80, rest),
        Some(("https", rest)) => (443, rest),
        Some(_) => return None,
        None => (80, address),
    };
    let (host, path) = rest.split_at(rest.find(['/', '?', '#']).unwrap_or(rest.len()));
    let path = if path.starts_with('/') { path.into() } else { format!("/{path}") };
    if let Ok(port) = host.parse() {
        return Some((port, path));
    }
    let digits = |port: &str| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit());
    let (name, port) = match host.rsplit_once(':') {
        Some((name, port)) if digits(port) => (name, port.parse().ok()?),
        _ => (host, usual),
    };
    ["localhost", "127.0.0.1", "0.0.0.0", "[::1]"].contains(&name).then_some((port, path))
}

/// The address in the VM of a page that came through the hub, where it is `/<session>/<port>/`.
fn behind_hub(url: &str) -> Option<String> {
    let (_, rest) = url.split_once("://")?;
    let (session, rest) = rest.split_once('/')?.1.split_once('/')?;
    let (port, path) = rest.split_once('/')?;
    let ours = session.len() == 32 && session.bytes().all(|b| b.is_ascii_hexdigit()) && port.parse::<u16>().is_ok();
    ours.then(|| format!("localhost:{port}/{path}"))
}

/// The address of a page on the internet, as it was typed or without the beginning.
fn on_internet(address: &str) -> Option<String> {
    let address = address.trim();
    match address.split_once("://") {
        Some(("http" | "https", rest)) if !rest.is_empty() => Some(address.into()),
        None if !address.is_empty() && !address.contains(char::is_whitespace) => Some(format!("https://{address}")),
        _ => None,
    }
}

/// What the tab is called: the server without the rest.
pub fn server(address: &str) -> Option<&str> {
    let rest = address.split_once("://").map_or(address, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().map(|host| host.strip_prefix("www.").unwrap_or(host)).filter(|host| !host.is_empty())
}

impl Web {
    /// The pages of another VM have to go at once.
    pub fn clear(&mut self) {
        self.tabs.clear();
        self.covered = false;
    }

    /// Before the interface is drawn.
    pub fn begin(&self, window: &mut Window) {
        self.tabs.values().filter_map(|tab| tab.page.as_ref()).for_each(|page| page.begin(window));
    }
}

impl Maisbot {
    fn web_tab(&mut self, number: u8, window: &mut Window, cx: &mut Context<Self>) -> &mut WebTab {
        self.web.tabs.entry(number).or_insert_with(|| {
            let address = cx.new(|cx| InputState::new(window, cx).placeholder("localhost:3000"));
            cx.subscribe_in(&address, window, move |this, input, event: &InputEvent, window, cx| match event {
                InputEvent::PressEnter { .. } => this.go(number, window, cx),
                // Like in other browsers. The click that gave the focus first puts the cursor somewhere.
                InputEvent::Focus => {
                    let input = input.clone();
                    window.on_next_frame(move |_, cx| {
                        input.update(cx, |state, cx| {
                            let end = state.value().len();
                            state.set_selections(vec![(0..end, false)], cx);
                        });
                    });
                }
                _ => {}
            })
            .detach();
            WebTab { open: None, address, page: None, missing: None }
        })
    }

    /// Shows the page of a server in the VM.
    pub fn open_web(&mut self, number: u8, port: u16, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self.chat.as_ref().map(|chat| chat.session.clone()).filter(|_| self.may_edit()) else { return };
        if self.send.is_none() {
            return;
        }
        self.show_address(number, Open::Port(port), format!("localhost:{port}{path}"), window, cx);
        self.call(Call::Preview { session: session.clone(), port }, Pending::Web { session, number, path: path.into() });
        cx.notify();
    }

    fn show_address(&mut self, number: u8, open: Open, address: String, window: &mut Window, cx: &mut Context<Self>) {
        let tab = self.web_tab(number, window, cx);
        tab.open = Some(open);
        tab.address.update(cx, |state, cx| state.set_value(address.clone(), window, cx));
        if let Some(chat) = &self.chat {
            self.tabs.entry(chat.session.clone()).or_default().addresses.insert(number, address);
        }
    }

    /// Opens an address of any kind in the tab.
    fn visit(&mut self, number: u8, address: &str, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((port, path)) = in_machine(address) {
            self.open_web(number, port, &path, window, cx);
        } else if let Some(url) = on_internet(address) {
            // Many sites forbid to be shown in a frame, so a browser opens them beside Maisbot.
            if cfg!(target_family = "wasm") || !self.may_edit() {
                return cx.open_url(&url);
            }
            self.show_address(number, Open::Internet, url.clone(), window, cx);
            self.load_page(number, &url, window, cx);
            cx.notify();
        }
    }

    /// Goes to the typed address, also once more to the same one.
    fn go(&mut self, number: u8, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(tab) = self.web.tabs.get(&number) {
            let address = tab.address.read(cx).value();
            self.visit(number, &address, window, cx);
        }
    }

    /// Opens what the tab showed before. The first one otherwise takes the first server as soon as there is one.
    pub fn look_at_web(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab() != View::Web {
            return;
        }
        let number = self.open_page();
        if self.web_tab(number, window, cx).open.is_some() {
            return;
        }
        let known = self.own_tabs().and_then(|tabs| tabs.addresses.get(&number).cloned());
        if let Some(address) = known {
            self.visit(number, &address, window, cx);
        } else if number == 0
            && let Some(port) = self.seen.vm.ports.first()
        {
            self.open_web(number, *port, "/", window, cx);
        }
    }

    /// The number of the browser tab in front.
    fn open_page(&self) -> u8 {
        self.own_tabs().map_or(0, |tabs| tabs.web.open)
    }

    pub fn focus_address(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let address = self.web_tab(self.open_page(), window, cx).address.clone();
        address.update(cx, |state, cx| state.focus(window, cx));
    }

    /// The hub has made the port reachable.
    pub fn web_answer(&mut self, (session, number): (&str, u8), url: &str, window: &mut Window, cx: &mut Context<Self>) {
        // Meanwhile somebody may have closed the tab or gone somewhere else with it.
        let waits = self.web.tabs.get(&number).is_some_and(|tab| matches!(tab.open, Some(Open::Port(_))));
        if waits && self.chat.as_ref().is_some_and(|chat| chat.session == session) {
            self.load_page(number, url, window, cx);
        }
    }

    /// The hub has no address for such pages.
    pub fn web_refused(&mut self, number: u8, error: &str, cx: &mut Context<Self>) {
        match self.web.tabs.get_mut(&number).filter(|_| error == NO_ADDRESS) {
            Some(tab) => (tab.missing, tab.page) = (Some(NO_ADDRESS), None),
            None => self.error = Some(self.language.get(error)),
        }
        cx.notify();
    }

    fn load_page(&mut self, number: u8, url: &str, window: &mut Window, cx: &mut Context<Self>) {
        let links = self.links(window, cx);
        let language = self.language;
        let tab = self.web_tab(number, window, cx);
        if tab.page.is_none() {
            tab.page = Page::new(language, links, window, cx);
            tab.missing = tab.page.is_none().then_some("web_outside");
        }
        if let Some(page) = &tab.page {
            tab.missing = None;
            page.load(url);
        }
    }

    /// Where pages send the links that want a window of their own.
    fn links(&mut self, window: &mut Window, cx: &mut Context<Self>) -> UnboundedSender<String> {
        if let Some(links) = &self.web.links {
            return links.clone();
        }
        let (links, mut wanted) = unbounded::<String>();
        cx.spawn_in(window, async move |this, cx| {
            while let Some(url) = wanted.next().await {
                let open = this.update_in(cx, |this, window, cx| {
                    let address = behind_hub(&url).unwrap_or(url);
                    this.add_web(Some(&address), window, cx);
                });
                if open.is_err() {
                    break;
                }
            }
        })
        .detach();
        self.web.links = Some(links.clone());
        links
    }

    /// Opens one more tab, with this address or for one that the user types.
    pub fn add_web(&mut self, address: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(number) = self.add_sub(View::Web) else { return };
        if let Some(address) = address {
            self.visit(number, address, window, cx);
        }
        self.add_view(View::Web, window, cx);
        if address.is_none() {
            self.focus_address(window, cx);
        }
    }

    /// Opens the same page in the user's own browser.
    fn open_outside(&mut self, number: u8, cx: &mut Context<Self>) {
        let Some(tab) = self.web.tabs.get(&number) else { return };
        let address = tab.address.read(cx).value();
        if let Some((port, path)) = in_machine(&address) {
            self.open_preview(port, &path, cx);
        } else if let Some(url) = on_internet(&address) {
            cx.open_url(&url);
        }
    }

    pub fn render_web(&self, cx: &mut Context<Self>) -> AnyElement {
        let number = self.open_page();
        let text = |key| self.language.get(key);
        let Some(tab) = self.web.tabs.get(&number) else { return div().into_any_element() };
        let (ports, open) = (&self.seen.vm.ports, &tab.open);
        let reload = Button::new("web-reload").small().label("↻").tooltip(text("reload")).disabled(open.is_none());
        let outside = Button::new("web-outside").small().label(text("open_outside")).tooltip(text("preview_hint"));
        // With one server there is nothing to choose, unless another one is open.
        let several = ports.len() > 1 || ports.iter().any(|port| *open != Some(Open::Port(*port)));
        let choice = ports.iter().filter(|_| several && *open != Some(Open::Internet)).map(|port| {
            let port = *port;
            let button = Button::new(("web-port", usize::from(port))).small().label(port.to_string());
            button
                .selected(*open == Some(Open::Port(port)))
                .on_click(cx.listener(move |this, _, window, cx| this.open_web(number, port, "/", window, cx)))
        });
        let bar = h_flex()
            .w_full()
            .p_2()
            .gap_1()
            .border_b_1()
            .border_color(cx.theme().border)
            .child(reload.on_click(cx.listener(move |this, _, window, cx| this.go(number, window, cx))))
            .children(choice.collect::<Vec<_>>())
            .child(div().flex_1().min_w_0().child(Input::new(&tab.address).small().aria_label(text("address"))))
            .child(outside.disabled(open.is_none()).on_click(cx.listener(move |this, _, _, cx| this.open_outside(number, cx))));
        let view = match tab.page.as_ref().filter(|_| open.is_some()) {
            Some(page) => div().size_full().child(page.element(self.web.covered)).into_any_element(),
            None => self.hint(text(web_hint(open.is_some(), tab.missing, number)), cx).p_4().into_any_element(),
        };
        v_flex()
            .size_full()
            .min_w_0()
            .child(self.render_subs(View::Web, cx))
            .child(bar)
            .child(div().flex_1().min_h_0().w_full().child(view))
            .into_any_element()
    }
}

/// What stands in place of a page.
fn web_hint(wanted: bool, missing: Option<&'static str>, number: u8) -> &'static str {
    match (wanted, missing) {
        (true, None) => "connecting",
        (true, Some(reason)) => reason,
        (false, _) if number == 0 => "web_none",
        (false, _) => "web_new",
    }
}

#[cfg(test)]
mod tests {
    use super::{behind_hub, in_machine, on_internet, server};

    #[test]
    fn only_servers_of_the_vm_are_local() {
        for (address, port, path) in [
            ("http://localhost:8000", 8000, "/"),
            ("http://localhost/a:b", 80, "/a:b"),
            ("https://127.0.0.1:3000/x?y", 3000, "/x?y"),
            ("http://[::1]:80/", 80, "/"),
            (" localhost:5173?a=b ", 5173, "/?a=b"),
            ("3000/a", 3000, "/a"),
        ] {
            assert_eq!(in_machine(address), Some((port, path.into())), "{address}");
        }
        for address in [
            "https://example.com",
            "http://localhost.example.com:80/",
            "http://localhost:1@example.com/",
            "mailto:a@localhost",
            "file:///etc/passwd",
            "localhost:99999",
            "",
        ] {
            assert_eq!(in_machine(address), None, "{address}");
        }
    }

    #[test]
    fn a_page_from_the_hub_is_one_of_the_vm() {
        let here = "https://web.example.com/65a5cb30a905509bd383876ab2f458a4";
        assert_eq!(behind_hub(&format!("{here}/3000/a?b")).as_deref(), Some("localhost:3000/a?b"));
        for other in [&format!("{here}/x/"), "https://example.com/", "https://example.com/a/80/", "about:blank"] {
            assert_eq!(behind_hub(other), None, "{other}");
        }
    }

    #[test]
    fn understands_typed_addresses() {
        assert_eq!(on_internet(" example.com/a ").as_deref(), Some("https://example.com/a"));
        assert_eq!(on_internet("http://example.com").as_deref(), Some("http://example.com"));
        for nothing in ["", "file:///etc/passwd", "two words", "https://"] {
            assert_eq!(on_internet(nothing), None, "{nothing}");
        }
        assert_eq!(server("localhost:3000/a"), Some("localhost:3000"));
        assert_eq!(server("https://www.example.com?a"), Some("example.com"));
    }
}
