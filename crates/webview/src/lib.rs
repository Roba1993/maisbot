//! Shows a web page inside the window of the app, drawn by the web view of the system: WebKit on macOS, WebView2 on Windows
//! and WebKitGTK on Linux.
use std::path::PathBuf;

/// What the page needs to know from the app.
pub struct Options {
    /// Where the page keeps its logins and other data. On macOS the system has a place of its own.
    pub data: PathBuf,
    /// Texts for the dialogs of the page. Windows and Linux bring theirs along.
    pub words: Words,
    /// Gets the addresses of links that want a window of their own.
    pub open: Box<dyn Fn(String)>,
}

#[derive(Clone)]
pub struct Words {
    /// Above every message, so nobody takes it for one of Maisbot.
    pub from_page: String,
    pub ok: String,
    pub cancel: String,
    /// Lets the user stop a page that asks again and again.
    pub no_more: String,
}

/// The pages come from VMs, whose content nobody has checked. They must not open files or programs of this device.
fn is_web(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

#[cfg(target_os = "macos")]
mod mac;
#[cfg(target_os = "macos")]
pub use mac::Page;

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod child;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(any(target_os = "linux", target_os = "windows"))]
pub use child::Page;

#[cfg(test)]
mod tests {
    #[test]
    fn only_web_pages_open() {
        assert!(super::is_web("http://3000-a.localhost:8470/a") && super::is_web("https://example.com"));
        assert!(!super::is_web("file:///etc/passwd") && !super::is_web("javascript:alert(1)") && !super::is_web("ms-settings:"));
    }
}
