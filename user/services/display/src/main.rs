//! The display server, the compositor to be: it takes the screen from the
//! console when asked (`proto::display::ON`), draws a background and a
//! pointer that follows the input server's events, and gives the screen
//! back (`OFF`, or F12).
//!
//! One endpoint, one wait: calls (glaze's ON, OFF, INFO), the input
//! server's notifications (events are waiting: READ them) and the endpoint's
//! own 60 Hz timer, on whose ticks the pointer is redrawn if it moved.
//! The scene is composed into a back buffer in memory and copied to the
//! framebuffer only where it changed: reading the framebuffer back is very
//! slow on real hardware (video memory across PCIe).
//!
//! When it starts (a restart too) it tells the console to take the screen
//! back, so a display server that died never leaves the screen to nobody.
#![no_std]
#![no_main]

use ulib::proto::{console, display::*, input};
use ulib::*;

ulib::entry!(main);

/// The background: a vertical gradient between these (0xRRGGBB).
const TOP: u32 = 0x1F3A5C;
const BOTTOM: u32 = 0x0B1422;
/// Frame ticks: 60 a second.
const FRAME_US: u64 = 16_667;
/// The key that gives the screen back (HID usage of F12).
const KEY_F12: u16 = 0x45;
/// The badge input notifications come with.
const BADGE_INPUT: u64 = 1;

/// The pointer: `#` black (outline), `.` white, ` ` clear; its hot spot is
/// the top left corner.
const ARROW: [&[u8]; 17] = [
    b"#",
    b"##",
    b"#.#",
    b"#..#",
    b"#...#",
    b"#....#",
    b"#.....#",
    b"#......#",
    b"#.......#",
    b"#........#",
    b"#.....#####",
    b"#..#..#",
    b"#.# #..#",
    b"##  #..#",
    b"#    #..#",
    b"     #..#",
    b"      ##",
];
const ARROW_W: usize = 11;
const ARROW_H: usize = ARROW.len();

/// The background's colour on row `y` of `h` (0xRRGGBB).
fn background(y: usize, h: usize) -> u32 {
    let mix = |shift: u32| {
        let (a, b) = ((TOP >> shift & 0xFF) as i64, (BOTTOM >> shift & 0xFF) as i64);
        (a + (b - a) * y as i64 / (h.max(2) - 1) as i64) as u32
    };
    mix(16) << 16 | mix(8) << 8 | mix(0)
}

struct Screen {
    fb: *mut u32,
    /// The composed scene without the pointer (same layout, `w` a row).
    back: *mut u32,
    w: usize,
    h: usize,
    stride: usize,
    bgr: bool,
}

impl Screen {
    fn pixel(&self, rgb: u32) -> u32 {
        if self.bgr { rgb } else { (rgb & 0xFF) << 16 | (rgb & 0xFF00) | rgb >> 16 & 0xFF }
    }

    fn compose(&mut self) {
        for y in 0..self.h {
            let p = self.pixel(background(y, self.h));
            let row = unsafe { core::slice::from_raw_parts_mut(self.back.add(y * self.w), self.w) };
            row.fill(p);
        }
    }

    /// Copy the scene to the framebuffer: rows `y0..y1`, columns `x0..x1`.
    fn show(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        let (x1, y1) = (x1.min(self.w), y1.min(self.h));
        if x0 >= x1 {
            return;
        }
        for y in y0..y1 {
            unsafe {
                core::ptr::copy_nonoverlapping(self.back.add(y * self.w + x0), self.fb.add(y * self.stride + x0), x1 - x0);
            }
        }
    }

    fn draw_pointer(&mut self, (px, py): (usize, usize)) {
        let (black, white) = (self.pixel(0), self.pixel(0xFFFFFF));
        for (dy, row) in ARROW.iter().enumerate() {
            for (dx, &c) in row.iter().enumerate() {
                let (x, y) = (px + dx, py + dy);
                if x >= self.w || y >= self.h || c == b' ' {
                    continue;
                }
                let v = if c == b'#' { black } else { white };
                unsafe { self.fb.add(y * self.stride + x).write_volatile(v) };
            }
        }
    }
}

struct Display {
    screen: Option<Screen>,
    on: bool,
    pointer: (usize, usize),
    /// Where the pointer is drawn now, while on.
    drawn: Option<(usize, usize)>,
    frames: u64,
    events: u64,
    ticks: u64,
    idle_ticks: u64,
}

impl Display {
    fn turn_on(&mut self) -> u64 {
        let Some(s) = self.screen.as_mut() else { return E_INVAL };
        if self.on {
            return 0;
        }
        if let Err(e) = console::screen(handle("console"), true) {
            return e.code;
        }
        self.on = true;
        s.compose();
        s.show(0, 0, s.w, s.h);
        s.draw_pointer(self.pointer);
        self.drawn = Some(self.pointer);
        self.frames += 1;
        // Input, woken by notifications on this endpoint; a frame tick.
        let to = handle_mint(service(), R_SEND | R_GRANT, BADGE_INPUT);
        if !is_err(to) {
            if input::subscribe(handle("input"), to).is_err() {
                println!("display: no input (the input server refused)");
            }
            handle_close(to);
        }
        timer(service(), FRAME_US, FRAME_US);
        0
    }

    fn turn_off(&mut self) {
        if !self.on {
            return;
        }
        self.on = false;
        self.drawn = None;
        timer_off(service());
        let _ = input::unsubscribe(handle("input"));
        let _ = console::screen(handle("console"), false);
    }

    /// Take what the input server has for us.
    fn input(&mut self) {
        let mut evs = [input::Event { kind: 0, code: 0, value: 0, x: 0, y: 0 }; input::EVENTS_PER_MSG];
        loop {
            let Ok((n, _, left)) = input::read(handle("input"), &mut evs) else { return };
            for e in &evs[..n] {
                self.event(e);
            }
            if left == 0 || n == 0 {
                return;
            }
        }
    }

    fn event(&mut self, e: &input::Event) {
        self.events += 1;
        let Some(s) = self.screen.as_ref() else { return };
        let (w, h) = (s.w as i64, s.h as i64);
        match e.kind {
            input::ABSOLUTE => {
                let scale = |v: i32, n: i64| (v as i64 * (n - 1) / input::ABS_MAX as i64).clamp(0, n - 1) as usize;
                self.pointer = (scale(e.x, w), scale(e.y, h));
            }
            input::MOTION => {
                let (x, y) = (self.pointer.0 as i64 + e.x as i64, self.pointer.1 as i64 + e.y as i64);
                self.pointer = (x.clamp(0, w - 1) as usize, y.clamp(0, h - 1) as usize);
            }
            input::KEY if e.code == KEY_F12 && e.value == 1 => self.turn_off(),
            _ => {}
        }
    }

    /// A frame tick: redraw what changed (the pointer).
    fn frame(&mut self) {
        self.ticks += 1;
        let Some(s) = self.screen.as_mut() else { return };
        if !self.on || self.drawn == Some(self.pointer) {
            self.idle_ticks += 1;
            return;
        }
        if let Some((x, y)) = self.drawn {
            s.show(x, y, x + ARROW_W, y + ARROW_H);
        }
        s.draw_pointer(self.pointer);
        self.drawn = Some(self.pointer);
        self.frames += 1;
    }
}

fn main() {
    // A display server that died may have had the screen: the console's again.
    let _ = console::screen(handle("console"), false);
    let mut fbm = FbMapping::default();
    let screen = if map_framebuffer(&mut fbm) == 0 {
        let (w, h) = (fbm.width as usize, fbm.height as usize);
        let mem = mem_create((w * h * 4).div_ceil(4096) as u64);
        let back = if is_err(mem) { mem } else { mem_map(mem) };
        if is_err(back) {
            println!("display: no memory for a {}x{} back buffer: {}", w, h, err_name(back));
            None
        } else {
            Some(Screen { fb: fbm.vaddr as *mut u32, back: back as *mut u32, w, h, stride: fbm.stride as usize, bgr: fbm.format == 1 })
        }
    } else {
        None
    };
    match &screen {
        Some(s) => println!("display: ready, {}x{}, off (the console has the screen)", s.w, s.h),
        None => println!("display: ready, no framebuffer"),
    }
    let pointer = screen.as_ref().map_or((0, 0), |s| (s.w / 2, s.h / 2));
    let mut d = Display { screen, on: false, pointer, drawn: None, frames: 0, events: 0, ticks: 0, idle_ticks: 0 };
    let mut m = Message::new(0);
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) {
            continue;
        }
        if m.badge == IRQ_BADGE | NOTIFY_IRQ {
            d.input();
            continue;
        }
        if m.badge == IRQ_BADGE | TIMER_IRQ {
            d.frame();
            continue;
        }
        if r == 0 {
            continue; // only calls come here
        }
        let mut out = Message::new(0);
        out.label = match m.label {
            ON => d.turn_on(),
            OFF => {
                d.turn_off();
                0
            }
            INFO => {
                let (w, h) = d.screen.as_ref().map_or((0, 0), |s| (s.w as u64, s.h as u64));
                out.args = [d.on as u64, w, h, (d.pointer.0 as u64) << 32 | d.pointer.1 as u64];
                for (i, v) in [d.frames, d.events, d.ticks, d.idle_ticks].iter().enumerate() {
                    out.data[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
                }
                out.len = 32;
                0
            }
            CRASH => unsafe {
                core::ptr::read_volatile(0x10 as *const u8); // page 0 is never mapped
                0
            },
            _ => E_INVAL, // the kernel lets nothing else through
        };
        reply(r, &out);
    }
}
