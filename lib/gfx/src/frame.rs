//! A window's frame, drawn by its program: a soft shadow in the margin
//! around it, the body (the window's colour, rounded corners), a faint
//! 1 px border, and a title bar with the title (the text colour while
//! the window has the keyboard, muted while not) over a separator.
//!
//! The canvas is the whole surface, margin included, and starts
//! transparent; the display server blends it over what is below, and the
//! pointer goes through the margin. The shadow is the body's shape,
//! moved down and blurred (three box blurs, close to a Gaussian), worked
//! out once for the window's size and kept.

use alloc::vec;
use alloc::vec::Vec;

use crate::{Canvas, Font, Rect, Theme, iround};

pub struct Frame {
    /// The window within the canvas.
    pub body: Rect,
    /// The shadow's coverage over the whole canvas (0-255).
    shadow: Vec<u8>,
    title_h: i32,
}

impl Frame {
    /// The frame of a window whose body is `w` x `h` (title bar
    /// included): the canvas it needs is `Frame::size`.
    pub fn new(t: &Theme, w: i32, h: i32) -> Frame {
        let m = t.margin;
        let (cw, ch) = (w + 2 * m, h + 2 * m);
        let body = Rect::new(m, m, w, h);
        let mut shadow = vec![0u8; (cw * ch) as usize];
        // The body's shape, filled, moved down.
        if let Some(mut c) = Canvas::new(cw as u32, ch as u32) {
            let r = Rect::new(m, m + t.shadow_y, w, h);
            c.fill_round_rect(r, t.radius, 0xFFFFFF);
            for (i, a) in shadow.iter_mut().enumerate() {
                *a = c.pixmap.data()[i * 4 + 3];
            }
        }
        for _ in 0..3 {
            blur(&mut shadow, cw as usize, ch as usize, t.shadow_blur as usize / 2);
        }
        for a in shadow.iter_mut() {
            *a = ((*a as u32 * t.shadow_alpha + 127) / 255) as u8;
        }
        Frame { body, shadow, title_h: t.title_h }
    }

    /// The canvas a frame needs for a `w` x `h` body.
    pub fn size(t: &Theme, w: i32, h: i32) -> (u32, u32) {
        ((w + 2 * t.margin) as u32, (h + 2 * t.margin) as u32)
    }

    /// Where the program draws: the body below the title bar.
    pub fn content(&self) -> Rect {
        Rect { y0: self.body.y0 + self.title_h, ..self.body }
    }

    /// The title bar, within the canvas.
    pub fn title_bar(&self) -> Rect {
        Rect { y1: self.body.y0 + self.title_h, ..self.body }
    }

    /// Draw it all: clear the canvas, the shadow, the body, the border,
    /// the title bar.
    pub fn draw(&self, cv: &mut Canvas, t: &Theme, font: &mut Font, title: &str, focused: bool) {
        cv.pixmap.fill(tiny_skia::Color::TRANSPARENT);
        let w = cv.w();
        for (i, &a) in self.shadow.iter().enumerate() {
            cv.blend(i as i32 % w, i as i32 / w, 0x000000, a);
        }
        cv.fill_round_rect(self.body, t.radius, t.window);
        cv.stroke_round_rect(self.body, t.radius, t.border);
        let b = self.body;
        cv.fill_rect(Rect::new(b.x0 + 1, b.y0 + self.title_h - 1, b.w() - 2, 1), t.border);
        self.title(cv, t, font, title, focused);
        cv.mark(Rect::new(0, 0, w, cv.h()));
    }

    /// Draw the title again (the window got or lost the keyboard).
    pub fn title(&self, cv: &mut Canvas, t: &Theme, font: &mut Font, title: &str, focused: bool) {
        let b = self.body;
        let r = t.radius as i32;
        // Inside the corners, the border and the separator.
        cv.fill_rect(Rect::new(b.x0 + r, b.y0 + 1, b.w() - 2 * r, self.title_h - 2), t.window);
        let line = font.line(t.text_px);
        let base = b.y0 + iround((self.title_h as f32 + line.ascent + line.descent) / 2.0);
        let color = if focused { t.text } else { t.muted };
        font.draw(cv, t.text_px, (b.x0 + 4 * t.grid) as f32, base, color, title);
    }
}

/// A box blur of radius `r` across then down `a` (`w` x `h`), outside it 0.
fn blur(a: &mut [u8], w: usize, h: usize, r: usize) {
    if r == 0 {
        return;
    }
    let n = (2 * r + 1) as u32;
    let mut line = vec![0u8; w.max(h)];
    let mut pass = |a: &mut [u8], len: usize, count: usize, at: &dyn Fn(usize, usize) -> usize| {
        for k in 0..count {
            let mut sum: u32 = 0;
            for i in 0..len.min(r + 1) {
                sum += a[at(k, i)] as u32;
            }
            for i in 0..len {
                line[i] = ((sum + n / 2) / n) as u8;
                if i + r + 1 < len {
                    sum += a[at(k, i + r + 1)] as u32;
                }
                if i >= r {
                    sum -= a[at(k, i - r)] as u32;
                }
            }
            for i in 0..len {
                a[at(k, i)] = line[i];
            }
        }
    };
    pass(a, w, h, &|row, i| row * w + i);
    pass(a, h, w, &|col, i| i * w + col);
}
