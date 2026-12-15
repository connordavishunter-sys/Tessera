//! kiln's GUI toolkit, the part that talks to the system: an app's window
//! (a surface of the display server, shown again if that restarts), the
//! loop that waits for its frames and input, and fonts read from the file
//! system. What an app draws, it draws with `gfx` into `App::canvas`; then
//! `present` shows what changed.
#![no_std]

pub use gfx;

use gfx::{Canvas, Font, Rect};
use ulib::alloc::vec;
use ulib::proto::{display, fs, input};
use ulib::*;

/// What `App::next` returns.
pub enum Event {
    /// Input for the window (`input::KEY`, `display::FOCUS`, ...).
    Input(input::Event),
    /// The last `present` is on screen: a good time to draw the next.
    Frame,
    /// The display server was restarted, and the window shown again.
    Shown,
}

pub struct App {
    pub canvas: Canvas,
    disp: u64,
    mem: u64,
    to: u64,
    px: &'static mut [u32],
    win: Option<display::Window>,
    ep: u64,
    m: Message,
    evs: [input::Event; input::EVENTS_PER_MSG],
    /// Events read but not yet returned: `evs[next..have]`.
    next: usize,
    have: usize,
    /// More are waiting at the server.
    more: bool,
    x: i32,
    y: i32,
}

impl App {
    /// A `w` x `h` window at (`x`, `y`), shown on the display server
    /// behind `disp` at the first `present`.
    pub fn new(disp: u64, w: u32, h: u32, x: i32, y: i32) -> Result<App, u64> {
        let canvas = Canvas::new(w, h).ok_or(E_INVAL)?;
        // My endpoint, where the display server notifies me.
        let ep = ep_create(proto::protocol_index("ping").unwrap_or(0));
        if is_err(ep) {
            return Err(ep);
        }
        let to = handle_mint(ep, R_SEND | R_GRANT, 0);
        let mem = mem_create((w as u64 * h as u64 * 4).div_ceil(4096));
        let va = if is_err(mem) { mem } else { mem_map(mem) };
        for r in [to, mem, va] {
            if is_err(r) {
                return Err(r);
            }
        }
        let px = unsafe { core::slice::from_raw_parts_mut(va as *mut u32, (w * h) as usize) };
        // Once a second: is it the same display server? (A window waiting
        // for input makes no calls that would say.)
        timer(ep, 1_000_000, 1_000_000);
        let none = input::Event::default();
        Ok(App { canvas, disp, mem, to, px, win: None, ep, m: Message::new(0), evs: [none; input::EVENTS_PER_MSG], next: 0, have: 0, more: false, x, y })
    }

    /// Its surface's id (0 before the first `present`).
    pub fn id(&self) -> u64 {
        self.win.as_ref().map_or(0, |w| w.id)
    }

    /// Where it is on the screen (as far as it knows: drags say).
    pub fn place(&self) -> (i32, i32) {
        self.win.as_ref().map_or((self.x, self.y), |w| (w.x, w.y))
    }

    /// Show what was drawn since the last time; `Frame` comes once it is
    /// on screen.
    pub fn present(&mut self) -> Result<(), u64> {
        let Some(r) = self.canvas.take_damage() else { return Ok(()) };
        let w = self.canvas.w() as usize;
        self.canvas.copy_to(r, self.px, w);
        match self.win.as_mut() {
            Some(win) => win.damage(r.x0 as u32, r.y0 as u32, r.w() as u32, r.h() as u32).map_err(|e| e.code),
            None => {
                let (cw, ch) = (self.canvas.w() as u32, self.canvas.h() as u32);
                let win = display::Window::new(self.disp, self.mem, self.to, cw, ch, self.x, self.y).map_err(|e| e.code)?;
                self.win = Some(win);
                Ok(())
            }
        }
    }

    /// Wait for what happens next.
    pub fn next(&mut self) -> Event {
        loop {
            if self.next < self.have {
                let e = self.evs[self.next];
                self.next += 1;
                if let Some(w) = self.win.as_mut() {
                    w.event(&e);
                }
                return Event::Input(e);
            }
            if self.more && self.read() {
                return Event::Shown;
            }
            if self.next < self.have {
                continue;
            }
            if recv(self.ep, &mut self.m) != 0 {
                continue;
            }
            if self.m.badge == IRQ_BADGE | TIMER_IRQ {
                if let Some(w) = self.win.as_mut()
                    && matches!(w.check(), Ok(true))
                {
                    return Event::Shown;
                }
            } else if self.m.badge == IRQ_BADGE | NOTIFY_IRQ {
                let bits = self.m.args[0];
                if bits & display::INPUT_BIT != 0 {
                    self.more = true;
                }
                if bits & display::FRAME_BIT != 0 {
                    return Event::Frame;
                }
            }
        }
    }

    /// Fetch waiting events; whether the window was shown again meanwhile.
    fn read(&mut self) -> bool {
        let Some(w) = self.win.as_mut() else {
            self.more = false;
            return false;
        };
        let id = w.id;
        match w.read(&mut self.evs) {
            Ok((n, _, left)) => {
                (self.next, self.have, self.more) = (0, n, left > 0);
            }
            Err(_) => self.more = false,
        }
        w.id != id
    }

    /// Draw everything again (after `Shown`, the new server has the
    /// pixels already: nothing to do).
    pub fn redraw_all(&mut self) {
        let (w, h) = (self.canvas.w(), self.canvas.h());
        self.canvas.mark(Rect::new(0, 0, w, h));
    }
}

/// The font at `path` below directory `dir`.
pub fn load_font(dir: u64, path: &str) -> Result<Font, &'static str> {
    let (h, st) = fs::open(dir, path).map_err(|_| "can't open it")?;
    let mut data = vec![0u8; st.size as usize];
    let mut off = 0;
    while off < data.len() {
        let end = (off + MSG_DATA).min(data.len());
        match fs::read(h, off as u64, &mut data[off..end]) {
            Ok(0) | Err(_) => break,
            Ok(n) => off += n,
        }
    }
    handle_close(h);
    if off < data.len() {
        return Err("can't read it");
    }
    Font::from_bytes(&data)
}
