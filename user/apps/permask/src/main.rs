//! permask: the popup glaze shows (`docs/apps.md`) when a program it is
//! about to start asks for permissions it wasn't given. `permask <path>
//! <program>`, given the display server with `R_SHOW` (`display`), the
//! root directory (`root`, for the font) and the directory the program's
//! image is in (`src`). It lists what the image's manifest asks for, each
//! with the reason the program gives, and two buttons. Exit status 1 is
//! Allow; anything else (Don't start, a click outside, the popup being
//! dismissed, a fault) is no.
#![no_std]
#![no_main]

use toolkit::gfx::prompt::{self, Button};
use toolkit::gfx::{Canvas, Rect, Theme};
use ulib::alloc::string::String;
use ulib::alloc::vec::Vec;
use ulib::proto::{display, input};
use ulib::*;

ulib::entry!(main);

/// What the prompt calls a permission.
fn permission_text(name: &str) -> &'static str {
    match name {
        "network" => "Use the network",
        "documents" => "Read and write your documents",
        "disk" => "Read and write everything on the disk",
        "start-programs" => "Start other programs",
        "power" => "Power off and restart",
        _ => "Something unknown",
    }
}

fn read_image(dir: u64, path: &str) -> Option<Vec<u8>> {
    let (h, st) = proto::fs::open(dir, path).ok()?;
    let mut data = alloc_zeroed(st.size as usize);
    let mut off = 0;
    while off < data.len() {
        let end = (off + MSG_DATA).min(data.len());
        match proto::fs::read(h, off as u64, &mut data[off..end]) {
            Ok(0) | Err(_) => break,
            Ok(n) => off += n,
        }
    }
    handle_close(h);
    data.truncate(off);
    Some(data)
}

fn alloc_zeroed(n: usize) -> Vec<u8> {
    let mut v = Vec::new();
    v.resize(n, 0);
    v
}

fn main() {
    let mut buf = [0u8; ARGS_MAX];
    let args = core::str::from_utf8(task_args(&mut buf)).unwrap_or("");
    let mut words = args.split_whitespace();
    let (Some(path), Some(name)) = (words.next(), words.next()) else { return println!("usage: permask <path> <program>") };
    let (disp, root, src) = (handle("display"), handle("root"), handle("src"));
    let Some(image) = read_image(src, path) else { return println!("permask: {}: can't read it", path) };
    let Ok(k) = kx::validate(&image) else { return println!("permask: {}: not a program", path) };
    let asks: Vec<(&str, bool, &str)> = k.requests().map(|r| (r.permission().name, r.permission().asked, k.str(r.reason))).collect();
    let items: Vec<prompt::Item> = asks.iter().filter(|a| a.1).map(|a| prompt::Item { what: permission_text(a.0), reason: a.2 }).collect();
    if items.is_empty() {
        exit_with(1); // nothing to ask about
    }
    let mut small = String::new();
    for a in asks.iter().filter(|a| !a.1) {
        small.push_str(if small.is_empty() { "Also uses: " } else { ", " });
        small.push_str(a.0);
    }
    let mut ui = match toolkit::load_font(root, "fonts/inter.ttf") {
        Ok(f) => f,
        Err(e) => return println!("permask: fonts/inter.ttf: {}", e),
    };
    let theme = Theme::by_name("clay").unwrap();
    let info = match display::info(disp) {
        Ok(i) if i.width > 0 => i,
        _ => return println!("permask: no screen"),
    };
    let (w, h) = prompt::size(items.len(), !small.is_empty());
    let (x, y) = ((info.width as i32 - w) / 2, (info.height as i32 - h) / 2);
    let (n, has_small) = (items.len(), !small.is_empty());
    let ep = ep_create(proto::protocol_index("ping").unwrap_or(0));
    let to = if is_err(ep) { ep } else { handle_mint(ep, R_SEND | R_GRANT, 0) };
    if is_err(to) {
        return println!("permask: {}", err_name(to));
    }
    let Some(mut canvas) = Canvas::new(w as u32, h as u32) else { return println!("permask: no memory") };
    prompt::draw(&mut canvas, &theme, &mut ui, name, &items, &small, None);
    let mem = mem_create((w as u64 * h as u64 * 4).div_ceil(4096));
    let va = if is_err(mem) { mem } else { mem_map(mem) };
    if is_err(va) {
        return println!("permask: no memory");
    }
    let px = unsafe { core::slice::from_raw_parts_mut(va as *mut u32, (w * h) as usize) };
    canvas.take_damage();
    canvas.copy_to(Rect::new(0, 0, w, h), px, w as usize);
    let style = display::Style { flags: display::ALPHA, ..Default::default() };
    let mut win = match display::Window::styled(disp, mem, to, w as u32, h as u32, x, y, style) {
        Ok(win) => win,
        Err(e) => return println!("permask: {}", e.name()),
    };
    if let Err(e) = win.set_role(display::POPUP) {
        return println!("permask: {}", e.name());
    }
    let (a, d) = (prompt::button_rect(n, has_small, Button::Allow), prompt::button_rect(n, has_small, Button::Deny));
    println!(
        "permask: {} asks at {},{} {}x{}: allow {},{},{},{} deny {},{},{},{}",
        name, x, y, w, h, x + a.x0, y + a.y0, x + a.x1, y + a.y1, x + d.x0, y + d.y0, x + d.x1, y + d.y1
    );
    let (mut hover, mut pressed): (Option<Button>, Option<Button>) = (None, None);
    let mut evs = [input::Event::default(); input::EVENTS_PER_MSG];
    let mut m = Message::new(0);
    loop {
        if recv(ep, &mut m) != 0 {
            continue;
        }
        loop {
            let Ok((got, _, left)) = win.read(&mut evs) else { break };
            for e in &evs[..got] {
                let before = hover;
                match e.kind {
                    display::DISMISS => {
                        let _ = win.destroy();
                        return println!("permask: dismissed");
                    }
                    display::POINTER => hover = prompt::button_at(n, has_small, e.x, e.y),
                    display::LEAVE => hover = None,
                    input::BUTTON if e.code == 1 => {
                        hover = prompt::button_at(n, has_small, e.x, e.y);
                        if e.value != 0 {
                            pressed = hover;
                        } else if let Some(b) = pressed.take()
                            && hover == Some(b)
                        {
                            let _ = win.destroy();
                            println!("permask: {}", if b == Button::Allow { "allowed" } else { "refused" });
                            exit_with(if b == Button::Allow { 1 } else { 0 });
                        }
                    }
                    _ => {}
                }
                if hover != before {
                    prompt::draw(&mut canvas, &theme, &mut ui, name, &items, &small, hover);
                    if let Some(r) = canvas.take_damage() {
                        canvas.copy_to(r, px, w as usize);
                        let _ = win.damage(r.x0 as u32, r.y0 as u32, r.w() as u32, r.h() as u32);
                    }
                }
            }
            if left == 0 || got == 0 {
                break;
            }
        }
    }
}
