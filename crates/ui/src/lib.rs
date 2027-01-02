//! The interface of Maisbot, the same for app and browser.
mod access;
mod ais;
mod app;
mod automations;
mod chat;
#[cfg(not(target_family = "wasm"))]
mod check;
mod compare;
mod connectors;
mod console;
mod documents;
mod entries;
mod files;
mod find;
mod folders;
mod frame;
mod load;
mod logo;
mod look;
mod memory;
mod network;
mod newyear;
mod panels;
mod pictures;
mod platform;
mod publish;
mod runners;
mod screen;
mod search;
mod servers;
mod services;
mod size;
mod skills;
mod speech;
mod start;
mod summary;
mod switches;
mod talk;
mod tasks;
mod text;
mod tree;
mod typing;
mod views;

use std::borrow::Cow;

use gpui_kit::{prelude::*, *};

gpui_kit::assets::icon_assets!(pub Icons, [Plus, ChevronDown, ChevronRight, ChevronUp, ChevronsUpDown, Check, Copy, X, Minus, Ellipsis, Menu, File, Folder, FolderOpen, FolderPlus, SquarePen, Search, Settings, Sun, Moon, Mic, Square, Volume2, Paperclip, Loader, Undo2, RotateCw, ListTodo, Brain, Bookmark, ArrowUp, Activity, Clock, CircleDashed, MessageSquare, Archive, Play, CalendarClock, FileDiff, Save, ArrowLeft, Flag, GitCommitHorizontal, Server, Plug, Puzzle, Bot, KeyRound, Terminal, MonitorSmartphone]);

pub fn launch(cx: &mut App) {
    gpui_kit::init(cx);
    cx.set_app_identity("org.maisbot.app", "Maisbot");
    cx.text_system()
        .add_fonts(vec![
            Cow::Borrowed(include_bytes!("../fonts/IBMPlexSans-Regular.ttf").as_slice()),
            Cow::Borrowed(include_bytes!("../fonts/IBMPlexSans-Bold.ttf").as_slice()),
            Cow::Borrowed(include_bytes!("../fonts/IBMPlexSans-Italic.ttf").as_slice()),
            Cow::Borrowed(include_bytes!("../fonts/JetBrainsMono-Regular.ttf").as_slice()),
        ])
        .expect("fonts load");
    cx.set_reduce_motion(platform::less_motion());
    look::init(cx);
    typing::init(cx);
    find::bind(cx);
    files::bind(cx);
    gpui_kit::open_window(frame::options(), cx, |window, cx| cx.new(|cx| app::Maisbot::new(window, cx))).detach_and_log_err(cx);
    cx.activate(true);
}

#[cfg(target_family = "wasm")]
pub mod web {
    use std::cell::RefCell;

    use gpui_kit::web::{CanvasFontFallback, WebBackendPreference, WebPlatform};

    thread_local! {
        static APP: RefCell<Option<gpui_kit::ApplicationHandle>> = const { RefCell::new(None) };
    }

    pub fn run() {
        console_error_panic_hook::set_once();
        gpui_kit::platform::web_init();
        let fallback = CanvasFontFallback::EmojiAndCjk;
        let platform = WebPlatform::new_with_backend_and_font_fallback(false, WebBackendPreference::Auto, fallback);
        let app = gpui_kit::Application::with_platform(std::rc::Rc::new(platform)).with_assets(super::Icons);
        APP.with(|slot| *slot.borrow_mut() = Some(app.run_embedded(super::launch)));
    }
}
