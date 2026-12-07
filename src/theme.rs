//! Adwaita (libadwaita 1.6+) palette, light and dark.
//!
//! Colours follow the libadwaita stylesheet: `window_bg_color`,
//! `headerbar_bg_color`, `card_bg_color`, the accent and the semantic colours.
//! Translucent "shade" colours are pre-blended where gpui needs an opaque one.

use gpui::{Hsla, Rgba, SharedString, WindowAppearance, rgb, rgba};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Light,
    Dark,
}

#[derive(Clone, Debug)]
pub struct Theme {
    pub mode: Mode,
    /// Main window background.
    pub window_bg: Hsla,
    /// Text on the window background.
    pub fg: Hsla,
    /// Secondary text (subtitles, captions): `fg` at ~55 %.
    pub fg_dim: Hsla,
    pub headerbar_bg: Hsla,
    /// Line under the header bar.
    pub headerbar_shade: Hsla,
    /// Background of boxed lists and cards.
    pub card_bg: Hsla,
    /// Separators between rows and card outlines.
    pub border: Hsla,
    /// Background of an inset `.view` (log console).
    pub view_bg: Hsla,
    /// Neutral button fill (`alpha(currentColor, .1)`).
    pub button_bg: Hsla,
    pub button_hover: Hsla,
    pub button_active: Hsla,
    /// Flat buttons on hover.
    pub flat_hover: Hsla,
    pub accent_bg: Hsla,
    pub accent_bg_hover: Hsla,
    /// Accent used as a foreground (links, selected check marks).
    pub accent_fg: Hsla,
    pub on_accent: Hsla,
    pub destructive_bg: Hsla,
    pub success: Hsla,
    pub warning: Hsla,
    pub error: Hsla,
    /// Track of an unchecked switch.
    pub switch_off: Hsla,
    pub popover_bg: Hsla,
    pub dialog_bg: Hsla,
    pub scrim: Hsla,
    /// Shadow colour for popovers / windows.
    pub shadow: Hsla,
    pub font: SharedString,
    pub mono_font: SharedString,
}

fn c(v: u32) -> Hsla {
    rgb(v).into()
}

fn ca(v: u32) -> Hsla {
    rgba(v).into()
}

/// `color` with alpha replaced by `alpha`.
pub fn alpha(color: Hsla, alpha: f32) -> Hsla {
    Hsla { a: alpha, ..color }
}

impl Theme {
    pub fn for_appearance(
        appearance: WindowAppearance,
        font: SharedString,
        mono: SharedString,
    ) -> Self {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::dark(font, mono),
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::light(font, mono),
        }
    }

    pub fn light(font: SharedString, mono_font: SharedString) -> Self {
        let fg: Hsla = Rgba {
            r: 0.0,
            g: 0.0,
            b: 6.0 / 255.0,
            a: 0.8,
        }
        .into();
        Self {
            mode: Mode::Light,
            window_bg: c(0xfafafb),
            fg,
            fg_dim: alpha(fg, 0.55),
            headerbar_bg: c(0xffffff),
            headerbar_shade: ca(0x00000612),
            card_bg: c(0xffffff),
            border: ca(0x00000614),
            view_bg: c(0xffffff),
            button_bg: ca(0x0000061a),
            button_hover: ca(0x00000626),
            button_active: ca(0x0000064d),
            flat_hover: ca(0x00000612),
            accent_bg: c(0x3584e4),
            accent_bg_hover: c(0x4a90e8),
            accent_fg: c(0x0461be),
            on_accent: c(0xffffff),
            destructive_bg: c(0xe01b24),
            success: c(0x1b8553),
            warning: c(0x9c6e03),
            error: c(0xc01c28),
            switch_off: ca(0x00000626),
            popover_bg: c(0xffffff),
            dialog_bg: c(0xffffff),
            scrim: ca(0x00000633),
            shadow: ca(0x00000630),
            font,
            mono_font,
        }
    }

    pub fn dark(font: SharedString, mono_font: SharedString) -> Self {
        let fg = c(0xffffff);
        Self {
            mode: Mode::Dark,
            window_bg: c(0x222226),
            fg,
            fg_dim: alpha(fg, 0.55),
            headerbar_bg: c(0x2e2e32),
            headerbar_shade: ca(0x00000c5c),
            card_bg: c(0x36363a),
            border: ca(0x00000c45),
            view_bg: c(0x1d1d20),
            button_bg: ca(0xffffff1a),
            button_hover: ca(0xffffff26),
            button_active: ca(0xffffff4d),
            flat_hover: ca(0xffffff12),
            accent_bg: c(0x3584e4),
            accent_bg_hover: c(0x4a90e8),
            accent_fg: c(0x81d0ff),
            on_accent: c(0xffffff),
            destructive_bg: c(0xc01c28),
            success: c(0x78e9ab),
            warning: c(0xffc252),
            error: c(0xff7b63),
            switch_off: ca(0xffffff26),
            popover_bg: c(0x3a3a3e),
            dialog_bg: c(0x36363a),
            scrim: ca(0x0000004d),
            shadow: ca(0x00000060),
            font,
            mono_font,
        }
    }
}

/// Picks the first installed family from a GNOME-ish preference list.
pub fn pick_font(installed: &[String], prefs: &[&str], fallback: &str) -> SharedString {
    prefs
        .iter()
        .find(|p| installed.iter().any(|f| f == *p))
        .map(|p| SharedString::from(p.to_string()))
        .unwrap_or_else(|| SharedString::from(fallback.to_string()))
}

/// Families with static bold faces come first: gpui 0.2 does not apply the
/// weight axis of variable fonts (Adwaita Sans, Cantarell VF, Ubuntu Sans),
/// so headings would lose their bold.
pub const UI_FONTS: &[&str] = &[
    "Noto Sans",
    "Inter",
    "Adwaita Sans",
    "Cantarell",
    "Ubuntu Sans",
    "DejaVu Sans",
];

pub const MONO_FONTS: &[&str] = &[
    "Adwaita Mono",
    "Source Code Pro",
    "Ubuntu Sans Mono",
    "Ubuntu Mono",
    "Noto Sans Mono",
    "DejaVu Sans Mono",
];
