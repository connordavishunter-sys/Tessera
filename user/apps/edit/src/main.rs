//! edit: a text editor. `edit [<cols> <rows> [<x> <y>]] [clay|ember] [path]` (or
//! `... -- <path>` for a path with spaces or one that looks like a number),
//! given the display server (`arg1`) and the root directory (`arg2`), as the
//! shell's apps are, and the documents folder if it was allowed
//! (`documents`).
//!
//! The text is `edit::Editor` (the crate with the model and its tests); this
//! is the window around it: JetBrains Mono in a grid of cells with line
//! numbers, the selection and the caret, and a status line under the text
//! that is also where it asks for a file name, a search or a line number.
//!
//! Keys (Ctrl, or Shift to extend a selection):
//!
//! | | |
//! |---|---|
//! | arrows, Home, End, PgUp, PgDn | move (Ctrl: by word, to the ends of the text) |
//! | Backspace, Delete | delete (Ctrl: a word) |
//! | Tab, Shift+Tab | indent, or move the selected lines in or out |
//! | Ctrl+S, Ctrl+Shift+S, Ctrl+O, Ctrl+N | save, save as, open, new (a file picker asks which file) |
//! | Ctrl+Z, Ctrl+Y (Shift+Ctrl+Z) | undo, redo |
//! | Ctrl+A, C, X, V | select all, copy, cut, paste (the clipboard is shared with the other programs) |
//! | Ctrl+F, Ctrl+G (Shift) | find; the next (previous) match |
//! | Ctrl+L | go to a line |
//! | Ctrl+Q, the close button | quit (asks if there is unsaved work) |
//!
//! A click puts the caret there, a drag selects, a double click selects a
//! word and a triple click a line; the wheel scrolls.
#![no_std]
#![no_main]

mod files;

use abi::keymap::{Keys, MOD_CTRL, MOD_SHIFT};
use edit_model::{Editor, Pos, View, col_at_vcol, vcol};
use files::Files;
use toolkit::picker::{Mode, Picker, Poll};
use toolkit::gfx::widget::mix;
use toolkit::gfx::grid::Metrics;
use toolkit::gfx::{Font, Rect, Theme, iround};
use toolkit::{App, Event};
use ulib::alloc::format;
use ulib::alloc::string::String;
use ulib::proto::{display, input};
use ulib::*;

ulib::entry!(main);

/// Key repeat: after this long held, then every REPEAT_US.
const REPEAT_DELAY_NS: u64 = 500_000_000;
const REPEAT_US: u64 = 33_000;
/// Lines a notch of the wheel scrolls.
const WHEEL_LINES: i32 = 3;
/// Two presses this close (ns, pixels) are a double click.
const MULTI_NS: u64 = 450_000_000;
const MULTI_PX: i32 = 4;
/// Space around the text.
const PAD: i32 = 6;
/// Longest thing typed into the status line.
const PROMPT_MAX: usize = 200;

// HID usages of the keys that aren't characters.
const K_ENTER: u16 = 0x28;
const K_ESC: u16 = 0x29;
const K_BACKSPACE: u16 = 0x2A;
const K_TAB: u16 = 0x2B;
const K_HOME: u16 = 0x4A;
const K_PGUP: u16 = 0x4B;
const K_DELETE: u16 = 0x4C;
const K_END: u16 = 0x4D;
const K_PGDN: u16 = 0x4E;
const K_RIGHT: u16 = 0x4F;
const K_LEFT: u16 = 0x50;
const K_DOWN: u16 = 0x51;
const K_UP: u16 = 0x52;

/// What the status line is asking, while it is.
#[derive(Clone, PartialEq, Eq)]
enum Ask {
    Find,
    Goto,
    /// Unsaved work is about to go: y to let it.
    Discard(Then),
}

/// What is waiting for the answer to `Ask::Discard`.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Then {
    New,
    Open,
    Quit,
}

struct Prompt {
    ask: Ask,
    input: String,
}

/// Where everything of the window goes.
struct Layout {
    content: Rect,
    gutter: Rect,
    text: Rect,
    status: Rect,
    rows: usize,
    cols: usize,
}

struct Win {
    app: App,
    mono: Font,
    m: Metrics,
    ed: Editor,
    view: View,
    files: Files,
    /// The file picker, while it is open (all input goes to it).
    picker: Option<Picker>,
    /// The file being edited (None: not saved anywhere yet).
    path: Option<String>,
    prompt: Option<Prompt>,
    /// What the status line says when it isn't asking.
    msg: String,
    keys: Keys,
    /// The key held for repeat: its code, character, and when it next repeats.
    held: Option<(u16, Option<u8>, u64)>,
    /// A `present` is not on screen yet.
    in_flight: bool,
    /// Something changed since the last `draw`.
    dirty: bool,
    /// The button is down (dragging a selection).
    mouse: bool,
    /// The last press: when, where, and how many in a row.
    click: (u64, i32, i32, u32),
    /// The last thing searched for.
    query: String,
    quit: bool,
}

impl Win {
    fn layout(&mut self) -> Layout {
        let c = self.app.content();
        let t = self.app.theme;
        let digits = digits(self.ed.line_count()).max(3) as i32;
        let gutter_w = (digits + 2) * self.m.w;
        let status_h = iround(self.app.ui.line(t.text_px).height) + 10;
        let body_h = c.h() - status_h;
        let text = Rect::new(c.x0 + gutter_w + PAD, c.y0 + PAD, (c.w() - gutter_w - 2 * PAD).max(self.m.w), (body_h - 2 * PAD).max(self.m.h));
        Layout {
            content: c,
            gutter: Rect::new(c.x0, c.y0, gutter_w, body_h),
            text,
            status: Rect::new(c.x0, c.y0 + body_h, c.w(), status_h),
            rows: (text.h() / self.m.h).max(1) as usize,
            cols: (text.w() / self.m.w).max(1) as usize,
        }
    }

    fn follow(&mut self) {
        let l = self.layout();
        self.view.clamp(&self.ed);
        self.view.follow(&self.ed, l.rows, l.cols);
        self.dirty = true;
    }

    fn title(&mut self) {
        let name = self.path.as_deref().map_or("untitled", |p| p.rsplit('/').next().unwrap_or(p));
        let t = format!("{}{} - Editor", if self.ed.modified() { "*" } else { "" }, name);
        self.app.set_title(&t);
    }

    fn say(&mut self, s: &str) {
        self.msg = String::from(s);
        self.dirty = true;
    }

    // ---- Drawing

    fn draw(&mut self) {
        let l = self.layout();
        let t = self.app.theme;
        let focused = self.app.focused;
        let (cw, ch) = (self.m.w, self.m.h);
        let cv = &mut self.app.canvas;
        let side = mix(t.window, t.border, 100);
        cv.fill_rect(l.content, t.window);
        cv.fill_rect(l.gutter, side);
        cv.fill_rect(Rect::new(l.gutter.x1 - 1, l.gutter.y0, 1, l.gutter.h()), t.border);

        let cursor = self.ed.cursor();
        let sel = self.ed.selection();
        let (left, cols) = (self.view.left, l.cols);
        for r in 0..l.rows {
            let i = self.view.top + r;
            if i >= self.ed.line_count() {
                break;
            }
            let line = self.ed.line(i);
            let y = l.text.y0 + r as i32 * ch;
            let row = Rect::new(l.text.x0 - PAD + 1, y, l.text.w() + 2 * PAD - 1, ch);
            let cell = |v: usize| l.text.x0 + (v as i32 - left as i32) * cw;
            if sel.is_none() && i == cursor.line && focused {
                cv.fill_rect(row, mix(t.window, t.border, 90));
            }
            if let Some((a, b)) = sel
                && (a.line..=b.line).contains(&i)
            {
                let from = if i == a.line { vcol(line, a.col) } else { 0 };
                // A selection that goes on to the next line includes this
                // line's end: one more cell, so it shows.
                let to = if i == b.line { vcol(line, b.col) } else { vcol(line, line.chars().count()) + 1 };
                let (x0, x1) = (cell(from.max(left)).max(l.text.x0), cell(to.min(left + cols)));
                if x1 > x0 {
                    let c = if focused { mix(t.window, t.accent, 90) } else { mix(t.window, t.muted, 60) };
                    cv.fill_rect(Rect::new(x0, y, x1 - x0, ch), c);
                }
            }
            // The text, a cell at a time, tabs spread to their stops.
            let mut v = 0;
            for c in line.chars() {
                let w = if c == '\t' { (v / edit_model::TAB + 1) * edit_model::TAB - v } else { 1 };
                if v >= left + cols {
                    break;
                }
                if v >= left && c != ' ' && c != '\t' && !c.is_control() {
                    let mut b = [0u8; 4];
                    self.mono.draw(cv, t.mono_px, cell(v) as f32, y + self.m.ascent, t.text, c.encode_utf8(&mut b));
                }
                v += w;
            }
            // The line number, to the right of the gutter.
            let n = format!("{}", i + 1);
            let color = if i == cursor.line { t.text } else { t.muted };
            let x = l.gutter.x1 - cw - n.len() as i32 * cw;
            self.mono.draw(cv, t.mono_px, x as f32, y + self.m.ascent, color, &n);
        }

        // The caret.
        if self.prompt.is_none() && (self.view.top..self.view.top + l.rows).contains(&cursor.line) {
            let v = vcol(self.ed.line(cursor.line), cursor.col);
            if v >= left && v <= left + cols {
                let x = l.text.x0 + (v - left) as i32 * cw;
                let y = l.text.y0 + (cursor.line - self.view.top) as i32 * ch;
                if focused {
                    cv.fill_rect(Rect::new(x, y, 2, ch), t.accent);
                } else {
                    cv.fill_rect(Rect::new(x, y, 1, ch), t.muted);
                }
            }
        }

        // The status line: what it says or asks on the left, where the
        // cursor is on the right.
        let s = l.status;
        cv.fill_rect(s, side);
        cv.fill_rect(Rect::new(s.x0, s.y0, s.w(), 1), t.border);
        let ui = &mut self.app.ui;
        let line = ui.line(t.text_px);
        let base = s.y0 + (s.h() + iround(line.ascent) + iround(line.descent)) / 2;
        let right = format!(
            "Ln {}, Col {}   {} lines{}{}",
            cursor.line + 1,
            cursor.col + 1,
            self.ed.line_count(),
            if self.ed.modified() { "   modified" } else { "" },
            if self.ed.readonly { "   read-only" } else { "" }
        );
        let rw = iround(ui.measure(t.text_px, &right));
        let rx = (s.x1 - PAD - rw).max(s.x0 + PAD);
        ui.draw(cv, t.text_px, rx as f32, base, t.muted, &right);
        let room = (rx - s.x0 - 2 * PAD - 12).max(0);
        match &self.prompt {
            Some(p) => {
                let label = match &p.ask {
                    Ask::Find => "Find: ",
                    Ask::Goto => "Go to line: ",
                    Ask::Discard(_) => "",
                };
                let text = match &p.ask {
                    Ask::Discard(_) => String::from("There is unsaved work. Discard it?  (y / n)"),
                    _ => format!("{}{}", label, p.input),
                };
                // Keep the end of what is typed in view.
                let mut shown = text.as_str();
                while iround(ui.measure(t.text_px, shown)) > room && shown.len() > 1 {
                    shown = &shown[shown.char_indices().nth(1).map_or(shown.len(), |(i, _)| i)..];
                }
                let end = ui.draw(cv, t.text_px, (s.x0 + PAD) as f32, base, t.text, shown);
                if !matches!(p.ask, Ask::Discard(_)) {
                    cv.fill_rect(Rect::new(iround(end) + 1, base - iround(line.ascent), 2, iround(line.height)), t.accent);
                }
            }
            None => {
                let msg = if self.msg.is_empty() { self.path.as_deref().unwrap_or("untitled") } else { self.msg.as_str() };
                let mut shown = msg;
                while iround(ui.measure(t.text_px, shown)) > room && shown.len() > 1 {
                    shown = &shown[shown.char_indices().nth(1).map_or(shown.len(), |(i, _)| i)..];
                }
                ui.draw(cv, t.text_px, (s.x0 + PAD) as f32, base, if self.msg.is_empty() { t.muted } else { t.text }, shown);
            }
        }
    }

    /// Draw what changed and show it, unless the last frame is still on its
    /// way (then this comes again with `Frame`).
    fn show(&mut self) {
        if self.in_flight || !self.dirty {
            return;
        }
        self.dirty = false;
        self.title();
        self.draw();
        if let Some(p) = self.picker.as_mut() {
            let c = self.app.content();
            let t = self.app.theme;
            p.draw(&mut self.app.canvas, c, &t, &mut self.app.ui);
        }
        match self.app.present() {
            Ok(()) => self.in_flight = true,
            Err(e) => println!("edit: {}", err_name(e)),
        }
    }

    // ---- Files

    fn new_text(&mut self) {
        self.ed = Editor::new();
        self.path = None;
        self.view = View::default();
        self.say("new file");
        self.follow();
    }

    fn open(&mut self, path: &str) {
        let (data, rw) = match self.files.read(path) {
            Ok(x) => x,
            Err(e) => return self.say(&format!("{}: {}", path, e)),
        };
        match Editor::from_bytes(&data) {
            Ok(mut ed) => {
                let lossy = ed.lossy;
                ed.readonly |= !rw;
                self.ed = ed;
                self.path = Some(String::from(path));
                self.view = View::default();
                let lines = self.ed.line_count();
                println!("edit: opened {} ({} lines)", path, lines);
                if lossy {
                    self.say(&format!("{}: not UTF-8, opened read-only", path));
                } else if !rw {
                    self.say(&format!("{}: read-only", path));
                } else {
                    self.say(&format!("opened {} ({} lines)", path, lines));
                }
                self.follow();
            }
            Err(edit_model::LoadError::TooBig) => self.say(&format!("{}: too big to edit", path)),
            Err(edit_model::LoadError::Binary) => self.say(&format!("{}: not a text file", path)),
        }
    }

    fn save(&mut self) {
        match self.path.clone() {
            Some(p) => self.save_to(&p),
            None => self.pick(Mode::Save),
        }
    }

    fn save_to(&mut self, path: &str) {
        if self.ed.lossy {
            return self.say("this file isn't UTF-8: saving would change it");
        }
        let bytes = self.ed.to_bytes();
        match self.files.write(path, &bytes) {
            Ok(()) => {
                self.ed.mark_saved();
                self.ed.readonly = false;
                self.path = Some(String::from(path));
                println!("edit: saved {} ({} bytes)", path, bytes.len());
                self.say(&format!("saved {} ({} bytes)", path, bytes.len()));
            }
            Err(e) => self.say(&format!("can't save {}: {}", path, e)),
        }
    }

    // ---- The status line as a question

    fn ask(&mut self, ask: Ask, input: &str) {
        self.prompt = Some(Prompt { ask, input: String::from(input) });
        self.dirty = true;
    }

    /// Something that would lose unsaved work: ask first if there is any.
    fn guard(&mut self, then: Then) {
        if self.ed.modified() {
            self.ask(Ask::Discard(then), "");
        } else {
            self.go(then);
        }
    }

    fn go(&mut self, then: Then) {
        match then {
            Then::New => self.new_text(),
            Then::Open => self.pick(Mode::Open),
            Then::Quit => self.quit = true,
        }
    }

    /// Open the file picker over the places the editor has, starting in
    /// the folder of the file being edited.
    fn pick(&mut self, mode: Mode) {
        self.stop_repeat();
        let (title, name) = match mode {
            Mode::Open => ("Open a file", String::new()),
            Mode::Save => ("Save as", self.path.as_deref().map_or(String::new(), |p| String::from(toolkit::browse::split(p).1))),
        };
        let (place, dir) = self.path.as_deref().map_or((0, String::new()), |p| self.files.locate(p));
        let mut src = self.files.source();
        let places = self.files.place_names();
        self.picker = Some(Picker::new(mode, title, &mut src, places, place, &dir, &name));
        self.dirty = true;
    }

    /// The picker's answer: the place and path it chose.
    fn picked(&mut self, mode: Mode, place: usize, path: &str) {
        let path = self.files.path_of(place, path);
        match mode {
            Mode::Open => self.open(&path),
            Mode::Save => self.save_to(&path),
        }
    }

    fn answer(&mut self, p: Prompt) {
        let text = p.input.trim();
        match p.ask {
            Ask::Find => {
                if !text.is_empty() {
                    self.query = String::from(text);
                }
                if !self.query.is_empty() {
                    self.find(true);
                }
            }
            Ask::Goto => match text.parse::<usize>() {
                Ok(n) => {
                    self.ed.goto_line(n);
                    self.follow();
                }
                Err(_) => self.say("not a line number"),
            },
            _ => {}
        }
    }

    fn find(&mut self, forward: bool) {
        if self.query.is_empty() {
            return self.ask(Ask::Find, "");
        }
        let q = self.query.clone();
        if self.ed.find(&q, forward) {
            self.say("");
            self.follow();
        } else {
            self.say(&format!("not found: {}", q));
        }
    }

    // ---- Keys

    fn key(&mut self, code: u16, down: bool) {
        let c = self.keys.key(code, down);
        if !down {
            if self.held.is_some_and(|(k, _, _)| k == code) {
                self.stop_repeat();
            }
            return;
        }
        let repeats = self.press(code, c);
        if repeats {
            self.held = Some((code, c, now_ns() + REPEAT_DELAY_NS));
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
        if let Some((k, c, due)) = self.held
            && now >= due
        {
            self.press(k, c);
            self.held = Some((k, c, now + REPEAT_US * 1000));
        }
    }

    /// A key went down; whether holding it repeats.
    fn press(&mut self, code: u16, c: Option<u8>) -> bool {
        self.dirty = true;
        if self.prompt.is_some() {
            return self.press_in_prompt(code, c);
        }
        let ctrl = self.keys.mods & MOD_CTRL != 0;
        let shift = self.keys.mods & MOD_SHIFT != 0;
        let rows = self.layout().rows.saturating_sub(1).max(1);
        if !self.msg.is_empty() {
            self.msg.clear();
        }
        let typed = c.is_some_and(|c| !ctrl && (b' '..=b'~').contains(&c));
        if self.ed.readonly && (typed || matches!(code, K_BACKSPACE | K_DELETE | K_ENTER | K_TAB)) {
            self.say("read-only");
        }
        let ed = &mut self.ed;
        match code {
            K_RIGHT => if ctrl { ed.word_right(shift) } else { ed.right(shift) },
            K_LEFT => if ctrl { ed.word_left(shift) } else { ed.left(shift) },
            K_DOWN => ed.down(shift),
            K_UP => ed.up(shift),
            K_HOME => if ctrl { ed.doc_start(shift) } else { ed.home(shift) },
            K_END => if ctrl { ed.doc_end(shift) } else { ed.end(shift) },
            K_PGUP => ed.page_up(rows, shift),
            K_PGDN => ed.page_down(rows, shift),
            K_DELETE => {
                if ctrl { ed.delete_word_right() } else { ed.delete() };
            }
            K_BACKSPACE => {
                if ctrl { ed.delete_word_left() } else { ed.backspace() };
            }
            K_ENTER => {
                ed.newline();
            }
            K_TAB => {
                ed.tab(shift);
            }
            K_ESC => {
                let c = ed.cursor();
                ed.set_cursor(c, false); // end the selection
            }
            _ => match c {
                Some(c) if ctrl && (1..=26).contains(&c) => return self.command(b'a' + c - 1, shift),
                Some(c) if !ctrl && (b' '..=b'~').contains(&c) => {
                    ed.insert_char(c as char);
                }
                _ => return false,
            },
        }
        self.follow();
        true
    }

    /// Put the editor's clipboard on the system's.
    fn share(&mut self) {
        let text = String::from(self.ed.clipboard());
        if !self.app.copy(&text) {
            self.say("copied, but only for this window");
        }
    }

    /// Ctrl+`key`; false: it doesn't repeat.
    fn command(&mut self, key: u8, shift: bool) -> bool {
        match key {
            b's' if shift => self.pick(Mode::Save),
            b's' => self.save(),
            b'o' => self.guard(Then::Open),
            b'n' => self.guard(Then::New),
            b'q' => self.guard(Then::Quit),
            b'z' if shift => {
                self.ed.redo();
            }
            b'z' => {
                if !self.ed.undo() {
                    self.say("nothing to undo");
                }
            }
            b'y' => {
                if !self.ed.redo() {
                    self.say("nothing to redo");
                }
            }
            b'a' => self.ed.select_all(),
            b'c' => {
                if self.ed.copy() {
                    self.share();
                }
            }
            b'x' => {
                if self.ed.cut() {
                    self.share();
                }
            }
            b'v' => {
                // What any program copied; the editor's own if the display
                // server has none.
                if let Some(s) = self.app.paste() {
                    self.ed.set_clipboard(&s);
                }
                if !self.ed.paste() && self.ed.clipboard().is_empty() {
                    self.say("nothing to paste");
                }
            }
            b'f' => {
                let q = self.ed.selected_text().filter(|t| !t.contains('\n')).unwrap_or_else(|| self.query.clone());
                self.ask(Ask::Find, &q);
            }
            b'g' => self.find(!shift),
            b'l' => self.ask(Ask::Goto, ""),
            _ => {}
        }
        self.follow();
        false
    }

    fn press_in_prompt(&mut self, code: u16, c: Option<u8>) -> bool {
        let Some(p) = self.prompt.as_mut() else { return false };
        if let Ask::Discard(then) = p.ask {
            // Anything but y keeps the work.
            if c.is_some() || code == K_ESC {
                self.prompt = None;
                if matches!(c, Some(b'y' | b'Y')) {
                    // (The text goes only when what replaces it is there:
                    // an Open that fails leaves it.)
                    self.go(then);
                }
            }
            return false;
        }
        match code {
            K_ENTER => {
                if let Some(p) = self.prompt.take() {
                    self.answer(p);
                }
                false
            }
            K_ESC => {
                self.prompt = None;
                false
            }
            K_BACKSPACE => {
                p.input.pop();
                true
            }
            _ => match c {
                Some(c) if (b' '..=b'~').contains(&c) && self.keys.mods & MOD_CTRL == 0 && p.input.len() < PROMPT_MAX => {
                    p.input.push(c as char);
                    true
                }
                _ => false,
            },
        }
    }

    // ---- The mouse

    /// The text position under a point in the canvas, and whether it is in
    /// the text at all (not the status line).
    fn pos_at(&mut self, x: i32, y: i32) -> (Pos, bool) {
        let l = self.layout();
        let row = ((y - l.text.y0).div_euclid(self.m.h)).max(0) as usize;
        let line = (self.view.top + row).min(self.ed.line_count() - 1);
        // The nearest cell boundary: half a cell over.
        let v = ((x - l.text.x0 + self.m.w / 2).div_euclid(self.m.w)).max(0) as usize + self.view.left;
        (Pos::new(line, col_at_vcol(self.ed.line(line), v)), y < l.status.y0)
    }

    fn press_at(&mut self, x: i32, y: i32) {
        let (p, in_text) = self.pos_at(x, y);
        if !in_text {
            return;
        }
        let now = now_ns();
        let (t, cx, cy, n) = self.click;
        let again = now.saturating_sub(t) < MULTI_NS && (x - cx).abs() <= MULTI_PX && (y - cy).abs() <= MULTI_PX;
        let n = if again { n % 3 + 1 } else { 1 };
        self.click = (now, x, y, n);
        let shift = self.keys.mods & MOD_SHIFT != 0;
        match n {
            1 => self.ed.set_cursor(p, shift),
            2 => self.ed.select_word(p),
            _ => {
                self.ed.set_cursor(Pos::new(p.line, 0), false);
                if p.line + 1 < self.ed.line_count() {
                    self.ed.set_cursor(Pos::new(p.line + 1, 0), true);
                } else {
                    self.ed.set_cursor(Pos::new(p.line, usize::MAX), true);
                }
            }
        }
        self.mouse = true;
        self.follow();
    }

    fn drag_to(&mut self, x: i32, y: i32) {
        if self.mouse {
            let (p, _) = self.pos_at(x, y);
            self.ed.set_cursor(p, true);
            self.follow();
        }
    }

    fn input(&mut self, e: input::Event) {
        let c = self.app.content();
        let (x, y) = (e.x + c.x0, e.y + c.y0);
        if self.picker.is_some() {
            return self.picker_input(input::Event { x, y, ..e });
        }
        match e.kind {
            input::KEY => self.key(e.code, e.value != 0),
            display::POINTER => self.drag_to(x, y),
            input::BUTTON if e.code == 1 => {
                if e.value != 0 {
                    self.press_at(x, y);
                } else {
                    self.mouse = false;
                }
            }
            input::WHEEL => {
                self.view.scroll(&self.ed, -e.value * WHEEL_LINES);
                self.dirty = true;
            }
            display::FOCUS => {
                if e.value == 0 {
                    self.stop_repeat();
                    self.mouse = false;
                }
                self.dirty = true;
            }
            display::LEAVE => {}
            _ => {}
        }
    }
}

impl Win {
    /// An event for the picker (positions in the canvas).
    fn picker_input(&mut self, e: input::Event) {
        self.dirty = true;
        if e.kind == display::FOCUS {
            return;
        }
        if e.kind == input::KEY {
            // The editor's own key state sees the releases too, or Ctrl and
            // Shift pressed to open the picker would stay down.
            self.keys.key(e.code, e.value != 0);
        }
        let mut src = self.files.source();
        let Some(p) = self.picker.as_mut() else { return };
        let mode = p.mode;
        match p.event(&mut src, &e, now_ns()) {
            Poll::Pending => {}
            Poll::Cancelled => self.picker = None,
            Poll::Chosen(place, path) => {
                self.picker = None;
                self.picked(mode, place, &path);
            }
        }
    }
}

fn digits(mut n: usize) -> usize {
    let mut d = 1;
    while n >= 10 {
        n /= 10;
        d += 1;
    }
    d
}

fn main() {
    let mut buf = [0u8; ARGS_MAX];
    let args = core::str::from_utf8(task_args(&mut buf)).unwrap_or("");
    let mut nums = ulib::alloc::vec::Vec::new();
    let (mut theme, mut path) = ("clay", None);
    // "... -- some path": everything after the "--" is the path, spaces and all.
    let (args, dashed) = match args.split_once(" -- ") {
        Some((a, p)) => (a, Some(p.trim())),
        None => (args, None),
    };
    for w in args.split_whitespace() {
        if let Ok(n) = w.parse::<i32>() {
            nums.push(n);
        } else if Theme::by_name(w).is_some() {
            theme = w;
        } else if path.is_none() {
            path = Some(w);
        }
    }
    let path = dashed.or(path);
    let Some(t) = Theme::by_name(theme) else { return };
    let (cols, rows) = match nums[..] {
        [c, r, ..] if c > 0 && r > 0 => (c as usize, r as usize),
        [] => (90, 28),
        _ => return println!("usage: edit [<cols> <rows> [<x> <y>]] [clay|ember] [path]"),
    };
    let (x, y) = match nums[..] {
        [_, _, x, y, ..] => (x, y),
        _ => (150, 70),
    };
    let (disp, root) = (app_handle("display", 1), app_handle("root", 2));
    let (ui, mono) = match (toolkit::load_font(root, "fonts/inter.ttf"), toolkit::load_font(root, "fonts/mono.ttf")) {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return println!("edit: {}", e),
    };
    let m = Metrics::new(&mono, t.mono_px);
    let status_h = iround(ui.line(t.text_px).height) + 10;
    // The gutter takes five cells, with three digits.
    let (w, h) = ((cols as i32 + 5) * m.w + 3 * PAD, rows as i32 * m.h + 2 * PAD + status_h);
    let mut app = match App::new(disp, t, ui, "untitled - Editor", w, h, x, y) {
        Ok(app) => app,
        Err(e) => return println!("edit: {}", err_name(e)),
    };
    app.set_min(12 * m.w, 4 * m.h + status_h);
    let files = Files { root, docs: permission("documents").unwrap_or(0), disk: permission("disk").unwrap_or(0) };
    let mut win = Win {
        app,
        mono,
        m,
        ed: Editor::new(),
        view: View::default(),
        files,
        picker: None,
        path: None,
        prompt: None,
        msg: String::new(),
        keys: Keys::default(),
        held: None,
        in_flight: false,
        dirty: true,
        mouse: false,
        click: (0, 0, 0, 0),
        query: String::new(),
        quit: false,
    };
    if let Some(p) = path {
        win.open(p);
    }
    win.show();
    let (fx, fy) = win.app.place();
    println!("edit: surface {}, {}x{} cells at {},{} ({})", win.app.id(), cols, rows, fx, fy, t.name);
    loop {
        match win.app.next() {
            Event::Frame | Event::Shown => win.in_flight = false,
            Event::Resized => {
                win.follow();
            }
            Event::Tick => win.tick(),
            Event::Close => win.guard(Then::Quit),
            Event::Input(e) => win.input(e),
            Event::Call(_) => {}
        }
        if win.quit {
            win.app.close();
            return println!("edit: closed");
        }
        win.show();
    }
}
