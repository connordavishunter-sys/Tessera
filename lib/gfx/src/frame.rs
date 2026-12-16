//! A window's frame, drawn by its program: a soft shadow in the margin
//! around it, the body (the window's colour, rounded corners), a faint
//! 1 px border, and a title bar with the title (the text colour while
//! the window has the keyboard, muted while not) over a separator, and
//! the window's controls at its right: minimize, maximize (restore, when
//! maximized) and close, which show where the pointer is.
//!
//! The canvas is the whole surface, margin included, and starts
//! transparent; the display server blends it over what is below, and the
//! pointer goes through the margin. The shadow is the body's shape,
//! moved down and blurred (three box blurs, close to a Gaussian), worked
//! out once for the window's size and kept. A maximized window has square
//! corners and no shadow.

use alloc::vec;
use alloc::vec::Vec;

use crate::{Canvas, Clip, Font, Rect, Theme, iround};

/// The window's controls.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Control {
    Minimize,
    Maximize,
    Close,
}

/// A control's size (square), and the room between them.
pub const CONTROL: i32 = 28;
const GAP: i32 = 4;

pub struct Frame {
    /// The window within the canvas.
    pub body: Rect,
    pub maximized: bool,
    /// The control under the pointer, and the one pressed (it shows
    /// pressed while the pointer is on it).
    pub hover: Option<Control>,
    pub pressed: Option<Control>,
    /// The shadow's coverage over the whole canvas (0-255).
    shadow: Vec<u8>,
    title_h: i32,
    radius: f32,
}

impl Frame {
    /// The frame of a window whose body is `w` x `h` (title bar
    /// included): the canvas it needs is `Frame::size`.
    pub fn new(t: &Theme, w: i32, h: i32) -> Frame {
        Frame::with(t, w, h, false)
    }

    /// `new`, maximized or not.
    pub fn with(t: &Theme, w: i32, h: i32, maximized: bool) -> Frame {
        let m = t.margin;
        let (cw, ch) = (w + 2 * m, h + 2 * m);
        let body = Rect::new(m, m, w, h);
        let mut shadow = vec![0u8; (cw * ch) as usize];
        if !maximized {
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
        }
        let radius = if maximized { 0.0 } else { t.radius };
        Frame { body, maximized, hover: None, pressed: None, shadow, title_h: t.title_h, radius }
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

    /// Keep what is drawn on `cv` from now on within the content, inside
    /// the border (the body's bottom corners rounded): the frame is drawn
    /// outside it.
    pub fn clip(&self, cv: &mut Canvas) {
        let b = self.body;
        let inside = Rect { x0: b.x0 + 1, y0: b.y0 + 1, x1: b.x1 - 1, y1: b.y1 - 1 };
        let top = self.content().y0;
        cv.set_clip(Clip::round_rect(cv.w() as u32, cv.h() as u32, inside, (self.radius - 1.0).max(0.0), top));
    }

    /// Where control `c` is, within the canvas.
    pub fn control_rect(&self, c: Control) -> Rect {
        let n = match c {
            Control::Close => 1,
            Control::Maximize => 2,
            Control::Minimize => 3,
        };
        let pad = (self.title_h - CONTROL) / 2;
        Rect::new(self.body.x1 - pad - n * CONTROL - (n - 1) * GAP, self.body.y0 + pad, CONTROL, CONTROL)
    }

    /// The control at (x, y) in the canvas, if any.
    pub fn control_at(&self, x: i32, y: i32) -> Option<Control> {
        [Control::Minimize, Control::Maximize, Control::Close].into_iter().find(|&c| {
            let r = self.control_rect(c);
            x >= r.x0 && x < r.x1 && y >= r.y0 && y < r.y1
        })
    }

    /// Draw it all: clear the canvas, the shadow, the body, the border,
    /// the title bar.
    pub fn draw(&self, cv: &mut Canvas, t: &Theme, font: &mut Font, title: &str, focused: bool) {
        let clip = cv.set_clip(None);
        cv.pixmap.fill(tiny_skia::Color::TRANSPARENT);
        let w = cv.w();
        for (i, &a) in self.shadow.iter().enumerate() {
            if a != 0 {
                cv.blend(i as i32 % w, i as i32 / w, 0x000000, a);
            }
        }
        cv.fill_round_rect(self.body, self.radius, t.window);
        cv.stroke_round_rect(self.body, self.radius, t.border);
        let b = self.body;
        cv.fill_rect(Rect::new(b.x0 + 1, b.y0 + self.title_h - 1, b.w() - 2, 1), t.border);
        self.title(cv, t, font, title, focused);
        cv.mark(Rect::new(0, 0, w, cv.h()));
        cv.set_clip(clip);
    }

    /// Draw the title bar again (the window got or lost the keyboard, or
    /// the pointer moved over its controls).
    pub fn title(&self, cv: &mut Canvas, t: &Theme, font: &mut Font, title: &str, focused: bool) {
        let clip = cv.set_clip(None);
        self.title_bar_unclipped(cv, t, font, title, focused);
        cv.set_clip(clip);
    }

    fn title_bar_unclipped(&self, cv: &mut Canvas, t: &Theme, font: &mut Font, title: &str, focused: bool) {
        let b = self.body;
        let r = self.radius as i32;
        // Inside the corners, the border and the separator.
        cv.fill_rect(Rect::new(b.x0 + r.max(1), b.y0 + 1, b.w() - 2 * r.max(1), self.title_h - 2), t.window);
        let line = font.line(t.text_px);
        let base = b.y0 + iround((self.title_h as f32 + line.ascent + line.descent) / 2.0);
        let color = if focused { t.text } else { t.muted };
        // The title, clipped short of the controls.
        let left = self.control_rect(Control::Minimize).x0 - GAP;
        cv.set_clip(Clip::round_rect(cv.w() as u32, cv.h() as u32, Rect { x1: left.max(b.x0), ..self.title_bar() }, 0.0, 0));
        font.draw(cv, t.text_px, (b.x0 + 4 * t.grid) as f32, base, color, title);
        cv.set_clip(None);
        for c in [Control::Minimize, Control::Maximize, Control::Close] {
            self.control(cv, t, c, color);
        }
    }

    /// Control `c`: its background where the pointer is, and its glyph.
    fn control(&self, cv: &mut Canvas, t: &Theme, c: Control, color: u32) {
        let r = self.control_rect(c);
        cv.fill_rect(r, t.window);
        let lit = self.hover == Some(c) && (self.pressed.is_none() || self.pressed == Some(c));
        let mut ink = color;
        if lit {
            let bg = if c == Control::Close { t.accent } else { t.border };
            cv.fill_round_rect(r, t.control_radius, bg);
            if c == Control::Close {
                ink = t.on_accent;
            }
        }
        // A 10 px glyph, centred.
        let (x, y) = (r.x0 + (CONTROL - 10) / 2, r.y0 + (CONTROL - 10) / 2);
        let (xf, yf) = (x as f32, y as f32);
        match c {
            Control::Minimize => cv.fill_rect(Rect::new(x, y + 5, 10, 1), ink),
            Control::Maximize if self.maximized => {
                // Two windows, the front one lower left.
                outline(cv, Rect::new(x, y + 2, 8, 8), ink);
                cv.fill_rect(Rect::new(x + 2, y, 8, 1), ink);
                cv.fill_rect(Rect::new(x + 9, y, 1, 8), ink);
            }
            Control::Maximize => outline(cv, Rect::new(x, y, 10, 10), ink),
            Control::Close => {
                cv.line((xf + 0.5, yf + 0.5), (xf + 9.5, yf + 9.5), 1.2, ink);
                cv.line((xf + 9.5, yf + 0.5), (xf + 0.5, yf + 9.5), 1.2, ink);
            }
        }
        cv.mark(r);
    }
}

/// A 1 px line just inside `r`'s edge.
fn outline(cv: &mut Canvas, r: Rect, c: u32) {
    cv.fill_rect(Rect::new(r.x0, r.y0, r.w(), 1), c);
    cv.fill_rect(Rect::new(r.x0, r.y1 - 1, r.w(), 1), c);
    cv.fill_rect(Rect::new(r.x0, r.y0, 1, r.h()), c);
    cv.fill_rect(Rect::new(r.x1 - 1, r.y0, 1, r.h()), c);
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
