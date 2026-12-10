//! Design tokens. One dark, calm palette; the waveform is the hero.
//!
//! Colour roles are strict:
//! * `accent` (blue) — selection, focus, the one primary action on screen.
//! * `record` (red)  — recording only: the record button and the live recording state.
//! * `warn` (amber)  — clipping and warnings.
//!
//! Spacing follows a 4 px grid (4/8/12/16/24/32); radii 6/8/12.

use gpui::{Hsla, Rgba, rgb, rgba};

pub const FONT_UI: &str = "Inter";
pub const FONT_MONO: &str = "JetBrains Mono";

fn c(hex: u32) -> Hsla {
    let c: Rgba = rgb(hex);
    c.into()
}

fn ca(hex: u32) -> Hsla {
    let c: Rgba = rgba(hex);
    c.into()
}

// Surfaces, darkest to lightest.
pub fn bg0() -> Hsla {
    c(0x0E0F11) // window
}
pub fn bg1() -> Hsla {
    c(0x15171A) // panels, sidebar
}
pub fn bg2() -> Hsla {
    c(0x1C1F23) // controls, cards
}
pub fn bg3() -> Hsla {
    c(0x252930) // hover, raised
}
pub fn border() -> Hsla {
    c(0x2A2E35)
}
pub fn border_strong() -> Hsla {
    c(0x3A3F48)
}

// Text.
pub fn text() -> Hsla {
    c(0xE8EAED)
}
pub fn text2() -> Hsla {
    c(0xA1A7B0)
}
pub fn text3() -> Hsla {
    c(0x6B717B)
}

// Roles.
pub fn accent() -> Hsla {
    c(0x7CA7FF)
}
pub fn accent_hover() -> Hsla {
    c(0x93B6FF)
}
pub fn on_accent() -> Hsla {
    c(0x0B1220)
}
pub fn accent_muted() -> Hsla {
    ca(0x7CA7FF29) // 16 %
}
pub fn accent_ring() -> Hsla {
    ca(0x7CA7FF99) // 60 %
}
pub fn record() -> Hsla {
    c(0xF2555A)
}
pub fn record_muted() -> Hsla {
    ca(0xF2555A26)
}
pub fn warn() -> Hsla {
    c(0xF5B841)
}
pub fn success() -> Hsla {
    c(0x6FCF97)
}
pub fn scrim() -> Hsla {
    ca(0x00000099)
}

// Waveform.
pub fn wave() -> Hsla {
    c(0x5D6672)
}
pub fn wave_rms() -> Hsla {
    c(0x9AA3AE)
}
pub fn wave_sel() -> Hsla {
    c(0x6F8FD6)
}
pub fn wave_sel_rms() -> Hsla {
    c(0xB4CBFF)
}
pub fn wave_preview() -> Hsla {
    c(0x8FD6B4)
}

// Spacing (px).
pub const S1: f32 = 4.0;
pub const S2: f32 = 8.0;
pub const S3: f32 = 12.0;
pub const S4: f32 = 16.0;
pub const S6: f32 = 24.0;
pub const S8: f32 = 32.0;

// Radii.
pub const R_CONTROL: f32 = 6.0;
pub const R_CARD: f32 = 8.0;
pub const R_MODAL: f32 = 12.0;

// Type scale.
pub const T_SMALL: f32 = 12.0;
pub const T_BODY: f32 = 13.0;
pub const T_TITLE: f32 = 15.0;
pub const T_HEAD: f32 = 20.0;

// Layout.
pub const SIDEBAR_W: f32 = 248.0;
pub const CONTROL_H: f32 = 32.0;
