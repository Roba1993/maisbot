//! A window of GTK inside the window of the app. GPUI knows nothing of GTK, and GTK paints only in windows that it made
//! itself, so the X server puts one into the other.
use std::{rc::Rc, time::Duration};

use gdkx11::X11Window;
use gpui_kit::{App, Window};
use gtk::{glib::Propagation, prelude::*};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use wry::{WebView, WebViewBuilder, WebViewBuilderExtUnix as _, WebViewExtUnix as _};
use x11rb::{
    CURRENT_TIME,
    connection::Connection as _,
    protocol::xproto::{
        CONFIGURE_NOTIFY_EVENT, ConfigureNotifyEvent, ConfigureWindowAux, ConnectionExt as _, EventMask, InputFocus,
    },
    rust_connection::RustConnection,
};

pub struct Frame {
    server: Rc<RustConnection>,
    /// The windows of the app and of GTK, as the X server knows them.
    app: u32,
    inner: u32,
    window: gtk::Window,
}

impl Frame {
    pub fn new(window: &Window) -> Option<Self> {
        // The app always uses X11, also under Wayland, so GTK has to do the same.
        gtk::gdk::set_allowed_backends("x11");
        gtk::init().inspect_err(|error| eprintln!("no web view: {error}")).ok()?;
        let RawWindowHandle::Xcb(app) = HasWindowHandle::window_handle(window).ok()?.as_raw() else { return None };
        let (server, _) = x11rb::connect(None).ok()?;
        let window = gtk::Window::new(gtk::WindowType::Toplevel);
        window.set_decorated(false);
        window.realize();
        let inner = window.window()?.downcast::<X11Window>().ok()?.xid() as u32;
        // The other connection has to have made the window before this one can move it.
        window.display().sync();
        server.reparent_window(inner, app.window.get(), 0, 0).ok()?.check().ok()?;
        Some(Self { server: Rc::new(server), app: app.window.get(), inner, window })
    }

    pub fn build(&self, builder: WebViewBuilder) -> wry::Result<WebView> {
        let inside = gtk::Box::new(gtk::Orientation::Vertical, 0);
        self.window.add(&inside);
        let page = builder.build_gtk(&inside)?;
        inside.show_all();
        // The window manager does not know this window, so it has to get the keyboard by itself.
        let (server, inner) = (self.server.clone(), self.inner);
        page.webview().connect_button_press_event(move |_, _| {
            focus(&server, inner);
            Propagation::Proceed
        });
        let (server, app) = (self.server.clone(), self.app);
        page.webview().connect_enter_notify_event(move |_, _| {
            tell_place(&server, app, inner);
            Propagation::Proceed
        });
        Ok(page)
    }

    pub fn place(&self, place: Option<(i32, i32, u32, u32)>) {
        let Some((x, y, width, height)) = place else { return self.window.hide() };
        let to = ConfigureWindowAux::new().x(x).y(y).width(width).height(height);
        self.server.configure_window(self.inner, &to).ok();
        self.server.flush().ok();
        self.window.show();
    }

    /// Gives the keyboard back to the app, if the page has it.
    pub fn leave(&self) {
        let has = self.server.get_input_focus().ok().and_then(|focus| focus.reply().ok()).map(|focus| focus.focus);
        if has == Some(self.inner) {
            focus(&self.server, self.app);
        }
    }
}

/// An open dialog of the page would otherwise keep the mouse for itself after the page has gone.
pub fn cancel_dialogs() {
    for window in gtk::Window::list_toplevels() {
        if let Some(dialog) = window.downcast_ref::<gtk::Dialog>() {
            dialog.response(gtk::ResponseType::Cancel);
        }
    }
    while let Some(widget) = gtk::grab_get_current() {
        widget.grab_remove();
    }
}

impl Drop for Frame {
    fn drop(&mut self) {
        self.leave();
        // The page in it is gone already.
        self.window.close();
    }
}

fn focus(server: &RustConnection, window: u32) {
    server.set_input_focus(InputFocus::PARENT, window, CURRENT_TIME).ok();
    server.flush().ok();
}

/// GTK does not notice when the app's window moves, but needs its own place on the screen for the menus of the page.
fn tell_place(server: &RustConnection, app: u32, inner: u32) -> Option<()> {
    let size = server.get_geometry(inner).ok()?.reply().ok()?;
    let at = server.translate_coordinates(inner, size.root, 0, 0).ok()?.reply().ok()?;
    let event = ConfigureNotifyEvent {
        response_type: CONFIGURE_NOTIFY_EVENT,
        sequence: 0,
        event: inner,
        window: inner,
        above_sibling: app,
        x: at.dst_x,
        y: at.dst_y,
        width: size.width,
        height: size.height,
        border_width: 0,
        override_redirect: false,
    };
    server.send_event(false, inner, EventMask::STRUCTURE_NOTIFY, event).ok()?;
    server.flush().ok()
}

/// GTK has no loop of its own here, so its work is done in between.
pub fn attend(page: &Rc<WebView>, cx: &mut App) {
    let page = Rc::downgrade(page);
    cx.spawn(async move |cx| {
        loop {
            let shown = page.upgrade().map(|page| page.webview().is_mapped());
            while gtk::events_pending() {
                gtk::main_iteration_do(false);
            }
            let Some(shown) = shown else { break };
            cx.background_executor().timer(Duration::from_millis(if shown { 8 } else { 50 })).await;
        }
    })
    .detach();
}
