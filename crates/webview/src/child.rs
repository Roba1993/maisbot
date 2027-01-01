//! Windows and Linux: a window of its own inside the window of the app, which lies over everything that the app draws.

use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

use gpui_kit::{App, Bounds, Pixels, Window};
use wry::{NewWindowResponse, WebContext, WebView, WebViewBuilder};
#[cfg(target_os = "windows")]
use wry::{
    Rect,
    dpi::{PhysicalPosition, PhysicalSize},
};

use crate::{Options, is_web};

thread_local! {
    /// All pages share their logins and other data, like the tabs of a browser.
    static CONTEXT: RefCell<Option<Rc<RefCell<WebContext>>>> = const { RefCell::new(None) };
}

pub struct Page {
    page: Rc<WebView>,
    /// Where the page is now, in pixels of the screen. Nothing while it is hidden.
    place: Cell<Option<(i32, i32, u32, u32)>>,
    #[cfg(target_os = "linux")]
    frame: crate::linux::Frame,
}

impl Page {
    /// Nothing if the web view of the system is missing.
    pub fn new(options: Options, window: &mut Window, cx: &mut App) -> Option<Self> {
        #[cfg(target_os = "linux")]
        let frame = crate::linux::Frame::new(window)?;

        let context = CONTEXT.with(|all| {
            all.borrow_mut().get_or_insert_with(|| Rc::new(RefCell::new(WebContext::new(Some(options.data))))).clone()
        });
        let mut shared = context.borrow_mut();
        let open = options.open;
        let builder =
            WebViewBuilder::new_with_web_context(&mut shared).with_focused(false).with_new_window_req_handler(move |url, _| {
                if is_web(&url) {
                    open(url);
                }
                NewWindowResponse::Deny
            });
        #[cfg(target_os = "linux")]
        let page = frame.build(builder);
        #[cfg(target_os = "windows")]
        let page = builder.with_visible(false).with_bounds(rect((0, 0, 1, 1))).build_as_child(&*window);
        let page = match page {
            Ok(page) => Rc::new(page),
            Err(error) => {
                eprintln!("no web view: {error}");
                return None;
            }
        };
        #[cfg(target_os = "linux")]
        crate::linux::attend(&page, cx);
        #[cfg(target_os = "windows")]
        let _ = cx;
        Some(Self {
            page,
            place: Cell::new(None),
            #[cfg(target_os = "linux")]
            frame,
        })
    }

    pub fn load(&self, url: &str) {
        if let Err(error) = self.page.load_url(url) {
            eprintln!("page not loaded: {error}");
        }
    }

    /// Moves the page, or hides it.
    pub fn place(&self, bounds: Option<Bounds<Pixels>>, scale: f32) {
        let pixels = |length: Pixels| (f32::from(length) * scale).round() as i32;
        let place = bounds.map(|bounds| {
            let (left, top) = (pixels(bounds.left()), pixels(bounds.top()));
            let size = |from: i32, to: Pixels| (pixels(to) - from).max(1) as u32;
            (left, top, size(left, bounds.right()), size(top, bounds.bottom()))
        });
        let before = self.place.replace(place);
        if before == place {
            return;
        }
        #[cfg(target_os = "linux")]
        self.frame.place(place);
        #[cfg(target_os = "windows")]
        {
            if let Some(place) = place {
                self.page.set_bounds(rect(place)).ok();
            }
            self.page.set_visible(place.is_some()).ok();
        }
        if place.is_none() {
            self.leave();
        }
    }

    /// Gives the keyboard back to the app.
    pub fn leave(&self) {
        #[cfg(target_os = "linux")]
        self.frame.leave();
        #[cfg(target_os = "windows")]
        self.page.focus_parent().ok();
    }
}

#[cfg(target_os = "linux")]
impl Drop for Page {
    fn drop(&mut self) {
        crate::linux::cancel_dialogs();
    }
}

#[cfg(target_os = "windows")]
fn rect((x, y, width, height): (i32, i32, u32, u32)) -> Rect {
    Rect { position: PhysicalPosition::new(x, y).into(), size: PhysicalSize::new(width, height).into() }
}
