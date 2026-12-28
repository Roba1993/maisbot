#[cfg(not(target_family = "wasm"))]
fn main() {
    gpui_kit::application()
        .with_assets(robos_ui_spike::Icons)
        .run(robos_ui_spike::launch);
}

#[cfg(target_family = "wasm")]
fn main() {
    robos_ui_spike::web::run();
}
