#![allow(unsafe_code)]

use std::cell::{Cell, OnceCell, RefCell};

use dispatch2::DispatchQueue;
use objc2::{
    AllocAnyThread as _, DefinedClass as _, MainThreadMarker, MainThreadOnly, define_class, msg_send,
    rc::{Allocated, Retained},
    runtime::{AnyObject, ProtocolObject, Sel},
    sel,
};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSAlertStyle, NSApplication, NSApplicationActivationPolicy, NSApplicationDelegate,
    NSApplicationTerminateReply, NSBackingStoreType, NSButton, NSColor, NSControlStateValueOff, NSControlStateValueOn, NSFont,
    NSGridCellPlacement, NSGridRowAlignment, NSGridView, NSImage, NSMenu, NSMenuDelegate, NSMenuItem, NSPopUpButton,
    NSRunningApplication, NSStackView, NSStatusBar, NSStatusItem, NSTextField, NSVariableStatusItemLength, NSView, NSWindow,
    NSWindowStyleMask, NSWorkspace,
};
use objc2_foundation::{NSArray, NSData, NSObject, NSObjectProtocol, NSPoint, NSRange, NSRect, NSSize, NSString, NSURL};

use crate::{
    Action, Chosen, Field, Link, Shared, Size, State, Vm,
    text::{fill, text},
};

const SYMBOL: &[u8] = include_bytes!("../../../assets/logo/maisbot-mono.svg");
/// For the dialogs; a program without a bundle would show a folder there.
const ICON: &[u8] = include_bytes!("../../../assets/logo/maisbot.icns");
const SYMBOL_SIZE: f64 = 18.;
/// More VMs than this go to a menu of their own, except for those that run.
const SHOWN: usize = 12;
const APP: &str = "org.maisbot.app";
const MAX_VMS: [u32; 12] = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12];
const MEMORY: [u32; 13] = [1, 2, 4, 6, 8, 12, 16, 24, 32, 48, 64, 96, 128];
const DISK: [u32; 8] = [10, 20, 30, 50, 75, 100, 200, 500];
/// The names of what a size has, in the order of the lists.
const SIZES: [&str; 3] = ["cpus", "memory", "disk"];
const MARGIN: f64 = 20.;
const WIDTH: f64 = 260.;

/// What an entry of the menu does.
#[derive(Clone)]
enum Does {
    Act(Action),
    /// Asks first, with a question, its explanation and the word on the button.
    Ask(Action, String, &'static str, &'static str),
    Open(String),
    Settings,
    Size(String),
}

/// Something to choose from, with the value behind each entry.
struct List {
    view: Retained<NSPopUpButton>,
    values: Vec<Option<u32>>,
}

/// A name and what belongs to it.
struct Row {
    views: [Retained<NSView>; 2],
    wide: bool,
}

/// What an open window changes.
enum About {
    Runner { hub: Retained<NSTextField>, name: Retained<NSTextField> },
    Vm(String),
}

struct Form {
    window: Retained<NSWindow>,
    about: About,
    lists: Vec<List>,
}

struct Inner {
    state: Shared,
    act: Box<dyn Fn(Action)>,
    item: OnceCell<Retained<NSStatusItem>>,
    /// What the entries of the menu do, by their tag.
    does: RefCell<Vec<Does>>,
    form: RefCell<Option<Form>>,
    ends: Cell<bool>,
}

thread_local! {
    static TRAY: RefCell<Option<Retained<Tray>>> = const { RefCell::new(None) };
}

define_class!(
    // SAFETY: NSObject has no rules for classes below it, and there is no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MaisbotTray"]
    #[ivars = Inner]
    struct Tray;

    unsafe impl NSObjectProtocol for Tray {}

    unsafe impl NSMenuDelegate for Tray {
        #[unsafe(method(menuNeedsUpdate:))]
        fn needs_update(&self, menu: &NSMenu) {
            self.fill_menu(menu);
        }
    }

    unsafe impl NSApplicationDelegate for Tray {
        /// Also when the user logs out. The program ends by itself once the VMs have stopped.
        #[unsafe(method(applicationShouldTerminate:))]
        fn should_terminate(&self, _: &NSApplication) -> NSApplicationTerminateReply {
            if !self.ivars().ends.replace(true) {
                (self.ivars().act)(Action::Quit);
            }
            NSApplicationTerminateReply::TerminateLater
        }
    }

    impl Tray {
        #[unsafe(method(chosen:))]
        fn chosen(&self, item: &NSMenuItem) {
            let does = self.ivars().does.borrow().get(item.tag() as usize).cloned();
            match does {
                Some(Does::Act(action)) => (self.ivars().act)(action),
                Some(Does::Ask(action, question, hint, button)) => {
                    if self.ask(&question, hint, button) {
                        (self.ivars().act)(action);
                    }
                }
                Some(Does::Open(address)) => open(&address),
                Some(Does::Settings) => self.show_settings(),
                Some(Does::Size(id)) => self.show_size(&id),
                None => {}
            }
        }

        #[unsafe(method(connect:))]
        fn connect(&self, _: &AnyObject) {
            let address = self.ivars().form.borrow().as_ref().and_then(|form| match &form.about {
                About::Runner { hub, .. } => Some(hub.stringValue().to_string()),
                About::Vm(_) => None,
            });
            if let Some(address) = address.map(|address| address.trim().to_owned()).filter(|address| !address.is_empty()) {
                (self.ivars().act)(Action::Connect(address));
            }
        }

        #[unsafe(method(save:))]
        fn save(&self, _: &AnyObject) {
            self.save_form(false);
        }

        #[unsafe(method(saveRestart:))]
        fn save_restart(&self, _: &AnyObject) {
            self.save_form(true);
        }

        #[unsafe(method(tell:))]
        fn tell_later(&self, problem: &NSString) {
            self.tell(&problem.to_string());
        }

        #[unsafe(method(cancel:))]
        fn cancel(&self, _: &AnyObject) {
            self.close_form();
        }
    }
);

fn string(text: &str) -> Retained<NSString> {
    NSString::from_str(text)
}

fn open(address: &str) {
    let url = if address.starts_with('/') {
        Some(NSURL::fileURLWithPath(&string(address)))
    } else {
        NSURL::URLWithString(&string(address))
    };
    if let Some(url) = url {
        NSWorkspace::sharedWorkspace().openURL(&url);
    }
}

/// Where the app is, if there is one.
fn app() -> Option<String> {
    // One that runs already comes to the front, also if there are several.
    let running = NSRunningApplication::runningApplicationsWithBundleIdentifier(&string(APP)).firstObject();
    let url = running.and_then(|app| app.bundleURL());
    let url = url.or_else(|| NSWorkspace::sharedWorkspace().URLForApplicationWithBundleIdentifier(&string(APP)))?;
    Some(url.path()?.to_string())
}

fn name_of(vm: &Vm) -> String {
    if vm.project.is_empty() { vm.title.clone() } else { format!("{} · {}", vm.project, vm.title) }
}

/// The processors and the memory that a VM can have on a device with so much.
fn numbers((processors, memory): (u32, u32)) -> (Vec<u32>, Vec<u32>) {
    let sizes = MEMORY.into_iter().filter(|size| *size <= memory.max(1));
    ((1..=processors.max(1)).collect(), sizes.collect())
}

fn symbol(name: &str) -> Option<Retained<NSImage>> {
    NSImage::imageWithSystemSymbolName_accessibilityDescription(&string(name), None)
}

/// At most so many characters.
fn cut(text: &str, most: usize) -> String {
    if text.chars().count() > most { text.chars().take(most - 1).chain(['…']).collect() } else { text.to_owned() }
}

/// The address as people write it.
fn short(hub: Option<&String>) -> &str {
    let hub = hub.map_or("", String::as_str);
    hub.split_once("://").map_or(hub, |(_, rest)| rest)
}

impl Tray {
    fn new(state: Shared, act: Box<dyn Fn(Action)>, main: MainThreadMarker) -> Retained<Self> {
        let inner = Inner {
            state,
            act,
            item: OnceCell::new(),
            does: Default::default(),
            form: Default::default(),
            ends: Cell::new(false),
        };
        let this = Self::alloc(main).set_ivars(inner);
        // SAFETY: The signature of `init` of NSObject.
        unsafe { msg_send![super(this), init] }
    }

    fn state(&self) -> State {
        self.ivars().state.lock().unwrap().clone()
    }

    fn start(&self) {
        let main = self.mtm();
        let item = NSStatusBar::systemStatusBar().statusItemWithLength(NSVariableStatusItemLength);
        if let Some(button) = item.button(main) {
            let image = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(SYMBOL));
            match image {
                Some(image) => {
                    image.setSize(NSSize::new(SYMBOL_SIZE, SYMBOL_SIZE));
                    // Takes the color of the menu bar.
                    image.setTemplate(true);
                    button.setImage(Some(&image));
                }
                None => button.setTitle(&string("Maisbot")),
            }
        }
        let menu = NSMenu::new(main);
        menu.setAutoenablesItems(false);
        menu.setDelegate(Some(ProtocolObject::from_ref(self)));
        item.setMenu(Some(&menu));
        self.ivars().item.set(item).ok();
        self.edit_menu();
        self.show_link();
    }

    /// Nobody sees this menu, but the keys for copy and paste come from it.
    fn edit_menu(&self) {
        let main = self.mtm();
        let (bar, holder, edit) = (NSMenu::new(main), NSMenuItem::new(main), NSMenu::new(main));
        edit.setTitle(&string(text("edit")));
        let keys = [
            ("cut", sel!(cut:), "x"),
            ("copy", sel!(copy:), "c"),
            ("paste", sel!(paste:), "v"),
            ("select_all", sel!(selectAll:), "a"),
            ("close", sel!(performClose:), "w"),
        ];
        for (name, action, key) in keys {
            edit.addItem(&self.entry(text(name), Some(action), key));
        }
        holder.setSubmenu(Some(&edit));
        bar.addItem(&holder);
        NSApplication::sharedApplication(main).setMainMenu(Some(&bar));
    }

    fn entry(&self, name: &str, action: Option<Sel>, key: &str) -> Retained<NSMenuItem> {
        let item: Allocated<NSMenuItem> = NSMenuItem::alloc(self.mtm());
        // SAFETY: The selectors take one object, like all actions.
        unsafe { NSMenuItem::initWithTitle_action_keyEquivalent(item, &string(name), action, &string(key)) }
    }

    /// An entry that does something.
    fn choice(&self, name: &str, does: Does) -> Retained<NSMenuItem> {
        let item = self.entry(name, Some(sel!(chosen:)), "");
        // SAFETY: This object lives as long as the program.
        unsafe { item.setTarget(Some(self)) };
        let mut all = self.ivars().does.borrow_mut();
        item.setTag(all.len() as isize);
        all.push(does);
        item
    }

    fn line(&self, name: &str) -> Retained<NSMenuItem> {
        let item = self.entry(name, None, "");
        item.setEnabled(false);
        item
    }

    fn fill_menu(&self, menu: &NSMenu) {
        let (main, state) = (self.mtm(), self.state());
        menu.removeAllItems();
        self.ivars().does.borrow_mut().clear();
        let (hub, vms) = (short(state.hub.as_ref()), state.vms.as_deref().unwrap_or_default());
        let head = match state.link {
            Link::New => text("new").to_owned(),
            Link::Blocked => text("blocked").to_owned(),
            Link::Waiting if state.problem.is_some() => fill("offline", &[hub]),
            Link::Waiting => fill("connecting", &[hub]),
            Link::Connected => fill("connected", &[hub]),
        };
        let head = self.line(&head);
        head.setToolTip(state.problem.as_deref().map(string).as_deref());
        menu.addItem(&head);
        if let Some(problem) = state.problem.as_deref().filter(|_| state.link == Link::Waiting) {
            menu.addItem(&self.line(&cut(problem, 60)));
        }
        if matches!(state.link, Link::New | Link::Blocked) {
            menu.addItem(&self.choice(text("connect"), Does::Settings));
        } else {
            let running = vms.iter().filter(|vm| vm.runs).count().to_string();
            menu.addItem(&self.line(&fill("vms", &[&running, &state.max_vms.to_string()])));
            menu.addItem(&NSMenuItem::separatorItem(main));
            if vms.is_empty() && state.link == Link::Connected {
                menu.addItem(&self.line(text(if state.vms.is_some() { "no_vms" } else { "busy" })));
            }
            let first = vms.iter().filter(|vm| vm.runs).count().max(SHOWN).min(vms.len());
            let (shown, rest) = vms.split_at(first);
            for vm in shown {
                menu.addItem(&self.vm(vm, state.link == Link::Connected));
            }
            if !rest.is_empty() {
                let (more, list) = (self.entry(text("more"), None, ""), NSMenu::new(main));
                list.setAutoenablesItems(false);
                rest.iter().for_each(|vm| list.addItem(&self.vm(vm, state.link == Link::Connected)));
                more.setSubmenu(Some(&list));
                menu.addItem(&more);
            }
        }
        menu.addItem(&NSMenuItem::separatorItem(main));
        if let Some(app) = app() {
            menu.addItem(&self.choice(text("open"), Does::Open(app)));
        } else if let Some(hub) = &state.hub {
            menu.addItem(&self.choice(text("open_web"), Does::Open(hub.clone())));
        }
        menu.addItem(&self.choice(text("settings"), Does::Settings));
        let autostart = self.choice(text("autostart"), Does::Act(Action::Autostart(!state.autostart)));
        autostart.setState(if state.autostart { NSControlStateValueOn } else { NSControlStateValueOff });
        menu.addItem(&autostart);
        if let Some(log) = &state.log {
            menu.addItem(&self.choice(text("log"), Does::Open(log.clone())));
        }
        menu.addItem(&NSMenuItem::separatorItem(main));
        let works = vms.iter().any(|vm| vm.working);
        let runs = vms.iter().any(|vm| vm.runs);
        menu.addItem(&self.choice(text("restart_runner"), careful(Action::RestartRunner, works, "restart")));
        let quit = Does::Ask(Action::Quit, text("quit_sure").into(), text("quit_hint"), text("quit_do"));
        menu.addItem(&self.choice(text("quit"), if runs { quit } else { Does::Act(Action::Quit) }));
    }

    fn vm(&self, vm: &Vm, connected: bool) -> Retained<NSMenuItem> {
        let name = cut(&name_of(vm), 50);
        if vm.busy {
            return self.line(&format!("{name}: {}", text("busy")));
        }
        let (item, menu) = (self.entry(&name, None, ""), NSMenu::new(self.mtm()));
        menu.setAutoenablesItems(false);
        item.setImage(symbol(if vm.runs { "play.circle.fill" } else { "stop.circle" }).as_deref());
        item.setEnabled(connected);
        let id = || vm.id.clone();
        if vm.runs {
            menu.addItem(&self.choice(text("stop"), careful(Action::Stop(id()), vm.working, "stop")));
            menu.addItem(&self.choice(text("restart"), careful(Action::Restart(id()), vm.working, "restart")));
        } else {
            menu.addItem(&self.choice(text("start"), Does::Act(Action::Start(id()))));
        }
        menu.addItem(&self.choice(text("size"), Does::Size(id())));
        menu.addItem(&NSMenuItem::separatorItem(self.mtm()));
        let question = fill("delete_sure", &[&name]);
        let delete = Does::Ask(Action::Delete(id()), question, text("delete_hint"), text("delete_do"));
        let delete = self.choice(text("delete"), delete);
        // The hub refuses it while an AI works there.
        delete.setEnabled(!vm.working);
        menu.addItem(&delete);
        item.setSubmenu(Some(&menu));
        item
    }

    /// Without a connection the symbol is pale.
    fn show_link(&self) {
        let connected = self.ivars().state.lock().unwrap().link == Link::Connected;
        if let Some(button) = self.ivars().item.get().and_then(|item| item.button(self.mtm())) {
            button.setAppearsDisabled(!connected);
        }
    }

    fn front(&self) {
        #[allow(deprecated, reason = "the new way needs macOS 14 and does not come to the front from a menu")]
        NSApplication::sharedApplication(self.mtm()).activateIgnoringOtherApps(true);
    }

    fn alert(&self) -> Retained<NSAlert> {
        let alert = NSAlert::new(self.mtm());
        let icon = NSImage::initWithData(NSImage::alloc(), &NSData::with_bytes(ICON));
        // SAFETY: The image is valid.
        unsafe { alert.setIcon(icon.as_deref()) };
        alert
    }

    fn ask(&self, question: &str, hint: &str, button: &str) -> bool {
        self.front();
        let alert = self.alert();
        alert.setMessageText(&string(question));
        alert.setInformativeText(&string(hint));
        alert.addButtonWithTitle(&string(button)).setHasDestructiveAction(true);
        alert.addButtonWithTitle(&string(text("cancel")));
        alert.runModal() == NSAlertFirstButtonReturn
    }

    fn tell(&self, problem: &str) {
        self.front();
        let alert = self.alert();
        alert.setAlertStyle(NSAlertStyle::Warning);
        alert.setMessageText(&string(text("failed")));
        let full = problem.starts_with("all places for VMs");
        alert.setInformativeText(&string(if full { text("full") } else { problem }));
        alert.addButtonWithTitle(&string(text("ok")));
        alert.runModal();
    }

    fn button(&self, name: &str, action: Sel) -> Retained<NSButton> {
        // SAFETY: This object has the method and lives as long as the program.
        unsafe { NSButton::buttonWithTitle_target_action(&string(name), Some(self), Some(action), self.mtm()) }
    }

    fn input(&self, value: &str, usual: &str, fixed: Option<&String>) -> Retained<NSTextField> {
        let input = NSTextField::textFieldWithString(&string(value), self.mtm());
        input.setPlaceholderString(Some(&string(usual)));
        input.setEnabled(fixed.is_none());
        input.setToolTip(fixed.map(|name| string(&fill("fixed", &[name]))).as_deref());
        input
    }

    /// A list of numbers, always with the one that counts now. `first` is the name of a choice before them, which is none of them.
    fn list(&self, now: Option<u32>, first: Option<String>, numbers: &[u32], unit: &str) -> List {
        let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(WIDTH, 25.));
        let view = NSPopUpButton::initWithFrame_pullsDown(NSPopUpButton::alloc(self.mtm()), frame, false);
        let mut all: Vec<u32> = numbers.iter().copied().chain(now).collect();
        all.sort_unstable();
        all.dedup();
        let names = first.iter().cloned().chain(all.iter().map(|number| format!("{number}{unit}")));
        // Not with `addItemWithTitle`, which removes an entry of the same name.
        let menu = NSMenu::new(self.mtm());
        names.for_each(|name| menu.addItem(&self.entry(&name, None, "")));
        view.setMenu(Some(&menu));
        let values: Vec<_> = first.iter().map(|_| None).chain(all.into_iter().map(Some)).collect();
        view.selectItemAtIndex(values.iter().position(|value| *value == now).unwrap_or(0) as isize);
        List { view, values }
    }

    /// A list for a setting of the runner.
    fn setting(&self, field: &Field<u32>, numbers: &[u32], unit: &str) -> List {
        let list = self.list(Some(field.value.unwrap_or(field.usual)), None, numbers, unit);
        list.view.setEnabled(field.fixed.is_none());
        list.view.setToolTip(field.fixed.as_ref().map(|name| string(&fill("fixed", &[name]))).as_deref());
        list
    }

    fn hint(&self, text: &str) -> Retained<NSTextField> {
        let hint = NSTextField::wrappingLabelWithString(&string(text), self.mtm());
        hint.setFont(Some(&NSFont::systemFontOfSize(NSFont::smallSystemFontSize())));
        hint.setTextColor(Some(&NSColor::secondaryLabelColor()));
        hint.setPreferredMaxLayoutWidth(WIDTH);
        hint
    }

    fn show_settings(&self) {
        let state = self.state();
        let settings = &state.settings;
        let (processors, memory) = numbers(state.has);
        let hub = self.input(state.hub.as_deref().unwrap_or_default(), "https://maisbot.example.com", None);
        let connect = self.button(text("connect"), sel!(connect:));
        let name =
            self.input(settings.name.value.as_deref().unwrap_or_default(), &settings.name.usual, settings.name.fixed.as_ref());
        let lists = vec![
            self.setting(&settings.max_vms, &MAX_VMS, ""),
            self.setting(&settings.cpus, &processors, ""),
            self.setting(&settings.memory, &memory, " GB"),
            self.setting(&settings.disk, &DISK, " GB"),
        ];
        let title = NSTextField::labelWithString(&string(text("defaults")), self.mtm());
        title.setFont(Some(&NSFont::boldSystemFontOfSize(NSFont::systemFontSize())));
        let mut rows = vec![
            self.row("hub", &hub),
            self.below(&connect),
            self.below(&self.hint(text("connect_hint"))),
            self.row("name", &name),
            self.row("max_vms", &lists[0].view),
            self.below(&self.hint(text("change_hint"))),
            self.below(&title),
        ];
        rows.extend(SIZES.into_iter().zip(&lists[1..]).map(|(key, list)| self.row(key, &list.view)));
        rows.push(self.below(&self.hint(text("defaults_hint"))));
        let window = self.window(text("title"), rows, false);
        *self.ivars().form.borrow_mut() = Some(Form { window, about: About::Runner { hub, name }, lists });
    }

    /// The size of one VM. Without a choice it follows the default.
    fn show_size(&self, id: &str) {
        let state = self.state();
        let Some(vm) = state.vms.iter().flatten().find(|vm| vm.id == id) else { return };
        let (processors, memory) = numbers(state.has);
        let list = |now, usual: Option<u32>, numbers: &[u32], unit: &str| {
            let usual = usual.map(|usual| fill("default", &[&format!("{usual}{unit}")]));
            self.list(now, Some(usual.unwrap_or_else(|| text("default_only").into())), numbers, unit)
        };
        let lists = vec![
            list(vm.size.cpus, vm.usual.cpus, &processors, ""),
            list(vm.size.memory, vm.usual.memory, &memory, " GB"),
            list(vm.size.disk, vm.usual.disk, &DISK, " GB"),
        ];
        let mut rows: Vec<_> = SIZES.into_iter().zip(&lists).map(|(key, list)| self.row(key, &list.view)).collect();
        rows.push(self.below(&self.hint(text("size_hint"))));
        let window = self.window(&cut(&name_of(vm), 50), rows, vm.runs);
        *self.ivars().form.borrow_mut() = Some(Form { window, about: About::Vm(vm.id.clone()), lists });
    }

    fn row(&self, key: &str, view: &NSView) -> Row {
        let label = NSTextField::labelWithString(&string(text(key)), self.mtm());
        // A button and a text begin at the left, everything else uses the whole width.
        Row { views: [Retained::from(&***label), Retained::from(view)], wide: true }
    }

    fn below(&self, view: &NSView) -> Row {
        Row { views: [NSView::new(self.mtm()), Retained::from(view)], wide: false }
    }

    /// A new window each time, so it shows what counts now. Below the rows it has the buttons, for a VM that runs also
    /// one that starts it again.
    fn window(&self, title: &str, mut rows: Vec<Row>, runs: bool) -> Retained<NSWindow> {
        self.close_form();
        let main = self.mtm();
        let (cancel, save) = (self.button(text("cancel"), sel!(cancel:)), self.button(text("save"), sel!(save:)));
        cancel.setKeyEquivalent(&string("\u{1b}"));
        save.setKeyEquivalent(&string("\r"));
        let restart = runs.then(|| self.button(text("save_restart"), sel!(saveRestart:)));
        let buttons: Vec<Retained<NSView>> =
            [Some(cancel), Some(save), restart].iter().flatten().map(|button| Retained::from(&***button)).collect();
        let buttons = NSStackView::stackViewWithViews(&NSArray::from_retained_slice(&buttons), main);
        rows.push(Row { views: [Retained::from(&**buttons), NSView::new(main)], wide: false });
        let all: Vec<_> = rows.iter().map(|row| NSArray::from_retained_slice(&row.views)).collect();
        let grid = NSGridView::gridViewWithViews(&NSArray::from_retained_slice(&all), main);
        grid.setRowSpacing(10.);
        grid.setColumnSpacing(12.);
        grid.columnAtIndex(0).setXPlacement(NSGridCellPlacement::Trailing);
        grid.columnAtIndex(1).setWidth(WIDTH);
        for (ix, row) in rows.iter().enumerate() {
            let ix = ix as isize;
            // A text of several lines has no line in common with an empty place.
            let align = if row.wide { NSGridRowAlignment::FirstBaseline } else { NSGridRowAlignment::None };
            grid.rowAtIndex(ix).setRowAlignment(align);
            if row.wide {
                grid.cellAtColumnIndex_rowIndex(1, ix).setXPlacement(NSGridCellPlacement::Fill);
            }
        }
        // The buttons use the whole width.
        let last = rows.len() - 1;
        grid.mergeCellsInHorizontalRange_verticalRange(NSRange::new(0, 2), NSRange::new(last, 1));
        grid.cellAtColumnIndex_rowIndex(0, last as isize).setXPlacement(NSGridCellPlacement::Trailing);

        let size = grid.fittingSize();
        let content = NSView::new(main);
        content.addSubview(&grid);
        grid.setFrame(NSRect::new(NSPoint::new(MARGIN, MARGIN), size));
        let frame = NSRect::new(NSPoint::new(0., 0.), NSSize::new(size.width + 2. * MARGIN, size.height + 2. * MARGIN));
        let style = NSWindowStyleMask::Titled | NSWindowStyleMask::Closable;
        // SAFETY: The arguments are valid, and the window belongs to us until nobody holds it any more.
        let window = unsafe {
            let window = NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(main),
                frame,
                style,
                NSBackingStoreType::Buffered,
                false,
            );
            window.setReleasedWhenClosed(false);
            window
        };
        window.setTitle(&string(title));
        window.setContentView(Some(&content));
        window.center();
        self.front();
        window.makeKeyAndOrderFront(None);
        window
    }

    fn close_form(&self) {
        let form = self.ivars().form.borrow_mut().take();
        if let Some(form) = form {
            form.window.close();
        }
    }

    /// Closes the window and does what was chosen there, unless the user wants to let an AI go on.
    fn save_form(&self, restart: bool) {
        let Some(action) = self.read_form(restart) else { return };
        if let Action::Resize(id, _, true) = &action {
            let works = self.state().vms.iter().flatten().any(|vm| vm.id == *id && vm.working);
            if works && !self.ask(text("work_sure"), text("work_hint"), text("restart")) {
                return;
            }
        }
        self.close_form();
        (self.ivars().act)(action);
    }

    fn read_form(&self, restart: bool) -> Option<Action> {
        let form = self.ivars().form.borrow();
        let form = form.as_ref()?;
        let number = |ix: usize| {
            let list: &List = form.lists.get(ix)?;
            *list.values.get(usize::try_from(list.view.indexOfSelectedItem()).ok()?)?
        };
        Some(match &form.about {
            About::Runner { name, .. } => {
                let name = name.stringValue().to_string().trim().to_owned();
                Action::Save(Chosen {
                    name: Some(name).filter(|name| !name.is_empty()),
                    max_vms: number(0),
                    cpus: number(1),
                    memory: number(2),
                    disk: number(3),
                })
            }
            About::Vm(id) => Action::Resize(id.clone(), Size { cpus: number(0), memory: number(1), disk: number(2) }, restart),
        })
    }
}

/// Asks first if an AI would be interrupted.
fn careful(action: Action, works: bool, button: &'static str) -> Does {
    if works { Does::Ask(action, text("work_sure").into(), text("work_hint"), text(button)) } else { Does::Act(action) }
}

fn on_main(work: impl FnOnce(&Tray) + Send + 'static) {
    DispatchQueue::main().exec_async(move || {
        // Not borrowed while it works, because a dialog lets other work run.
        let tray = TRAY.with(|tray| tray.borrow().clone());
        if let Some(tray) = tray {
            work(&tray);
        }
    });
}

/// After a change of the state, from any thread.
pub fn update() {
    on_main(Tray::show_link);
}

/// Tells the user that something did not work, from any thread.
pub fn failed(problem: String) {
    on_main(move |tray| {
        // Not at once, because a dialog in here would hold up all later updates.
        // SAFETY: The method takes a text, which is kept until then.
        unsafe { msg_send![tray, performSelector: sel!(tell:), withObject: &*string(&problem), afterDelay: 0f64] }
    });
}

/// Shows the symbol. It needs the main thread and never comes back; the program ends in another way.
pub fn run(state: Shared, act: impl Fn(Action) + 'static) {
    let main = MainThreadMarker::new().expect("the menu bar needs the main thread");
    let app = NSApplication::sharedApplication(main);
    // No symbol in the Dock.
    app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    let tray = Tray::new(state, Box::new(act), main);
    app.setDelegate(Some(ProtocolObject::from_ref(&*tray)));
    tray.start();
    TRAY.with(|known| *known.borrow_mut() = Some(tray));
    app.run();
}
