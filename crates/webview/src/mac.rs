#![allow(unsafe_code)]

use std::{cell::Cell, ptr::NonNull};

use block2::{DynBlock, RcBlock};
use gpui_kit::{App, NativeView, Window};
use objc2::{
    DefinedClass as _, MainThreadMarker, MainThreadOnly, Message as _, define_class, msg_send,
    rc::Retained,
    runtime::{Bool, ProtocolObject},
};
use objc2_app_kit::{
    NSAlert, NSAlertFirstButtonReturn, NSControlStateValueOn, NSModalResponse, NSModalResponseOK, NSOpenPanel, NSTextField,
};
use objc2_foundation::{NSArray, NSObject, NSObjectProtocol, NSPoint, NSRect, NSSize, NSString, NSURL, NSURLRequest};
use objc2_web_kit::{
    WKFrameInfo, WKNavigationAction, WKOpenPanelParameters, WKUIDelegate, WKWebView, WKWebViewConfiguration, WKWindowFeatures,
};

use crate::{Options, Words, is_web};

/// A longer message would make the dialog larger than the screen.
const LONGEST: usize = 2000;

struct State {
    words: Words,
    open: Box<dyn Fn(String)>,
    /// How many dialogs the page has opened, and whether the user wants no more of them.
    asked: Cell<u32>,
    quiet: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no rules for classes below it, and there is no `Drop`.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "MaisbotPageDelegate"]
    #[ivars = State]
    struct Delegate;

    unsafe impl NSObjectProtocol for Delegate {}

    // The system calls all of this on the main thread with objects that live, and waits for every `answer` exactly once.
    unsafe impl WKUIDelegate for Delegate {
        /// The app shows it, because there are no further windows.
        #[unsafe(method_id(webView:createWebViewWithConfiguration:forNavigationAction:windowFeatures:))]
        fn new_window(
            &self,
            _: &WKWebView,
            _: &WKWebViewConfiguration,
            action: &WKNavigationAction,
            _: &WKWindowFeatures,
        ) -> Option<Retained<WKWebView>> {
            // SAFETY: See above.
            let request = unsafe { action.request() };
            if let Some(url) = request.URL().and_then(|url| url.absoluteString()).filter(|url| is_web(&url.to_string())) {
                (self.ivars().open)(url.to_string());
            }
            None
        }

        #[unsafe(method(webView:runJavaScriptAlertPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn alert(&self, view: &WKWebView, message: &NSString, _: &WKFrameInfo, answer: &DynBlock<dyn Fn()>) {
            let answer = answer.copy();
            self.ask(view, message, false, None, move |_| answer.call(()));
        }

        #[unsafe(method(webView:runJavaScriptConfirmPanelWithMessage:initiatedByFrame:completionHandler:))]
        fn confirm(&self, view: &WKWebView, message: &NSString, _: &WKFrameInfo, answer: &DynBlock<dyn Fn(Bool)>) {
            let answer = answer.copy();
            self.ask(view, message, true, None, move |yes| answer.call((Bool::new(yes),)));
        }

        #[unsafe(method(webView:runJavaScriptTextInputPanelWithPrompt:defaultText:initiatedByFrame:completionHandler:))]
        fn prompt(
            &self,
            view: &WKWebView,
            message: &NSString,
            usual: Option<&NSString>,
            _: &WKFrameInfo,
            answer: &DynBlock<dyn Fn(*mut NSString)>,
        ) {
            let answer = answer.copy();
            let size = NSRect::new(NSPoint::new(0., 0.), NSSize::new(260., 24.));
            let field = NSTextField::initWithFrame(NSTextField::alloc(self.mtm()), size);
            if let Some(usual) = usual {
                field.setStringValue(usual);
            }
            let typed = field.clone();
            self.ask(view, message, true, Some(&field), move |yes| {
                let text = yes.then(|| typed.stringValue());
                answer.call((text.as_deref().map_or(std::ptr::null_mut(), |text| std::ptr::from_ref(text).cast_mut()),));
            });
        }

        #[unsafe(method(webView:runOpenPanelWithParameters:initiatedByFrame:completionHandler:))]
        fn choose_files(
            &self,
            view: &WKWebView,
            wanted: &WKOpenPanelParameters,
            _: &WKFrameInfo,
            answer: &DynBlock<dyn Fn(*mut NSArray<NSURL>)>,
        ) {
            let Some(window) = view.window() else { return answer.call((std::ptr::null_mut(),)) };
            let panel = NSOpenPanel::openPanel(self.mtm());
            // SAFETY: See above.
            let (several, folders) = unsafe { (wanted.allowsMultipleSelection(), wanted.allowsDirectories()) };
            panel.setAllowsMultipleSelection(several);
            panel.setCanChooseDirectories(folders);
            panel.setCanChooseFiles(true);
            let (answer, chosen) = (answer.copy(), panel.clone());
            let done = RcBlock::new(move |button: NSModalResponse| {
                let files = (button == NSModalResponseOK).then(|| chosen.URLs());
                answer.call((files.as_deref().map_or(std::ptr::null_mut(), |files| std::ptr::from_ref(files).cast_mut()),));
            });
            panel.beginSheetModalForWindow_completionHandler(&window, &done);
        }
    }
);

impl Delegate {
    fn new(main: MainThreadMarker, words: Words, open: Box<dyn Fn(String)>) -> Retained<Self> {
        let state = State { words, open, asked: Cell::new(0), quiet: Cell::new(false) };
        let this = Self::alloc(main).set_ivars(state);
        // SAFETY: `init` of NSObject takes nothing and always works.
        unsafe { msg_send![super(this), init] }
    }

    /// Shows a dialog at the window of the page. `done` gets whether the user agreed.
    fn ask(
        &self,
        view: &WKWebView,
        message: &NSString,
        choice: bool,
        field: Option<&NSTextField>,
        done: impl Fn(bool) + 'static,
    ) {
        let state = self.ivars();
        let Some(window) = view.window().filter(|_| !state.quiet.get()) else { return done(false) };
        let alert = NSAlert::new(self.mtm());
        alert.setMessageText(&NSString::from_str(&state.words.from_page));
        let message: String = message.to_string().chars().take(LONGEST).collect();
        alert.setInformativeText(&NSString::from_str(&message));
        alert.addButtonWithTitle(&NSString::from_str(&state.words.ok));
        if choice {
            let cancel = alert.addButtonWithTitle(&NSString::from_str(&state.words.cancel));
            cancel.setKeyEquivalent(&NSString::from_str("\u{1b}"));
        }
        if let Some(field) = field {
            alert.setAccessoryView(Some(field));
            alert.window().setInitialFirstResponder(Some(field));
        }
        let asked = state.asked.replace(state.asked.get() + 1);
        if asked > 0 {
            alert.setShowsSuppressionButton(true);
            if let Some(button) = alert.suppressionButton() {
                button.setTitle(&NSString::from_str(&state.words.no_more));
            }
        }
        let (this, shown) = (self.retain(), alert.clone());
        let closed = RcBlock::new(move |button: NSModalResponse| {
            if shown.suppressionButton().is_some_and(|button| button.state() == NSControlStateValueOn) {
                this.ivars().quiet.set(true);
            }
            done(button == NSAlertFirstButtonReturn);
        });
        alert.beginSheetModalForWindow_completionHandler(&window, Some(&closed));
    }
}

pub struct Page {
    /// Goes into the window like any other element.
    pub view: NativeView,
    page: Retained<WKWebView>,
    /// The web view does not keep it alive.
    delegate: Retained<Delegate>,
}

impl Page {
    pub fn new(options: Options, window: &mut Window, cx: &mut App) -> Option<Self> {
        let main = MainThreadMarker::new()?;
        // SAFETY: This is the main thread, and the new view is in no other window.
        unsafe {
            let page = WKWebView::new(main);
            page.setAllowsBackForwardNavigationGestures(true);
            let delegate = Delegate::new(main, options.words, options.open);
            page.setUIDelegate(Some(ProtocolObject::from_ref(&*delegate)));
            let view = NativeView::new(NonNull::from(&*page).cast(), window, cx).ok()?;
            Some(Self { view, page, delegate })
        }
    }

    pub fn load(&self, url: &str) {
        let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else { return };
        // The user wants to see it anew, with its dialogs.
        self.delegate.ivars().asked.set(0);
        self.delegate.ivars().quiet.set(false);
        // SAFETY: A page only exists on the main thread, because it cannot be sent to another.
        unsafe { self.page.loadRequest(&NSURLRequest::requestWithURL(&url)) };
    }
}
