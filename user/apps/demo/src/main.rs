//! demo: a client of the display server. It draws into a memory object
//! of its own and shows it as a surface, through the display handle its
//! spawner passed (`arg1`):
//!
//! - `demo <w> <h> <x> <y>`: a still picture (red rising left to right,
//!   green top to bottom, blue 0x80) until killed;
//! - `demo <w> <h> <x> <y> <frames>`: the same with a white bar sweeping
//!   across, a step each frame: it redraws and damages only the columns
//!   the bar left and entered, then waits for the display server to say
//!   that frame is on screen before drawing the next. Then it says how
//!   long the frames took, takes the surface away and ends.
#![no_std]
#![no_main]

use ulib::proto::display;
use ulib::*;

ulib::entry!(main);

const BAR: usize = 8;
const STEP: usize = 6;

/// The picture's pixel at (x, y) of a w x h surface (0x00RRGGBB).
fn pattern(x: usize, y: usize, w: usize, h: usize) -> u32 {
    let r = (x * 255 / (w - 1).max(1)) as u32;
    let g = (y * 255 / (h - 1).max(1)) as u32;
    r << 16 | g << 8 | 0x80
}

fn main() {
    let mut buf = [0u8; ARGS_MAX];
    let args = core::str::from_utf8(task_args(&mut buf)).unwrap_or("");
    let mut words = args.split_whitespace();
    let mut num = || words.next().and_then(|s| s.parse::<i64>().ok());
    let (Some(w @ 2..=4096), Some(h @ 2..=4096), Some(x), Some(y)) = (num(), num(), num(), num()) else {
        return println!("usage: demo <w> <h> <x> <y> [frames]");
    };
    let frames = num().unwrap_or(0).max(0) as u64;
    let (w, h) = (w as usize, h as usize);
    let disp = handle("arg1");
    // My endpoint, where the display server says a frame is on screen.
    let ep = ep_create(proto::protocol_index("ping").unwrap_or(0));
    let to = if is_err(ep) { ep } else { handle_mint(ep, R_SEND | R_GRANT, 0) };
    let mem = mem_create(((w * h * 4) as u64).div_ceil(4096));
    let va = if is_err(mem) { mem } else { mem_map(mem) };
    if is_err(to) || is_err(va) {
        return println!("demo: {}", err_name(if is_err(to) { to } else { va }));
    }
    let px = unsafe { core::slice::from_raw_parts_mut(va as *mut u32, w * h) };
    for yy in 0..h {
        for xx in 0..w {
            px[yy * w + xx] = pattern(xx, yy, w, h);
        }
    }
    let id = match display::create(disp, mem, to, w as u32, h as u32, x as i32, y as i32) {
        Ok(id) => id,
        Err(e) => return println!("demo: create: {}", e),
    };
    println!("demo: surface {}, {}x{} at {},{}", id, w, h, x, y);
    let mut m = Message::new(0);
    // The first frame (the whole surface) goes out by itself.
    let wait_frame = |m: &mut Message| loop {
        if recv(ep, m) == 0 && m.badge == IRQ_BADGE | NOTIFY_IRQ && m.args[0] & display::FRAME_BIT != 0 {
            return;
        }
    };
    wait_frame(&mut m);
    if frames == 0 {
        loop {
            recv(ep, &mut m);
        }
    }
    let start = now_ns();
    let mut bar = 0usize;
    for f in 1..=frames {
        let old = bar;
        bar = (f as usize * STEP) % (w - BAR).max(1);
        for yy in 0..h {
            for xx in old..old + BAR {
                px[yy * w + xx] = pattern(xx, yy, w, h);
            }
            for xx in bar..bar + BAR {
                px[yy * w + xx] = 0xFFFFFF;
            }
        }
        let (x0, x1) = (old.min(bar), (old.max(bar) + BAR).min(w));
        if let Err(e) = display::damage(disp, id, x0 as u32, 0, (x1 - x0) as u32, h as u32) {
            return println!("demo: damage: {}", e);
        }
        wait_frame(&mut m);
    }
    let ms = (now_ns() - start) / 1_000_000;
    println!("demo: {} frames in {} ms", frames, ms);
    let _ = display::destroy(disp, id);
}
