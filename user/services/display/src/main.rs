//! The display server, the compositor: it takes the screen from the
//! console when asked (`proto::display::ON`), composes the background,
//! the clients' surfaces and a pointer that follows the input server's
//! events, and gives the screen back (`OFF`, or F12).
//!
//! A transparent surface (`ALPHA`) is blended over what is below it; one
//! with a margin keeps its shadow there, and the pointer goes through the
//! margin to what is below.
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
//! Input is routed to surfaces as it comes: the pointer's to the surface
//! under it (or the one a held button went down on), keys to the focused
//! one, each queued for its surface and its client notified
//! (`INPUT_BIT`). A press raises and focuses its surface; a drag (the
//! client's `GRAB`, or Alt held) moves it.
//!
//! A restarted display server that finds the console still hidden (the
//! dead one had the screen) takes it straight back and draws; otherwise
//! the console keeps it. Its clients show their surfaces again themselves:
//! surface ids carry this instance's epoch, so one from a dead instance is
//! `E_NOENT`.
#![no_std]
#![no_main]

use ulib::proto::{console, display::*, input};
use ulib::proto::display::{MAX_SURFACES, QUEUE};
use ulib::proto::input::Event;
use ulib::*;

ulib::entry!(main);

/// The desktop, behind the windows: Clay's (0xRRGGBB).
const DESKTOP: u32 = 0xE9E4DE;
/// Frame ticks: 60 a second.
const FRAME_US: u64 = 16_667;
/// The key that gives the screen back (HID usage of F12).
const KEY_F12: u16 = 0x45;
/// The badge input notifications come with.
const BADGE_INPUT: u64 = 1;
/// The Alt keys (HID usages): held, a press drags the surface under it.
const KEY_LALT: u16 = 0xE2;
const KEY_RALT: u16 = 0xE6;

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

/// `src` (premultiplied 0xAARRGGBB) over `dst` (0x00RRGGBB): each channel
/// `s + d * (255 - a) / 255`, rounded (as gfx's canvas blends).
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
    /// Its pixels have alpha (`ALPHA`), and the band around the window
    /// the pointer goes through.
    alpha: bool,
    margin: i64,
    /// Damage of its waiting to go out, and damage that went out on this
    /// tick (the client is told once the frame is drawn).
    damaged: bool,
    shown: bool,
    /// Its events not read yet: `queued` of them from `head`, oldest
    /// first; `dropped` since the last READ; `woken`: it has new ones its
    /// client hasn't been told of.
    queue: [Event; QUEUE],
    head: usize,
    queued: usize,
    dropped: u64,
    woken: bool,
}

impl Surface {
    fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, self.h)
    }

    /// Whether the pointer at (x, y) is on the window (not its margin).
    fn contains(&self, (x, y): (usize, usize)) -> bool {
        let (x, y, m) = (x as i64, y as i64, self.margin);
        x >= self.x + m && x < self.x + self.w - m && y >= self.y + m && y < self.y + self.h - m
    }

    /// Queue `e`, with the pointer at `p` (screen) made the surface's own.
    fn push(&mut self, mut e: Event, p: (usize, usize)) {
        if e.kind != input::KEY && e.kind != FOCUS && e.kind != LEAVE && e.kind != PLACED {
            (e.x, e.y) = ((p.0 as i64 - self.x) as i32, (p.1 as i64 - self.y) as i32);
        }
        self.woken = true;
        // The pointer's position: only the latest matters.
        if e.kind == POINTER && self.queued > 0 {
            let last = (self.head + self.queued - 1) % QUEUE;
            if self.queue[last].kind == POINTER {
                self.queue[last] = e;
                return;
            }
        }
        if self.queued == QUEUE {
            self.head = (self.head + 1) % QUEUE;
            self.queued -= 1;
            self.dropped += 1;
        }
        self.queue[(self.head + self.queued) % QUEUE] = e;
        self.queued += 1;
    }
}

const fn ev(kind: u16, code: u16, value: i32) -> Event {
    Event { kind, code, value, x: 0, y: 0 }
}

struct Screen {
    fb: *mut u32,
    /// The composed scene without the pointer (0x00RRGGBB, `w` a row).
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
            let row = unsafe { core::slice::from_raw_parts_mut(self.back.add(y as usize * self.w), self.w) };
            row[r.x0 as usize..r.x1 as usize].fill(DESKTOP);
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
                    unsafe {
                        let p = src.add(i).read_volatile();
                        let v = if s.alpha { over(p, dst.add(i).read()) } else { p & 0xFF_FFFF };
                        dst.add(i).write(v);
                    }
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
            let (src, dst, n) = unsafe { (self.back.add(y * self.w + r.x0 as usize), self.fb.add(y * self.stride + r.x0 as usize), (r.x1 - r.x0) as usize) };
            if self.bgr {
                unsafe { core::ptr::copy_nonoverlapping(src, dst, n) };
            } else {
                for i in 0..n {
                    unsafe { dst.add(i).write(self.pixel(src.add(i).read())) };
                }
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
    /// Surface ids (0: none): the focused one, the one the pointer was
    /// last over, the one the buttons went down on (it has the pointer
    /// until they are all up), and one being dragged, with the pointer's
    /// offset from its corner.
    focus: u64,
    hover: u64,
    pressed: u64,
    drag: Option<(u64, i64, i64)>,
    /// Buttons down (bit n-1 for button n), and whether an Alt key is.
    buttons: u32,
    alt: u32,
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
        (self.hover, self.pressed, self.drag, self.buttons, self.alt) = (0, 0, None, 0, 0);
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

    /// Tell the clients of surfaces with new events (after each message:
    /// input, a press, a surface's coming and going all queue them).
    fn wake(&mut self) {
        let mut i = 0;
        while i < MAX_SURFACES {
            if let Some(s) = self.surfaces[i].as_mut().filter(|s| s.woken) {
                s.woken = false;
                if notify(s.to, INPUT_BIT) == E_DEAD {
                    // Gone: what that changed may wake ones already passed.
                    self.remove(i);
                    i = 0;
                    continue;
                }
            }
            i += 1;
        }
    }

    /// The index of surface `id`.
    fn index(&self, id: u64) -> Option<usize> {
        if id == 0 {
            return None;
        }
        self.surfaces.iter().position(|s| s.as_ref().is_some_and(|s| s.id == id))
    }

    /// Queue `e` for surface `id`, if it is there.
    fn send(&mut self, id: u64, e: Event) {
        let p = self.pointer;
        if let Some(i) = self.index(id) {
            self.surfaces[i].as_mut().unwrap().push(e, p);
        }
    }

    /// The topmost surface under the pointer.
    fn under_pointer(&self) -> u64 {
        self.surfaces.iter().flatten().rev().find(|s| s.contains(self.pointer)).map_or(0, |s| s.id)
    }

    /// Give surface `id` (0: none) the keyboard.
    fn set_focus(&mut self, id: u64) {
        if self.focus != id {
            self.send(self.focus, ev(FOCUS, 0, 0));
            self.focus = id;
            self.send(id, ev(FOCUS, 0, 1));
        }
    }

    /// Put surface `id` on top of the others.
    fn raise(&mut self, id: u64) {
        let Some(i) = self.index(id) else { return };
        let top = self.surfaces.iter().rposition(|s| s.is_some()).unwrap();
        if i == top {
            return;
        }
        let s = self.surfaces[i].take();
        for j in i..top {
            self.surfaces[j] = self.surfaces[j + 1].take();
        }
        self.dirty = self.dirty.union(s.as_ref().unwrap().rect());
        self.surfaces[top] = s;
    }

    /// The pointer moved: drag, or tell the surface it is over now (and
    /// the one it left).
    fn pointer_moved(&mut self) {
        if let Some((id, ox, oy)) = self.drag {
            if let Some(i) = self.index(id) {
                let s = self.surfaces[i].as_mut().unwrap();
                let old = s.rect();
                (s.x, s.y) = (self.pointer.0 as i64 - ox, self.pointer.1 as i64 - oy);
                self.dirty = self.dirty.union(old).union(s.rect());
            }
            return;
        }
        let over = if self.pressed != 0 { self.pressed } else { self.under_pointer() };
        if over != self.hover {
            self.send(self.hover, ev(LEAVE, 0, 0));
            self.hover = over;
        }
        self.send(over, ev(POINTER, 0, 0));
    }

    fn button(&mut self, code: u16, down: bool) {
        let bit = 1u32.checked_shl(code as u32 - 1).unwrap_or(0);
        if down {
            if self.buttons == 0 {
                let id = self.under_pointer();
                self.raise(id);
                if id != 0 {
                    self.set_focus(id);
                }
                if code == 1 && self.alt != 0 && id != 0 {
                    self.start_drag(id);
                } else {
                    self.pressed = id;
                }
            }
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
        if let Some((id, _, _)) = self.drag {
            if code == 1 && !down {
                self.drag = None;
                if let Some(i) = self.index(id) {
                    let s = self.surfaces[i].as_mut().unwrap();
                    let (x, y) = (s.x as i32, s.y as i32);
                    s.push(Event { kind: PLACED, code: 0, value: 0, x, y }, (0, 0));
                }
                self.pointer_moved();
            }
            return;
        }
        self.send(self.pressed, Event { kind: input::BUTTON, code, value: down as i32, x: 0, y: 0 });
        if self.buttons == 0 && self.pressed != 0 {
            self.pressed = 0;
            self.pointer_moved();
        }
    }

    fn start_drag(&mut self, id: u64) {
        let Some(i) = self.index(id) else { return };
        let s = self.surfaces[i].as_ref().unwrap();
        self.drag = Some((id, self.pointer.0 as i64 - s.x, self.pointer.1 as i64 - s.y));
        self.pressed = 0;
        if self.hover != 0 {
            self.send(self.hover, ev(LEAVE, 0, 0));
            self.hover = 0;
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
                self.pointer_moved();
            }
            input::MOTION => {
                let (x, y) = (self.pointer.0 as i64 + e.x as i64, self.pointer.1 as i64 + e.y as i64);
                self.pointer = (x.clamp(0, w - 1) as usize, y.clamp(0, h - 1) as usize);
                self.pointer_moved();
            }
            input::KEY if e.code == KEY_F12 && e.value == 1 => self.turn_off(),
            input::KEY => {
                if e.code == KEY_LALT || e.code == KEY_RALT {
                    let bit = if e.code == KEY_LALT { 1 } else { 2 };
                    self.alt = if e.value != 0 { self.alt | bit } else { self.alt & !bit };
                }
                self.send(self.focus, *e);
            }
            input::BUTTON if (1..=32).contains(&e.code) => self.button(e.code, e.value != 0),
            input::WHEEL if self.drag.is_none() => {
                let to = if self.pressed != 0 { self.pressed } else { self.under_pointer() };
                self.send(to, *e);
            }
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
        if self.hover == s.id {
            self.hover = 0;
        }
        if self.pressed == s.id {
            self.pressed = 0;
        }
        if self.drag.is_some_and(|d| d.0 == s.id) {
            self.drag = None;
        }
        // The keyboard goes to the surface on top.
        if self.focus == s.id {
            self.focus = 0;
            let top = self.surfaces.iter().flatten().last().map_or(0, |t| t.id);
            self.set_focus(top);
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
            None => Err(E_NOENT),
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
        // The style, if the client gave one: flags, then the margin.
        let b = m.bytes();
        let word = |i: usize| b.get(i..i + 4).map_or(0, |v| u32::from_le_bytes(v.try_into().unwrap()));
        let (flags, margin) = (word(0), word(4) as i64);
        if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) || mem == 0 || to == 0 || flags & !ALPHA != 0 || 2 * margin >= w.min(h) {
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
        let s = Surface {
            id: self.next_id,
            badge: m.badge,
            mem,
            pixels: va as *const u32,
            w,
            h,
            x,
            y,
            to,
            alpha: flags & ALPHA != 0,
            margin,
            damaged: true,
            shown: false,
            queue: [ev(0, 0, 0); QUEUE],
            head: 0,
            queued: 0,
            dropped: 0,
            woken: false,
        };
        self.dirty = self.dirty.union(s.rect());
        self.surfaces[slot] = Some(s);
        // A new surface has the keyboard.
        self.set_focus(self.next_id);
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

    fn read(&mut self, m: &Message, out: &mut Message) -> u64 {
        let i = match self.find(m.args[0], m.badge) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let s = self.surfaces[i].as_mut().unwrap();
        let n = s.queued.min(input::EVENTS_PER_MSG);
        for k in 0..n {
            s.queue[(s.head + k) % QUEUE].put(&mut out.data[k * input::EVENT_SIZE..]);
        }
        (s.head, s.queued) = ((s.head + n) % QUEUE, s.queued - n);
        out.args = [n as u64, core::mem::take(&mut s.dropped), s.queued as u64, 0];
        out.len = (n * input::EVENT_SIZE) as u64;
        0
    }

    fn grab(&mut self, m: &Message) -> u64 {
        let i = match self.find(m.args[0], m.badge) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let id = self.surfaces[i].as_ref().unwrap().id;
        if self.buttons & 1 == 0 || self.pressed != id {
            return E_INVAL;
        }
        self.start_drag(id);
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
    // A display server that died may have had the screen: then it is ours.
    let had = console::screen_taken(handle("console")).unwrap_or(false);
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
        Some(s) if had => println!("display: ready, {}x{}, on (the screen was still ours)", s.w, s.h),
        Some(s) => println!("display: ready, {}x{}, off (the console has the screen)", s.w, s.h),
        None => println!("display: ready, no framebuffer"),
    }
    let pointer = screen.as_ref().map_or((0, 0), |s| (s.w / 2, s.h / 2));
    // Surface ids start at this instance's epoch, so a dead instance's are
    // never taken for ours.
    let mut hi = HandleInfo::default();
    handle_info(service(), &mut hi);
    let mut d = Display {
        screen,
        on: false,
        pointer,
        drawn: None,
        surfaces: [const { None }; MAX_SURFACES],
        next_id: hi.epoch << 32,
        dirty: NONE,
        frames: 0,
        events: 0,
        ticks: 0,
        idle_ticks: 0,
        composed: 0,
        focus: 0,
        hover: 0,
        pressed: 0,
        drag: None,
        buttons: 0,
        alt: 0,
    };
    // The endpoint's timer outlives a dead instance: ours starts with ON.
    timer_off(service());
    if had && d.turn_on() != 0 {
        let _ = console::screen(handle("console"), false);
    }
    let mut m = Message::new(0);
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) {
            continue;
        }
        if m.badge == IRQ_BADGE | NOTIFY_IRQ {
            d.input();
            d.wake();
            continue;
        }
        if m.badge == IRQ_BADGE | TIMER_IRQ {
            d.take_damage();
            d.frame();
            d.wake();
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
                for (i, v) in [d.frames, d.events, d.ticks, d.idle_ticks, n, d.composed, d.focus].iter().enumerate() {
                    out.data[i * 8..i * 8 + 8].copy_from_slice(&v.to_le_bytes());
                }
                out.len = 56;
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
            READ => d.read(&m, &mut out),
            GRAB => d.grab(&m),
            _ => E_INVAL, // the kernel lets nothing else through
        };
        reply(r, &out);
        d.wake();
    }
}
