//! shell: the desktop's taskbar. `shell [clay|ember]`, given the display
//! server (`arg1`, with `R_SHOW`), a directory with `fonts/` in it
//! (`arg2`, the root) and, if it may, the time service (`arg3`, for the
//! clock): a panel along the bottom of the screen with a button for each
//! window, in the order they came, and the time (hours and minutes).
//!
//! The display server keeps the panel above the windows and leaves its
//! band out of maximized ones, and tells it when the windows change; it
//! lists them again then. A click on a window's button shows the window
//! and gives it the keyboard, or, if it has the keyboard already,
//! minimizes it. Killed, the shell's panel goes, and maximized windows
//! grow back over its band; started again, it finds the windows there
//! are. If the display server restarts, it shows the panel again.
#![no_std]
#![no_main]

use toolkit::gfx::taskbar::{self, Button};
use toolkit::gfx::{Canvas, Rect, Theme};
use ulib::alloc::string::String;
use ulib::alloc::vec::Vec;
use ulib::proto::{display, input, time};
use ulib::*;

ulib::entry!(main);

/// A window, as the taskbar shows it.
struct Entry {
    id: u64,
    title: String,
    flags: u32,
}

struct Shell {
    disp: u64,
    win: display::Window,
    canvas: Canvas,
    px: &'static mut [u32],
    theme: Theme,
    ui: toolkit::gfx::Font,
    windows: Vec<Entry>,
    /// The button under the pointer, and the one the left button went
    /// down on.
    hover: Option<usize>,
    pressed: Option<usize>,
    /// Seconds since 1970 at boot (the clock), if the time service said;
    /// and the clock as drawn.
    base: Option<i64>,
    clock: String,
    /// What the last line printed said of the windows.
    said: String,
}

impl Shell {
    /// Ask the display server what windows there are, in the order they
    /// came (their ids), and draw them.
    fn relist(&mut self) {
        let mut ws = [(0u64, 0u32); display::MAX_SURFACES];
        let Ok(n) = display::list(self.disp, &mut ws) else { return };
        let mut buf = [0u8; display::TITLE_MAX];
        self.windows.clear();
        for &(id, flags) in &ws[..n] {
            let len = display::title(self.disp, id, &mut buf).unwrap_or(0);
            let title = String::from(core::str::from_utf8(&buf[..len]).unwrap_or("?"));
            self.windows.push(Entry { id, title, flags });
        }
        self.windows.sort_by_key(|e| e.id);
        self.pressed = None;
        self.draw();
        let mut said = String::new();
        for e in &self.windows {
            if !said.is_empty() {
                said.push_str(", ");
            }
            said.push('\'');
            said.push_str(&e.title);
            said.push('\'');
            if e.flags & display::LIST_MINIMIZED != 0 {
                said.push_str(" minimized");
            }
            if e.flags & display::LIST_FOCUSED != 0 {
                said.push_str(" focused");
            }
        }
        if said.is_empty() {
            said.push_str("no windows");
        }
        if said != self.said {
            println!("shell: {}", said);
            self.said = said;
        }
    }

    fn draw(&mut self) {
        let buttons: Vec<Button> = self
            .windows
            .iter()
            .map(|e| Button { title: &e.title, focused: e.flags & display::LIST_FOCUSED != 0, minimized: e.flags & display::LIST_MINIMIZED != 0 })
            .collect();
        taskbar::draw(&mut self.canvas, &self.theme, &mut self.ui, &buttons, self.hover, &self.clock);
        self.present();
    }

    fn present(&mut self) {
        let Some(r) = self.canvas.take_damage() else { return };
        self.canvas.copy_to(r, self.px, self.canvas.w() as usize);
        let _ = self.win.damage(r.x0 as u32, r.y0 as u32, r.w() as u32, r.h() as u32);
    }

    /// The time, hours and minutes ("" without the time service).
    fn now(&self) -> String {
        let Some(base) = self.base else { return String::new() };
        let mins = (base + (now_ns() / 1_000_000_000) as i64).rem_euclid(86_400) / 60;
        let mut s = String::new();
        let _ = core::fmt::write(&mut s, format_args!("{:02}:{:02}", mins / 60, mins % 60));
        s
    }

    fn tick(&mut self) {
        let c = self.now();
        if c != self.clock {
            self.clock = c;
            taskbar::draw_clock(&mut self.canvas, &self.theme, &mut self.ui, &self.clock);
            self.present();
        }
    }

    /// The pointer is at (x, y) in the bar, or gone (`None`).
    fn point(&mut self, at: Option<(i32, i32)>) {
        let w = self.canvas.w();
        let h = at.and_then(|(x, y)| taskbar::button_at(w, self.windows.len(), x, y));
        if h != self.hover {
            self.hover = h;
            self.draw();
        }
    }

    /// The left button went down or up.
    fn button(&mut self, down: bool) {
        if down {
            self.pressed = self.hover;
            return;
        }
        let Some(i) = self.pressed.take() else { return };
        if self.hover != Some(i) {
            return;
        }
        let e = &self.windows[i];
        let active = e.flags & display::LIST_FOCUSED != 0 && e.flags & display::LIST_MINIMIZED == 0;
        let r = if active { display::minimize(self.disp, e.id) } else { display::activate(self.disp, e.id) };
        if let Err(err) = r {
            println!("shell: window {}: {}", e.id, err);
        }
    }

    fn input(&mut self) {
        let mut evs = [input::Event::default(); input::EVENTS_PER_MSG];
        loop {
            let Ok((n, _, left)) = self.win.read(&mut evs) else { return };
            for e in &evs[..n] {
                match e.kind {
                    display::WINDOWS => self.relist(),
                    display::POINTER => self.point(Some((e.x, e.y))),
                    display::LEAVE => self.point(None),
                    input::BUTTON if e.code == 1 => {
                        self.point(Some((e.x, e.y)));
                        self.button(e.value != 0);
                    }
                    _ => {}
                }
            }
            if left == 0 || n == 0 {
                return;
            }
        }
    }
}

fn main() {
    let mut buf = [0u8; ARGS_MAX];
    let args = core::str::from_utf8(task_args(&mut buf)).unwrap_or("");
    let name = args.split_whitespace().next().unwrap_or("clay");
    let Some(theme) = Theme::by_name(name) else { return println!("shell: no theme {}", name) };
    let disp = handle("arg1");
    let ui = match toolkit::load_font(handle("arg2"), "fonts/inter.ttf") {
        Ok(f) => f,
        Err(e) => return println!("shell: fonts/inter.ttf: {}", e),
    };
    let info = match display::info(disp) {
        Ok(i) if i.width > 0 => i,
        Ok(_) => return println!("shell: no screen"),
        Err(e) => return println!("shell: {}", e),
    };
    let (w, h) = (info.width as u32, taskbar::H as u32);
    let y = info.height as i32 - taskbar::H;
    let base = match handle("arg3") {
        0 => None,
        t => time::now(t).ok().map(|(n, _)| n.secs - (now_ns() / 1_000_000_000) as i64),
    };
    // My endpoint, where the display server notifies me.
    let ep = ep_create(proto::protocol_index("ping").unwrap_or(0));
    let to = if is_err(ep) { ep } else { handle_mint(ep, R_SEND | R_GRANT, 0) };
    let mem = if is_err(to) { to } else { mem_create((w as u64 * h as u64 * 4).div_ceil(4096)) };
    let va = if is_err(mem) { mem } else { mem_map(mem) };
    let Some(canvas) = Canvas::new(w, h).filter(|_| !is_err(va)) else { return println!("shell: {}", err_name(va)) };
    let px = unsafe { core::slice::from_raw_parts_mut(va as *mut u32, (w * h) as usize) };
    let mut win = match display::Window::new(disp, mem, to, w, h, 0, y) {
        Ok(win) => win,
        Err(e) => return println!("shell: {}", e),
    };
    if let Err(e) = win.set_role(display::PANEL) {
        let _ = win.destroy();
        return println!("shell: a panel: {}", e);
    }
    let mut sh = Shell { disp, win, canvas, px, theme, ui, windows: Vec::new(), hover: None, pressed: None, base, clock: String::new(), said: String::new() };
    sh.clock = sh.now();
    sh.relist();
    println!("shell: taskbar {}x{} at 0,{}{}", w, h, y, if sh.base.is_some() { "" } else { ", no clock" });
    // Once a second: the clock, and whether the display server restarted.
    timer(ep, 1_000_000, 1_000_000);
    let mut m = Message::new(0);
    loop {
        if recv(ep, &mut m) != 0 {
            continue;
        }
        if m.badge == IRQ_BADGE | TIMER_IRQ {
            if matches!(sh.win.check(), Ok(true)) {
                println!("shell: shown again as {}", sh.win.id);
                let all = Rect::new(0, 0, sh.canvas.w(), sh.canvas.h());
                sh.canvas.mark(all);
                sh.relist();
            }
            sh.tick();
        } else if m.badge == IRQ_BADGE | NOTIFY_IRQ && m.args[0] & display::INPUT_BIT != 0 {
            sh.input();
        }
    }
}
