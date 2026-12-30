//! Projects from a folder of a device, and writing changes back into it.
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    clipboard::Clipboard,
    h_flex,
    input::{Input, InputState},
    label::Label,
    v_flex,
};
use gpui_kit::{prelude::*, *};
use maisbot_api::{DeviceInfo, FileState, FolderInfo, FolderList, FolderPlace, FolderPlan, Network, NewProject};

use crate::{
    app::Maisbot,
    look::scaled,
    network::{Find, NetworkForm},
    text::Language,
};

/// More names than this only make the list longer.
const SHOWN: usize = 200;

/// What the sessions of a new project start with.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Files {
    /// Neither files nor a VM.
    Chat,
    Empty,
    Folder,
}

/// Everything about a new project.
pub struct Picker {
    pub name: Entity<InputState>,
    pub files: Files,
    pub network: NetworkForm,
    pub device: Option<String>,
    pub list: Option<FolderList>,
    /// The chosen folder with what it holds.
    pub chosen: Option<(String, FolderInfo)>,
    pub busy: bool,
}

/// What writing to the folder would do or did.
pub struct Plan {
    pub plan: FolderPlan,
    /// The state of the files that the plan belongs to; nothing after they were taken back.
    pub commit: Option<String>,
}

pub fn size(bytes: u64) -> String {
    match bytes {
        0..1_000 => format!("{bytes} B"),
        1_000..1_000_000 => format!("{} KB", bytes / 1_000),
        _ => format!("{:.1} MB", bytes as f64 / 1e6),
    }
}

/// The last part of a path from any system.
pub fn last_name(path: &str) -> &str {
    path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or(path)
}

fn page() -> Stateful<Div> {
    v_flex().id("folder-page").size_full().p_4().gap_3().items_start().overflow_y_scroll()
}

impl Picker {
    pub fn new(files: Files, window: &mut Window, cx: &mut Context<Maisbot>) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx));
        name.update(cx, |state, cx| state.focus(window, cx));
        let network = NetworkForm::new(Network::default(), window, cx);
        Self { name, files, network, device: None, list: None, chosen: None, busy: false }
    }

    /// The project as it was described, or the text that says what is missing.
    pub fn read(&self, cx: &App) -> Result<NewProject, &'static str> {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return Err("a name has 1 to 100 characters");
        }
        let folder = match (self.files, &self.device, &self.chosen) {
            (Files::Folder, Some(device), Some((path, _))) => Some(FolderPlace { device: device.clone(), path: path.clone() }),
            (Files::Folder, ..) => return Err("choose_folder"),
            _ => None,
        };
        if self.files == Files::Chat {
            return Ok(NewProject { machine: false, ..NewProject::named(name) });
        }
        let network = self.network.read(cx).ok_or("internet_hosts_wrong")?;
        Ok(NewProject { folder, network, ..NewProject::named(name) })
    }

    pub fn render(&self, devices: &[DeviceInfo], hub: &str, language: Language, cx: &mut Context<Maisbot>) -> AnyElement {
        let text = |key| language.get(key);
        let muted = cx.theme().muted_foreground;
        let hint = |text: SharedString| div().w_full().text_sm().text_color(muted).child(text);
        let section = |title| v_flex().w_full().gap_2().items_start().child(text(title));
        let files = [(Files::Chat, "files_chat"), (Files::Empty, "files_empty"), (Files::Folder, "files_folder")];
        let about = match self.files {
            Files::Chat => "files_chat_hint",
            Files::Empty => "files_empty_hint",
            Files::Folder => "files_folder_hint",
        };
        let files = files.map(|(files, key)| {
            let button = Button::new(key).small().selected(self.files == files).label(text(key));
            button.on_click(cx.listener(move |this, _, _, cx| this.choose_files(files, cx)))
        });
        let online = devices.iter().any(|device| device.online);
        let missing = self.files != Files::Chat && !online;
        let missing = missing.then(|| {
            let command = format!("maisbot-runner connect {hub}");
            let copy = Clipboard::new("runner-copy").small().value(command.clone()).tooltip(text("copy"));
            let line = Label::new(command).text_sm().font_family(cx.theme().mono_font_family.clone()).selectable(true);
            v_flex()
                .w_full()
                .gap_1()
                .items_start()
                .child(hint(text("connect_runner")))
                .child(h_flex().max_w_full().gap_1().child(line).child(copy))
        });
        let folder = (self.files == Files::Folder && online).then(|| self.render_folder(devices, language, cx));
        let network = (self.files != Files::Chat).then(|| {
            let find: Find = |this| this.picker.as_mut().map(|picker| &mut picker.network);
            self.network.render(true, find, language, cx)
        });
        let label = if self.busy && self.files == Files::Folder { text("copying") } else { text("create_project") };
        let create = Button::new("picker-create").small().primary().disabled(self.busy).label(label);
        let create = create.on_click(cx.listener(|this, _, _, cx| this.create_project(cx)));
        let cancel = Button::new("picker-close").small().ghost().label(text("cancel"));
        let cancel = cancel.on_click(cx.listener(|this, _, _, cx| {
            (this.picker, this.error) = (None, None);
            cx.notify();
        }));
        let name = Input::new(&self.name).aria_label(text("project_name"));
        let form = v_flex()
            .w_full()
            .max_w(scaled(640.))
            .gap_5()
            .items_start()
            .child(div().text_lg().child(text("new_project")))
            .child(section("name").child(div().w(scaled(320.)).max_w_full().child(name)))
            .child(
                section("files")
                    .child(h_flex().gap_2().flex_wrap().children(files))
                    .child(hint(text(about)))
                    .children(missing)
                    .children(folder),
            )
            .children(network)
            .child(h_flex().gap_2().child(create).child(cancel));
        page().child(form).into_any_element()
    }

    /// The chosen folder, or the way to it.
    fn render_folder(&self, devices: &[DeviceInfo], language: Language, cx: &mut Context<Maisbot>) -> Div {
        let text = |key| language.get(key);
        let muted = cx.theme().muted_foreground;
        let hint = |text: SharedString| div().text_sm().text_color(muted).child(text);
        let theme = cx.theme();
        let view = v_flex().w_full().p_3().gap_2().items_start().border_1().border_color(theme.border).rounded_md();
        if let Some((path, info)) = &self.chosen {
            let names = |title: SharedString, names: &[String]| {
                (!names.is_empty()).then(|| {
                    let more = names.len().saturating_sub(SHOWN);
                    v_flex()
                        .gap_1()
                        .child(hint(title))
                        .children(names.iter().take(SHOWN).map(|name| div().text_sm().child(name.clone())))
                        .when(more > 0, |list| list.child(hint(format!("+ {more}").into())))
                })
            };
            let git = if info.git { text("with_history") } else { text("without_history") };
            let other = Button::new("picker-back").small().ghost().disabled(self.busy).label(text("other_folder"));
            let other = other.on_click(cx.listener(|this, _, _, cx| {
                if let Some(picker) = &mut this.picker {
                    picker.chosen = None;
                }
                cx.notify();
            }));
            return view
                .child(h_flex().w_full().gap_2().child(div().flex_1().min_w_0().child(path.clone())).child(other))
                .child(hint(format!("{} {} · {} · {git}", info.files, text("files_count"), size(info.bytes)).into()))
                .children(names(text("left_out_secrets"), &info.secrets))
                .children(names(text("known_secrets"), &info.known_secrets))
                .children(names(text("left_out_other"), &info.skipped));
        }
        let buttons = devices.iter().enumerate().map(|(ix, device)| {
            let id = device.id.clone();
            let label = if device.online { device.name.clone() } else { format!("{} ({})", device.name, text("offline")) };
            let button = Button::new(("picker-device", ix)).small().label(label).disabled(!device.online);
            let button = button.selected(self.device.as_ref() == Some(&device.id));
            button.on_click(cx.listener(move |this, _, _, cx| this.browse_folders(id.clone(), None, cx)))
        });
        let buttons: Vec<_> = buttons.collect();
        let view = view.child(h_flex().flex_wrap().gap_2().children(buttons));
        if self.device.is_none() {
            return view;
        }
        self.render_list(view, language, cx)
    }

    fn render_list(&self, view: Div, language: Language, cx: &mut Context<Maisbot>) -> Div {
        let text = |key| language.get(key);
        let muted = cx.theme().muted_foreground;
        let hint = |text: SharedString| div().text_sm().text_color(muted).child(text);
        let (Some(list), Some(device)) = (&self.list, &self.device) else {
            return view.child(hint(text("loading")));
        };
        let go = |button: Button, path: Option<String>, cx: &mut Context<Maisbot>| {
            let device = device.clone();
            button.on_click(cx.listener(move |this, _, _, cx| this.browse_folders(device.clone(), path.clone(), cx)))
        };
        let rows = list.folders.iter().enumerate().map(|(ix, folder)| {
            let label = if folder.git { format!("{}  (Git)", folder.name) } else { folder.name.clone() };
            go(Button::new(("folder", ix)).small().ghost().label(label), Some(folder.path.clone()), cx)
        });
        let rows: Vec<_> = rows.collect();
        let view = match &list.path {
            None if rows.is_empty() => view.child(div().child(text("no_folders"))).child(hint(text("no_folders_hint"))),
            None => view.child(hint(text("allowed_folders"))),
            Some(path) => {
                let place = FolderPlace { device: device.clone(), path: path.clone() };
                let up = go(Button::new("folder-up").small().label("‹").tooltip(text("back")), list.parent.clone(), cx);
                let label = if self.busy { text("loading") } else { text("use_folder") };
                let choose = Button::new("folder-use").small().primary().disabled(self.busy).label(label);
                view.child(
                    h_flex()
                        .gap_2()
                        .flex_wrap()
                        .child(up)
                        .child(div().child(path.clone()))
                        .child(choose.on_click(cx.listener(move |this, _, _, cx| this.scan_folder(place.clone(), cx)))),
                )
            }
        };
        view.child(v_flex().gap_1().items_start().children(rows))
    }
}

impl Plan {
    pub fn render(&self, language: Language, busy: bool, cx: &mut Context<Maisbot>) -> AnyElement {
        let text = |key| language.get(key);
        let files = &self.plan.files;
        let is = |state: FileState| files.iter().any(|file| file.state == state);
        let (conflict, open) = (is(FileState::Conflict), files.iter().any(|file| file.state != FileState::Same));
        let title = match (self.plan.written, &self.commit, conflict) {
            (true, Some(_), _) => text("folder_written"),
            (true, None, _) => text("folder_undone"),
            (false, _, true) => text("folder_conflict"),
            (false, _, false) if open => text("folder_preview"),
            _ => text("folder_same"),
        };
        let theme = cx.theme();
        let (red, green, muted) = (theme.danger, theme.success, theme.muted_foreground);
        let rows = files.iter().filter(|file| file.state != FileState::Same || !open).take(SHOWN * 5).map(|file| {
            let (key, color) = match file.state {
                FileState::New => ("file_new", green),
                FileState::Changed => ("file_changed", muted),
                FileState::Deleted => ("file_deleted", red),
                FileState::Merged => ("file_merged", muted),
                FileState::Same => ("file_same", muted),
                FileState::Conflict => ("file_conflict", red),
            };
            let state = div().w(scaled(150.)).flex_none().text_sm().text_color(color).child(text(key));
            h_flex().gap_2().child(state).child(div().min_w_0().child(file.path.clone()))
        });
        let rows: Vec<_> = rows.collect();
        let commit = self.commit.clone().filter(|_| !self.plan.written && open && !conflict);
        page()
            .child(div().child(title))
            .child(v_flex().gap_1().children(rows))
            .child(
                h_flex()
                    .gap_2()
                    .children(commit.map(|commit| {
                        let button = Button::new("folder-write").small().primary().disabled(busy).label(text("write_folder"));
                        button.on_click(cx.listener(move |this, _, _, cx| this.apply(Some(commit.clone()), cx)))
                    }))
                    .child(Button::new("folder-close").small().ghost().label(text("close")).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.plan = None;
                            cx.notify();
                        },
                    ))),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    // Not everything: GPUI has its own `test`.
    use super::{last_name, size};

    #[test]
    fn names_and_sizes_are_short() {
        assert_eq!((last_name("/a/b c/"), last_name(r"C:\x\y")), ("b c", "y"));
        assert_eq!((size(999), size(1_500), size(2_340_000)), ("999 B".into(), "1 KB".into(), "2.3 MB".into()));
    }
}
