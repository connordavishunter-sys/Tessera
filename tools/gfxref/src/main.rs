//! `gfxref <out.ppm> [clay|ember] [focused|-] [<w> <h> [max]]`: draw the
//! `fonts` program's window (gfx's sample scene in its frame, the title as
//! with or without the keyboard; its content `w` x `h`, maximized or not)
//! with the fonts in third_party/fonts, as kiln does, and
//! write what the display server shows of it as a binary PPM: the whole
//! surface, shadow included, blended over the Clay desktop.
//!
//! `gfxref <out.ppm> taskbar <w> [<title>:<f|m|->...]`: the shell's
//! taskbar, `w` wide, in Clay, with a button for each window (`f`: it has
//! the keyboard, `m`: minimized), no button under the pointer, no clock;
//! `start` before the width lights the start button.
//!
//! `gfxref <out.ppm> menu [<hover>] <app>...`: the start menu with these
//! apps (`hover`: the line under the pointer, `-` none), blended over the
//! desktop. `gfxref <out.ppm> desktop <w> <h> [<selected>|-] <app>...`:
//! the desktop with an icon for each app.
//!
//! `gfxref <out.ppm> term <clay|ember> <focused|-> <cols> <rows> <file>`:
//! the terminal's grid (not the space around it) after the bytes in
//! `file` were written to it.

use gfx::taskbar::{self, Button};
use gfx::{Canvas, Font, Frame, Rect, Theme, desktop, menu, sample, theme};

fn font(path: &str) -> Font {
    let data = std::fs::read(path).unwrap_or_else(|e| panic!("{}: {}", path, e));
    Font::from_bytes(&data).unwrap_or_else(|e| panic!("{}: {}", path, e))
}

/// `src` (premultiplied 0xAARRGGBB) over `dst` (0xRRGGBB), as the display
/// server blends.
fn over(src: u32, dst: u32) -> u32 {
    let a = src >> 24;
    if a == 255 {
        return src & 0xFF_FFFF;
    }
    let ch = |shift: u32| {
        let (s, d) = (src >> shift & 0xFF, dst >> shift & 0xFF);
        (s + (d * (255 - a) + 127) / 255).min(255) << shift
    };
    ch(16) | ch(8) | ch(0)
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let Some(out) = args.get(1) else {
        eprintln!("usage: gfxref <out.ppm> [clay|ember] [focused|-] [<w> <h> [max]]");
        std::process::exit(2);
    };
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../third_party/fonts/");
    let inter = || font(&format!("{root}Inter-Regular.ttf"));
    let t = theme::CLAY;
    let sel = |a: &str| if a == "-" { None } else { Some(a.parse::<usize>().expect("not a number")) };
    if args.get(2).is_some_and(|a| a == "menu") {
        let apps: Vec<&str> = args[4..].iter().map(|s| s.as_str()).collect();
        let (w, h) = menu::size(apps.len());
        let mut cv = Canvas::new(w as u32, h as u32).unwrap();
        menu::draw(&mut cv, &t, &mut inter(), &apps, sel(&args[3]));
        return write(out, &cv);
    }
    if args.get(2).is_some_and(|a| a == "desktop") {
        let n = |i: usize| args[i].parse::<u32>().expect("not a number");
        let apps: Vec<&str> = args[6..].iter().map(|s| s.as_str()).collect();
        let mut cv = Canvas::new(n(3), n(4)).unwrap();
        desktop::draw(&mut cv, &t, &mut inter(), taskbar::H, &apps, sel(&args[5]));
        return write(out, &cv);
    }
    if args.get(2).is_some_and(|a| a == "term") {
        use gfx::grid::{Grid, Metrics};
        let t = Theme::by_name(&args[3]).expect("no such theme");
        let n = |i: usize| args[i].parse::<usize>().expect("not a number");
        let mut mono = font(&format!("{root}JetBrainsMono-Regular.ttf"));
        let m = Metrics::new(&mono, t.mono_px);
        let mut g = Grid::new(n(5), n(6));
        g.write(&std::fs::read(&args[7]).expect("the bytes"));
        let mut cv = Canvas::new((n(5) as i32 * m.w) as u32, (n(6) as i32 * m.h) as u32).unwrap();
        cv.clear(t.window);
        g.draw(&mut cv, &t, &mut mono, t.mono_px, m, 0, 0, args[4] == "focused");
        return write(out, &cv);
    }
    if args.get(2).is_some_and(|a| a == "taskbar") {
        let lit = args.get(3).is_some_and(|a| a == "start");
        let at = 3 + lit as usize;
        let w: i32 = args.get(at).expect("taskbar <w>").parse().expect("not a number");
        let buttons: Vec<Button> = args[at + 1..]
            .iter()
            .map(|a| {
                let (title, how) = a.rsplit_once(':').expect("<title>:<f|m|->");
                Button { title, focused: how.contains('f'), minimized: how.contains('m') }
            })
            .collect();
        let mut cv = Canvas::new(w as u32, taskbar::H as u32).unwrap();
        taskbar::draw(&mut cv, &t, &mut inter(), &buttons, None, lit, "");
        return write(out, &cv);
    }
    let t = args.get(2).map_or(Some(theme::CLAY), |n| Theme::by_name(n)).expect("no such theme");
    let focused = args.get(3).is_some_and(|a| a == "focused");
    let (mut ui, mut mono) = (font(&format!("{root}Inter-Regular.ttf")), font(&format!("{root}JetBrainsMono-Regular.ttf")));
    let num = |i: usize, d: i32| args.get(i).map_or(d, |a| a.parse().expect("not a number"));
    let (cw, ch) = (num(4, sample::W), num(5, sample::H));
    let max = args.get(6).is_some_and(|a| a == "max");
    let frame = Frame::with(&t, cw, ch + t.title_h, max);
    let (w, h) = Frame::size(&t, cw, ch + t.title_h);
    let mut cv = Canvas::new(w, h).unwrap();
    sample::window(&mut cv, &frame, &mut ui, &mut mono, &t, focused);
    write(out, &cv);
}

/// `cv` blended over the Clay desktop, as a binary PPM.
fn write(out: &str, cv: &Canvas) {
    let (w, h) = (cv.w() as usize, cv.h() as usize);
    let mut px = vec![0u32; w * h];
    cv.copy_to(Rect::new(0, 0, w as i32, h as i32), &mut px, w);
    let mut ppm = format!("P6\n{} {}\n255\n", w, h).into_bytes();
    for p in px {
        let p = over(p, theme::CLAY.desktop);
        ppm.extend_from_slice(&[(p >> 16) as u8, (p >> 8) as u8, p as u8]);
    }
    std::fs::write(out, ppm).unwrap_or_else(|e| panic!("{}: {}", out, e));
}
