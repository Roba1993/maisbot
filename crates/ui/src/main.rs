#[cfg(not(target_family = "wasm"))]
fn main() {
    gpui_kit::application().with_assets(robos_ui::Icons).run(robos_ui::launch);
}

#[cfg(target_family = "wasm")]
fn main() {
    robos_ui::web::run();
}
