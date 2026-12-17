//! edit: a text editor. `edit <x> <y> [clay|ember] [<path>]`, given the
//! display server (`arg1`), the root directory (`arg2`, which has `fonts/`
//! in it) and, if it has one, `/disk` (`arg3`: the shell passes it), its
//! frame's corner at (x, y), the file at `path` open if one is named.
//!
//! The window has a bar with the file's path, Open and Save, the text
//! (`gfx::editor`: line numbers, the caret, scrolling) and a line of
//! status below. Clicking in the text, or Escape, gives it the keys; in
//! the path, Enter opens it. Ctrl+S saves, Ctrl+O goes to the path. A
//! path is glaze's: `/disk/x` is on the disk, anything else is below the
//! root (which is read-only for most of it). Saving writes a file beside
//! the first and renames it over, so a failed save leaves the old file as
//! it was.
//!
//! Text has to be UTF-8 and at most `gfx::editor::MAX_BYTES`. With changes
//! not saved, a second Open or close asks again before it throws them away.
//! Said on its console: what is opened and saved, and what a warning
//! stopped.
#![no_std]
#![no_main]

use toolkit::gfx::editor::{Editor, MAX_BYTES};
use toolkit::gfx::grid::Metrics;
use toolkit::gfx::widget::{Action, Align, Input, Key, Ui, Widget};
use toolkit::gfx::{Font, Rect, Theme, iround};
use toolkit::{App, Event, Keyboard};
use ulib::alloc::format;
use ulib::alloc::string::{String, ToString};
use ulib::alloc::vec;
use ulib::proto::{display, fs, input};
use ulib::*;

ulib::entry!(main);

const TITLE: &str = "Edit";
/// The window's content at first, in columns and lines of text.
const COLS: i32 = 80;
const ROWS: i32 = 24;
/// The status line's height.
const STATUS_H: i32 = 28;
/// The room around the bar's widgets.
const BAR_PAD: i32 = 8;
/// Key repeat: after this long held, then every REPEAT_US.
const REPEAT_DELAY_NS: u64 = 500_000_000;
const REPEAT_US: u64 = 33_000;

struct Edit {
    app: App,
    mono: Font,
    m: Metrics,
    kb: Keyboard,
    bar: Ui,
    path_id: usize,
    open_id: usize,
    save_id: usize,
    ed: Editor,
    /// The file open (the path as typed; "" for none).
    file: String,
    root: u64,
    disk: u64,
    /// What the status line says besides the position.
    msg: String,
    /// The path the next Open was warned about (it throws away changes),
    /// and whether the next close was.
    warned: Option<String>,
    warned_close: bool,
    status: Rect,
    /// The key held for repeat, and when it next repeats (ns).
    held: Option<(u16, Input, u64)>,
}

/// Where `path` is: the directory handle to ask, and the path below it.
fn resolve(path: &str, root: u64, disk: u64) -> Result<(u64, String), &'static str> {
    let p = path.trim().trim_start_matches('/');
    if p.is_empty() {
        return Err("no path");
    }
    match p.strip_prefix("disk") {
        Some(rest) if rest.starts_with('/') && rest.len() > 1 => {
            if disk == 0 { Err("no /disk") } else { Ok((disk, rest.trim_start_matches('/').to_string())) }
        }
        Some("") => Err("/disk is a directory"),
        _ => Ok((root, p.to_string())),
    }
}

/// The file at `path`, as text.
fn read_text(dir: u64, rel: &str) -> Result<String, String> {
    let (h, st) = fs::open(dir, rel).map_err(|e| e.to_string())?;
    let result = (|| {
        if st.kind != abi::fs::KIND_FILE {
            return Err(String::from("not a file"));
        }
        if st.size as usize > MAX_BYTES {
            return Err(format!("too big ({} KiB at most)", MAX_BYTES / 1024));
        }
        let mut data = vec![0u8; st.size as usize];
        let mut off = 0;
        while off < data.len() {
            let end = (off + MSG_DATA).min(data.len());
            match fs::read(h, off as u64, &mut data[off..end]) {
                Ok(0) => break,
                Ok(n) => off += n,
                Err(e) => return Err(e.to_string()),
            }
        }
        data.truncate(off);
        String::from_utf8(data).map_err(|_| String::from("not UTF-8 text"))
    })();
    handle_close(h);
    result
}

/// Write `text` to `rel` below `dir`: to a file beside it first, then
/// renamed over it.
fn write_text(dir: u64, rel: &str, text: &str) -> Result<(), String> {
    let tmp = format!("{}.edit-tmp", rel);
    let (h, _) = fs::open_rw(dir, &tmp, fs::CREATE | fs::TRUNC).map_err(|e| e.to_string())?;
    let mut result = Ok(());
    for (i, chunk) in text.as_bytes().chunks(MSG_DATA).enumerate() {
        if let Err(e) = fs::write(h, (i * MSG_DATA) as u64, chunk) {
            result = Err(e.to_string());
            break;
        }
    }
    handle_close(h);
    if result.is_ok() {
        result = fs::rename(dir, &tmp, rel).map_err(|e| e.to_string());
    }
    if result.is_err() {
        let _ = fs::unlink(dir, &tmp);
    }
    result
}

impl Edit {
    fn theme(&self) -> Theme {
        self.app.theme
    }

    /// The window's title: the file's name, `*` if it has changes.
    fn retitle(&mut self) {
        let name = self.file.rsplit('/').next().unwrap_or("");
        let title = match (name.is_empty(), self.ed.modified) {
            (true, false) => String::from(TITLE),
            (true, true) => format!("* - {}", TITLE),
            (false, false) => format!("{} - {}", name, TITLE),
            (false, true) => format!("{}* - {}", name, TITLE),
        };
        self.app.set_title(&title);
    }

    /// Where the bar, the text and the status go in the window's content.
    fn layout(&mut self) {
        let c = self.app.content();
        let t = self.theme();
        let bar_h = self.bar.min_size(&self.app.ui, &t).1;
        self.bar.layout(Rect::new(c.x0, c.y0, c.w(), bar_h), &self.app.ui, &t);
        self.status = Rect::new(c.x0, c.y1 - STATUS_H, c.w(), STATUS_H);
        self.ed.layout(Rect { x0: c.x0, y0: c.y0 + bar_h, x1: c.x1, y1: self.status.y0 }, self.m);
    }

    /// The text has the keys (not the bar).
    fn in_text(&self) -> bool {
        self.bar.focus().is_none()
    }

    fn draw_status(&mut self) {
        let t = self.theme();
        let s = self.status;
        let cv = &mut self.app.canvas;
        cv.fill_rect(s, t.window);
        cv.fill_rect(Rect::new(s.x0, s.y0, s.w(), 1), t.border);
        let ui = &mut self.app.ui;
        let line = ui.line(t.text_px);
        let base = s.y0 + iround((s.h() as f32 + line.ascent + line.descent) / 2.0);
        let (ln, col) = self.ed.position();
        let right = format!("Ln {}, Col {}", ln, col);
        let rx = s.x1 as f32 - 12.0 - ui.measure(t.text_px, &right);
        ui.draw(cv, t.text_px, rx, base, t.muted, &right);
        let left = if !self.msg.is_empty() {
            self.msg.clone()
        } else if self.ed.modified {
            String::from("Unsaved changes")
        } else {
            String::new()
        };
        // What fits before the position.
        let room = rx - (s.x0 + 12) as f32 - 12.0;
        let n = (0..=left.len()).rev().filter(|&n| left.is_char_boundary(n)).find(|&n| ui.measure(t.text_px, &left[..n]) <= room).unwrap_or(0);
        ui.draw(cv, t.text_px, (s.x0 + 12) as f32, base, t.text, &left[..n]);
    }

    /// Draw it all, and show it.
    fn paint(&mut self) {
        let t = self.theme();
        self.bar.draw(&mut self.app.canvas, &mut self.app.ui, &t);
        self.paint_text();
    }

    /// The text and the status: after what the keys or the wheel did.
    fn paint_text(&mut self) {
        let t = self.theme();
        let focused = self.app.focused && self.in_text();
        self.ed.draw(&mut self.app.canvas, &t, &mut self.mono, focused);
        self.draw_status();
        let _ = self.app.present();
    }

    /// Say something on the status line.
    fn say(&mut self, msg: &str) {
        self.msg = String::from(msg);
    }

    /// Open the path in the bar.
    fn open(&mut self) {
        let path = String::from(self.bar.text(self.path_id).trim());
        if self.ed.modified && self.warned.as_deref() != Some(&path) {
            self.warned = Some(path);
            println!("edit: unsaved changes: not opened");
            return self.say("Unsaved changes: Open again to throw them away, or Save");
        }
        self.warned = None;
        let loaded = resolve(&path, self.root, self.disk).map_err(String::from).and_then(|(dir, rel)| read_text(dir, &rel));
        match loaded {
            Ok(text) => {
                self.ed.load(&text);
                self.layout();
                self.file = path;
                self.bar.set_focus(None);
                let (bytes, lines) = (self.ed.len_bytes(), self.ed.line_count());
                println!("edit: opened {} ({} bytes, {} lines)", self.file, bytes, lines);
                self.say(&format!("Opened {} ({} lines)", self.file, lines));
            }
            Err(e) => {
                println!("edit: {}: {}", path, e);
                self.say(&format!("{}: {}", path, e));
            }
        }
        self.retitle();
    }

    /// Save to the path in the bar.
    fn save(&mut self) {
        let path = String::from(self.bar.text(self.path_id).trim());
        let text = self.ed.text();
        let saved = resolve(&path, self.root, self.disk).map_err(String::from).and_then(|(dir, rel)| write_text(dir, &rel, &text));
        match saved {
            Ok(()) => {
                self.ed.modified = false;
                self.file = path;
                self.warned = None;
                self.warned_close = false;
                println!("edit: saved {} ({} bytes)", self.file, text.len());
                self.say(&format!("Saved {} ({} bytes)", self.file, text.len()));
            }
            Err(e) => {
                println!("edit: {}: {}", path, e);
                self.say(&format!("Not saved: {}: {}", path, e));
            }
        }
        self.retitle();
    }

    /// An input of the window: to the bar or to the text.
    fn input(&mut self, i: Input) {
        let t = self.theme();
        let before = self.ed.modified;
        match i {
            Input::Ctrl('s') => self.save(),
            Input::Ctrl('o') => {
                self.bar.set_focus(Some(self.path_id));
                self.say("Type a path, then Enter");
            }
            Input::Ctrl(_) => {}
            Input::Press(x, y) if self.ed.contains(x, y) => {
                self.bar.set_focus(None);
                self.ed.input(i);
            }
            Input::Wheel(x, y, _) => {
                if self.ed.contains(x, y) {
                    self.ed.input(i);
                }
            }
            Input::Key(Key::Escape) => self.bar.set_focus(None),
            Input::Char(_) | Input::Key(_) if self.in_text() => {
                if self.ed.input(i) && self.ed.modified {
                    // What was said is old news once the text changes.
                    self.msg.clear();
                    self.warned = None;
                    self.warned_close = false;
                }
            }
            _ => match self.bar.input(i, &self.app.ui, &t) {
                Some(Action::Clicked(id)) if id == self.open_id => self.open(),
                Some(Action::Clicked(id)) if id == self.save_id => self.save(),
                Some(Action::Submitted(id)) if id == self.path_id => self.open(),
                _ => {}
            },
        }
        if self.ed.modified != before {
            self.retitle();
        }
        self.bar.draw_changed(&mut self.app.canvas, &mut self.app.ui, &t);
        self.paint_text();
    }

    /// A key of the window: the keyboard's input, repeated while it's held.
    fn key(&mut self, e: &input::Event) {
        let Some(i) = self.kb.input(e, self.app.content()) else {
            if e.value == 0 && self.held.is_some_and(|(k, _, _)| k == e.code) {
                self.stop_repeat();
            }
            return;
        };
        self.input(i);
        if matches!(i, Input::Char(_) | Input::Key(_)) && !matches!(i, Input::Key(Key::Escape | Key::Tab | Key::BackTab)) {
            self.held = Some((e.code, i, now_ns() + REPEAT_DELAY_NS));
            self.app.set_tick(REPEAT_US);
        }
    }

    fn stop_repeat(&mut self) {
        if self.held.take().is_some() {
            self.app.set_tick(0);
        }
    }

    fn tick(&mut self) {
        let now = now_ns();
        if let Some((k, i, due)) = self.held
            && now >= due
        {
            self.input(i);
            self.held = Some((k, i, now + REPEAT_US * 1000));
        }
    }
}

fn main() {
    let mut buf = [0u8; ARGS_MAX];
    let args = core::str::from_utf8(task_args(&mut buf)).unwrap_or("");
    let mut words = args.split_whitespace();
    let mut num = || words.next().and_then(|s| s.parse::<i32>().ok());
    let (Some(x), Some(y)) = (num(), num()) else {
        return println!("usage: edit <x> <y> [clay|ember] [<path>]");
    };
    let mut rest = args.split_whitespace().skip(2).peekable();
    let t = match rest.peek().and_then(|w| Theme::by_name(w)) {
        Some(t) => {
            rest.next();
            t
        }
        None => toolkit::gfx::theme::CLAY,
    };
    let start = rest.next().unwrap_or("");
    let (disp, root, disk) = (handle("arg1"), handle("arg2"), handle("arg3"));
    let (ui, mono) = match (toolkit::load_font(root, "fonts/inter.ttf"), toolkit::load_font(root, "fonts/mono.ttf")) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return println!("edit: {}", e),
    };
    let m = Metrics::new(&mono, t.mono_px);

    let mut bar = Ui::new();
    bar.pad = BAR_PAD;
    let ids = bar.row(Align::Stretch, 0, [Widget::field("Path, such as /disk/notes.txt"), Widget::button("Open", false), Widget::button("Save", true)]);
    // The content: the bar, COLS x ROWS of text, the status line.
    let bar_h = bar.min_size(&ui, &t).1;
    let (tw, th) = Editor::size_for(COLS as usize, ROWS as usize, m);
    let (min_tw, min_th) = Editor::size_for(20, 4, m);
    let (w, h) = (tw.max(bar.min_size(&ui, &t).0), bar_h + th + STATUS_H);
    let mut app = match App::new(disp, t, ui, TITLE, w, h, x, y) {
        Ok(app) => app,
        Err(e) => return println!("edit: {}", err_name(e)),
    };
    app.set_min(min_tw.max(bar.min_size(&app.ui, &t).0), bar_h + min_th + STATUS_H);
    let mut e = Edit {
        app,
        mono,
        m,
        kb: Keyboard::default(),
        bar,
        path_id: ids[0],
        open_id: ids[1],
        save_id: ids[2],
        ed: Editor::new(),
        file: String::new(),
        root,
        disk,
        msg: String::new(),
        warned: None,
        warned_close: false,
        status: Rect::new(0, 0, 0, 0),
        held: None,
    };
    e.bar.set_text(e.path_id, start);
    e.layout();
    if !start.is_empty() {
        e.open();
    } else {
        e.bar.set_focus(Some(e.path_id));
    }
    e.paint();
    if let Err(err) = e.app.present() {
        return println!("edit: {}", err_name(err));
    }
    let (px, py) = e.app.place();
    println!("edit: surface {}, {}x{} at {},{} ({})", e.app.id(), w, h, px, py, t.name);
    loop {
        match e.app.next() {
            Event::Resized => {
                e.layout();
                e.paint();
            }
            Event::Tick => e.tick(),
            Event::Close => {
                if e.ed.modified && !e.warned_close {
                    e.warned_close = true;
                    println!("edit: unsaved changes: not closed");
                    e.say("Unsaved changes: close again to throw them away, or Save");
                    e.paint_text();
                    continue;
                }
                e.app.close();
                return println!("edit: closed");
            }
            Event::Input(ev) => {
                if ev.kind == display::FOCUS && ev.value == 0 {
                    e.stop_repeat();
                }
                if ev.kind == input::KEY {
                    e.key(&ev);
                } else if let Some(i) = e.kb.input(&ev, e.app.content()) {
                    e.input(i);
                }
            }
            _ => {}
        }
    }
}
