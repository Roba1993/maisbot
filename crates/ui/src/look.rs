//! Colors of the interface, light and dark.
use gpui_kit::{
    App, Rems, Window, WindowAppearance,
    component::theme::{Theme, ThemeMode, ThemeRegistry},
    px, rems,
};

use crate::platform::Settings;

/// What the user has chosen; anything unknown follows the system.
pub const LOOKS: [&str; 3] = ["system", "light", "dark"];

/// Sizes of the text to choose from, in percent.
pub const SIZES: [u16; 5] = [90, 100, 115, 130, 150];

/// Height of normal text at 100 percent.
const TEXT: f32 = 15.;
/// The same for code.
pub const CODE: f32 = 13.;

/// A length that is `pixels` at 100 percent and grows with the text.
pub fn scaled(pixels: f32) -> Rems {
    rems(pixels / TEXT)
}

/// The colors of a terminal.
pub struct Palette {
    pub colors: [u32; 16],
    pub back: u32,
    pub front: u32,
}

pub static DARK: Palette = Palette {
    colors: [
        0x3b414d, 0xd9828a, 0xa1c181, 0xdec184, 0x74ade8, 0xb477cf, 0x6eb4bf, 0xc8ccd4, 0x7d8694, 0xe59aa0, 0xb6d29a, 0xe8d3a0,
        0x93c1ef, 0xc79ade, 0x8fcad3, 0xffffff,
    ],
    back: 0x282c33,
    front: 0xdce0e5,
};

/// "White" has to be readable here, because programs use it for normal and bold text.
pub static LIGHT: Palette = Palette {
    colors: [
        0x242529, 0xc0432f, 0x477a3c, 0x8a6d12, 0x4d6bd6, 0x984ea5, 0x2f77a6, 0x6a6b70, 0x7c7e86, 0xa83321, 0x38672e, 0x745a0a,
        0x3a57bd, 0x843b91, 0x226490, 0x242529,
    ],
    back: 0xfafafa,
    front: 0x242529,
};

pub fn palette(dark: bool) -> &'static Palette {
    if dark { &DARK } else { &LIGHT }
}

pub fn init(cx: &mut App) {
    let registry = ThemeRegistry::global_mut(cx);
    registry.load_themes_from_str(include_str!("../themes/maisbot.json")).expect("themes are valid");
    let find = |name: &str| registry.themes().get(name).expect("theme exists").clone();
    let (light, dark) = (find("Maisbot Light"), find("Maisbot Dark"));
    Theme::update(cx, |theme| {
        (theme.light_theme, theme.dark_theme) = (light, dark);
    });
}

/// Shows the chosen look and size. Called again when the system changes its own look.
pub fn apply(settings: &Settings, window: &Window, cx: &mut App) {
    let mode = match (settings.look.as_str(), window.appearance()) {
        ("dark", _) => ThemeMode::Dark,
        ("light", _) => ThemeMode::Light,
        (_, WindowAppearance::Dark | WindowAppearance::VibrantDark) => ThemeMode::Dark,
        _ => ThemeMode::Light,
    };
    Theme::change(mode, None, cx);
    // Themes bring no fonts, so these stay the same in both.
    Theme::update(cx, |theme| {
        theme.font_family = "IBM Plex Sans".into();
        theme.mono_font_family = "JetBrains Mono".into();
        let share = f32::from(settings.size()) / 100.;
        (theme.font_size, theme.mono_font_size) = (px(TEXT * share), px(CODE * share));
    });
    crate::frame::place_buttons(px(TEXT * f32::from(settings.size()) / 100.), window);
}

#[cfg(test)]
mod tests {
    /// Contrast of two colors after WCAG.
    fn contrast(a: u32, b: u32) -> f64 {
        let light = |color: u32| {
            let part = |shift: u32| {
                let part = f64::from(color >> shift & 0xff) / 255.;
                if part <= 0.03928 { part / 12.92 } else { ((part + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * part(16) + 0.7152 * part(8) + 0.0722 * part(0)
        };
        let (a, b) = (light(a), light(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn text_is_readable_in_every_look() {
        let all: serde_json::Value = serde_json::from_str(include_str!("../themes/maisbot.json")).unwrap();
        for theme in all["themes"].as_array().unwrap() {
            let color = |name: &str| {
                let text = theme["colors"][name].as_str().unwrap();
                u32::from_str_radix(&text[1..7], 16).unwrap()
            };
            for (front, back) in [
                ("foreground", "background"),
                ("muted.foreground", "background"),
                ("muted.foreground", "sidebar.background"),
                ("muted.foreground", "status_bar.background"),
                ("foreground", "sidebar.accent.background"),
                ("primary.foreground", "primary.background"),
                ("danger.foreground", "danger.background"),
                ("danger.background", "background"),
                ("link", "background"),
            ] {
                let found = contrast(color(front), color(back));
                assert!(found >= 4.5, "{} {front} on {back}: {found:.1}", theme["name"]);
            }
        }
        for palette in [&super::DARK, &super::LIGHT] {
            for color in &palette.colors[1..] {
                assert!(contrast(*color, palette.back) >= 3.5, "{color:06x}");
            }
        }
    }
}
