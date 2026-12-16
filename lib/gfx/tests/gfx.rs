//! gfx on the host: blending, shapes, damage, the copy to a surface, and
//! text (with the real fonts). The QEMU tests check kiln draws exactly
//! what the host does; these check what the host draws is right.

use gfx::frame::{CONTROL, Control};
use gfx::{Canvas, Font, Frame, Rect, theme};

fn font(name: &str) -> Font {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../third_party/fonts/").to_string() + name;
    Font::from_bytes(&std::fs::read(path).unwrap()).unwrap()
}

fn inter() -> Font {
    font("Inter-Regular.ttf")
}

#[test]
fn blend() {
    let mut cv = Canvas::new(4, 1).unwrap();
    cv.clear(0x000000);
    cv.blend(0, 0, 0xFF8040, 0);
    cv.blend(1, 0, 0xFF8040, 255);
    cv.blend(2, 0, 0xFF8040, 128);
    cv.blend(9, 0, 0xFF8040, 255); // off the canvas: nothing
    assert_eq!(cv.get(0, 0), 0x000000, "no coverage, no change");
    assert_eq!(cv.get(1, 0), 0xFF8040, "full coverage, the colour");
    assert_eq!(cv.get(2, 0), 0x804020, "half coverage, half way");
}

#[test]
fn copy_to_is_rgb() {
    let mut cv = Canvas::new(3, 2).unwrap();
    cv.clear(0x123456);
    cv.fill_rect(Rect::new(1, 1, 1, 1), 0xABCDEF);
    let mut dst = vec![0u32; 4 * 2];
    cv.copy_to(Rect::new(0, 0, 3, 2), &mut dst, 4);
    let o = 0xFF00_0000;
    assert_eq!(dst, [o | 0x123456, o | 0x123456, o | 0x123456, 0, o | 0x123456, o | 0xABCDEF, o | 0x123456, 0], "0xAARRGGBB, `stride` a row");
}

#[test]
fn damage() {
    let mut cv = Canvas::new(100, 50).unwrap();
    assert_eq!(cv.take_damage(), Some(Rect::new(0, 0, 100, 50)), "a new canvas is all damage");
    assert_eq!(cv.take_damage(), None);
    cv.fill_rect(Rect::new(10, 10, 5, 5), 0xFFFFFF);
    cv.fill_rect(Rect::new(90, 40, 20, 20), 0xFFFFFF);
    assert_eq!(cv.take_damage(), Some(Rect { x0: 10, y0: 10, x1: 100, y1: 50 }), "the union, cut to the canvas");
}

#[test]
fn round_rect() {
    let mut cv = Canvas::new(40, 40).unwrap();
    cv.clear(0x000000);
    cv.fill_round_rect(Rect::new(0, 0, 40, 40), 10.0, 0xFFFFFF);
    assert_eq!(cv.get(0, 0), 0x000000, "the corner left out");
    assert_eq!(cv.get(20, 20), 0xFFFFFF, "the middle filled");
    assert_eq!(cv.get(20, 0), 0xFFFFFF, "the straight edge filled");
    let partial = (0..10).flat_map(|y| (0..10).map(move |x| (x, y))).filter(|&(x, y)| (1..0xFF).contains(&(cv.get(x, y) & 0xFF))).count();
    assert!(partial >= 8, "the curve anti-aliased: {} pixels part covered", partial);
    cv.clear(0x000000);
    cv.stroke_round_rect(Rect::new(0, 0, 40, 40), 6.0, 0xFFFFFF);
    assert_eq!(cv.get(20, 0), 0xFFFFFF, "the outline's top");
    assert_eq!(cv.get(20, 1), 0x000000, "1 px wide");
    assert_eq!(cv.get(20, 20), 0x000000, "hollow");
}

#[test]
fn text() {
    let mut f = inter();
    let px = 20.0;
    let line = f.line(px);
    assert!(line.ascent > 14.0 && line.ascent < 22.0 && line.descent < 0.0 && line.height >= line.ascent - line.descent, "{:?}", line);
    let mut cv = Canvas::new(200, 50).unwrap();
    cv.clear(0x000000);
    cv.take_damage();
    let end = f.draw(&mut cv, px, 10.0, 35, 0xFFFFFF, "Hxg");
    assert!((end - 10.0 - f.measure(px, "Hxg")).abs() < 0.01, "draw ends where measure says");
    let ink: Vec<(i32, i32)> = (0..50).flat_map(|y| (0..200).map(move |x| (x, y))).filter(|&(x, y)| cv.get(x, y) != 0).collect();
    let top = ink.iter().map(|p| p.1).min().unwrap();
    let bottom = ink.iter().map(|p| p.1).max().unwrap();
    let (left, right) = (ink.iter().map(|p| p.0).min().unwrap(), ink.iter().map(|p| p.0).max().unwrap());
    assert!(top >= 35 - line.ascent as i32 - 1 && top < 35 - 10, "H's top near the cap height: {}", top);
    assert!(bottom > 35 && bottom <= 35 - line.descent as i32 + 1, "g below the baseline: {}", bottom);
    assert!(left >= 10 && left <= 13 && right < end as i32 + 1, "from x to where it ends: {}..{} ({})", left, right, end);
    let shades: std::collections::BTreeSet<u32> = ink.iter().map(|&(x, y)| cv.get(x, y) & 0xFF).collect();
    assert!(shades.len() > 10, "anti-aliased: {} shades", shades.len());
    let d = cv.take_damage().unwrap();
    assert!(d.x0 <= left && d.x1 > right && d.y0 <= top && d.y1 > bottom, "the damage covers the ink: {:?}", d);
}

#[test]
fn kerning() {
    let mut f = inter();
    let (a, v) = (f.measure(20.0, "A"), f.measure(20.0, "V"));
    assert!(f.measure(20.0, "AV") < a + v - 0.5, "AV kerned closer");
    let mut cv = Canvas::new(100, 40).unwrap();
    let end = f.draw(&mut cv, 20.0, 0.0, 30, 0xFFFFFF, "AV");
    assert!((end - f.measure(20.0, "AV")).abs() < 0.01, "draw kerns as measure does");
}

#[test]
fn mono_is_monospaced() {
    let f = font("JetBrainsMono-Regular.ttf");
    let w = f.measure(14.0, "i");
    for s in ["W", "m", "0", "-", " "] {
        assert_eq!(f.measure(14.0, s), w, "{:?} as wide as i", s);
    }
}

#[test]
fn themes() {
    assert_eq!(gfx::Theme::by_name("clay").unwrap().accent, 0xC4572B);
    assert_eq!(gfx::Theme::by_name("ember").unwrap().desktop, 0x161514);
    assert_eq!(theme::EMBER.radius, theme::CLAY.radius, "Ember changes only colours");
    assert!(gfx::Theme::by_name("nope").is_none());
}

#[test]
fn frame() {
    let t = theme::CLAY;
    let (bw, bh) = (200, 120);
    let f = Frame::new(&t, bw, bh);
    let (w, h) = Frame::size(&t, bw, bh);
    assert_eq!((w, h), ((bw + 2 * t.margin) as u32, (bh + 2 * t.margin) as u32));
    let mut cv = Canvas::new(w, h).unwrap();
    let mut ui = inter();
    f.draw(&mut cv, &t, &mut ui, "Title", true);
    let alpha = |x: i32, y: i32| cv.pixmap.data()[((y * w as i32 + x) * 4 + 3) as usize];
    let m = t.margin;
    assert_eq!(alpha(0, 0), 0, "the surface's corner: nothing");
    assert_eq!(cv.get(m + bw / 2, m + bh / 2), t.window, "the body");
    assert_eq!(alpha(m + bw / 2, m + bh / 2), 255);
    assert_eq!(cv.get(m + bw / 2, m), t.border, "the border, at the body's top edge");
    assert_eq!(cv.get(m + bw / 2, m + t.title_h - 1), t.border, "the title bar's separator");
    assert!(alpha(m, m) < 255, "the body's corner rounded");
    let (below, above) = (alpha(m + bw / 2, m + bh + 4), alpha(m + bw / 2, m - 4));
    assert!(below > 0 && below > above, "a shadow, darker below than above: {} {}", below, above);
    assert!(alpha(m + bw / 2, m + bh + m - 1) < below, "fading out");
    assert_eq!(f.content(), Rect::new(m, m + t.title_h, bw, bh - t.title_h));
    // The title: ink in the title bar, the text colour with the keyboard,
    // muted without.
    let bar = f.title_bar();
    let ink = |cv: &Canvas| (bar.y0 + 1..bar.y1 - 1).flat_map(|y| (bar.x0 + 10..bar.x1 - 10).map(move |x| (x, y))).map(|(x, y)| cv.get(x, y)).filter(|&p| p != t.window).collect::<Vec<_>>();
    let dark = ink(&cv).into_iter().min_by_key(|p| p & 0xFF).unwrap();
    f.title(&mut cv, &t, &mut ui, "Title", false);
    let light = ink(&cv).into_iter().min_by_key(|p| p & 0xFF).unwrap();
    assert_eq!(dark, t.text, "focused: the text colour");
    assert_eq!(light, t.muted, "unfocused: muted");
}

#[test]
fn controls() {
    let t = theme::CLAY;
    let (bw, bh) = (300, 160);
    let mut f = Frame::new(&t, bw, bh);
    let (w, h) = Frame::size(&t, bw, bh);
    let mut cv = Canvas::new(w, h).unwrap();
    let mut ui = inter();
    // Right to left: close, maximize, minimize, in the title bar.
    let (close, max, min) = (f.control_rect(Control::Close), f.control_rect(Control::Maximize), f.control_rect(Control::Minimize));
    let bar = f.title_bar();
    assert!(close.x1 < bar.x1 && close.x0 > max.x1 && max.x0 > min.x1, "{:?} {:?} {:?}", min, max, close);
    for r in [close, max, min] {
        assert_eq!((r.w(), r.h()), (CONTROL, CONTROL));
        assert!(r.y0 > bar.y0 && r.y1 < bar.y1);
    }
    assert_eq!(f.control_at(close.x0 + 3, close.y0 + 3), Some(Control::Close));
    assert_eq!(f.control_at(min.x0 - 1, min.y0 + 3), None);
    // Each has a glyph; none has a background until the pointer is on it.
    f.draw(&mut cv, &t, &mut ui, "Title", true);
    for r in [close, max, min] {
        assert!((r.y0..r.y1).flat_map(|y| (r.x0..r.x1).map(move |x| (x, y))).any(|(x, y)| cv.get(x, y) == t.text), "a glyph in {:?}", r);
        assert_eq!(cv.get(r.x0 + 1, r.y0 + 1), t.window);
    }
    // Close, under the pointer: the accent, its glyph on_accent.
    f.hover = Some(Control::Close);
    f.title(&mut cv, &t, &mut ui, "Title", true);
    assert_eq!(cv.get(close.x0 + 3, close.y0 + 3), t.accent);
    assert!((close.y0..close.y1).flat_map(|y| (close.x0..close.x1).map(move |x| (x, y))).any(|(x, y)| cv.get(x, y) == t.on_accent));
    // Maximize, under it: the border's colour; close is plain again.
    f.hover = Some(Control::Maximize);
    f.title(&mut cv, &t, &mut ui, "Title", true);
    assert_eq!(cv.get(max.x0 + 3, max.y0 + 3), t.border);
    assert_eq!(cv.get(close.x0 + 3, close.y0 + 3), t.window);
    // Pressed on close, the pointer on maximize: neither lights.
    f.pressed = Some(Control::Close);
    f.title(&mut cv, &t, &mut ui, "Title", true);
    assert_eq!(cv.get(max.x0 + 3, max.y0 + 3), t.window);
    // Maximized: square corners, no shadow, the restore glyph.
    let mut m = Frame::with(&t, bw, bh, true);
    m.draw(&mut cv, &t, &mut ui, "Title", true);
    let alpha = |cv: &Canvas, x: i32, y: i32| cv.pixmap.data()[((y * w as i32 + x) * 4 + 3) as usize];
    let b = m.body;
    assert_eq!(alpha(&cv, b.x0, b.y0), 255, "a square corner");
    assert_eq!(alpha(&cv, b.x0 + bw / 2, b.y1 + 4), 0, "no shadow");
    let r = m.control_rect(Control::Maximize);
    let normal = Frame::new(&t, bw, bh);
    let mut cv2 = Canvas::new(w, h).unwrap();
    normal.draw(&mut cv2, &t, &mut ui, "Title", true);
    let glyph = |cv: &Canvas| (r.y0..r.y1).flat_map(|y| (r.x0..r.x1).map(move |x| (x, y))).map(|(x, y)| cv.get(x, y)).collect::<Vec<_>>();
    assert_ne!(glyph(&cv), glyph(&cv2), "restore, not maximize");
    m.hover = None;
}
