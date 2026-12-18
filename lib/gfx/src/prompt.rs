//! The shell's permission prompt (`docs/apps.md`): a popup that says what
//! an app wants, one line for each permission with its reason under it,
//! the permissions that are only listed in small type, and two buttons,
//! "Don't start" and "Allow". Its canvas is just the popup, transparent
//! outside its rounded corners.

use crate::{Canvas, Font, Rect, Theme, iround};

pub const W: i32 = 380;
const PAD: i32 = 16;
const LINE: i32 = 20;
/// A permission's room: its line and its reason's.
const ITEM_H: i32 = 2 * LINE + 8;
const BTN_W: i32 = 112;
const BTN_H: i32 = 32;
const GAP: i32 = 8;

pub const ALLOW: &str = "Allow";
pub const DENY: &str = "Don't start";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    Allow,
    Deny,
}

/// One thing the app wants: what it is, and why (the app's own words).
pub struct Item<'a> {
    pub what: &'a str,
    pub reason: &'a str,
}

/// The popup's size for `n` items, and whether there is a small line.
pub fn size(n: usize, small: bool) -> (i32, i32) {
    (W, PAD + 2 * LINE + 8 + n as i32 * ITEM_H + if small { LINE + 4 } else { 0 } + 12 + BTN_H + PAD)
}

/// A button's place in the popup.
pub fn button_rect(n: usize, small: bool, b: Button) -> Rect {
    let (w, h) = size(n, small);
    let y = h - PAD - BTN_H;
    let x = match b {
        Button::Allow => w - PAD - BTN_W,
        Button::Deny => w - PAD - 2 * BTN_W - GAP,
    };
    Rect::new(x, y, BTN_W, BTN_H)
}

/// The button at (x, y), if any.
pub fn button_at(n: usize, small: bool, x: i32, y: i32) -> Option<Button> {
    [Button::Allow, Button::Deny].into_iter().find(|&b| {
        let r = button_rect(n, small, b);
        x >= r.x0 && x < r.x1 && y >= r.y0 && y < r.y1
    })
}

/// Draw it: `title` wants to: `items`, then `small` (if any) in small
/// type; `hover` is the button under the pointer.
pub fn draw(cv: &mut Canvas, t: &Theme, font: &mut Font, title: &str, items: &[Item], small: &str, hover: Option<Button>) {
    let has_small = !small.is_empty();
    let (w, h) = size(items.len(), has_small);
    cv.pixmap.fill(tiny_skia::Color::TRANSPARENT);
    let body = Rect::new(0, 0, w, h);
    cv.fill_round_rect(body, t.radius, t.window);
    cv.stroke_round_rect(body, t.radius, t.border);
    let line = font.line(t.text_px);
    // The baseline of the text in a LINE-high row at `y`.
    let base = |y: i32| y + iround((LINE as f32 + line.ascent + line.descent) / 2.0);
    let x = PAD as f32;
    font.draw(cv, t.text_px, x, base(PAD), t.text, title);
    font.draw(cv, t.text_px, x, base(PAD + LINE), t.muted, "wants to:");
    let mut y = PAD + 2 * LINE + 8;
    for it in items {
        font.draw(cv, t.text_px, x + (2 * t.grid) as f32, base(y), t.text, it.what);
        font.draw(cv, t.text_px, x + (2 * t.grid) as f32, base(y + LINE), t.muted, it.reason);
        y += ITEM_H;
    }
    if has_small {
        font.draw(cv, t.text_px, x, base(y), t.muted, small);
    }
    for b in [Button::Deny, Button::Allow] {
        let r = button_rect(items.len(), has_small, b);
        let (fill, ink, text) = match b {
            Button::Allow => (t.accent, t.on_accent, ALLOW),
            Button::Deny => (t.border, t.text, DENY),
        };
        cv.fill_round_rect(r, t.control_radius, fill);
        if hover == Some(b) {
            cv.stroke_round_rect(r, t.control_radius, t.text);
        }
        let tw = font.measure(t.text_px, text);
        font.draw(cv, t.text_px, r.x0 as f32 + (r.w() as f32 - tw) / 2.0, r.y0 + iround((r.h() as f32 + line.ascent + line.descent) / 2.0), ink, text);
    }
    cv.mark(body);
}
