//! demo: a client of the display server. It draws into a memory object
//! of its own and shows it as a surface, through the display handle its
//! spawner passed (`arg1`):
//!
//! - `demo <w> <h> <x> <y>`: a still picture (red rising left to right,
//!   green top to bottom, blue 0x80, under a title bar, blue while it has
//!   the keyboard and grey while not) until killed. It says what input it
//!   gets (`demo 1: key 0x04 down`), but not the pointer's moves; a press
//!   on the title bar asks the display server to drag it (`GRAB`);
//! - `demo <w> <h> <x> <y> <frames>`: the same with a white bar sweeping
//!   across, a step each frame: it redraws and damages only the columns
//!   the bar left and entered, then waits for the display server to say
//!   that frame is on screen before drawing the next. Then it says how
//!   long the frames took, takes the surface away and ends.
//!
//! When the display server is restarted, it shows its surface again where
//! it last was (`display::Window` does that), and says so (`demo 1: shown
//! again as 4294967298, at 100,80`).
#![no_std]
#![no_main]

use ulib::proto::{display, input};
use ulib::*;

ulib::entry!(main);

const BAR: usize = 8;
const STEP: usize = 6;

/// The title bar: its height, and its colour with the keyboard and
/// without.
const TITLE: usize = 16;
const TITLE_FOCUSED: u32 = 0x3A6EA5;
const TITLE_UNFOCUSED: u32 = 0x5A5A5A;

/// The picture's pixel at (x, y) of a w x h surface (0x00RRGGBB).
fn pattern(x: usize, y: usize, w: usize, h: usize, focused: bool) -> u32 {
    if y < TITLE {
        return if focused { TITLE_FOCUSED } else { TITLE_UNFOCUSED };
    }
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
    let disp = app_handle("display", 1);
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
            px[yy * w + xx] = pattern(xx, yy, w, h, false);
        }
    }
    let mut win = match display::Window::new(disp, mem, to, w as u32, h as u32, x as i32, y as i32) {
        Ok(win) => win,
        Err(e) => return println!("demo: create: {}", e),
    };
    let _ = win.set_title("Demo"); // for the taskbar
    println!("demo: surface {}, {}x{} at {},{}", win.id, w, h, x, y);
    // Once a second: is it the same display server?
    timer(ep, 1_000_000, 1_000_000);
    let mut d = Demo { shown: win.id, win, px, w, h, ep, m: Message::new(0) };
    // The first frame (the whole surface) goes out by itself.
    d.wait(display::FRAME_BIT);
    if frames == 0 {
        // The keyboard may have come with the first frame: read before waiting.
        let mut evs = [input::Event::default(); input::EVENTS_PER_MSG];
        loop {
            loop {
                let r = d.win.read(&mut evs);
                d.note();
                let Ok((n, _, left)) = r else { break };
                for e in &evs[..n] {
                    d.event(e);
                }
                if left == 0 {
                    break;
                }
            }
            d.wait(display::INPUT_BIT);
        }
    }
    let start = now_ns();
    let mut bar = 0usize;
    for f in 1..=frames {
        let old = bar;
        bar = (f as usize * STEP) % (w - BAR).max(1);
        for yy in 0..h {
            for xx in old..old + BAR {
                d.px[yy * w + xx] = pattern(xx, yy, w, h, false);
            }
            for xx in bar..bar + BAR {
                d.px[yy * w + xx] = 0xFFFFFF;
            }
        }
        let (x0, x1) = (old.min(bar), (old.max(bar) + BAR).min(w));
        let r = d.win.damage(x0 as u32, 0, (x1 - x0) as u32, h as u32);
        d.note();
        if let Err(e) = r {
            return println!("demo: damage: {}", e);
        }
        d.wait(display::FRAME_BIT);
    }
    let ms = (now_ns() - start) / 1_000_000;
    println!("demo: {} frames in {} ms", frames, ms);
    let _ = d.win.destroy();
}

struct Demo {
    win: display::Window,
    /// The surface id last said.
    shown: u64,
    px: &'static mut [u32],
    w: usize,
    h: usize,
    ep: u64,
    m: Message,
}

impl Demo {
    /// Say so if the surface was shown again (the display server was
    /// restarted).
    fn note(&mut self) {
        if self.win.id != self.shown {
            println!("demo {}: shown again as {}, at {},{}", self.shown, self.win.id, self.win.x, self.win.y);
            self.shown = self.win.id;
        }
    }

    /// Wait for a notification with one of `bits`, checking once a second
    /// that the display server still has the surface. A surface shown
    /// again counts as anything waited for.
    fn wait(&mut self, bits: u64) {
        loop {
            if recv(self.ep, &mut self.m) != 0 {
                continue;
            }
            if self.m.badge == IRQ_BADGE | TIMER_IRQ {
                let again = self.win.check();
                self.note();
                if matches!(again, Ok(true)) {
                    return;
                }
            } else if self.m.badge == IRQ_BADGE | NOTIFY_IRQ && self.m.args[0] & bits != 0 {
                return;
            }
        }
    }

    /// What the surface heard: said, and acted on.
    fn event(&mut self, e: &input::Event) {
        let (id, w, h) = (self.win.id, self.w, self.h);
        let updown = |v: i32| if v != 0 { "down" } else { "up" };
        self.win.event(e);
        match e.kind {
            display::FOCUS => {
                println!("demo {}: focus {}", id, if e.value != 0 { "in" } else { "out" });
                for yy in 0..TITLE.min(h) {
                    for xx in 0..w {
                        self.px[yy * w + xx] = pattern(xx, yy, w, h, e.value != 0);
                    }
                }
                let _ = self.win.damage(0, 0, w as u32, TITLE.min(h) as u32);
                self.note();
            }
            display::PLACED => println!("demo {}: placed at {},{}", id, e.x, e.y),
            input::KEY => println!("demo {}: key {:#04x} {}", id, e.code, updown(e.value)),
            input::BUTTON => {
                println!("demo {}: button {} {} at {},{}", id, e.code, updown(e.value), e.x, e.y);
                if e.code == 1 && e.value != 0 && (0..TITLE as i32).contains(&e.y) {
                    let r = self.win.grab();
                    self.note();
                    match r {
                        Ok(()) => println!("demo {}: dragged", id),
                        Err(err) => println!("demo {}: grab: {}", id, err),
                    }
                }
            }
            input::WHEEL => println!("demo {}: wheel {:+} at {},{}", id, e.value, e.x, e.y),
            _ => {} // the pointer's moves, and leaving
        }
    }
}
