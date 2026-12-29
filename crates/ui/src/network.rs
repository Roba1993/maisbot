//! What the VMs of a project reach, for new projects and for their settings.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::Button,
    h_flex,
    input::{Input, InputState},
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Internet, Network};

use crate::{app::Maisbot, look::scaled, text::Language};

pub struct NetworkForm {
    network: Network,
    /// The hosts for `Internet::Only`, as typed.
    hosts: Entity<InputState>,
}

/// Where a click finds the form again.
pub type Find = fn(&mut Maisbot) -> Option<&mut NetworkForm>;

impl NetworkForm {
    pub fn new(network: Network, window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        let hosts = if let Internet::Only(hosts) = &network.internet { hosts.join(" ") } else { String::new() };
        let hosts = cx.new(|cx| InputState::new(window, cx).placeholder("github.com *.npmjs.org").default_value(hosts));
        Self { network, hosts }
    }

    /// Nothing if the list of hosts is wrong.
    pub fn read(&self, cx: &App) -> Option<Network> {
        let mut network = self.network.clone();
        if let Internet::Only(_) = network.internet {
            network.internet = Internet::only(&self.hosts.read(cx).value());
        }
        network.internet.is_valid().then_some(network)
    }

    pub fn render(&self, enabled: bool, find: Find, language: Language, cx: &mut Context<Maisbot>) -> Div {
        let text = |key| language.get(key);
        let muted = cx.theme().muted_foreground;
        let hint = |key| div().w_full().text_sm().text_color(muted).child(text(key));
        let choice = |id: &'static str, key, to: Network, selected: bool, cx: &mut Context<Maisbot>| {
            let button = Button::new(id).small().selected(selected).label(text(key)).disabled(!enabled);
            button.on_click(cx.listener(move |this, _, _, cx| {
                if let Some(form) = find(this) {
                    form.network = to.clone();
                }
                cx.notify();
            }))
        };
        let Network { internet, local } = &self.network;
        let sites = [
            ("internet-on", "internet_on", Internet::All),
            ("internet-only", "internet_only", Internet::Only(Vec::new())),
            ("internet-off", "internet_off", Internet::None),
        ];
        let sites = sites.map(|(id, key, to)| {
            let selected = std::mem::discriminant(internet) == std::mem::discriminant(&to);
            choice(id, key, Network { internet: to, local: *local }, selected, cx)
        });
        let locals = [("local-off", "internet_off", false), ("local-on", "internet_on", true)]
            .map(|(id, key, to)| choice(id, key, Network { internet: internet.clone(), local: to }, *local == to, cx));
        let section = |key| v_flex().w_full().items_start().gap_1().child(text(key));
        let hosts = matches!(internet, Internet::Only(_)).then(|| {
            let input = Input::new(&self.hosts).disabled(!enabled).aria_label(text("internet_hosts"));
            v_flex().w_full().gap_1().child(div().w(scaled(480.)).max_w_full().child(input)).child(hint("internet_hosts_hint"))
        });
        v_flex()
            .w_full()
            .gap_4()
            .child(section("internet").child(h_flex().flex_wrap().gap_2().children(sites)).children(hosts))
            .child(section("local_network").child(h_flex().gap_2().children(locals)).child(hint("local_network_hint")))
            .child(hint("network_hint"))
    }
}
