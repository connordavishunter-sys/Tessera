//! The shell's taskbar, along the bottom of the screen: the start button
//! (lit under the pointer and while the menu is open), a button for each
//! window (its title; lit under the pointer, and with an accent bar below
//! it while the window has the keyboard; the title muted while the window
//! is minimized), and a clock at the right. The canvas is the whole bar,
//! opaque.

use crate::{Canvas, Clip, Font, Rect, Theme, iround};

/// The bar's height.
pub const H: i32 = 48;
/// The clock's room, at the right.
pub const CLOCK_W: i32 = 80;
/// A button's widest, its height, and the room around and between them.
pub const BUTTON_W: i32 = 200;
const BUTTON_H: i32 = 36;
const PAD: i32 = 8;
const GAP: i32 = 4;
/// The start button's width, and the room it takes before the windows'.
const START_W: i32 = 40;
const START_ROOM: i32 = START_W + 2 * GAP;

/// A window's button.
#[derive(Clone, Copy, Debug)]
pub struct Button<'a> {
    pub title: &'a str,
    pub focused: bool,
    pub minimized: bool,
}

/// Where button `i` of `n` is, on a bar `w` wide: as wide as `BUTTON_W`,
/// narrower when they would reach the clock.
pub fn button_rect(w: i32, n: usize, i: usize) -> Rect {
    let n = n.max(1) as i32;
    let room = w - 2 * PAD - START_ROOM - CLOCK_W;
    let bw = BUTTON_W.min((room - (n - 1) * GAP) / n).max(1);
    Rect::new(PAD + START_ROOM + i as i32 * (bw + GAP), (H - BUTTON_H) / 2, bw, BUTTON_H)
}

/// Where the start button is.
pub fn start_rect() -> Rect {
    Rect::new(PAD, (H - BUTTON_H) / 2, START_W, BUTTON_H)
}

/// Whether (x, y) is on the start button.
pub fn on_start(x: i32, y: i32) -> bool {
    let r = start_rect();
    x >= r.x0 && x < r.x1 && y >= r.y0 && y < r.y1
}

/// The button at (x, y) of `n`, if any.
pub fn button_at(w: i32, n: usize, x: i32, y: i32) -> Option<usize> {
    (0..n).find(|&i| {
        let r = button_rect(w, n, i);
        x >= r.x0 && x < r.x1 && y >= r.y0 && y < r.y1
    })
}

/// Where the clock is.
pub fn clock_rect(w: i32) -> Rect {
    Rect::new(w - CLOCK_W, 0, CLOCK_W, H)
}

/// Draw the bar: its background and top edge, the start button (lit or
/// not), the windows' buttons (`hover`: the one under the pointer), and
/// the clock.
#[allow(clippy::too_many_arguments)]
pub fn draw(cv: &mut Canvas, t: &Theme, font: &mut Font, buttons: &[Button], hover: Option<usize>, start_lit: bool, clock: &str) {
    let w = cv.w();
    cv.fill_rect(Rect::new(0, 0, w, H), t.window);
    cv.fill_rect(Rect::new(0, 0, w, 1), t.border);
    // The start button: a kiln, an accent block with its opening.
    let s = start_rect();
    if start_lit {
        cv.fill_round_rect(s, t.control_radius, t.border);
    }
    let (cx, cy) = ((s.x0 + s.x1) / 2, (s.y0 + s.y1) / 2);
    cv.fill_round_rect(Rect::new(cx - 10, cy - 10, 20, 20), 5.0, t.accent);
    cv.fill_round_rect(Rect::new(cx - 4, cy + 1, 8, 9), 3.0, t.window);
    let line = font.line(t.text_px);
    let base = |r: Rect| r.y0 + iround((r.h() as f32 + line.ascent + line.descent) / 2.0);
    for (i, b) in buttons.iter().enumerate() {
        let r = button_rect(w, buttons.len(), i);
        let active = b.focused && !b.minimized;
        if active || hover == Some(i) {
            cv.fill_round_rect(r, t.control_radius, t.border);
        }
        if active {
            cv.fill_rect(Rect::new(r.x0 + 3 * t.grid, r.y1 - 3, r.w() - 6 * t.grid, 3), t.accent);
        }
        // The title, cut short of the button's right edge.
        let text = Rect { x0: r.x0 + 3 * t.grid, x1: r.x1 - 3 * t.grid, ..r };
        if !text.is_empty() {
            cv.set_clip(Clip::round_rect(cv.w() as u32, cv.h() as u32, text, 0.0, 0));
            let color = if b.minimized { t.muted } else { t.text };
            font.draw(cv, t.text_px, text.x0 as f32, base(r), color, b.title);
            cv.set_clip(None);
        }
    }
    draw_clock(cv, t, font, clock);
    cv.mark(Rect::new(0, 0, w, cv.h()));
}

/// Draw the clock again (the minute changed).
pub fn draw_clock(cv: &mut Canvas, t: &Theme, font: &mut Font, clock: &str) {
    let r = clock_rect(cv.w());
    cv.fill_rect(Rect { y0: 1, ..r }, t.window);
    let line = font.line(t.text_px);
    let x = r.x0 as f32 + (r.w() as f32 - font.measure(t.text_px, clock)) / 2.0;
    font.draw(cv, t.text_px, x, iround((H as f32 + line.ascent + line.descent) / 2.0), t.text, clock);
    cv.mark(r);
}
