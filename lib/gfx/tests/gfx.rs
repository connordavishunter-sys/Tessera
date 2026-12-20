//! gfx on the host: blending, shapes, damage, the copy to a surface, and
//! text (with the real fonts). The QEMU tests check kiln draws exactly
//! what the host does; these check what the host draws is right.

use gfx::frame::{CONTROL, Control};
use gfx::{Canvas, Clip, Font, Frame, Rect, theme};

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

#[test]
fn clip() {
    let t = theme::CLAY;
    let (bw, bh) = (200, 120);
    let f = Frame::new(&t, bw, bh);
    let (w, h) = Frame::size(&t, bw, bh);
    let mut cv = Canvas::new(w, h).unwrap();
    let mut ui = inter();
    f.draw(&mut cv, &t, &mut ui, "Title", true);
    let before: Vec<u8> = cv.pixmap.data().to_vec();
    f.clip(&mut cv);
    // Everything, everywhere: only the content (inside the border, below
    // the title bar) changes.
    let all = Rect::new(-10, -10, w as i32 + 20, h as i32 + 20);
    cv.fill_rect(all, 0x123456);
    cv.fill_round_rect(all, 4.0, 0x123456);
    cv.line((0.0, 0.0), (w as f32, h as f32), 3.0, 0x123456);
    ui.draw(&mut cv, 40.0, -20.0, 60, 0x123456, "WWWWWWWWWWWWWWWWWWWWWWWWWWW");
    let c = f.content();
    let b = f.body;
    for y in 0..h as i32 {
        for x in 0..w as i32 {
            let i = ((y * w as i32 + x) * 4) as usize;
            let inside = x > b.x0 && x < b.x1 - 1 && y >= c.y0 && y < b.y1 - 1;
            if !inside {
                assert_eq!(&cv.pixmap.data()[i..i + 4], &before[i..i + 4], "({}, {}) outside the content changed", x, y);
            }
        }
    }
    assert_eq!(cv.get(c.x0 + c.w() / 2, c.y0 + c.h() / 2), 0x123456, "the content filled");
    // The bottom corners are rounded: a pixel in the corner is only partly
    // covered, the corner itself not at all.
    let corner = cv.get(b.x0 + 1, b.y1 - 2);
    assert_eq!(corner, before_rgb(&before, w, b.x0 + 1, b.y1 - 2), "the rounded corner's very corner untouched");
    // No clip: anywhere again.
    cv.set_clip(None);
    cv.fill_rect(Rect::new(0, 0, 1, 1), 0xABCDEF);
    assert_eq!(cv.get(0, 0), 0xABCDEF);
    // A clip that is a plain rectangle.
    cv.set_clip(Clip::round_rect(w, h, Rect::new(10, 10, 5, 5), 0.0, 0));
    cv.fill_rect(Rect::new(0, 0, 40, 40), 0x00FF00);
    assert_eq!((cv.get(10, 10), cv.get(14, 14), cv.get(15, 15), cv.get(9, 12)), (0x00FF00, 0x00FF00, before_rgb(&before, w, 15, 15), before_rgb(&before, w, 9, 12)));
}

fn before_rgb(d: &[u8], w: u32, x: i32, y: i32) -> u32 {
    let i = ((y * w as i32 + x) * 4) as usize;
    (d[i] as u32) << 16 | (d[i + 1] as u32) << 8 | d[i + 2] as u32
}

#[test]
fn taskbar() {
    use gfx::taskbar::{self, BUTTON_W, Button, CLOCK_W, H};
    let t = gfx::theme::CLAY;
    // Two buttons: full width, side by side; nothing between them is one.
    let (a, b) = (taskbar::button_rect(1280, 2, 0), taskbar::button_rect(1280, 2, 1));
    assert_eq!((a.w(), b.w()), (BUTTON_W, BUTTON_W));
    assert!(a.x1 < b.x0 && a.y0 > 0 && a.y1 < H);
    assert_eq!(taskbar::button_at(1280, 2, a.x0 + 5, H / 2), Some(0));
    assert_eq!(taskbar::button_at(1280, 2, b.x1 - 1, H / 2), Some(1));
    assert_eq!(taskbar::button_at(1280, 2, a.x1, H / 2), None);
    assert_eq!(taskbar::button_at(1280, 2, a.x0 + 5, 0), None);
    // Sixteen on a narrow bar: narrower, all short of the clock.
    let last = taskbar::button_rect(800, 16, 15);
    assert!(last.w() < BUTTON_W && last.x1 <= 800 - CLOCK_W, "{:?}", last);
    // Drawn: the focused one lit, with the accent below its title; the
    // minimized one's title muted; the top edge a line.
    let mut ui = inter();
    let mut cv = Canvas::new(1280, H as u32).unwrap();
    let bs = [Button { title: "One", focused: true, minimized: false }, Button { title: "Two", focused: false, minimized: true }];
    taskbar::draw(&mut cv, &t, &mut ui, &bs, None, true, "12:34");
    assert_eq!(cv.get(640, 0), t.border);
    // The start button, lit, left of the windows' buttons.
    let s = taskbar::start_rect();
    assert!(s.x1 < a.x0 && taskbar::on_start(s.x0 + 1, H / 2) && !taskbar::on_start(a.x0, H / 2));
    assert_eq!(cv.get(s.x0 + 2, s.y0 + 6), t.border);
    assert_eq!(cv.get((s.x0 + s.x1) / 2, (s.y0 + s.y1) / 2 - 5), t.accent);
    assert_eq!(cv.get(a.x1 - 4, a.y0 + 4), t.border);
    assert_eq!(cv.get((a.x0 + a.x1) / 2, a.y1 - 2), t.accent);
    assert_eq!(cv.get(b.x1 - 4, b.y0 + 4), t.window);
    let darkest = |r: gfx::Rect| (r.y0..r.y1).flat_map(|y| (r.x0..r.x1).map(move |x| (x, y))).map(|(x, y)| cv.get(x, y) & 0xFF).min().unwrap();
    assert_eq!(darkest(a), t.text & 0xFF, "the focused title in the text colour");
    assert_eq!(darkest(b), t.muted & 0xFF, "the minimized title muted");
    assert!(darkest(taskbar::clock_rect(1280)) < 0x80, "the clock drawn");
}

#[test]
fn menu() {
    use gfx::menu;
    let t = gfx::theme::CLAY;
    // Two apps, then "Power off" below a separator.
    let (w, h) = menu::size(2);
    let (a, p) = (menu::item_rect(2, 0), menu::item_rect(2, 2));
    assert!(p.y0 > menu::item_rect(2, 1).y1 && p.y1 < h && a.x0 > 0 && a.x1 < w);
    assert_eq!(menu::item_at(2, a.x0 + 1, a.y0 + 1), Some(0));
    assert_eq!(menu::item_at(2, p.x0 + 1, p.y1 - 1), Some(2));
    assert_eq!(menu::item_at(2, 1, a.y0 + 1), None);
    let mut cv = Canvas::new(w as u32, h as u32).unwrap();
    menu::draw(&mut cv, &t, &mut inter(), &["Fonts", "Demo"], Some(1));
    let b = menu::item_rect(2, 1);
    assert_eq!(cv.get(b.x1 - 4, b.y0 + 4), t.border, "the line under the pointer lit");
    assert_eq!(cv.get(a.x1 - 4, a.y0 + 4), t.window);
    assert_eq!(cv.get(w / 2, (menu::item_rect(2, 1).y1 + p.y0) / 2), t.border, "the separator");
    assert_eq!(cv.pixmap.pixel(0, 0).unwrap().alpha(), 0, "a rounded corner, clear");
}

#[test]
fn desktop() {
    use gfx::{desktop, taskbar};
    let t = gfx::theme::CLAY;
    // In columns from the top left, none under the taskbar.
    let (a, b) = (desktop::icon_rect(800, taskbar::H, 0), desktop::icon_rect(800, taskbar::H, 1));
    assert_eq!((a.x0, b.x0), (a.x0, a.x0));
    assert_eq!(b.y0, a.y1);
    let last = (0..20).map(|i| desktop::icon_rect(800, taskbar::H, i)).max_by_key(|r| r.y1).unwrap();
    assert!(last.y1 <= 800 - taskbar::H);
    assert!(desktop::icon_rect(800, taskbar::H, 7).x0 > a.x0, "a second column");
    assert_eq!(desktop::icon_at(800, taskbar::H, 2, a.x0 + 10, a.y0 + 10), Some(0));
    assert_eq!(desktop::icon_at(800, taskbar::H, 2, 600, 300), None);
    let mut cv = Canvas::new(640, 480).unwrap();
    desktop::draw(&mut cv, &t, &mut inter(), taskbar::H, &["Fonts", "Demo"], Some(1));
    assert_eq!(cv.get(600, 400), t.desktop);
    assert_eq!(cv.get(a.x0 + desktop::CELL_W / 2, a.y0 + 12), t.accent, "the tile");
    assert_eq!(cv.get(b.x0 + 6, b.y0 + 50), t.border, "the selected icon lit");
    assert_eq!(cv.get(a.x0 + 6, a.y0 + 50), t.desktop);
}

#[test]
fn grid_writes() {
    use gfx::grid::{DEFAULT, Grid};
    let mut g = Grid::new(10, 3);
    g.write(b"\x1b[1;32mkiln\x1b[0m> ab\x08 \x08\n");
    assert_eq!(g.text(0), "kiln> a", "colours and backspace leave the text");
    assert_eq!(g.cursor(), (0, 1));
    g.write(b"0123456789xy\tz");
    assert_eq!((g.text(1).as_str(), g.text(2).as_str()), ("0123456789", "xy  z"), "a full line wraps; tab to 4");
    g.write(b"\n\nlast");
    assert_eq!((g.history(), g.text(2).as_str()), (2, "last"), "lines scroll into the scrollback");
    g.scroll(5);
    assert_eq!((g.view(), g.text(0).as_str()), (2, "kiln> a"), "scrolled back as far as there is");
    g.write(b"!\n");
    assert_eq!((g.view(), g.text(0).as_str()), (3, "kiln> a"), "output while scrolled back leaves the view");
    g.to_bottom();
    assert_eq!(g.text(1), "last!");
    g.write(b"\x1b[2J\x1b[Hhi");
    assert_eq!((g.text(0).as_str(), g.text(2).as_str(), g.history()), ("hi", "", 3), "clear: the screen, not the scrollback");
    let _ = DEFAULT;
}

#[test]
fn grid_resizes() {
    use gfx::grid::Grid;
    let mut g = Grid::new(10, 3);
    g.write(b"a\nb\nc\nd\ne");
    assert_eq!((g.history(), g.cursor()), (2, (1, 2)));
    g.resize(10, 5);
    assert_eq!((0..5).map(|y| g.text(y)).collect::<Vec<_>>(), ["a", "b", "c", "d", "e"], "more rows: from the scrollback");
    assert_eq!((g.history(), g.cursor()), (0, (1, 4)));
    g.resize(4, 2);
    assert_eq!((g.text(0).as_str(), g.text(1).as_str(), g.cursor()), ("d", "e", (1, 1)), "fewer: the cursor's line stays");
    g.write(b"\x1b[2J\x1b[Hx");
    g.resize(4, 4);
    assert_eq!((g.text(0).as_str(), g.text(2).as_str(), g.cursor()), ("b", "x", (1, 2)), "more rows: the scrollback comes down");
}

#[test]
fn grid_draws() {
    use gfx::grid::{Grid, Metrics, palette};
    let t = theme::CLAY;
    let mut mono = font("JetBrainsMono-Regular.ttf");
    let m = Metrics::new(&mono, t.mono_px);
    assert!(m.w >= 7 && m.w <= 10 && m.h >= 16 && m.h <= 22, "a cell at 14 px: {m:?}");
    let (w, h) = m.size(4, 2);
    let mut cv = Canvas::new(w as u32, h as u32).unwrap();
    cv.clear(0);
    let mut g = Grid::new(4, 2);
    g.write(b"\x1b[31m#");
    assert!(g.draw(&mut cv, &t, &mut mono, t.mono_px, m, 8, 8, true));
    assert!(!g.draw(&mut cv, &t, &mut mono, t.mono_px, m, 8, 8, true), "nothing changed, nothing drawn");
    let cell = |cv: &Canvas, c: i32, r: i32| (0..m.h).flat_map(|y| (0..m.w).map(move |x| (x, y))).map(|(x, y)| cv.get(8 + c * m.w + x, 8 + r * m.h + y)).collect::<Vec<_>>();
    let red = |p: &u32| (p >> 16 & 0xFF) > (p >> 8 & 0xFF) + 60;
    assert!(cell(&cv, 0, 0).iter().any(red), "'#' in red");
    assert_eq!(palette(&t)[1], 0xB3261E);
    assert!(cell(&cv, 1, 0).iter().all(|&p| p == t.accent), "the cursor: a block in the accent");
    assert!(cell(&cv, 0, 1).iter().all(|&p| p == t.window), "a blank cell: the window");
    g.write(b"\x08");
    g.draw(&mut cv, &t, &mut mono, t.mono_px, m, 8, 8, false);
    assert!(cell(&cv, 1, 0).iter().all(|&p| p == t.window), "the cursor moved off");
    let c = cell(&cv, 0, 0);
    assert!(c.contains(&t.accent) && c.iter().any(red), "an outline without the keyboard, the character in it");
    assert_eq!(m.fit(w, h), (4, 2));
}

#[test]
fn widget_layout() {
    use gfx::widget::{Align, GAP, PAD, Style, Ui, Widget};
    let (t, f) = (theme::CLAY, inter());
    let mut ui = Ui::new();
    let l = ui.row(Align::Fill, 0, [Widget::label("Name", Style::Body)])[0];
    let x = ui.row(Align::Fill, 0, [Widget::field("hint")])[0];
    let b = ui.row(Align::End, 0, [Widget::button("No", false), Widget::button("Yes", true)]);
    let s = ui.row(Align::Start, 0, [Widget::button("A", false)])[0];
    ui.layout(Rect::new(10, 20, 400, 300), &f, &t);
    let (rl, rx, rb0, rb1, rs) = (ui.rect(l), ui.rect(x), ui.rect(b[0]), ui.rect(b[1]), ui.rect(s));
    assert_eq!((rl.x0, rl.y0, rl.x1), (10 + PAD, 20 + PAD, 410 - PAD), "a Fill row spans the width");
    assert_eq!(rx.y0, rl.y1 + GAP);
    assert_eq!((rx.x0, rx.x1, rx.h()), (rl.x0, rl.x1, 36));
    assert_eq!((rb1.x1, rb0.x1 + GAP), (410 - PAD, rb1.x0), "an End row packs at the right");
    assert!(rb0.w() >= 80, "a button is at least 20 grid steps wide");
    assert_eq!(rs.x0, 10 + PAD, "a Start row packs at the left");
    let (w, h) = ui.min_size(&f, &t);
    assert_eq!(h, rs.y1 - 20 + PAD);
    assert!(w <= 400 && w >= rb0.w() + rb1.w() + GAP + 2 * PAD);
}

#[test]
fn widget_input() {
    use gfx::widget::{Action, Align, Input, Key, Style, Ui, Widget};
    let (t, f) = (theme::CLAY, inter());
    let mut ui = Ui::new();
    ui.row(Align::Fill, 0, [Widget::label("Name", Style::Body)]);
    let x = ui.row(Align::Fill, 0, [Widget::field("hint")])[0];
    let y = ui.row(Align::Fill, 0, [Widget::field("more")])[0];
    let b = ui.row(Align::End, 0, [Widget::button("Go", true)])[0];
    ui.layout(Rect::new(0, 0, 400, 300), &f, &t);
    // Keys go nowhere until something has the focus; Tab skips the label.
    assert_eq!(ui.input(Input::Char('a'), &f, &t), None);
    ui.input(Input::Key(Key::Tab), &f, &t);
    assert_eq!(ui.focus(), Some(x));
    for c in "kiln".chars() {
        assert_eq!(ui.input(Input::Char(c), &f, &t), Some(Action::Changed(x)));
    }
    ui.input(Input::Key(Key::Left), &f, &t);
    ui.input(Input::Key(Key::Left), &f, &t);
    ui.input(Input::Char('-'), &f, &t);
    assert_eq!(ui.text(x), "ki-ln");
    ui.input(Input::Key(Key::Home), &f, &t);
    assert_eq!(ui.input(Input::Key(Key::Backspace), &f, &t), None, "nothing before the caret");
    assert_eq!(ui.input(Input::Key(Key::Delete), &f, &t), Some(Action::Changed(x)));
    ui.input(Input::Key(Key::End), &f, &t);
    ui.input(Input::Key(Key::Backspace), &f, &t);
    assert_eq!(ui.text(x), "i-l");
    assert_eq!(ui.input(Input::Char('\u{e9}'), &f, &t), None, "ASCII only");
    assert_eq!(ui.input(Input::Key(Key::Enter), &f, &t), Some(Action::Submitted(x)));
    // Tab on, Shift+Tab back, round.
    ui.input(Input::Key(Key::Tab), &f, &t);
    ui.input(Input::Key(Key::Tab), &f, &t);
    assert_eq!(ui.focus(), Some(b));
    assert_eq!(ui.input(Input::Char(' '), &f, &t), Some(Action::Clicked(b)));
    assert_eq!(ui.input(Input::Key(Key::Enter), &f, &t), Some(Action::Clicked(b)));
    ui.input(Input::Key(Key::Tab), &f, &t);
    assert_eq!(ui.focus(), Some(x));
    ui.input(Input::Key(Key::BackTab), &f, &t);
    assert_eq!(ui.focus(), Some(b));
    // A click: press and release on it; released elsewhere, nothing.
    let r = ui.rect(b);
    let (cx, cy) = ((r.x0 + r.x1) / 2, (r.y0 + r.y1) / 2);
    ui.input(Input::Press(cx, cy), &f, &t);
    assert_eq!(ui.input(Input::Release(cx, cy), &f, &t), Some(Action::Clicked(b)));
    ui.input(Input::Press(cx, cy), &f, &t);
    assert_eq!(ui.input(Input::Release(cx, r.y1 + 30), &f, &t), None);
    // A press in a field focuses it, the caret where it was pressed.
    let r = ui.rect(y);
    ui.set_text(y, "abcdef");
    ui.input(Input::Press(r.x0 + 1, r.y0 + 5), &f, &t);
    assert_eq!(ui.focus(), Some(y));
    ui.input(Input::Char('>'), &f, &t);
    assert_eq!(ui.text(y), ">abcdef");
    ui.input(Input::Press(r.x1 - 2, r.y0 + 5), &f, &t);
    ui.input(Input::Char('<'), &f, &t);
    assert_eq!(ui.text(y), ">abcdef<");
    // At most FIELD_MAX characters.
    for _ in 0..100 {
        ui.input(Input::Char('x'), &f, &t);
    }
    assert_eq!(ui.text(y).len(), gfx::widget::FIELD_MAX);
}

#[test]
fn widget_drawing() {
    use gfx::widget::{Align, Input, Ui, Widget, mix};
    let (t, mut f) = (theme::CLAY, inter());
    let mut ui = Ui::new();
    let x = ui.row(Align::Fill, 0, [Widget::field("")])[0];
    let b = ui.row(Align::End, 0, [Widget::button("Go", true)])[0];
    let mut cv = Canvas::new(400, 200).unwrap();
    ui.layout(Rect::new(0, 0, 400, 200), &f, &t);
    ui.draw(&mut cv, &mut f, &t);
    let (rx, rb) = (ui.rect(x), ui.rect(b));
    assert_eq!(cv.get(rb.x0 + 4, rb.y0 + 4), t.accent, "a primary button");
    assert_eq!(cv.get(rx.x0 + 20, rx.y0), t.border, "an unfocused field's border");
    assert!(!ui.draw_changed(&mut cv, &mut f, &t), "nothing changed");
    cv.take_damage();
    // Hovered: darker; only the button is drawn again.
    ui.input(Input::Move(rb.x0 + 4, rb.y0 + 4), &f, &t);
    assert!(ui.draw_changed(&mut cv, &mut f, &t));
    assert_eq!(cv.get(rb.x0 + 4, rb.y0 + 4), mix(t.accent, t.text, 32));
    let d = cv.take_damage().unwrap();
    assert!(d.y0 >= rx.y1, "only the button's damage", );
    // The field with the focus, in a focused window: an accent border and
    // a caret at its start.
    ui.input(Input::Focus(true), &f, &t);
    ui.set_focus(Some(x));
    ui.draw_changed(&mut cv, &mut f, &t);
    assert_eq!(cv.get(rx.x0 + 20, rx.y0), t.accent);
    assert_eq!(cv.get(rx.x0 + 12, (rx.y0 + rx.y1) / 2), t.accent, "the caret");
    // The window loses the keyboard: no caret.
    ui.input(Input::Focus(false), &f, &t);
    ui.draw_changed(&mut cv, &mut f, &t);
    assert_eq!(cv.get(rx.x0 + 12, (rx.y0 + rx.y1) / 2), t.window);
}

#[test]
fn gallery() {
    use gfx::gallery::{Done, EMPTY, Gallery};
    use gfx::widget::{Input, Key};
    let (t, f) = (theme::CLAY, inter());
    let mut g = Gallery::new();
    let (w, h) = g.size(&f, &t);
    g.layout(Rect::new(0, 0, w, h), &f, &t);
    assert_eq!(g.ui.text(g.status), EMPTY);
    // The name field has the focus: Sign without a name asks for one.
    assert_eq!(g.ui.focus(), Some(g.name));
    assert!(matches!(g.input(Input::Key(Key::Enter), &f, &t), None), "Enter in the name moves on");
    assert_eq!(g.ui.focus(), Some(g.message));
    assert!(matches!(g.input(Input::Key(Key::Enter), &f, &t), Some(Done::NoName)));
    assert_eq!((g.ui.text(g.status), g.ui.focus()), ("A name, please.", Some(g.name)));
    for c in "kiln".chars() {
        g.input(Input::Char(c), &f, &t);
    }
    g.input(Input::Key(Key::Tab), &f, &t);
    for c in "hi".chars() {
        g.input(Input::Char(c), &f, &t);
    }
    assert!(matches!(g.input(Input::Key(Key::Enter), &f, &t), Some(Done::Signed(n)) if n == "kiln"));
    assert_eq!(g.ui.text(g.status), "kiln: hi (1 signature)");
    assert_eq!((g.ui.text(g.name), g.ui.text(g.message)), ("", ""));
    // The Clear button, clicked.
    g.input(Input::Char('x'), &f, &t);
    let r = g.ui.rect(g.clear);
    g.input(Input::Press(r.x0 + 2, r.y0 + 2), &f, &t);
    assert!(matches!(g.input(Input::Release(r.x0 + 2, r.y0 + 2), &f, &t), Some(Done::Cleared)));
    assert_eq!(g.ui.text(g.name), "");
}

#[test]
fn grid_selects_and_copies() {
    use gfx::grid::Grid;
    let mut g = Grid::new(10, 4);
    g.write(b"hello world\r\nfoo bar\r\n");
    assert_eq!(g.selected_text(), None);
    // A drag over "lo wor" (the first line wraps at 10 columns: "hello worl", "d").
    g.select_start(0, 3);
    g.select_to(0, 8);
    assert!(g.has_selection());
    assert_eq!(g.selected_text().as_deref(), Some("lo wor"));
    // Backwards is the same.
    g.select_start(0, 8);
    g.select_to(0, 3);
    assert_eq!(g.selected_text().as_deref(), Some("lo wor"));
    // Over lines: blanks at the end of a line are left off.
    g.select_start(1, 0);
    g.select_to(2, 2);
    assert_eq!(g.selected_text().as_deref(), Some("d\nfoo"));
    // A word, a line.
    g.select_word(2, 5);
    assert_eq!(g.selected_text().as_deref(), Some("bar"));
    g.select_line(0);
    assert_eq!(g.selected_text().as_deref(), Some("hello worl"));
    // Only the cell pressed on is not a selection to keep.
    g.select_start(0, 1);
    assert!(!g.has_selection());
    // Output takes it away.
    g.select_word(2, 1);
    g.write(b"x");
    assert_eq!(g.selected_text(), None);
}
