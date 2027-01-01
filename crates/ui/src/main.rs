// Without this, Windows opens a console beside the app.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(not(target_family = "wasm"))]
fn main() {
    gpui_kit::application().with_assets(maisbot_ui::Icons).run(maisbot_ui::launch);
}

#[cfg(target_family = "wasm")]
fn main() {
    maisbot_ui::web::run();
}
