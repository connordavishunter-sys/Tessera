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
//! `gfxref <out.ppm> prompt <allow|deny|-> <title> <small|-> [<what>=<reason>...]`:
//! the permission prompt, with the button under the pointer, the app's
//! title, the small line (`-`: none) and what it asks for.
//!
//! `gfxref <out.ppm> term <clay|ember> <focused|-> <cols> <rows> <file>`:
//! the terminal's grid (not the space around it) after the bytes in
//! `file` were written to it.
//!
//! `gfxref <out.ppm> widgets <clay|ember> <file>`: the `widgets` program's
//! window (gfx's guest book in its frame) after the input in `file`, a
//! step a line: `focus` or `blur` (the window gets or loses the
//! keyboard), `click <widget>` (the pointer onto its middle, pressed,
//! released, and away out of the window; `name`, `message`, `clear` or
//! `sign`), `type <text>` and `key <tab|backtab|enter|backspace|delete|
//! left|right|home|end>`. It prints where each widget is in the content
//! area (`<widget> <x0> <y0> <x1> <y1>`), and what the guest book said.

use gfx::taskbar::{self, Button};
use gfx::{Canvas, Font, Frame, Rect, Theme, desktop, menu, prompt, sample, theme};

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
    if args.get(2).is_some_and(|a| a == "prompt") {
        let hover = match args[3].as_str() {
            "allow" => Some(prompt::Button::Allow),
            "deny" => Some(prompt::Button::Deny),
            _ => None,
        };
        let small = if args[5] == "-" { "" } else { args[5].as_str() };
        let items: Vec<(&str, &str)> = args[6..].iter().map(|s| s.split_once('=').expect("what=reason")).collect();
        let items: Vec<prompt::Item> = items.iter().map(|&(what, reason)| prompt::Item { what, reason }).collect();
        let (w, h) = prompt::size(items.len(), !small.is_empty());
        let mut cv = Canvas::new(w as u32, h as u32).unwrap();
        prompt::draw(&mut cv, &t, &mut inter(), &args[4], &items, small, hover);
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
    if args.get(2).is_some_and(|a| a == "widgets") {
        return widgets(out, &args[3], &args[4], inter());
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

/// `gfxref <out> widgets <theme> <script>`.
fn widgets(out: &str, theme: &str, script: &str, mut ui: Font) {
    use gfx::gallery::{Done, Gallery, TITLE};
    use gfx::widget::{Input, Key};
    let t = Theme::by_name(theme).expect("no such theme");
    let mut g = Gallery::new();
    let (w, h) = g.size(&ui, &t);
    let frame = Frame::new(&t, w, h + t.title_h);
    let (cw, ch) = Frame::size(&t, w, h + t.title_h);
    let mut cv = Canvas::new(cw, ch).unwrap();
    let area = frame.content();
    g.layout(area, &ui, &t);
    let ids = [("name", g.name), ("message", g.message), ("clear", g.clear), ("sign", g.sign)];
    let mut focused = false;
    let mut inputs = Vec::new();
    for line in std::fs::read_to_string(script).expect("the script").lines() {
        let (op, arg) = line.trim().split_once(' ').unwrap_or((line.trim(), ""));
        match op {
            "" => {}
            "focus" | "blur" => {
                focused = op == "focus";
                inputs.push(Input::Focus(focused));
            }
            "click" => {
                let id = ids.iter().find(|(n, _)| *n == arg).expect("no such widget").1;
                let r = g.ui.rect(id);
                let (x, y) = ((r.x0 + r.x1) / 2, (r.y0 + r.y1) / 2);
                inputs.extend([Input::Move(x, y), Input::Press(x, y), Input::Release(x, y), Input::Leave]);
            }
            "type" => inputs.extend(arg.chars().map(Input::Char)),
            "key" => inputs.push(Input::Key(match arg {
                "tab" => Key::Tab,
                "backtab" => Key::BackTab,
                "enter" => Key::Enter,
                "backspace" => Key::Backspace,
                "delete" => Key::Delete,
                "left" => Key::Left,
                "right" => Key::Right,
                "home" => Key::Home,
                "end" => Key::End,
                k => panic!("no key {k}"),
            })),
            op => panic!("no step {op}"),
        }
    }
    for i in inputs {
        match g.input(i, &ui, &t) {
            Some(Done::Signed(n)) => println!("signed {n}"),
            Some(Done::Cleared) => println!("cleared"),
            Some(Done::NoName) => println!("no name"),
            None => {}
        }
    }
    frame.draw(&mut cv, &t, &mut ui, TITLE, focused);
    frame.clip(&mut cv);
    g.ui.draw(&mut cv, &mut ui, &t);
    for (n, id) in ids {
        let r = g.ui.rect(id);
        println!("{n} {} {} {} {}", r.x0 - area.x0, r.y0 - area.y0, r.x1 - area.x0, r.y1 - area.y0);
    }
    write(out, &cv);
}
