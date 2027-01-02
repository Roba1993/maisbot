//! What devices and VMs use, with small charts of the last minutes.
use std::time::Duration;

use gpui_kit::component::{
    ActiveTheme as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    h_flex, v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{Call, DeviceLoad, Internet, LOAD_SPAN, Load, LoadHistory, LoadPoint};

use crate::{
    app::{Maisbot, Pending},
    look::scaled,
    panels::{Kind, length},
    size::SizeForm,
};

/// As often as devices measure.
const PAUSE: Duration = Duration::from_secs(5);
/// A longer time without measurements is a gap in the chart.
const GAP: i64 = 20_000;
const CHART_HEIGHT: f32 = 36.;

/// `1288490189` as `1.2 GB`.
pub fn bytes(number: u64) -> String {
    const NAMES: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    let (mut value, mut name) = (number as f64, 0);
    while value >= 999.5 && name + 1 < NAMES.len() {
        value /= 1024.;
        name += 1;
    }
    let places = usize::from(name > 0 && value < 9.95);
    format!("{value:.places$} {}", NAMES[name])
}

/// Adds the new points to those that were known before.
fn merge(old: &[DeviceLoad], new: &mut [DeviceLoad]) {
    fn join(old: Option<&LoadHistory>, new: &mut LoadHistory) {
        let first = new.points.first().map_or(i64::MAX, |point| point.at);
        let known = old.map_or(&[][..], |old| &old.points);
        let mut points: Vec<_> = known.iter().filter(|point| point.at < first).copied().collect();
        points.append(&mut new.points);
        let newest = points.last().map_or(0, |point| point.at);
        points.retain(|point| point.at > newest - LOAD_SPAN);
        new.points = points;
    }
    for device in new {
        let old = old.iter().find(|old| old.id == device.id);
        if let Some(load) = &mut device.load {
            join(old.and_then(|old| old.load.as_ref()), load);
        }
        for (session, load) in &mut device.vms {
            let vm = old.and_then(|old| old.vms.iter().find(|(id, _)| id == session));
            join(vm.map(|(_, load)| load), load);
        }
    }
}

fn newest(devices: &[DeviceLoad]) -> i64 {
    let all = devices.iter().flat_map(|device| device.load.iter().chain(device.vms.iter().map(|(_, load)| load)));
    all.filter_map(|load| load.points.last()).map(|point| point.at).max().unwrap_or_default()
}

/// Positions of the points between 0 and 1, in parts without a gap.
fn lines(points: &[LoadPoint], value: fn(&LoadPoint) -> u8) -> Vec<Vec<(f32, f32)>> {
    let Some(end) = points.last().map(|point| point.at) else { return Vec::new() };
    points
        .chunk_by(|a, b| b.at - a.at <= GAP)
        .map(|part| {
            let place = |point: &LoadPoint| {
                (1. - (end - point.at) as f32 / LOAD_SPAN as f32, 1. - f32::from(value(point).min(100)) / 100.)
            };
            part.iter().map(place).collect()
        })
        .collect()
}

/// The last minutes from 0 to 100 percent.
fn chart(points: &[LoadPoint], value: fn(&LoadPoint) -> u8, color: Hsla, base: Hsla) -> impl IntoElement + use<> {
    let lines = lines(points, value);
    let paint = move |bounds: Bounds<Pixels>, (), window: &mut Window, _: &mut App| {
        // Half of the line would be cut off at the edges.
        let height = bounds.size.height - px(2.);
        let place = |(x, y): (f32, f32)| point(bounds.left() + bounds.size.width * x, bounds.top() + px(1.) + height * y);
        let floor = Bounds::new(point(bounds.left(), bounds.bottom() - px(1.)), size(bounds.size.width, px(1.)));
        window.paint_quad(fill(floor, base));
        for line in lines.iter().filter(|line| line.len() > 1) {
            let (mut area, mut stroke) = (PathBuilder::fill(), PathBuilder::stroke(px(1.5)));
            area.move_to(place((line[0].0, 1.)));
            stroke.move_to(place(line[0]));
            for (ix, spot) in line.iter().enumerate() {
                area.line_to(place(*spot));
                if ix > 0 {
                    stroke.line_to(place(*spot));
                }
            }
            area.line_to(place((line[line.len() - 1].0, 1.)));
            area.close();
            if let Ok(area) = area.build() {
                window.paint_path(area, color.opacity(0.12));
            }
            if let Ok(stroke) = stroke.build() {
                window.paint_path(stroke, color);
            }
        }
    };
    canvas(|_, _, _| (), paint).w_full().h(px(CHART_HEIGHT))
}

impl Maisbot {
    /// Asks again and again while somebody can see the numbers.
    pub fn watch_load(window: &mut Window, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn_in(window, async move |this, cx| {
            while this.update(cx, |this, _| this.ask_load()).is_ok() {
                cx.background_executor().timer(PAUSE).await;
            }
        })
    }

    pub fn ask_load(&mut self) {
        let shown = self.shows_machine() || self.panel.as_ref().is_some_and(|panel| panel.kind == Kind::Load);
        if shown {
            self.call(Call::Load { after: newest(&self.load) }, Pending::Load);
        }
    }

    pub fn receive_load(&mut self, mut devices: Vec<DeviceLoad>) {
        merge(&self.load, &mut devices);
        self.load = devices;
    }

    /// The VM of the open session: where it runs, what it uses and what it reaches.
    pub fn render_machine(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let page = v_flex().id("machine").size_full().p_4().gap_4().items_start().overflow_y_scroll();
        let Some(info) = self.current() else { return page };
        let vm = self.load.iter().flat_map(|device| &device.vms).find(|(id, _)| *id == info.id).map(|(_, load)| load);
        let state = match vm {
            Some(load) => {
                let uptime = length(load.now.uptime as i64 / 60);
                format!("{}, {} {uptime}", text("only_this_vm"), text("running_for")).into()
            }
            None => text("machine_off"),
        };
        let head = h_flex()
            .gap_2()
            .flex_wrap()
            .children(info.device.clone().filter(|_| self.several_devices()))
            .child(self.hint(state, cx));
        let head = head.children(self.power_button("machine", info, false, cx));
        let load = vm.map(|load| {
            let load = v_flex().w_full().max_w(scaled(900.)).gap_2().child(self.render_load(load, cx));
            load.child(self.hint(text("load_hint"), cx))
        });
        let network = self.projects().iter().find(|project| project.id == info.project).map(|project| {
            let network = info.network.as_ref().unwrap_or(&project.network);
            let internet = match &network.internet {
                Internet::All => text("internet_on"),
                Internet::None => text("internet_off"),
                Internet::Only(hosts) => format!("{}: {}", text("internet_only"), hosts.join(" ")).into(),
            };
            let local = text(if network.local { "internet_on" } else { "internet_off" });
            let line = |name, value: SharedString| {
                h_flex()
                    .gap_2()
                    .items_start()
                    .child(div().flex_none().w(scaled(150.)).child(self.hint(text(name), cx)))
                    .child(value)
            };
            let kind = Kind::Session(info.id.clone());
            let change = Button::new("machine-network").small().label(text("machine_network"));
            let change = change.on_click(cx.listener(move |this, _, window, cx| this.open_panel(kind.clone(), window, cx)));
            v_flex()
                .gap_1()
                .items_start()
                .text_sm()
                .child(line("internet", internet))
                .child(line("local_network", local))
                .child(div().mt_1().child(change))
        });
        page.child(head).children(load).children(network)
    }

    /// What the VMs of an own device get where nobody has chosen.
    pub fn render_device_size(&self, id: &str, cx: &mut Context<Self>) -> Option<Div> {
        let text = |key| self.language.get(key);
        let device = self.overview().devices.iter().find(|device| device.id == id && device.online)?;
        let usual = device.usual?;
        let part = v_flex().w_full().gap_2().items_start();
        if let Some((_, form)) = self.device_size.as_ref().filter(|(open, _)| open == id) {
            let (cancel, save) = (Button::new("device-size-cancel"), Button::new("device-size-save"));
            let cancel = cancel.small().label(text("cancel")).on_click(cx.listener(|this, _, _, cx| {
                this.device_size = None;
                cx.notify();
            }));
            let save = save.small().primary().label(text("save")).on_click(cx.listener(|this, _, _, cx| {
                if let Some((device, form)) = this.device_size.take() {
                    this.call(Call::ChangeDevice { device, size: form.read(cx) }, Pending::Nothing);
                }
                cx.notify();
            }));
            return Some(
                part.child(div().text_sm().child(text("device_size")))
                    .child(form.render(true, self.language, cx))
                    .child(self.hint(text("device_size_hint"), cx))
                    .child(h_flex().gap_2().child(save).child(cancel)),
            );
        }
        let value = |number: Option<u32>, unit: &str| number.map(|number| format!("{number} {unit}"));
        let cores = value(usual.cpus, &text("device_cores"));
        let values: Vec<_> = cores
            .into_iter()
            .chain(value(usual.memory, &text("device_memory")))
            .chain(value(usual.disk, &text("device_disk")))
            .collect();
        let line = format!("{}: {}", text("device_size"), values.join(" · "));
        let change = (!device.usual_fixed).then(|| {
            let id = id.to_owned();
            let button = Button::new(SharedString::from(format!("device-size-{id}"))).small().label(text("change"));
            button.on_click(cx.listener(move |this, _, _, cx| {
                let device = this.overview().devices.iter().find(|device| device.id == id).cloned();
                this.device_size = device.map(|device| (id.clone(), SizeForm::of_device(&device, cx)));
                cx.notify();
            }))
        });
        let fixed = device.usual_fixed.then(|| self.hint(text("device_size_fixed"), cx));
        Some(part.child(h_flex().gap_2().flex_wrap().text_sm().child(line).children(change)).children(fixed))
    }

    /// Four numbers side by side, the first two with their last minutes.
    fn render_load(&self, history: &LoadHistory, cx: &Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let theme = cx.theme();
        let (muted, line, color, warn) = (theme.muted_foreground, theme.border, theme.primary, theme.danger);
        let of = |used: u64, total: u64| format!("{} {} {}", bytes(used), text("of"), bytes(total));
        let share = |used: u64, total: u64| used as f32 / total.max(1) as f32;
        let tile = |name: SharedString, value: String, below: AnyElement| {
            v_flex()
                .flex_1()
                .min_w(scaled(150.))
                .gap_1()
                .child(div().text_xs().text_color(muted).child(name))
                .child(div().text_sm().child(value))
                .child(below)
        };
        let Load { cpu, cpus, memory, memory_total, disk, disk_total, received, sent, .. } = history.now;
        let cores = format!("{cpu} % {} {cpus} {}", text("of"), text("cores"));
        let full = share(disk, disk_total);
        let bar = div()
            .w_full()
            .h(px(4.))
            .mt_1()
            .rounded_full()
            .bg(line)
            .child(div().h_full().rounded_full().bg(if full >= 0.9 { warn } else { color }).w(relative(full.clamp(0., 1.))));
        let net = format!("↓ {}/s   ↑ {}/s", bytes(received), bytes(sent));
        h_flex()
            .w_full()
            .items_start()
            .flex_wrap()
            .gap_4()
            .child(tile(text("processor"), cores, chart(&history.points, |point| point.cpu, color, line).into_any_element()))
            .child(tile(
                text("memory"),
                of(memory, memory_total),
                chart(&history.points, |point| point.memory, color, line).into_any_element(),
            ))
            .child(tile(text("disk"), of(disk, disk_total), bar.into_any_element()))
            .child(tile(text("network"), net, div().into_any_element()))
    }

    pub fn render_loads(&self, page: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        let text = |key| self.language.get(key);
        let border = cx.theme().border;
        let mut parts = Vec::new();
        for device in &self.load {
            let since = |load: &Load| format!("{} {}", text("running_for"), length(load.uptime as i64 / 60));
            let count = format!("{} {} {} VMs", device.vms.len(), text("of"), device.max_vms);
            let state = device.load.iter().map(|load| since(&load.now)).chain([count]).collect::<Vec<_>>().join(" · ");
            let head = h_flex().gap_2().child(div().child(device.name.clone())).child(self.hint(state.into(), cx));
            let own = device.load.as_ref().map(|load| self.render_load(load, cx));
            let mut vms = Vec::new();
            for (ix, (id, load)) in device.vms.iter().enumerate() {
                let session = self.overview().sessions.iter().find(|session| session.id == *id);
                let title = session.map(|session| {
                    let project = self.projects().iter().find(|project| project.id == session.project);
                    format!("{} · {}", project.map_or("?", |project| &project.name), session.title)
                });
                let id = id.clone();
                let open = Button::new(SharedString::from(format!("vm-{}-{ix}", device.id))).small().ghost();
                let open = open.label(title.unwrap_or_else(|| "?".into())).on_click(cx.listener(move |this, _, window, cx| {
                    this.open(id.clone(), window, cx);
                }));
                let head =
                    h_flex().gap_2().child(div().ml(scaled(-8.)).child(open)).child(self.hint(since(&load.now).into(), cx));
                vms.push(
                    v_flex()
                        .w_full()
                        .gap_1()
                        .p_3()
                        .items_start()
                        .border_1()
                        .border_color(border)
                        .rounded_md()
                        .child(head)
                        .child(self.render_load(load, cx)),
                );
            }
            parts.push(v_flex().w_full().max_w(scaled(900.)).gap_3().items_start().child(head).children(own).children(vms));
        }
        let empty = parts.is_empty().then(|| self.hint(text("no_device"), cx));
        page.child(self.hint(text("load_hint"), cx)).children(parts).children(empty)
    }
}

#[cfg(test)]
mod tests {
    // Not everything: GPUI has its own `test`.
    use super::{DeviceLoad, LOAD_SPAN, LoadHistory, LoadPoint, bytes, lines, merge, newest};

    fn device(times: &[i64]) -> DeviceLoad {
        let points = times.iter().map(|at| LoadPoint { at: *at, cpu: 50, memory: 0 }).collect();
        let load = LoadHistory { points, ..Default::default() };
        DeviceLoad { id: "d".into(), name: String::new(), max_vms: 4, load: Some(load.clone()), vms: vec![("s".into(), load)] }
    }

    #[test]
    fn sizes_are_short() {
        assert_eq!([0, 999, 2048, 340 << 20, 2 << 30].map(bytes), ["0 B", "999 B", "2.0 kB", "340 MB", "2.0 GB"]);
        assert_eq!(bytes(1023 << 20), "1.0 GB");
    }

    #[test]
    fn new_points_follow_the_known_ones_once() {
        let times = |device: &DeviceLoad| device.vms[0].1.points.iter().map(|point| point.at).collect::<Vec<_>>();
        let mut new = [device(&[2000, 3000])];
        merge(&[device(&[1000, 2000])], &mut new);
        assert_eq!((times(&new[0]), newest(&new)), (vec![1000, 2000, 3000], 3000));
        let mut later = [device(&[2500 + LOAD_SPAN])];
        merge(&new, &mut later);
        assert_eq!(times(&later[0]), [3000, 2500 + LOAD_SPAN]);
    }

    #[test]
    fn a_pause_is_a_gap_in_the_chart() {
        let parts = lines(&device(&[0, 5_000, 60_000, LOAD_SPAN]).load.unwrap().points, |point| point.cpu);
        assert_eq!(parts.iter().map(Vec::len).collect::<Vec<_>>(), [2, 1, 1]);
        assert_eq!((parts[0][0], parts[2][0]), ((0., 0.5), (1., 0.5)));
    }
}
