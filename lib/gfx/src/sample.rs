//! The scene the `fonts` program shows, drawn the same way by `gfxref` on
//! the host, so a test can compare kiln's screen with it pixel for pixel:
//! a heading, text at several sizes, the terminal's font, and a button and
//! a field drawn with tiny-skia, in a window's content area (`window`
//! draws the window, frame and all).

use crate::{Canvas, Font, Frame, Rect, Theme, iround};

/// The content's size.
pub const W: i32 = 520;
pub const H: i32 = 240;
pub const TITLE: &str = "Fonts";

/// The window: its frame, then the scene in it. The frame is `Frame::new(t,
/// W, H + t.title_h)`, the canvas its size; what the scene draws is
/// kept within the content.
pub fn window(cv: &mut Canvas, frame: &Frame, ui: &mut Font, mono: &mut Font, t: &Theme, focused: bool) {
    frame.draw(cv, t, ui, TITLE, focused);
    frame.clip(cv);
    draw(cv, frame.content(), ui, mono, t);
}

/// The scene, in `area` (which has the window's colour already).
pub fn draw(cv: &mut Canvas, area: Rect, ui: &mut Font, mono: &mut Font, t: &Theme) {
    let g = t.grid;
    let left = (area.x0 + 6 * g) as f32;
    let mut y = area.y0 + 4 * g + iround(ui.line(t.heading_px).ascent);
    ui.draw(cv, t.heading_px, left, y, t.accent, "kiln");
    y += iround(ui.line(t.heading_px).height);
    for s in ["The quick brown fox jumps over the lazy dog.", "Inter for the interface, JetBrains Mono for the terminal."] {
        ui.draw(cv, t.text_px, left, y, t.text, s);
        y += iround(ui.line(t.text_px).height);
    }
    y += 2 * g;
    let mut x = left;
    for px in [11.0, 13.0, 17.0, 22.0] {
        x = ui.draw(cv, px, x, y, t.muted, "Aa Gg 0123") + (4 * g) as f32;
    }
    y += iround(ui.line(22.0).height) + g;
    mono.draw(cv, t.mono_px, left, y, t.text, "fn main() { let x = 0O1lI; } // -> != ==");
    y += iround(mono.line(t.mono_px).height) + 3 * g;
    // A button and a text field.
    let (bw, bh) = (24 * g, 9 * g);
    let button = Rect::new(left as i32, y, bw, bh);
    cv.fill_round_rect(button, t.control_radius, t.accent);
    let label = "Button";
    let lx = button.x0 as f32 + (bw as f32 - ui.measure(t.text_px, label)) / 2.0;
    let line = ui.line(t.text_px);
    let base = button.y0 + iround((bh as f32 + line.ascent + line.descent) / 2.0);
    ui.draw(cv, t.text_px, iround(lx) as f32, base, t.on_accent, label);
    let field = Rect::new(button.x1 + 4 * g, y, 60 * g, bh);
    cv.stroke_round_rect(field, t.control_radius, t.border);
    ui.draw(cv, t.text_px, (field.x0 + 3 * g) as f32, base, t.muted, "A text field");
}
