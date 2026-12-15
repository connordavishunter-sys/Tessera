//! The display server, the compositor: it takes the screen from the
//! console when asked (`proto::display::ON`), composes the background,
//! the clients' surfaces and a pointer that follows the input server's
//! events, and gives the screen back (`OFF`, or F12).
//!
//! One endpoint, one wait: calls (glaze's ON, OFF, INFO; clients' CREATE,
//! DAMAGE, MOVE, DESTROY), the input server's notifications (events are
//! waiting: READ them) and the endpoint's own 60 Hz timer. Nothing is
//! drawn between ticks: damage and pointer motion are gathered, and each
//! tick composes what changed into a back buffer in memory (background,
//! then the surfaces bottom to top), copies that to the framebuffer, and
//! draws the pointer over it. Reading the framebuffer back is very slow on
//! real hardware (video memory across PCIe), so it is only ever written.
//! Then each client whose damage went out is notified (`FRAME_BIT`).
//!
//! When it starts (a restart too) it tells the console to take the screen
//! back, so a display server that died never leaves the screen to nobody.
#![no_std]
#![no_main]

use ulib::proto::{console, display::*, input};
use ulib::proto::display::MAX_SURFACES;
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

/// A rectangle on the screen, `x0..x1` by `y0..y1`.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Rect {
    x0: i64,
    y0: i64,
    x1: i64,
    y1: i64,
}

impl Rect {
    fn new(x: i64, y: i64, w: i64, h: i64) -> Rect {
        Rect { x0: x, y0: y, x1: x + w, y1: y + h }
    }
    fn is_empty(&self) -> bool {
        self.x0 >= self.x1 || self.y0 >= self.y1
    }
    fn union(self, o: Rect) -> Rect {
        if self.is_empty() {
            return o;
        }
        if o.is_empty() {
            return self;
        }
        Rect { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }
    fn intersect(self, o: Rect) -> Rect {
        Rect { x0: self.x0.max(o.x0), y0: self.y0.max(o.y0), x1: self.x1.min(o.x1), y1: self.y1.min(o.y1) }
    }
}

/// A client's surface.
struct Surface {
    id: u64,
    /// The badge that made it: only it may change it.
    badge: u64,
    mem: u64,
    pixels: *const u32,
    w: i64,
    h: i64,
    x: i64,
    y: i64,
    /// Our client handle to its client's endpoint.
    to: u64,
    /// Damage of its waiting to go out, and damage that went out on this
    /// tick (the client is told once the frame is drawn).
    damaged: bool,
    shown: bool,
}

impl Surface {
    fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, self.h)
    }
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
        if self.bgr { rgb & 0xFFFFFF } else { (rgb & 0xFF) << 16 | (rgb & 0xFF00) | rgb >> 16 & 0xFF }
    }

    fn all(&self) -> Rect {
        Rect::new(0, 0, self.w as i64, self.h as i64)
    }

    /// Compose `r` into the back buffer: the background, then each surface
    /// (bottom to top) where it covers `r`.
    fn compose(&mut self, r: Rect, surfaces: &[Option<Surface>]) {
        let r = r.intersect(self.all());
        if r.is_empty() {
            return;
        }
        for y in r.y0..r.y1 {
            let p = self.pixel(background(y as usize, self.h));
            let row = unsafe { core::slice::from_raw_parts_mut(self.back.add(y as usize * self.w), self.w) };
            row[r.x0 as usize..r.x1 as usize].fill(p);
        }
        for s in surfaces.iter().flatten() {
            let c = r.intersect(s.rect());
            if c.is_empty() {
                continue;
            }
            for y in c.y0..c.y1 {
                let src = unsafe { s.pixels.add(((y - s.y) * s.w + (c.x0 - s.x)) as usize) };
                let dst = unsafe { self.back.add(y as usize * self.w + c.x0 as usize) };
                for i in 0..(c.x1 - c.x0) as usize {
                    unsafe { dst.add(i).write(self.pixel(src.add(i).read_volatile())) };
                }
            }
        }
    }

    /// Copy the scene to the framebuffer where `r` is.
    fn show(&mut self, r: Rect) {
        let r = r.intersect(self.all());
        if r.is_empty() {
            return;
        }
        for y in r.y0 as usize..r.y1 as usize {
            unsafe {
                core::ptr::copy_nonoverlapping(
                    self.back.add(y * self.w + r.x0 as usize),
                    self.fb.add(y * self.stride + r.x0 as usize),
                    (r.x1 - r.x0) as usize,
                );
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

fn pointer_rect((x, y): (usize, usize)) -> Rect {
    Rect::new(x as i64, y as i64, ARROW_W as i64, ARROW_H as i64)
}

struct Display {
    screen: Option<Screen>,
    on: bool,
    pointer: (usize, usize),
    /// Where the pointer is drawn now, while on.
    drawn: Option<(usize, usize)>,
    /// The surfaces, bottom to top.
    surfaces: [Option<Surface>; MAX_SURFACES],
    next_id: u64,
    /// What must be composed again on the next tick (screen coordinates).
    dirty: Rect,
    frames: u64,
    events: u64,
    ticks: u64,
    idle_ticks: u64,
    composed: u64,
}

const NONE: Rect = Rect { x0: 0, y0: 0, x1: 0, y1: 0 };

impl Display {
    fn turn_on(&mut self) -> u64 {
        let Some(s) = self.screen.as_ref() else { return E_INVAL };
        if self.on {
            return 0;
        }
        if let Err(e) = console::screen(handle("console"), true) {
            return e.code;
        }
        self.on = true;
        self.dirty = s.all();
        self.drawn = None;
        // Input, woken by notifications on this endpoint; a frame tick.
        let to = handle_mint(service(), R_SEND | R_GRANT, BADGE_INPUT);
        if !is_err(to) {
            if input::subscribe(handle("input"), to).is_err() {
                println!("display: no input (the input server refused)");
            }
            handle_close(to);
        }
        timer(service(), FRAME_US, FRAME_US);
        self.frame();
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
        // Clients waiting to hear their damage went out: it won't, for now.
        for s in self.surfaces.iter_mut().flatten() {
            if s.damaged {
                s.damaged = false;
                notify(s.to, FRAME_BIT);
            }
        }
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

    /// A frame tick: compose and show what changed, put the pointer back
    /// on top, and tell clients their damage is on screen.
    fn frame(&mut self) {
        self.ticks += 1;
        if self.ticks % 60 == 0 {
            self.reap();
        }
        if !self.on || self.screen.is_none() {
            self.idle_ticks += 1;
            return;
        }
        let dirty = core::mem::replace(&mut self.dirty, NONE);
        let moved = self.drawn != Some(self.pointer);
        if dirty.is_empty() && !moved {
            self.idle_ticks += 1;
            return;
        }
        let s = self.screen.as_mut().unwrap();
        if !dirty.is_empty() {
            s.compose(dirty, &self.surfaces);
            self.composed += 1;
        }
        // Where the pointer was comes back from the scene, then the scene
        // where it changed, then the pointer on top.
        let mut show = dirty;
        if let Some(p) = self.drawn {
            if moved || !dirty.intersect(pointer_rect(p)).is_empty() {
                show = show.union(pointer_rect(p));
            }
        }
        s.show(show);
        if self.drawn.is_none() || moved || !show.intersect(pointer_rect(self.pointer)).is_empty() {
            s.draw_pointer(self.pointer);
        }
        self.drawn = Some(self.pointer);
        self.frames += 1;
        for i in 0..MAX_SURFACES {
            let Some(sf) = self.surfaces[i].as_mut() else { continue };
            if sf.shown {
                sf.shown = false;
                if notify(sf.to, FRAME_BIT) == E_DEAD {
                    self.remove(i);
                }
            }
        }
    }

    /// Mark surfaces whose damage is in this frame (`frame` tells them).
    fn take_damage(&mut self) {
        for s in self.surfaces.iter_mut().flatten() {
            if s.damaged {
                s.damaged = false;
                s.shown = true;
            }
        }
    }

    /// Take away surface `i`, keeping the rest bottom to top with no gaps.
    fn remove(&mut self, i: usize) {
        let Some(s) = self.surfaces[i].take() else { return };
        self.dirty = self.dirty.union(s.rect());
        mem_unmap(s.pixels as u64);
        handle_close(s.mem);
        handle_close(s.to);
        for j in i..MAX_SURFACES - 1 {
            self.surfaces[j] = self.surfaces[j + 1].take();
        }
    }

    /// Take away the surfaces of clients that have died.
    fn reap(&mut self) {
        let mut i = 0;
        while i < MAX_SURFACES {
            let dead = self.surfaces[i].as_ref().is_some_and(|s| {
                let mut hi = HandleInfo::default();
                handle_info(s.to, &mut hi) != 0 || hi.dead != 0
            });
            if dead {
                self.remove(i);
            } else {
                i += 1;
            }
        }
    }

    fn find(&self, id: u64, badge: u64) -> Result<usize, u64> {
        match self.surfaces.iter().position(|s| s.as_ref().is_some_and(|s| s.id == id)) {
            None => Err(E_INVAL),
            Some(i) if self.surfaces[i].as_ref().unwrap().badge != badge => Err(E_PERM),
            Some(i) => Ok(i),
        }
    }

    fn create(&mut self, m: &Message, out: &mut Message) -> u64 {
        let (mem, to) = (m.handles[0] as u64, m.handles[1] as u64);
        let r = self.create_with(m, mem, to);
        match r {
            Ok(id) => {
                out.args[0] = id;
                0
            }
            Err(e) => {
                for h in [mem, to] {
                    if h != 0 {
                        handle_close(h);
                    }
                }
                e
            }
        }
    }

    fn create_with(&mut self, m: &Message, mem: u64, to: u64) -> Result<u64, u64> {
        let (w, h) = (m.args[0] as i64, m.args[1] as i64);
        let (x, y) = (m.args[2] as u32 as i32 as i64, m.args[3] as u32 as i32 as i64);
        if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) || mem == 0 || to == 0 {
            return Err(E_INVAL);
        }
        let mut hi = HandleInfo::default();
        if handle_info(to, &mut hi) != 0 || hi.rights & R_SEND == 0 {
            return Err(E_INVAL);
        }
        let Some(slot) = self.surfaces.iter().position(|s| s.is_none()) else { return Err(E_FULL) };
        // Just the pages the pixels take: an object too small fails here.
        let va = mem_map_part(mem, 0, ((w * h * 4) as u64).div_ceil(4096));
        if is_err(va) {
            return Err(va);
        }
        self.next_id += 1;
        let s = Surface { id: self.next_id, badge: m.badge, mem, pixels: va as *const u32, w, h, x, y, to, damaged: true, shown: false };
        self.dirty = self.dirty.union(s.rect());
        self.surfaces[slot] = Some(s);
        Ok(self.next_id)
    }

    fn damage(&mut self, m: &Message) -> u64 {
        let i = match self.find(m.args[0], m.badge) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let s = self.surfaces[i].as_mut().unwrap();
        let (dx, dy) = ((m.args[1] >> 32) as i64, (m.args[1] & 0xFFFF_FFFF) as i64);
        let (dw, dh) = ((m.args[2] >> 32) as i64, (m.args[2] & 0xFFFF_FFFF) as i64);
        let r = if dw == 0 { s.rect() } else { Rect::new(s.x + dx, s.y + dy, dw, dh).intersect(s.rect()) };
        s.damaged = true;
        self.dirty = self.dirty.union(r);
        if !self.on {
            // Nothing is drawn while off: don't keep the client waiting.
            s.damaged = false;
            notify(s.to, FRAME_BIT);
        }
        0
    }

    fn move_to(&mut self, m: &Message) -> u64 {
        let i = match self.find(m.args[0], m.badge) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let s = self.surfaces[i].as_mut().unwrap();
        let old = s.rect();
        (s.x, s.y) = (m.args[1] as u32 as i32 as i64, m.args[2] as u32 as i32 as i64);
        self.dirty = self.dirty.union(old).union(s.rect());
        0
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
    let mut d = Display {
        screen,
        on: false,
        pointer,
        drawn: None,
        surfaces: [const { None }; MAX_SURFACES],
        next_id: 0,
        dirty: NONE,
        frames: 0,
        events: 0,
        ticks: 0,
        idle_ticks: 0,
        composed: 0,
    };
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
            d.take_damage();
            d.frame();
            continue;
        }
        if r == 0 {
            continue; // only calls come here
        }
        let mut out = Message::new(0);
        out.label = match m.label {
            ON => {
                d.take_damage();
                d.turn_on()
            }
            OFF => {
                d.turn_off();
                0
            }
            INFO => {
                d.reap();
                let (w, h) = d.screen.as_ref().map_or((0, 0), |s| (s.w as u64, s.h as u64));
                out.args = [d.on as u64, w, h, (d.pointer.0 as u64) << 32 | d.pointer.1 as u64];
                let n = d.surfaces.iter().flatten().count() as u64;
                for (i, v) in [d.frames, d.events, d.ticks, d.idle_ticks, n, d.composed].iter().enumerate() {
                    out.data[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
                }
                out.len = 48;
                0
            }
            CRASH => unsafe {
                core::ptr::read_volatile(0x10 as *const u8); // page 0 is never mapped
                0
            },
            CREATE => d.create(&m, &mut out),
            DAMAGE => d.damage(&m),
            DESTROY => match d.find(m.args[0], m.badge) {
                Ok(i) => {
                    d.remove(i);
                    0
                }
                Err(e) => e,
            },
            MOVE => d.move_to(&m),
            _ => E_INVAL, // the kernel lets nothing else through
        };
        reply(r, &out);
    }
}
