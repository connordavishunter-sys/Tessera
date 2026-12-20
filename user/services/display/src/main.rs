//! The display server, the compositor: it takes the screen from the
//! console when asked (`proto::display::ON`), composes the background,
//! the clients' surfaces and a pointer that follows the input server's
//! events, and gives the screen back (`OFF`, or F12).
//!
//! A transparent surface (`ALPHA`) is blended over what is below it; one
//! with a margin keeps its shadow there, and the pointer goes through the
//! margin to what is below, except for the band just outside a resizable
//! window (`RESIZABLE`), where the pointer turns to arrows and a drag
//! resizes it: the client is asked for the new size (`CONFIGURE`) and
//! answers with a surface that size (`ATTACH`), which is placed so the
//! edges not dragged stay put. Maximizing asks for the screen's size the
//! same way; a minimized surface is left out until it is activated.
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
//! Panels (`SET_ROLE`: the shell's taskbar) are kept above the windows and
//! never get the keyboard; one along the screen's top or bottom edge
//! takes its band out of the work area, where windows are maximized to,
//! and maximized windows are asked for the new size whenever that
//! changes. Panels hear when the windows change (`WINDOWS`), and list
//! them (`LIST`, `TITLE`). A desktop surface goes below the windows and a
//! popup above the panels; a press anywhere but on the popup's client's
//! surfaces tells the popup (`DISMISS`).
//!
//! A restarted display server that finds the console still hidden (the
//! dead one had the screen) takes it straight back and draws; otherwise
//! the console keeps it. Its clients show their surfaces again themselves:
//! surface ids carry this instance's epoch, so one from a dead instance is
//! `E_NOENT`.
#![no_std]
#![no_main]

use ulib::proto::{console, display::*, input};
use ulib::proto::display::{LIST_ENTRY, MAX_SURFACES, QUEUE, TITLE_MAX};
use ulib::proto::input::Event;
use ulib::*;

ulib::entry!(main);

/// The desktop, behind the windows: Clay's (0xRRGGBB).
const BACKGROUND: u32 = 0xE9E4DE;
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

/// The pointer's shapes: the arrow, and the resize arrows: left-right,
/// up-down, and the two diagonals (top left to bottom right, top right to
/// bottom left), drawn around the hot spot out to `RESIZE_R`.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Cursor {
    Arrow,
    Horizontal,
    Vertical,
    Down,
    Up,
}
const RESIZE_R: i64 = 11;

impl Cursor {
    /// The cursor for dragging `edges`.
    fn of(edges: u16) -> Cursor {
        let (h, v) = (edges & (LEFT | RIGHT), edges & (TOP | BOTTOM));
        match (h, v) {
            (0, 0) => Cursor::Arrow,
            (_, 0) => Cursor::Horizontal,
            (0, _) => Cursor::Vertical,
            _ if (edges & LEFT != 0) == (edges & TOP != 0) => Cursor::Down,
            _ => Cursor::Up,
        }
    }

    /// Whether (u, v) from the hot spot is inside a resize arrow (white):
    /// a shaft and a head at each end.
    fn inside(self, u: i64, v: i64) -> bool {
        let (a, b) = match self {
            Cursor::Arrow => return false,
            Cursor::Horizontal => (u, v),
            Cursor::Vertical => (v, u),
            // Along and across the diagonal, both twice as fine.
            Cursor::Down => (u + v, u - v),
            Cursor::Up => (u - v, u + v),
        };
        if matches!(self, Cursor::Horizontal | Cursor::Vertical) {
            (b.abs() <= 1 && a.abs() <= 6) || ((5..=9).contains(&a.abs()) && b.abs() <= 9 - a.abs())
        } else {
            (b.abs() <= 2 && a.abs() <= 10) || ((8..=16).contains(&a.abs()) && b.abs() <= 16 - a.abs())
        }
    }

    /// What it covers with its hot spot at p.
    fn rect(self, (x, y): (usize, usize)) -> Rect {
        match self {
            Cursor::Arrow => Rect::new(x as i64, y as i64, ARROW_W as i64, ARROW_H as i64),
            _ => Rect::new(x as i64 - RESIZE_R, y as i64 - RESIZE_R, 2 * RESIZE_R + 1, 2 * RESIZE_R + 1),
        }
    }
}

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
    /// Our client handle to its client's endpoint, and that endpoint
    /// (the client: its surfaces all notify the same one).
    to: u64,
    client: u64,
    /// Its pixels have alpha (`ALPHA`), and the band around the window
    /// the pointer goes through.
    alpha: bool,
    margin: i64,
    /// Resized by its edges (`RESIZABLE`), no smaller than `min`.
    resizable: bool,
    min: (i64, i64),
    /// `NORMAL` or `MAXIMIZED` (with the window it had before, to put
    /// back), and whether it is minimized as well.
    state: u64,
    restore: Rect,
    minimized: bool,
    /// Where the last `CONFIGURE` meant its window to be, and the edges
    /// that moved: its `ATTACH` is placed there.
    target: Option<(Rect, u16)>,
    /// Damage of its waiting to go out, and damage that went out on this
    /// tick (the client is told once the frame is drawn).
    damaged: bool,
    shown: bool,
    /// `WINDOW` or `PANEL`, and its title (`SET_TITLE`).
    role: u64,
    title: [u8; TITLE_MAX],
    title_len: usize,
    /// Its events not read yet: `queued` of them from `head`, oldest
    /// first; `dropped` since the last READ; `woken`: it has new ones its
    /// client hasn't been told of.
    queue: [Event; QUEUE],
    head: usize,
    queued: usize,
    dropped: u64,
    woken: bool,
}

/// Where a role's surfaces stack: desktops, windows, panels, popups.
fn layer(role: u64) -> u64 {
    match role {
        DESKTOP => 0,
        WINDOW => 1,
        PANEL => 2,
        _ => 3,
    }
}

impl Surface {
    fn rect(&self) -> Rect {
        Rect::new(self.x, self.y, self.w, self.h)
    }

    /// Its window: the surface less the margin.
    fn body(&self) -> Rect {
        let m = self.margin;
        Rect::new(self.x + m, self.y + m, self.w - 2 * m, self.h - 2 * m)
    }

    /// Whether the pointer at (x, y) is on the window (`Some(0)`: not its
    /// margin), or in the band that resizes it (the edges it drags).
    fn hit(&self, (x, y): (usize, usize)) -> Option<u16> {
        let (x, y, b) = (x as i64, y as i64, self.body());
        if x >= b.x0 && x < b.x1 && y >= b.y0 && y < b.y1 {
            return Some(0);
        }
        let n = RESIZE_BAND;
        if !self.resizable || self.state != NORMAL || self.role != WINDOW || x < b.x0 - n || x >= b.x1 + n || y < b.y0 - n || y >= b.y1 + n {
            return None;
        }
        // Near a corner (a band's length from it), both edges.
        const CORNER: i64 = 16;
        let (lb, rb, tb, bb) = (x < b.x0, x >= b.x1, y < b.y0, y >= b.y1);
        let mut edges = 0;
        if lb || ((tb || bb) && x < b.x0 + CORNER) {
            edges |= LEFT;
        }
        if rb || ((tb || bb) && x >= b.x1 - CORNER) {
            edges |= RIGHT;
        }
        if tb || ((lb || rb) && y < b.y0 + CORNER) {
            edges |= TOP;
        }
        if bb || ((lb || rb) && y >= b.y1 - CORNER) {
            edges |= BOTTOM;
        }
        Some(edges)
    }

    /// Queue `e`, with the pointer at `p` (screen) made the surface's own.
    fn push(&mut self, mut e: Event, p: (usize, usize)) {
        if !matches!(e.kind, input::KEY | FOCUS | LEAVE | PLACED | CONFIGURE | WINDOWS | DISMISS) {
            (e.x, e.y) = ((p.0 as i64 - self.x) as i32, (p.1 as i64 - self.y) as i32);
        }
        self.woken = true;
        // The pointer's position, and the size asked for: only the latest
        // matters.
        if matches!(e.kind, POINTER | CONFIGURE | WINDOWS) && self.queued > 0 {
            let last = (self.head + self.queued - 1) % QUEUE;
            if self.queue[last].kind == e.kind {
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
            row[r.x0 as usize..r.x1 as usize].fill(BACKGROUND);
        }
        for s in surfaces.iter().flatten().filter(|s| !s.minimized) {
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

    fn draw_pointer(&mut self, (px, py): (usize, usize), c: Cursor) {
        let (black, white) = (self.pixel(0), self.pixel(0xFFFFFF));
        if c != Cursor::Arrow {
            // White inside, a black outline around it.
            let r = RESIZE_R;
            for v in -r..=r {
                for u in -r..=r {
                    let (x, y) = (px as i64 + u, py as i64 + v);
                    if x < 0 || y < 0 || x >= self.w as i64 || y >= self.h as i64 {
                        continue;
                    }
                    let fill = if c.inside(u, v) {
                        white
                    } else if (-1..=1).any(|dv| (-1..=1).any(|du| c.inside(u + du, v + dv))) {
                        black
                    } else {
                        continue;
                    };
                    unsafe { self.fb.add(y as usize * self.stride + x as usize).write_volatile(fill) };
                }
            }
            return;
        }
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

/// A resize under way: the surface, the edges it drags, where the pointer
/// and the window were when it began.
#[derive(Clone, Copy)]
struct Resize {
    id: u64,
    edges: u16,
    from: (i64, i64),
    body: Rect,
}

struct Display {
    /// The clipboard, its generation (changes with it), and a clip that is
    /// still arriving.
    clip: ulib::alloc::vec::Vec<u8>,
    clip_gen: u64,
    clip_new: ulib::alloc::vec::Vec<u8>,
    screen: Option<Screen>,
    on: bool,
    pointer: (usize, usize),
    /// Where the pointer is drawn now, and as what, while on.
    drawn: Option<((usize, usize), Cursor)>,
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
    resize: Option<Resize>,
    /// Buttons down (bit n-1 for button n), and whether an Alt key is.
    buttons: u32,
    alt: u32,
    /// The windows changed since panels were last told (`WINDOWS`), and
    /// the work area maximized windows were last sized to.
    changed: bool,
    work: Rect,
}

const NONE: Rect = Rect { x0: 0, y0: 0, x1: 0, y1: 0 };

impl Display {
    /// A piece of a clip (`CLIP_SET`).
    fn clip_set(&mut self, m: &Message) -> u64 {
        let (off, total) = (m.args[0] as usize, m.args[1] as usize);
        if total > CLIP_MAX {
            self.clip_new.clear();
            return E_FULL;
        }
        if off == 0 {
            self.clip_new.clear();
        }
        let n = (m.len as usize).min(MSG_DATA);
        if off != self.clip_new.len() || off + n > total {
            self.clip_new.clear();
            return E_INVAL;
        }
        self.clip_new.extend_from_slice(&m.data[..n]);
        if self.clip_new.len() == total {
            core::mem::swap(&mut self.clip, &mut self.clip_new);
            self.clip_new.clear();
            self.clip_gen += 1;
        } else if n == 0 {
            self.clip_new.clear();
            return E_INVAL; // no progress
        }
        0
    }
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
        (self.hover, self.pressed, self.drag, self.resize, self.buttons, self.alt) = (0, 0, None, None, 0, 0);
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
        self.rework();
        if core::mem::take(&mut self.changed) {
            for s in self.surfaces.iter_mut().flatten().filter(|s| s.role == PANEL) {
                s.push(ev(WINDOWS, 0, 0), (0, 0));
            }
        }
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

    /// The topmost surface under the pointer, and the edges a press there
    /// would resize (0: none, it is on the window).
    fn hit(&self) -> (u64, u16) {
        self.surfaces.iter().flatten().rev().filter(|s| !s.minimized).find_map(|s| s.hit(self.pointer).map(|e| (s.id, e))).unwrap_or((0, 0))
    }

    /// The topmost surface under the pointer (not in a resize band).
    fn under_pointer(&self) -> u64 {
        match self.hit() {
            (id, 0) => id,
            _ => 0,
        }
    }

    /// The pointer's shape: arrows over a resize band or while resizing.
    fn cursor(&self) -> Cursor {
        match self.resize {
            Some(r) => Cursor::of(r.edges),
            None if self.drag.is_none() && self.pressed == 0 => Cursor::of(self.hit().1),
            None => Cursor::Arrow,
        }
    }

    /// The topmost window that is shown (0: none).
    fn top_shown(&self) -> u64 {
        self.surfaces.iter().flatten().filter(|s| !s.minimized && s.role == WINDOW).last().map_or(0, |t| t.id)
    }

    /// Whether surface `id` is a window (not a panel).
    fn is_window(&self, id: u64) -> bool {
        self.index(id).is_some_and(|i| self.surfaces[i].as_ref().unwrap().role == WINDOW)
    }

    /// The screen, less what panels keep for themselves (the band each
    /// covers along the top or bottom edge): where windows are maximized
    /// to.
    fn work_area(&self) -> Rect {
        let Some(sc) = self.screen.as_ref() else { return NONE };
        let all = sc.all();
        let mut w = all;
        for s in self.surfaces.iter().flatten().filter(|s| s.role == PANEL) {
            let r = s.rect().intersect(all);
            if r.is_empty() {
                continue;
            }
            if r.y1 == all.y1 {
                w.y1 = w.y1.min(r.y0);
            } else if r.y0 == all.y0 {
                w.y0 = w.y0.max(r.y1);
            }
        }
        if w.is_empty() { all } else { w }
    }

    /// The work area changed: maximized windows are asked for its size.
    fn rework(&mut self) {
        let w = self.work_area();
        if w == self.work {
            return;
        }
        self.work = w;
        if w.is_empty() {
            return;
        }
        for s in self.surfaces.iter_mut().flatten().filter(|s| s.role == WINDOW && s.state == MAXIMIZED) {
            s.target = Some((w, 0));
            s.push(Event { kind: CONFIGURE, code: 0, value: MAXIMIZED as i32, x: (w.x1 - w.x0) as i32, y: (w.y1 - w.y0) as i32 }, (0, 0));
        }
    }

    /// Give surface `id` (0: none) the keyboard.
    fn set_focus(&mut self, id: u64) {
        if self.focus != id {
            self.changed = true;
            self.send(self.focus, ev(FOCUS, 0, 0));
            self.focus = id;
            self.send(id, ev(FOCUS, 0, 1));
        }
    }

    /// Put surface `id` on top of the others of its role (the windows
    /// stay below the panels).
    fn raise(&mut self, id: u64) {
        let Some(i) = self.index(id) else { return };
        let role = self.surfaces[i].as_ref().unwrap().role;
        if self.surfaces.get(i + 1).is_none_or(|o| o.as_ref().is_none_or(|o| layer(o.role) > layer(role))) {
            return; // there already
        }
        self.place(i);
    }

    /// Move surface `i` to the top of its role's surfaces.
    fn place(&mut self, i: usize) {
        let Some(s) = self.surfaces[i].take() else { return };
        for j in i..MAX_SURFACES - 1 {
            self.surfaces[j] = self.surfaces[j + 1].take();
        }
        // The last slot is free now: those above it move up into it.
        let at = self.surfaces.iter().position(|o| o.as_ref().is_none_or(|o| layer(o.role) > layer(s.role))).unwrap();
        for j in (at + 1..MAX_SURFACES).rev() {
            self.surfaces[j] = self.surfaces[j - 1].take();
        }
        self.dirty = self.dirty.union(s.rect());
        self.surfaces[at] = Some(s);
    }

    /// The pointer moved: drag, or tell the surface it is over now (and
    /// the one it left).
    fn pointer_moved(&mut self) {
        if let Some(r) = self.resize {
            self.resize_to(r);
            return;
        }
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
                let (id, edges) = self.hit();
                self.dismiss(id);
                self.raise(id);
                if self.is_window(id) {
                    self.set_focus(id);
                }
                if edges != 0 {
                    // Pressed in the band: the left button resizes, the
                    // others do nothing.
                    if code == 1 {
                        let s = self.surfaces[self.index(id).unwrap()].as_ref().unwrap();
                        self.resize = Some(Resize { id, edges, from: (self.pointer.0 as i64, self.pointer.1 as i64), body: s.body() });
                        if self.hover != 0 {
                            self.send(self.hover, ev(LEAVE, 0, 0));
                            self.hover = 0;
                        }
                    }
                } else if code == 1 && self.alt != 0 && self.is_window(id) {
                    self.start_drag(id);
                } else {
                    self.pressed = id;
                }
            }
            self.buttons |= bit;
        } else {
            self.buttons &= !bit;
        }
        if self.resize.is_some() {
            if code == 1 && !down {
                self.resize = None;
                self.pointer_moved();
            }
            return;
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

    /// A button went down on surface `id` (0: none): popups of other
    /// clients (other endpoints: programs may share a badge) hear of it.
    fn dismiss(&mut self, id: u64) {
        let client = self.index(id).map(|i| self.surfaces[i].as_ref().unwrap().client);
        for s in self.surfaces.iter_mut().flatten().filter(|s| s.role == POPUP && Some(s.client) != client) {
            s.push(ev(DISMISS, 0, 0), (0, 0));
        }
    }

    /// The pointer moved during a resize: ask for the window the drag
    /// makes, if it changed.
    fn resize_to(&mut self, r: Resize) {
        let Some(i) = self.index(r.id) else {
            self.resize = None;
            return;
        };
        let (dx, dy) = (self.pointer.0 as i64 - r.from.0, self.pointer.1 as i64 - r.from.1);
        let s = self.surfaces[i].as_mut().unwrap();
        let (mw, mh) = s.min;
        let big = 8192 - 2 * s.margin;
        let mut b = r.body;
        if r.edges & LEFT != 0 {
            b.x0 = (b.x0 + dx).clamp(b.x1 - big, b.x1 - mw);
        }
        if r.edges & RIGHT != 0 {
            b.x1 = (b.x1 + dx).clamp(b.x0 + mw, b.x0 + big);
        }
        if r.edges & TOP != 0 {
            b.y0 = (b.y0 + dy).clamp(b.y1 - big, b.y1 - mh);
        }
        if r.edges & BOTTOM != 0 {
            b.y1 = (b.y1 + dy).clamp(b.y0 + mh, b.y0 + big);
        }
        let asked = s.target.map_or(s.body(), |t| t.0);
        if b != asked {
            s.target = Some((b, r.edges));
            s.push(Event { kind: CONFIGURE, code: r.edges, value: NORMAL as i32, x: (b.x1 - b.x0) as i32, y: (b.y1 - b.y0) as i32 }, (0, 0));
        }
    }

    fn start_drag(&mut self, id: u64) {
        let Some(i) = self.index(id) else { return };
        let s = self.surfaces[i].as_mut().unwrap();
        s.target = None;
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
        let cursor = self.cursor();
        let moved = self.drawn != Some((self.pointer, cursor));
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
        if let Some((p, c)) = self.drawn {
            if moved || !dirty.intersect(c.rect(p)).is_empty() {
                show = show.union(c.rect(p));
            }
        }
        s.show(show);
        if self.drawn.is_none() || moved || !show.intersect(cursor.rect(self.pointer)).is_empty() {
            s.draw_pointer(self.pointer, cursor);
        }
        self.drawn = Some((self.pointer, cursor));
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
        self.changed |= s.role == WINDOW;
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
        if self.resize.is_some_and(|r| r.id == s.id) {
            self.resize = None;
        }
        // The keyboard goes to the surface on top.
        if self.focus == s.id {
            self.focus = 0;
            self.set_focus(self.top_shown());
        }
    }

    /// Hide surface `id` (minimized): what the pointer and keyboard had of
    /// it goes.
    fn minimize(&mut self, id: u64) {
        let Some(i) = self.index(id) else { return };
        let s = self.surfaces[i].as_mut().unwrap();
        if s.minimized || s.role != WINDOW {
            return;
        }
        s.minimized = true;
        self.changed = true;
        self.dirty = self.dirty.union(s.rect());
        if self.hover == id {
            self.send(id, ev(LEAVE, 0, 0));
            self.hover = 0;
        }
        if self.pressed == id {
            self.pressed = 0;
        }
        if self.drag.is_some_and(|d| d.0 == id) {
            self.drag = None;
        }
        if self.resize.is_some_and(|r| r.id == id) {
            self.resize = None;
        }
        if self.focus == id {
            self.set_focus(0);
            self.set_focus(self.top_shown());
        }
        self.pointer_moved();
    }

    /// Show surface `id` if minimized, raise it and give it the keyboard.
    fn activate(&mut self, id: u64) -> u64 {
        let Some(i) = self.index(id) else { return E_NOENT };
        let s = self.surfaces[i].as_mut().unwrap();
        if s.role != WINDOW {
            return E_INVAL;
        }
        if s.minimized {
            s.minimized = false;
            self.changed = true;
            self.dirty = self.dirty.union(s.rect());
        }
        self.raise(id);
        self.set_focus(id);
        self.pointer_moved();
        0
    }

    fn set_state(&mut self, m: &Message) -> u64 {
        let i = match self.find(m.args[0], m.badge) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let work = self.work_area();
        let s = self.surfaces[i].as_mut().unwrap();
        let id = s.id;
        if s.role != WINDOW {
            return E_INVAL;
        }
        let to = match (m.args[1], s.state) {
            (MINIMIZED, _) => {
                self.minimize(id);
                return 0;
            }
            (MAXIMIZED, NORMAL) if !work.is_empty() => {
                s.restore = s.body();
                work
            }
            (NORMAL, MAXIMIZED) => s.restore,
            (NORMAL | MAXIMIZED, _) => return 0, // as it is already
            _ => return E_INVAL,
        };
        s.state = m.args[1];
        self.changed = true;
        s.target = Some((to, 0));
        s.push(Event { kind: CONFIGURE, code: 0, value: s.state as i32, x: (to.x1 - to.x0) as i32, y: (to.y1 - to.y0) as i32 }, (0, 0));
        if self.drag.is_some_and(|d| d.0 == id) {
            self.drag = None;
        }
        if self.resize.is_some_and(|r| r.id == id) {
            self.resize = None;
        }
        0
    }

    /// A surface's new memory, at a new size, placed where its last
    /// `CONFIGURE` meant (the edges not dragged where they were).
    fn attach(&mut self, m: &Message, out: &mut Message) -> u64 {
        let mem = m.handles[0] as u64;
        let r = self.attach_with(m, mem, out);
        if r != 0 && mem != 0 {
            handle_close(mem);
        }
        r
    }

    fn attach_with(&mut self, m: &Message, mem: u64, out: &mut Message) -> u64 {
        let i = match self.find(m.args[0], m.badge) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let (w, h) = ((m.args[1] >> 32) as i64, (m.args[1] & 0xFFFF_FFFF) as i64);
        let s = self.surfaces[i].as_mut().unwrap();
        if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) || mem == 0 || 2 * s.margin >= w.min(h) {
            return E_INVAL;
        }
        let va = mem_map_part(mem, 0, ((w * h * 4) as u64).div_ceil(4096));
        if is_err(va) {
            return va;
        }
        let old = s.rect();
        mem_unmap(s.pixels as u64);
        handle_close(s.mem);
        (s.mem, s.pixels, s.w, s.h) = (mem, va as *const u32, w, h);
        let (bw, bh, mg) = (w - 2 * s.margin, h - 2 * s.margin, s.margin);
        if let Some((t, edges)) = s.target {
            s.x = if edges & LEFT != 0 { t.x1 - bw - mg } else { t.x0 - mg };
            s.y = if edges & TOP != 0 { t.y1 - bh - mg } else { t.y0 - mg };
            if (t.x1 - t.x0, t.y1 - t.y0) == (bw, bh) && self.resize.is_none_or(|r| r.id != s.id) {
                s.target = None;
            }
        }
        s.damaged = true;
        self.dirty = self.dirty.union(old).union(s.rect());
        out.args[0] = s.x as i32 as u32 as u64;
        out.args[1] = s.y as i32 as u32 as u64;
        if !self.on {
            s.damaged = false;
            notify(s.to, FRAME_BIT);
        }
        0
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
        let (flags, margin, min) = (word(0), word(4) as i64, (word(8).max(1) as i64, word(12).max(1) as i64));
        if !(1..=8192).contains(&w) || !(1..=8192).contains(&h) || mem == 0 || to == 0 || flags & !(ALPHA | RESIZABLE) != 0 || 2 * margin >= w.min(h) {
            return Err(E_INVAL);
        }
        if flags & RESIZABLE != 0 && margin < RESIZE_BAND {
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
            client: hi.object,
            alpha: flags & ALPHA != 0,
            margin,
            resizable: flags & RESIZABLE != 0,
            min,
            state: NORMAL,
            restore: NONE,
            minimized: false,
            role: WINDOW,
            title: [0; TITLE_MAX],
            title_len: 0,
            target: None,
            damaged: true,
            shown: false,
            queue: [ev(0, 0, 0); QUEUE],
            head: 0,
            queued: 0,
            dropped: 0,
            woken: false,
        };
        self.surfaces[slot] = Some(s);
        // Below the panels; a new window has the keyboard.
        self.place(slot);
        self.changed = true;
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
        if self.buttons & 1 == 0 || self.pressed != id || !self.is_window(id) {
            return E_INVAL;
        }
        self.start_drag(id);
        0
    }

    /// Make a surface of the caller's a window or a panel.
    fn set_role(&mut self, m: &Message) -> u64 {
        let i = match self.find(m.args[0], m.badge) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let role = m.args[1];
        if !matches!(role, WINDOW | PANEL | DESKTOP | POPUP) {
            return E_INVAL;
        }
        let s = self.surfaces[i].as_mut().unwrap();
        if s.role == role {
            return 0;
        }
        let id = s.id;
        s.role = role;
        (s.state, s.minimized, s.target) = (NORMAL, false, None);
        self.changed = true;
        self.place(i);
        if role != WINDOW {
            if self.drag.is_some_and(|d| d.0 == id) {
                self.drag = None;
            }
            if self.resize.is_some_and(|r| r.id == id) {
                self.resize = None;
            }
            if self.focus == id {
                self.set_focus(0);
                self.set_focus(self.top_shown());
            }
        }
        0
    }

    fn set_title(&mut self, m: &Message) -> u64 {
        let i = match self.find(m.args[0], m.badge) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let s = self.surfaces[i].as_mut().unwrap();
        let b = m.bytes();
        let n = b.len().min(TITLE_MAX);
        s.title[..n].copy_from_slice(&b[..n]);
        s.title_len = n;
        self.changed |= s.role == WINDOW;
        0
    }

    /// The windows, bottom to top: id and flags.
    fn list(&self, out: &mut Message) -> u64 {
        let mut n = 0;
        for s in self.surfaces.iter().flatten().filter(|s| s.role == WINDOW) {
            let mut f = 0;
            if s.minimized {
                f |= LIST_MINIMIZED;
            }
            if s.state == MAXIMIZED {
                f |= LIST_MAXIMIZED;
            }
            if self.focus == s.id {
                f |= LIST_FOCUSED;
            }
            let d = &mut out.data[n * LIST_ENTRY..(n + 1) * LIST_ENTRY];
            d[..8].copy_from_slice(&s.id.to_le_bytes());
            d[8..].copy_from_slice(&f.to_le_bytes());
            n += 1;
        }
        out.args[0] = n as u64;
        out.len = (n * LIST_ENTRY) as u64;
        0
    }

    fn move_to(&mut self, m: &Message) -> u64 {
        let i = match self.find(m.args[0], m.badge) {
            Ok(i) => i,
            Err(e) => return e,
        };
        let s = self.surfaces[i].as_mut().unwrap();
        let old = s.rect();
        s.target = None;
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
        clip: ulib::alloc::vec::Vec::new(),
        clip_gen: 0,
        clip_new: ulib::alloc::vec::Vec::new(),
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
        resize: None,
        buttons: 0,
        alt: 0,
        changed: false,
        work: NONE,
    };
    d.work = d.work_area();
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
            ATTACH => d.attach(&m, &mut out),
            SET_STATE => d.set_state(&m),
            ACTIVATE => d.activate(m.args[0]),
            SET_ROLE => d.set_role(&m),
            SET_TITLE => d.set_title(&m),
            LIST => d.list(&mut out),
            TITLE => match d.index(m.args[0]) {
                Some(i) => {
                    let s = d.surfaces[i].as_ref().unwrap();
                    out.set_bytes(&s.title[..s.title_len]);
                    0
                }
                None => E_NOENT,
            },
            MINIMIZE => {
                if d.is_window(m.args[0]) {
                    d.minimize(m.args[0]);
                    0
                } else if d.index(m.args[0]).is_some() {
                    E_INVAL
                } else {
                    E_NOENT
                }
            }
            CLIP_SET => d.clip_set(&m),
            CLIP_GET => {
                let off = (m.args[0] as usize).min(d.clip.len());
                let n = (d.clip.len() - off).min(MSG_DATA);
                out.set_bytes(&d.clip[off..off + n]);
                out.args[0] = d.clip.len() as u64;
                out.args[1] = d.clip_gen;
                0
            }
            _ => E_INVAL, // the kernel lets nothing else through
        };
        reply(r, &out);
        d.wake();
    }
}
