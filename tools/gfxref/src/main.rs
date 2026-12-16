//! `gfxref <out.ppm> [clay|ember] [focused|-] [<w> <h> [max]]`: draw the
//! `fonts` program's window (gfx's sample scene in its frame, the title as
//! with or without the keyboard; its content `w` x `h`, maximized or not)
//! with the fonts in third_party/fonts, as kiln does, and
//! write what the display server shows of it as a binary PPM: the whole
//! surface, shadow included, blended over the Clay desktop.
//!
//! `gfxref <out.ppm> taskbar <w> [<title>:<f|m|->...]`: the shell's
//! taskbar, `w` wide, in Clay, with a button for each window (`f`: it has
//! the keyboard, `m`: minimized), no button under the pointer, no clock.

use gfx::taskbar::{self, Button};
use gfx::{Canvas, Font, Frame, Rect, Theme, sample, theme};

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
    if args.get(2).is_some_and(|a| a == "taskbar") {
        let w: i32 = args.get(3).expect("taskbar <w>").parse().expect("not a number");
        let buttons: Vec<Button> = args[4..]
            .iter()
            .map(|a| {
                let (title, how) = a.rsplit_once(':').expect("<title>:<f|m|->");
                Button { title, focused: how.contains('f'), minimized: how.contains('m') }
            })
            .collect();
        let mut cv = Canvas::new(w as u32, taskbar::H as u32).unwrap();
        taskbar::draw(&mut cv, &theme::CLAY, &mut font(&format!("{root}Inter-Regular.ttf")), &buttons, None, "");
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
