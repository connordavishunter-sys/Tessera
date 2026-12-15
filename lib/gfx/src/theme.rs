//! The style (PLAN.md, "The GUI"): every colour, size and spacing the
//! toolkit uses, in one place. "Clay" is light warm paper tones with a
//! terracotta accent; "Ember" is its dark mode. The one accent marks
//! focus, the cursor and selections. Windows have rounded corners, a faint
//! border, a title bar and a soft shadow (`frame`).

use crate::Rgb;

#[derive(Clone, Copy, Debug)]
pub struct Theme {
    pub name: &'static str,
    /// Behind the windows.
    pub desktop: Rgb,
    /// A window's background.
    pub window: Rgb,
    pub text: Rgb,
    /// Secondary text: hints, captions.
    pub muted: Rgb,
    /// Faint 1 px lines: window edges, separators, unfocused fields.
    pub border: Rgb,
    pub accent: Rgb,
    /// Text on the accent.
    pub on_accent: Rgb,
    /// Window corners, and smaller ones for controls.
    pub radius: f32,
    pub control_radius: f32,
    /// The spacing grid: everything is a multiple of this.
    pub grid: i32,
    /// Text sizes in pixels: the interface's, headings', and the terminal's.
    pub text_px: f32,
    pub heading_px: f32,
    pub mono_px: f32,
    /// A window's title bar: its height.
    pub title_h: i32,
    /// The shadow under a window: the band around it that holds it (the
    /// surface's margin), how far it is blurred, how far down it falls,
    /// and how dark it is at most (0-255).
    pub margin: i32,
    pub shadow_blur: i32,
    pub shadow_y: i32,
    pub shadow_alpha: u32,
}

pub const CLAY: Theme = Theme {
    name: "clay",
    desktop: 0xE9E4DE,
    window: 0xFBF9F7,
    text: 0x2A2723,
    muted: 0x7A7168,
    border: 0xDDD5CC,
    accent: 0xC4572B,
    on_accent: 0xFFFFFF,
    radius: 10.0,
    control_radius: 6.0,
    grid: 4,
    text_px: 15.0,
    heading_px: 28.0,
    mono_px: 14.0,
    title_h: 36,
    margin: 24,
    shadow_blur: 10,
    shadow_y: 4,
    shadow_alpha: 56,
};

pub const EMBER: Theme = Theme {
    name: "ember",
    desktop: 0x161514,
    window: 0x232120,
    text: 0xE9E2DC,
    muted: 0x9A918A,
    border: 0x38342F,
    accent: 0xE8743B,
    on_accent: 0x161514,
    shadow_alpha: 140,
    ..CLAY
};

impl Theme {
    pub fn by_name(name: &str) -> Option<Theme> {
        [CLAY, EMBER].into_iter().find(|t| t.name == name)
    }
}
