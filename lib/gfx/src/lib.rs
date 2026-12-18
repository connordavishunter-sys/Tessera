//! Drawing for the toolkit, the same on kiln and on the host: a canvas
//! (a tiny-skia pixmap, so shapes are anti-aliased), the theme, and text
//! (fontdue's glyphs, cached).
//!
//! A program draws into its `Canvas`, which remembers what changed; the
//! toolkit copies that into the program's surface (`copy_to`) and tells
//! the display server. The host builds this crate too: `gfxref` draws the
//! `sample` scene with it, so the tests can check kiln's pixels exactly.
#![no_std]

extern crate alloc;

pub mod desktop;
pub mod frame;
pub mod gallery;
pub mod grid;
pub mod menu;
pub mod prompt;
pub mod sample;
pub mod taskbar;
pub mod text;
pub mod theme;
pub mod widget;

pub use fontdue;
pub use frame::Frame;
pub use text::Font;
pub use theme::Theme;
pub use tiny_skia;

use tiny_skia::{FillRule, Mask, Paint, PathBuilder, Pixmap, Transform};

/// A colour, 0xRRGGBB (opaque).
pub type Rgb = u32;

/// `x` to the nearest whole number, halves away from zero, as `f32::round`
/// (which `core` lacks).
pub fn iround(x: f32) -> i32 {
    if x >= 0.0 { (x + 0.5) as i32 } else { (x - 0.5) as i32 }
}

/// A rectangle in pixels, `x0..x1` by `y0..y1`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Rect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x0: x, y0: y, x1: x + w, y1: y + h }
    }
    pub fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }
    pub fn w(&self) -> i32 {
        self.x1 - self.x0
    }
    pub fn h(&self) -> i32 {
        self.y1 - self.y0
    }
    pub fn union(self, o: Rect) -> Rect {
        if self.is_empty() {
            return o;
        }
        if o.is_empty() {
            return self;
        }
        Rect { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }
    pub fn intersect(self, o: Rect) -> Rect {
        Rect { x0: self.x0.max(o.x0), y0: self.y0.max(o.y0), x1: self.x1.min(o.x1), y1: self.y1.min(o.y1) }
    }
}

const EMPTY: Rect = Rect { x0: 0, y0: 0, x1: 0, y1: 0 };

fn paint(c: Rgb) -> Paint<'static> {
    let mut p = Paint::default();
    p.set_color_rgba8((c >> 16) as u8, (c >> 8) as u8, c as u8, 255);
    p.anti_alias = true;
    p
}

/// What a program draws into: premultiplied RGBA (tiny-skia's), with the
/// union of what changed since the last `take_damage`, and where drawing
/// may land (`Clip`; all of it without one).
pub struct Canvas {
    pub pixmap: Pixmap,
    damage: Rect,
    clip: Option<Clip>,
}

/// Where drawing lands: a shape's coverage (anti-aliased, 0-255), within
/// its bounds.
pub struct Clip {
    mask: Mask,
    bounds: Rect,
}

impl Clip {
    /// `r` with its corners rounded to `radius`, on a `w` x `h` canvas,
    /// less what is above `top` (a window's content: its body below the
    /// title bar, the body's bottom corners rounded).
    pub fn round_rect(w: u32, h: u32, r: Rect, radius: f32, top: i32) -> Option<Clip> {
        let mut mask = Mask::new(w, h)?;
        mask.fill_path(&round_rect(r, radius)?, FillRule::Winding, true, Transform::identity());
        let bounds = Rect { y0: r.y0.max(top), ..r }.intersect(Rect::new(0, 0, w as i32, h as i32));
        let data = mask.data_mut();
        for y in 0..(bounds.y0.max(0) as usize).min(h as usize) {
            data[y * w as usize..(y + 1) * w as usize].fill(0);
        }
        Some(Clip { mask, bounds })
    }

    /// The coverage at (x, y), in the canvas.
    fn at(&self, x: i32, y: i32) -> u8 {
        self.mask.data()[y as usize * self.mask.width() as usize + x as usize]
    }
}

impl Canvas {
    /// A `w` x `h` canvas, transparent black, all of it damaged.
    pub fn new(w: u32, h: u32) -> Option<Canvas> {
        let pixmap = Pixmap::new(w, h)?;
        Some(Canvas { pixmap, damage: Rect::new(0, 0, w as i32, h as i32), clip: None })
    }

    /// Draw only within `c` from now on (`None`: anywhere); the clip
    /// there was.
    pub fn set_clip(&mut self, c: Option<Clip>) -> Option<Clip> {
        core::mem::replace(&mut self.clip, c)
    }

    /// Where drawing may land.
    fn bounds(&self) -> Rect {
        self.clip.as_ref().map_or(self.all(), |c| c.bounds.intersect(self.all()))
    }


    pub fn w(&self) -> i32 {
        self.pixmap.width() as i32
    }
    pub fn h(&self) -> i32 {
        self.pixmap.height() as i32
    }
    fn all(&self) -> Rect {
        Rect::new(0, 0, self.w(), self.h())
    }

    /// Note that `r` changed.
    pub fn mark(&mut self, r: Rect) {
        self.damage = self.damage.union(r.intersect(self.all()));
    }

    /// What changed since the last call (`None`: nothing).
    pub fn take_damage(&mut self) -> Option<Rect> {
        let d = core::mem::replace(&mut self.damage, EMPTY);
        (!d.is_empty()).then_some(d)
    }

    /// Fill all of it (the clip aside).
    pub fn clear(&mut self, c: Rgb) {
        self.pixmap.fill(tiny_skia::Color::from_rgba8((c >> 16) as u8, (c >> 8) as u8, c as u8, 255));
        self.damage = self.all();
    }

    /// Fill `r` (whole pixels, no blending, but at the clip's edge).
    pub fn fill_rect(&mut self, r: Rect, c: Rgb) {
        let r = r.intersect(self.bounds());
        if r.is_empty() {
            return;
        }
        if let Some(clip) = self.clip.take() {
            for y in r.y0..r.y1 {
                for x in r.x0..r.x1 {
                    match clip.at(x, y) {
                        0 => {}
                        255 => self.put(x, y, c),
                        a => self.blend(x, y, c, a),
                    }
                }
            }
            self.clip = Some(clip);
            self.mark(r);
            return;
        }
        let w = self.w() as usize;
        let px = [(c >> 16) as u8, (c >> 8) as u8, c as u8, 255];
        let data = self.pixmap.data_mut();
        for y in r.y0 as usize..r.y1 as usize {
            for x in r.x0 as usize..r.x1 as usize {
                data[(y * w + x) * 4..(y * w + x) * 4 + 4].copy_from_slice(&px);
            }
        }
        self.mark(r);
    }

    /// Fill `r` with its corners rounded to `radius`, anti-aliased.
    pub fn fill_round_rect(&mut self, r: Rect, radius: f32, c: Rgb) {
        if r.is_empty() {
            return;
        }
        let Some(path) = round_rect(r, radius) else { return };
        let mask = self.clip.as_ref().map(|c| &c.mask);
        self.pixmap.fill_path(&path, &paint(c), FillRule::Winding, Transform::identity(), mask);
        self.mark(r);
    }

    /// A 1 px line just inside `r`'s edge, its corners rounded to `radius`.
    pub fn stroke_round_rect(&mut self, r: Rect, radius: f32, c: Rgb) {
        let inner = Rect { x0: r.x0 + 1, y0: r.y0 + 1, x1: r.x1 - 1, y1: r.y1 - 1 };
        let (Some(outer), Some(inner)) = (round_rect(r, radius), round_rect(inner, (radius - 1.0).max(0.0))) else { return };
        let mut pb = PathBuilder::new();
        pb.push_path(&outer);
        pb.push_path(&inner);
        let Some(ring) = pb.finish() else { return };
        let mask = self.clip.as_ref().map(|c| &c.mask);
        self.pixmap.fill_path(&ring, &paint(c), FillRule::EvenOdd, Transform::identity(), mask);
        self.mark(r);
    }

    /// A line from (x0, y0) to (x1, y1), `width` wide, anti-aliased, with
    /// square ends (coordinates are pixel edges: a pixel's centre is at
    /// +0.5).
    pub fn line(&mut self, (x0, y0): (f32, f32), (x1, y1): (f32, f32), width: f32, c: Rgb) {
        let mut pb = PathBuilder::new();
        pb.move_to(x0, y0);
        pb.line_to(x1, y1);
        let Some(path) = pb.finish() else { return };
        let stroke = tiny_skia::Stroke { width, line_cap: tiny_skia::LineCap::Square, ..Default::default() };
        let mask = self.clip.as_ref().map(|c| &c.mask);
        self.pixmap.stroke_path(&path, &paint(c), &stroke, Transform::identity(), mask);
        let pad = width.max(1.0) as i32 + 1;
        let (lx, ly) = (x0.min(x1) as i32 - pad, y0.min(y1) as i32 - pad);
        self.mark(Rect::new(lx, ly, (x0 - x1).abs() as i32 + 2 * pad + 1, (y0 - y1).abs() as i32 + 2 * pad + 1));
    }

    /// Blend `c` over pixel (x, y) by `cover` (0-255).
    #[inline]
    pub fn blend(&mut self, x: i32, y: i32, c: Rgb, cover: u8) {
        if cover == 0 || x < 0 || y < 0 || x >= self.w() || y >= self.h() {
            return;
        }
        let a = match &self.clip {
            Some(clip) => (cover as u32 * clip.at(x, y) as u32 + 127) / 255,
            None => cover as u32,
        };
        if a == 0 {
            return;
        }
        let i = (y as usize * self.w() as usize + x as usize) * 4;
        let d = &mut self.pixmap.data_mut()[i..i + 4];
        let mix = |d: u8, s: u32| ((d as u32 * (255 - a) + s * a + 127) / 255) as u8;
        d[0] = mix(d[0], c >> 16 & 0xFF);
        d[1] = mix(d[1], c >> 8 & 0xFF);
        d[2] = mix(d[2], c & 0xFF);
        d[3] = mix(d[3], 255);
    }

    /// Copy `r` into `dst` (0xAARRGGBB, premultiplied, `stride` pixels a
    /// row): a surface's pixels (an opaque one's alpha is 0xFF).
    pub fn copy_to(&self, r: Rect, dst: &mut [u32], stride: usize) {
        let r = r.intersect(self.all());
        let (w, data) = (self.w() as usize, self.pixmap.data());
        for y in r.y0 as usize..r.y1 as usize {
            for x in r.x0 as usize..r.x1 as usize {
                let p = &data[(y * w + x) * 4..(y * w + x) * 4 + 4];
                dst[y * stride + x] = (p[3] as u32) << 24 | (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32;
            }
        }
    }

    /// Set pixel (x, y), opaque.
    fn put(&mut self, x: i32, y: i32, c: Rgb) {
        let i = (y as usize * self.w() as usize + x as usize) * 4;
        self.pixmap.data_mut()[i..i + 4].copy_from_slice(&[(c >> 16) as u8, (c >> 8) as u8, c as u8, 255]);
    }

    /// Pixel (x, y) as 0xRRGGBB (over black).
    pub fn get(&self, x: i32, y: i32) -> Rgb {
        let i = (y as usize * self.w() as usize + x as usize) * 4;
        let p = &self.pixmap.data()[i..i + 4];
        (p[0] as u32) << 16 | (p[1] as u32) << 8 | p[2] as u32
    }
}

fn round_rect(r: Rect, radius: f32) -> Option<tiny_skia::Path> {
    let (x0, y0, x1, y1) = (r.x0 as f32, r.y0 as f32, r.x1 as f32, r.y1 as f32);
    let k = radius.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0);
    // A quarter circle as a cubic: control points 0.5523 of the radius along.
    let c = k * (1.0 - 0.552_284_8);
    let mut pb = PathBuilder::new();
    pb.move_to(x0 + k, y0);
    pb.line_to(x1 - k, y0);
    pb.cubic_to(x1 - c, y0, x1, y0 + c, x1, y0 + k);
    pb.line_to(x1, y1 - k);
    pb.cubic_to(x1, y1 - c, x1 - c, y1, x1 - k, y1);
    pb.line_to(x0 + k, y1);
    pb.cubic_to(x0 + c, y1, x0, y1 - c, x0, y1 - k);
    pb.line_to(x0, y0 + k);
    pb.cubic_to(x0, y0 + c, x0 + c, y0, x0 + k, y0);
    pb.close();
    pb.finish()
}
