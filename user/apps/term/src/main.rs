//! term: a terminal, glaze in a window. `term [<cols> <rows> [<x> <y>]]
//! [clay|ember]`, given the display server (`arg1`) and the root directory
//! (`arg2`), as the shell's apps are.
//!
//! The window's endpoint serves the console protocol too
//! (`toolkit::App::serve`), and term starts a glaze of its own with a
//! handle to it as its `console`: what glaze and the programs it runs
//! print (`WRITE`, `CLEAR`) goes into a `gfx::grid::Grid`, drawn in
//! JetBrains Mono, and keys typed in the window go to glaze's `READ`s, as
//! the USB keyboard's go to the console (the same keymap, with repeat).
//! The wheel scrolls back through what scrolled off. A drag selects text (a
//! double click a word, a triple click a line); Ctrl+Shift+C (or
//! Ctrl+Insert) copies it to the clipboard every program shares, and
//! Ctrl+Shift+V (or Shift+Insert) types what is on it. Ctrl+C alone is
//! still the interrupt. That glaze has the
//! root as `fs` and the display server as `display`, nothing else; the
//! kernel restarts it if it crashes or `exit`s, and the window's close
//! button ends it with the terminal. Resizing the window changes the grid's
//! columns and rows (lines are not wrapped again).
#![no_std]
#![no_main]

use toolkit::gfx::grid::{Grid, Metrics, PAD};
use toolkit::gfx::{Font, Theme};
use toolkit::{App, Event};
use abi::keymap::{Keys, MOD_CTRL, MOD_SHIFT};
use ulib::alloc::collections::VecDeque;
use ulib::alloc::vec;
use ulib::alloc::vec::Vec;
use ulib::proto::{console, display, fs, input};
use ulib::*;

ulib::entry!(main);

/// Key repeat: after this long held, then every REPEAT_US.
const REPEAT_DELAY_NS: u64 = 500_000_000;
const REPEAT_US: u64 = 33_000;
/// Lines a notch of the wheel scrolls.
const WHEEL_LINES: i32 = 3;
/// Readers waiting at once, at most.
const READERS: usize = 8;
/// Typed or pasted bytes kept for glaze to read.
const TYPED_MAX: usize = 64 * 1024;
/// Two presses this close (ns, pixels) are a double click, three a triple.
const MULTI_NS: u64 = 450_000_000;
const MULTI_PX: i32 = 4;
// HID usages: the keys of copy and paste.
const K_C: u16 = 0x06;
const K_V: u16 = 0x19;
const K_INSERT: u16 = 0x49;

struct Term {
    app: App,
    mono: Font,
    m: Metrics,
    grid: Grid,
    /// Typed, not read yet.
    typed: VecDeque<u8>,
    /// Waiting `READ`s: the reply handle, and how many bytes they take.
    readers: VecDeque<(u64, usize)>,
    keys: Keys,
    /// The key held for repeat, and when it next repeats (ns).
    held: Option<(u16, u8, u64)>,
    /// A `present` is not on screen yet.
    in_flight: bool,
    /// The button is down, selecting.
    selecting: bool,
    /// The last press: when, where, and how many in a row.
    click: (u64, i32, i32, u32),
}

impl Term {
    /// Draw what changed and show it, unless the last frame is still
    /// on its way (then this comes again with `Frame`).
    fn show(&mut self) {
        if self.in_flight {
            return;
        }
        let c = self.app.content();
        let t = self.app.theme;
        let focused = self.app.focused;
        if self.grid.draw(&mut self.app.canvas, &t, &mut self.mono, t.mono_px, self.m, c.x0 + PAD, c.y0 + PAD, focused) {
            match self.app.present() {
                Ok(()) => self.in_flight = true,
                Err(e) => println!("term: {}", err_name(e)),
            }
        }
    }

    /// The window's content, all of it: the background, then the grid.
    fn draw_all(&mut self) {
        let c = self.app.content();
        let bg = self.app.theme.window;
        self.app.canvas.fill_rect(c, bg);
        self.grid.redraw();
    }

    fn call(&mut self, r: u64) {
        let m = self.app.msg();
        match m.label {
            console::WRITE => {
                let n = (m.len as usize).min(MSG_DATA);
                let bytes = m.data;
                self.grid.write(&bytes[..n]);
                answer(r, 0);
            }
            console::READ => {
                let max = (m.args[0] as usize).clamp(1, MSG_DATA);
                if self.readers.len() == READERS {
                    answer(r, E_INVAL); // too many waiting readers
                } else {
                    self.readers.push_back((r, max));
                    self.hand_over();
                }
            }
            console::CLEAR => {
                self.grid.clear();
                answer(r, 0);
            }
            _ => answer(r, E_INVAL),
        }
    }

    /// Typed bytes to waiting readers, oldest first. A reader that is gone
    /// takes nothing.
    fn hand_over(&mut self) {
        while !self.typed.is_empty() {
            let Some((r, max)) = self.readers.pop_front() else { break };
            let mut out = Message::new(0);
            let n = self.typed.len().min(max);
            for (i, &b) in self.typed.iter().take(n).enumerate() {
                out.data[i] = b;
            }
            out.len = n as u64;
            if reply(r, &out) == 0 {
                self.typed.drain(..n);
            }
        }
    }

    fn typed(&mut self, c: u8) {
        self.typed.push_back(c);
        if self.typed.len() > TYPED_MAX {
            self.typed.pop_front();
        }
        self.grid.clear_selection();
        self.grid.to_bottom();
        self.hand_over();
    }

    /// Copy the selection to the clipboard, shared with the other programs.
    fn copy(&mut self) {
        if let Some(text) = self.grid.selected_text().filter(|_| self.grid.has_selection()) {
            if !self.app.copy(&text) {
                println!("term: the clipboard is unavailable");
            }
        }
    }

    /// Type what is on the clipboard, as if it were typed: lines end with
    /// a newline, and what isn't text (or a tab) is left out.
    fn paste(&mut self) {
        let Some(text) = self.app.paste() else { return };
        for &b in text.as_bytes() {
            match b {
                b'\r' => {}
                b'\n' | b'\t' | 0x20..=0x7E | 0x80..=0xFF => self.typed.push_back(b),
                _ => {}
            }
        }
        while self.typed.len() > TYPED_MAX {
            self.typed.pop_front();
        }
        self.grid.clear_selection();
        self.grid.to_bottom();
        self.hand_over();
    }

    /// The grid's row and column under a point of the window's content.
    fn cell_at(&self, x: i32, y: i32) -> (usize, usize) {
        let col = ((x - PAD).max(0) / self.m.w) as usize;
        let row = ((y - PAD).max(0) / self.m.h) as usize;
        (row.min(self.grid.rows() - 1), col.min(self.grid.cols() - 1))
    }

    fn button(&mut self, down: bool, x: i32, y: i32) {
        if !down {
            self.selecting = false;
            if !self.grid.has_selection() {
                self.grid.clear_selection(); // a click, not a drag
            }
            return;
        }
        let (row, col) = self.cell_at(x, y);
        let now = now_ns();
        let (t, cx, cy, n) = self.click;
        let again = now.saturating_sub(t) < MULTI_NS && (x - cx).abs() <= MULTI_PX && (y - cy).abs() <= MULTI_PX;
        let n = if again { n % 3 + 1 } else { 1 };
        self.click = (now, x, y, n);
        match n {
            1 => {
                self.grid.select_start(row, col);
                self.selecting = true;
            }
            2 => self.grid.select_word(row, col),
            _ => self.grid.select_line(row),
        }
    }

    fn key(&mut self, code: u16, down: bool) {
        let ctrl = self.keys.mods & MOD_CTRL != 0;
        let shift = self.keys.mods & MOD_SHIFT != 0;
        let c = self.keys.key(code, down);
        if down && ((ctrl && shift && code == K_C) || (ctrl && code == K_INSERT)) {
            return self.copy(); // Ctrl+C alone is still the interrupt
        }
        if down && ((ctrl && shift && code == K_V) || (shift && code == K_INSERT)) {
            return self.paste();
        }
        if down {
            if let Some(c) = c {
                self.typed(c);
                self.held = Some((code, c, now_ns() + REPEAT_DELAY_NS));
                self.app.set_tick(REPEAT_US);
            }
        } else if self.held.is_some_and(|(k, _, _)| k == code) {
            self.stop_repeat();
        }
    }

    fn stop_repeat(&mut self) {
        if self.held.take().is_some() {
            self.app.set_tick(0);
        }
    }

    fn tick(&mut self) {
        let now = now_ns();
        if let Some((k, c, due)) = self.held
            && now >= due
        {
            self.typed(c);
            self.held = Some((k, c, now + REPEAT_US * 1000));
        }
    }

    /// The window has a new size: as many cells as fit.
    fn resized(&mut self) {
        let c = self.app.content();
        let (cols, rows) = self.m.fit(c.w(), c.h());
        if (cols, rows) != (self.grid.cols(), self.grid.rows()) {
            self.grid.resize(cols, rows);
            println!("term: {}x{} cells", cols, rows);
        }
        self.draw_all();
        // The new buffer goes over with the next present, whatever is in
        // flight.
        self.in_flight = false;
        self.show();
    }
}

fn answer(r: u64, code: u64) {
    let mut m = Message::new(code);
    m.len = 0;
    reply(r, &m);
}

fn read_file(dir: u64, path: &str) -> Result<Vec<u8>, u64> {
    let (h, st) = fs::open(dir, path).map_err(|e| e.code)?;
    let mut data = vec![0u8; st.size as usize];
    let mut off = 0;
    while off < data.len() {
        let end = (off + MSG_DATA).min(data.len());
        match fs::read(h, off as u64, &mut data[off..end]) {
            Ok(0) => break,
            Ok(n) => off += n,
            Err(e) => {
                handle_close(h);
                return Err(e.code);
            }
        }
    }
    handle_close(h);
    data.truncate(off);
    Ok(data)
}

/// Start glaze with `console` as its console, the root and the display
/// server; restarted by the kernel if it ends with anything but 0. Returns
/// its task handle.
fn start_glaze(console: u64, root: u64, disp: u64) -> Result<u64, u64> {
    let image = read_file(root, "bin/glaze.kx")?;
    let mut a = spawn_args(&image, "glaze", b"");
    a.flags |= SPAWN_RESTART | SPAWN_MAY_SPAWN; // may spawn if I may
    let mut given = vec![(0, "self"), (console, "console"), (root, "fs"), (disp, "display")];
    // What I was given, under glaze's names for it: the network, /disk,
    // the entropy driver and the time service.
    for (perm, name) in [("network", "net"), ("disk", "diskfs"), ("random", "rng"), ("clock", "time")] {
        if let Some(h) = permission(perm) {
            given.push((h, name));
        }
    }
    for (k, (h, name)) in given.into_iter().enumerate() {
        a.handles[k] = h as u32;
        a.names[k] = handle_name(name);
    }
    let h = spawn(&a);
    if is_err(h) { Err(h) } else { Ok(h) }
}

fn main() {
    let mut buf = [0u8; ARGS_MAX];
    let args = core::str::from_utf8(task_args(&mut buf)).unwrap_or("");
    let nums: Vec<i32> = args.split_whitespace().filter_map(|s| s.parse().ok()).collect();
    let name = args.split_whitespace().find(|s| s.parse::<i32>().is_err()).unwrap_or("clay");
    let Some(t) = Theme::by_name(name) else { return println!("term: no theme {}", name) };
    let (cols, rows) = match nums[..] {
        [c, r, ..] if c > 0 && r > 0 => (c as usize, r as usize),
        [] => (80, 24),
        _ => return println!("usage: term [<cols> <rows> [<x> <y>]] [clay|ember]"),
    };
    let (x, y) = match nums[..] {
        [_, _, x, y, ..] => (x, y),
        _ => (120, 60),
    };
    let (disp, root) = (app_handle("display", 1), app_handle("root", 2));
    let (ui, mono) = match (toolkit::load_font(root, "fonts/inter.ttf"), toolkit::load_font(root, "fonts/mono.ttf")) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return println!("term: {}", e),
    };
    let m = Metrics::new(&mono, t.mono_px);
    let (w, h) = m.size(cols, rows);
    let mut app = match App::new(disp, t, ui, "Terminal", w, h, x, y) {
        Ok(app) => app,
        Err(e) => return println!("term: {}", err_name(e)),
    };
    let (min_w, min_h) = m.size(20, 4);
    app.set_min(min_w, min_h);
    let client = match app.serve("console", R_CALL | R_GRANT, 1) {
        Ok(h) => h,
        Err(e) => return println!("term: {}", err_name(e)),
    };
    let mut term = Term {
        app,
        mono,
        m,
        grid: Grid::new(cols, rows),
        typed: VecDeque::new(),
        readers: VecDeque::new(),
        keys: Keys::default(),
        held: None,
        in_flight: false,
        selecting: false,
        click: (0, 0, 0, 0),
    };
    term.draw_all();
    term.show();
    let glaze = match start_glaze(client, root, disp) {
        Ok(h) => h,
        Err(e) => {
            term.app.close();
            return println!("term: glaze: {}", err_name(e));
        }
    };
    handle_close(client); // glaze has its own
    let (fx, fy) = term.app.place();
    println!("term: surface {}, {}x{} cells at {},{} ({}), glaze started", term.app.id(), cols, rows, fx, fy, t.name);
    loop {
        match term.app.next() {
            Event::Call(r) => term.call(r),
            Event::Frame => term.in_flight = false,
            Event::Shown => term.in_flight = false,
            Event::Resized => term.resized(),
            Event::Tick => term.tick(),
            Event::Close => {
                task_kill(glaze);
                handle_close(glaze);
                term.app.close();
                return println!("term: closed");
            }
            Event::Input(e) => match e.kind {
                input::KEY => term.key(e.code, e.value != 0),
                input::WHEEL => term.grid.scroll(e.value * WHEEL_LINES),
                input::BUTTON if e.code == 1 => term.button(e.value != 0, e.x, e.y),
                display::POINTER if term.selecting => {
                    let (row, col) = term.cell_at(e.x, e.y);
                    term.grid.select_to(row, col);
                }
                display::FOCUS => {
                    if e.value == 0 {
                        term.stop_repeat();
                        term.selecting = false;
                    }
                    term.grid.redraw(); // the cursor, filled or not
                }
                _ => {}
            },
        }
        term.show();
    }
}
