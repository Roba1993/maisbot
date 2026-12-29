//! The logo, drawn from the same files as everywhere else.
use std::sync::{Arc, OnceLock};

use gpui_kit::{prelude::*, *};

/// Draws at once. GPUI would load an SVG in the background, and the logo would appear late.
fn draw(kept: &OnceLock<Arc<RenderImage>>, svg: &str, size: f32, cx: &App) -> Img {
    let image = kept.get_or_init(|| {
        // It gets its size on the screen here, because shrinking a large picture makes it rough.
        let svg = svg.replacen("<svg ", &format!("<svg width=\"{size}\" height=\"{size}\" "), 1);
        cx.svg_renderer().render_single_frame(svg.as_bytes(), 1.).expect("the logo is valid")
    });
    img(image.clone()).size(px(size)).flex_none()
}

pub fn large(cx: &App) -> Img {
    static KEPT: OnceLock<Arc<RenderImage>> = OnceLock::new();
    draw(&KEPT, include_str!("../../../assets/logo/maisbot.svg"), 96., cx)
}

/// With fewer details, for lines of text.
pub fn small(cx: &App) -> Img {
    static KEPT: OnceLock<Arc<RenderImage>> = OnceLock::new();
    draw(&KEPT, include_str!("../../../assets/logo/maisbot-small.svg"), 20., cx)
}

/// For the days around the turn of the year.
pub fn hat(cx: &App) -> Img {
    static KEPT: OnceLock<Arc<RenderImage>> = OnceLock::new();
    draw(&KEPT, include_str!("../../../assets/logo/party-hat.svg"), 50., cx)
}
