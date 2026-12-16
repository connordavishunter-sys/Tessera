//! The shell's start menu: the apps, one to a line, then a separator and
//! "Power off"; the line under the pointer lit. Its canvas is just the
//! menu, transparent outside its rounded corners.

use crate::{Canvas, Font, Rect, Theme, iround};

/// Its width, a line's height, the room around the lines, and the
/// separator's.
pub const W: i32 = 240;
pub const ITEM_H: i32 = 36;
const PAD: i32 = 8;
const SEP: i32 = 9;
/// The last line's text.
pub const POWER: &str = "Power off";

/// The menu's size with `n` apps.
pub fn size(n: usize) -> (i32, i32) {
    (W, 2 * PAD + (n as i32 + 1) * ITEM_H + SEP)
}

/// Line `i` (`n`: "Power off") of a menu with `n` apps.
pub fn item_rect(n: usize, i: usize) -> Rect {
    let y = PAD + i as i32 * ITEM_H + if i == n { SEP } else { 0 };
    Rect::new(PAD, y, W - 2 * PAD, ITEM_H)
}

/// The line at (x, y), if any.
pub fn item_at(n: usize, x: i32, y: i32) -> Option<usize> {
    (0..=n).find(|&i| {
        let r = item_rect(n, i);
        x >= r.x0 && x < r.x1 && y >= r.y0 && y < r.y1
    })
}

/// Draw it, with the line under the pointer (`hover`) lit.
pub fn draw(cv: &mut Canvas, t: &Theme, font: &mut Font, apps: &[&str], hover: Option<usize>) {
    let n = apps.len();
    let (w, h) = size(n);
    cv.pixmap.fill(tiny_skia::Color::TRANSPARENT);
    let body = Rect::new(0, 0, w, h);
    cv.fill_round_rect(body, t.radius, t.window);
    cv.stroke_round_rect(body, t.radius, t.border);
    let sep = item_rect(n, n).y0 - SEP / 2 - 1;
    cv.fill_rect(Rect::new(PAD, sep, w - 2 * PAD, 1), t.border);
    let line = font.line(t.text_px);
    for i in 0..=n {
        let r = item_rect(n, i);
        if hover == Some(i) {
            cv.fill_round_rect(r, t.control_radius, t.border);
        }
        let base = r.y0 + iround((r.h() as f32 + line.ascent + line.descent) / 2.0);
        let text = if i == n { POWER } else { apps[i] };
        font.draw(cv, t.text_px, (r.x0 + 3 * t.grid) as f32, base, t.text, text);
    }
    cv.mark(body);
}
