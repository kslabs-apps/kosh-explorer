//! Calm ledger palette matching `~/aiDevTest/kosh-explorer-design/index.html` and KS-Suite rules.
//! Warm stone (light) / dark obsidian (dark), no shadows, no cards, no color icons.

use gpui::{Font, FontFallbacks, Hsla, font, rgb};
use kosh_core::settings::Theme;

pub const ROW_HEIGHT_PX: f32 = 34.0;
pub const COMPACT_LINE: f32 = 1.40;
pub const BODY_LINE: f32 = 1.55;
pub const HEADER_HEIGHT_PX: f32 = 32.0;
pub const SIDEBAR_WIDTH_PX: f32 = 216.0;
pub const TABBAR_HEIGHT_PX: f32 = 40.0;
pub const WAYBAR_HEIGHT_PX: f32 = 48.0;
pub const FOOTER_HEIGHT_PX: f32 = 28.0;
pub const SUM_HEIGHT_PX: f32 = 38.0;
pub const SIZE_BAR_TRACK_PX: f32 = 120.0;
pub const SIZE_BAR_TRACK_SPLIT_PX: f32 = 76.0;
pub const SIZE_COL_PX: f32 = 96.0;
pub const KIND_COL_PX: f32 = 104.0;
pub const DATE_COL_PX: f32 = 124.0;
pub const PILL_SCROLL_PAD_PX: f32 = 96.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colors {
    pub bg: Hsla,
    pub surface: Hsla,
    pub raised: Hsla,
    pub text: Hsla,
    pub subtle: Hsla,
    pub muted: Hsla,
    pub hairline: Hsla,
    pub border: Hsla,
    pub accent: Hsla,
    pub on_accent: Hsla,
    pub warning: Hsla,
    pub bar: Hsla,
    pub bar_track: Hsla,
    pub sel: Hsla,
    pub veil: Hsla,
    pub dark: bool,
}

impl Colors {
    pub fn resolve(theme: Theme, system_dark: bool) -> Self {
        match theme {
            Theme::Light => Self::new(false),
            Theme::Dark => Self::new(true),
            Theme::System => Self::new(system_dark),
        }
    }

    pub fn new(dark: bool) -> Self {
        let c = |hex: u32| Hsla::from(rgb(hex));
        let text = c(if dark { 0xefe9de } else { 0x1f1b16 });
        let (hairline, border) = (text.opacity(0.10), text.opacity(0.22));
        if dark {
            let accent = c(0x5fd4c4);
            Self {
                bg: c(0x161513),
                surface: c(0x1c1a18),
                raised: c(0x262421),
                text,
                subtle: c(0xaaa398),
                muted: c(0x8f897f),
                hairline,
                border,
                accent,
                on_accent: c(0x0d201e),
                warning: c(0xe0a33a),
                bar: accent.opacity(0.30),
                bar_track: c(0x262421),
                sel: accent.opacity(0.13),
                veil: c(0x000000).opacity(0.50),
                dark: true,
            }
        } else {
            let accent = c(0x0f6b63);
            Self {
                bg: c(0xf7f4ee),
                surface: c(0xfdfbf7),
                raised: c(0xefe9df),
                text,
                subtle: c(0x5e554a),
                muted: c(0x6e655a),
                hairline,
                border,
                accent,
                on_accent: c(0xffffff),
                warning: c(0xb45309),
                bar: accent.opacity(0.30),
                bar_track: c(0xe3dccf),
                sel: accent.opacity(0.12),
                veil: text.opacity(0.28),
                dark: false,
            }
        }
    }
}

fn with_hindi(name: &'static str) -> Font {
    let mut f = font(name);
    f.fallbacks = Some(FontFallbacks::from_fonts(
        ["Kohinoor Devanagari", "Devanagari Sangam MN", "Nirmala UI", "Noto Sans Devanagari"]
            .map(String::from)
            .to_vec(),
    ));
    f
}

pub fn ui_font() -> Font {
    with_hindi(if cfg!(windows) { "Segoe UI" } else { ".SystemUIFont" })
}
