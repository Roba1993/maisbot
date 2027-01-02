//! The page of the devices that provide the VMs: what is on them, their default size, and who may be one at all.
use gpui_kit::component::{
    Disableable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    h_flex, v_flex,
};
use gpui_kit::{assets::IconName, prelude::*, *};
use maisbot_api::{Call, DeviceInfo, KeyInfo, SessionInfo, Size};

use crate::{
    access::{about, ago},
    app::{Maisbot, Pending},
    entries::{Details, Entry, Page},
    panels::Kind,
    platform::WEB,
};

#[derive(Default)]
pub struct RunnersView {
    /// The first one without a choice.
    open: Option<String>,
    /// Shows how to connect another one.
    connects: bool,
    /// Whether a narrow window shows the runner instead of the list.
    details: bool,
    /// What needs a second click, such as the deletion of a VM.
    confirm: Option<String>,
}

impl RunnersView {
    pub fn connect(&mut self) {
        (self.connects, self.details, self.confirm) = (true, true, None);
    }

    /// Back to the list, where the new one appears.
    pub fn connected(&mut self) {
        (self.connects, self.details) = (false, false);
    }

    fn show(&mut self, id: String) {
        *self = Self { open: Some(id), details: true, ..Self::default() };
    }

    /// Whether this was the second click.
    fn confirms(&mut self, what: &str) -> bool {
        let second = self.confirm.as_deref() == Some(what);
        self.confirm = (!second).then(|| what.into());
        second
    }

    fn asks(&self, what: &str) -> bool {
        self.confirm.as_deref() == Some(what)
    }
}

impl Maisbot {
    fn vms_on(&self, device: &str) -> Vec<&SessionInfo> {
        let here = |info: &&SessionInfo| info.device_id.as_deref() == Some(device) && !info.planner && !info.archived;
        let mut all: Vec<_> = self.overview().sessions.iter().filter(here).collect();
        all.sort_by_key(|info| (!info.runs, std::cmp::Reverse(info.at)));
        all
    }

    fn runner_state(&self, device: &DeviceInfo) -> SharedString {
        let text = |key| self.language.get(key);
        let vms = self.vms_on(&device.id);
        match device.max_vms {
            Some(most) => {
                let runs = vms.iter().filter(|info| info.runs).count();
                format!("{} · {runs} {} {most} VMs", text("online"), text("of")).into()
            }
            None => format!("{} · {} VMs", text("offline"), vms.len()).into(),
        }
    }

    pub fn render_runners(&self, narrow: bool, cx: &mut Context<Self>) -> AnyElement {
        let text = |key| self.language.get(key);
        let (view, devices) = (&self.runners, &self.overview().devices);
        let open = devices.iter().find(|device| Some(&device.id) == view.open.as_ref()).or(devices.first());
        let open = open.filter(|_| !view.connects);
        let entries = devices.iter().enumerate().map(|(ix, device)| {
            let selected = !narrow && open.is_some_and(|open| open.id == device.id);
            let (name, about) = (device.name.clone().into(), self.runner_state(device));
            let entry = Entry { icon: IconName::Server, name, about, selected, changed: false, side: None };
            let id = device.id.clone();
            let click = move |this: &mut Self, _: &mut Window, _: &mut Context<Self>| {
                this.runners.show(id.clone());
                this.device_size = None;
            };
            self.render_entry(("runner", ix), entry, click, cx)
        });
        let entries = entries.collect();
        let details = match open {
            Some(device) => Details {
                name: device.name.clone().into(),
                about: Some(self.runner_state(device)),
                side: Vec::new(),
                body: self.render_runner(device, cx).into_any_element(),
            },
            None => Details {
                name: text("runner_connect"),
                about: None,
                side: Vec::new(),
                body: self.render_connect(cx).into_any_element(),
            },
        };
        let add = Button::new("runner-connect").small().ghost().icon(IconName::Plus).tooltip(text("runner_connect"));
        let add = add.on_click(cx.listener(|this, _, _, cx| {
            (this.access.found, this.error) = (None, None);
            this.runners.connect();
            cx.notify();
        }));
        let page = Page {
            name: text("runners"),
            add: Some(add.into_any_element()),
            entries,
            hint: devices.is_empty().then(|| text("no_device")),
            details: Some(details),
            back: view.details.then_some(|this| this.runners.details = false),
        };
        self.render_page(page, narrow, cx)
    }

    fn render_connect(&self, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let command = format!("maisbot-runner connect {}", self.settings.hub.trim_end_matches('/'));
        let copy = Clipboard::new("runner-command").small().label(text("copy")).value(command.clone());
        v_flex()
            .w_full()
            .gap_5()
            .child(
                v_flex()
                    .w_full()
                    .gap_2()
                    .items_start()
                    .child(self.hint(text("runner_connect_hint"), cx))
                    .child(h_flex().gap_2().flex_wrap().text_sm().child(command).child(copy)),
            )
            .child(self.render_pair(cx))
            .child(self.hint(text("runner_approve_hint"), cx))
    }

    fn render_runner(&self, device: &DeviceInfo, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let size = self.render_device_size(&device.id, cx).map(|size| self.group(None, vec![size], cx));
        let vms = self.vms_on(&device.id).into_iter().map(|info| self.render_runner_vm(device, info, cx));
        let mut vms: Vec<_> = vms.collect();
        if vms.is_empty() {
            vms.push(self.hint(text("runner_no_vms"), cx));
        }
        let vms = self.group(Some(text("runner_vms")), vms, cx);
        v_flex().w_full().gap_5().children(size).child(vms).children(self.render_runner_link(device, cx))
    }

    fn render_runner_vm(&self, device: &DeviceInfo, info: &SessionInfo, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let project = self.projects().iter().find(|project| project.id == info.project);
        let name = project.map_or_else(|| info.title.clone(), |project| format!("{} · {}", project.name, info.title));
        let size = info.size.unwrap_or_default().or(project.map(|project| project.size).unwrap_or_default());
        let Size { cpus, memory, disk } = size.or(device.usual.unwrap_or_default());
        let value = |number: Option<u32>, unit: &str| number.map(|number| format!("{number} {unit}")).unwrap_or_default();
        let works = if info.working { text("vm_works") } else { SharedString::default() };
        let state = text(if info.runs { "vm_runs" } else { "vm_stopped" });
        let sizes =
            [value(cpus, &text("device_cores")), value(memory, &text("device_memory")), value(disk, &text("device_disk"))];
        let hint = about([&state, &works, &sizes[0], &sizes[1], &sizes[2]]);

        let key = |what: &str| SharedString::from(format!("runner-{what}-{}", info.id));
        let button = |what: &str, icon, label| Button::new(key(what)).small().ghost().icon(icon).tooltip(text(label));
        let id = info.id.clone();
        let open = button("open", IconName::MessageSquare, "open_vm");
        let open = open.on_click(cx.listener(move |this, _, window, cx| {
            this.panel = None;
            this.open(id.clone(), window, cx);
        }));
        let kind = Kind::Session(info.id.clone());
        let settings = button("settings", IconName::Settings, "vm_settings");
        let settings = settings.on_click(cx.listener(move |this, _, window, cx| this.open_panel(kind.clone(), window, cx)));
        let edits = self.edits(&info.project) && device.online;
        // An AI that works there would be interrupted, so that needs a second click.
        let restart = (edits && info.runs).then(|| {
            let (id, works, what) = (info.id.clone(), info.working, key("restart"));
            let restart = if self.runners.asks(&what) {
                Button::new(what.clone()).small().label(text("restart_really"))
            } else {
                button("restart", IconName::RotateCw, "restart_vm")
            };
            restart.on_click(cx.listener(move |this, _, _, cx| {
                if !works || this.runners.confirms(&what) {
                    this.restart_vm(id.clone(), cx);
                }
                cx.notify();
            }))
        });
        let what = key("delete");
        let asks = self.runners.asks(&what);
        let delete = (edits && !info.working).then(|| {
            let id = info.id.clone();
            let delete = if asks {
                Button::new(what.clone()).small().danger().label(text("archive_really"))
            } else {
                button("delete", IconName::Archive, "to_archive")
            };
            delete.on_click(cx.listener(move |this, _, _, cx| {
                if this.runners.confirms(&what) {
                    this.error = None;
                    let call = Call::ArchiveSession { session: id.clone(), archived: true };
                    this.call(call, Pending::Nothing);
                }
                cx.notify();
            }))
        });
        let power = self.power_button("runner-power", info, true, cx).filter(|_| device.online);
        let buttons = h_flex().gap_1().children(power).children(restart).child(open).child(settings).children(delete);
        let row = self.setting(name, Some(hint), Some(buttons.into_any_element()), cx);
        v_flex().w_full().gap_2().child(row).children(asks.then(|| self.hint(text("archive_hint"), cx)))
    }

    /// Whether the runner may connect, and the end of that.
    fn render_runner_link(&self, device: &DeviceInfo, cx: &mut Context<Self>) -> Option<Div> {
        let text = |key| self.language.get(key);
        let keys = &self.access.data.as_ref()?.keys;
        let key = keys.iter().find(|key| key.device.as_ref() == Some(&device.id));
        let row = match key {
            Some(key) => self.render_disconnect(device, key, cx),
            None => self.render_remove(device, cx),
        };
        Some(self.group(Some(text("runner_link")), vec![row], cx))
    }

    fn render_disconnect(&self, device: &DeviceInfo, key: &KeyInfo, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let last = (!device.online).then(|| format!("{} {}", text("runner_last"), ago(key.seen, self.language)));
        let hint = about([&key.address, last.as_deref().unwrap_or_default()]);
        let what = format!("disconnect-{}", device.id);
        let asks = self.runners.asks(&what);
        let button = Button::new("runner-disconnect").small().disabled(self.access.busy);
        let button = if asks { button.danger() } else { button };
        let button = button.label(text(if asks { "runner_disconnect_really" } else { "runner_disconnect" }));
        let id = key.id.clone();
        let button = button.on_click(cx.listener(move |this, _, window, cx| {
            if this.runners.confirms(&what) {
                let call = Call::Revoke { id: id.clone() };
                this.error = None;
                if WEB {
                    this.call(call, Pending::AccessChanged);
                } else {
                    this.call_with_passkey(call, Pending::AccessChanged, window, cx);
                }
            }
            cx.notify();
        }));
        let name = format!("{} {}", text("runner_allowed"), ago(key.created, self.language));
        let row = self.setting(name, Some(hint), Some(button.into_any_element()), cx);
        v_flex().w_full().gap_2().child(row).children(asks.then(|| self.hint(text("runner_disconnect_hint"), cx)))
    }

    fn render_remove(&self, device: &DeviceInfo, cx: &mut Context<Self>) -> Div {
        let text = |key| self.language.get(key);
        let here = |folder: &maisbot_api::FolderPlace| folder.device == device.id;
        let folders = self.projects().iter().filter(|project| project.folder.as_ref().is_some_and(here));
        let folders: Vec<_> = folders.map(|project| project.name.as_str()).collect();
        let what = format!("remove-{}", device.id);
        let asks = self.runners.asks(&what);
        let button = Button::new("runner-remove").small().danger().disabled(!folders.is_empty());
        let button = button.label(text(if asks { "runner_remove_really" } else { "remove" }));
        let id = device.id.clone();
        let button = button.on_click(cx.listener(move |this, _, _, cx| {
            if this.runners.confirms(&what) {
                this.error = None;
                this.call(Call::RemoveDevice { device: id.clone() }, Pending::Nothing);
            }
            cx.notify();
        }));
        let row = self.setting(text("runner_blocked"), Some(text("runner_blocked_hint")), Some(button.into_any_element()), cx);
        let more = if folders.is_empty() {
            asks.then(|| text("runner_remove_hint"))
        } else {
            Some(text("runner_folders").replace("{}", &folders.join(", ")).into())
        };
        v_flex().w_full().gap_2().child(row).children(more.map(|more| self.hint(more, cx)))
    }
}
