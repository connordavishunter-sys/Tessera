//! The file picker: a dialog an app puts over its own window to ask for a
//! file to open or a name to save under. It is the app's own code, so it
//! shows only the places the app was given (`FsSource`), and what it
//! returns is a place and a path in it, for the app to use as it likes.
//!
//! The app gives it every input event while it is open (positions in the
//! canvas), draws it after its own content, and polls the answer:
//! `Poll::Chosen(place, path)` or `Poll::Cancelled`.
//!
//! The dialog is a `FileView`, a name field, and two buttons. Open: a click
//! on a file, or a name typed and Enter, opens it; a folder's name goes into
//! it. Save: a name typed (or a file clicked, to replace it) and Enter; a
//! name that is taken asks first (Enter again). Escape cancels. The
//! keyboard types in the name field; Up and Down move in the list,
//! PageUp/PageDown page, and Backspace on an empty name goes up a folder.

use crate::fileview::{Act, FileView, Key, fit};
use abi::keymap::{Keys, MOD_ALT};
use ulib::alloc::format;
use ulib::alloc::string::String;
use ulib::alloc::vec::Vec;
use browse::{LineEdit, Source, check_name, join};
use gfx::widget::mix;
use gfx::{Canvas, Font, Rect, Theme, iround};
use ulib::proto::{display, input};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Open,
    Save,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Poll {
    Pending,
    /// The place (an index into the places given) and the path in it.
    Chosen(usize, String),
    Cancelled,
}

const KEY_ENTER: u16 = 0x28;
const KEY_ESC: u16 = 0x29;
const KEY_BACKSPACE: u16 = 0x2A;
const KEY_TAB: u16 = 0x2B;
const KEY_HOME: u16 = 0x4A;
const KEY_PGUP: u16 = 0x4B;
const KEY_DELETE: u16 = 0x4C;
const KEY_END: u16 = 0x4D;
const KEY_PGDN: u16 = 0x4E;
const KEY_RIGHT: u16 = 0x4F;
const KEY_LEFT: u16 = 0x50;
const KEY_DOWN: u16 = 0x51;
const KEY_UP: u16 = 0x52;

pub struct Picker {
    pub mode: Mode,
    title: String,
    pub view: FileView,
    pub name: LineEdit,
    keys: Keys,
    /// What to tell the person (an error, or the question about replacing).
    pub msg: String,
    /// The file the next Enter would replace.
    confirm: Option<String>,
    /// Per place: whether it can be saved to.
    writable: Vec<bool>,
    dialog: Rect,
    list: Rect,
    field: Rect,
    ok: Rect,
    cancel: Rect,
    /// Not answered yet; `poll` is taken once.
    done: Option<Poll>,
}

impl Picker {
    /// A dialog for `mode`, called `title`, over `places` (names), starting
    /// in `place` at `path`, with `name` in the name field.
    pub fn new(mode: Mode, title: &str, src: &mut dyn Source, places: Vec<String>, place: usize, path: &str, name: &str) -> Picker {
        let writable = (0..places.len()).map(|i| src.writable(i)).collect();
        let mut view = FileView::new(places);
        if !view.b.go(src, place, path) {
            view.b.go(src, place, "");
        }
        let zero = Rect::new(0, 0, 0, 0);
        Picker {
            mode,
            title: String::from(title),
            view,
            name: LineEdit::new(name),
            keys: Keys::default(),
            msg: String::new(),
            confirm: None,
            writable,
            dialog: zero,
            list: zero,
            field: zero,
            ok: zero,
            cancel: zero,
            done: None,
        }
    }

    pub fn draw(&mut self, cv: &mut Canvas, content: Rect, t: &Theme, ui: &mut Font) {
        let px = t.text_px;
        let lh = iround(ui.line(px).height);
        let w = (content.w() - 40).clamp(300, 680).min(content.w());
        let h = (content.h() - 40).clamp(240, 460).min(content.h());
        let d = Rect::new(content.x0 + (content.w() - w) / 2, content.y0 + (content.h() - h) / 2, w, h);
        self.dialog = d;
        let pad = 12;
        let title_h = lh + 2 * pad;
        let foot_h = lh * 2 + 3 * pad + 8;
        // A frame with a soft edge, so it reads as above the window.
        cv.fill_round_rect(Rect::new(d.x0 - 2, d.y0 - 1, d.w() + 4, d.h() + 5), t.radius, mix(t.window, 0x000000, 40));
        cv.fill_round_rect(d, t.radius, t.window);
        cv.stroke_round_rect(d, t.radius, t.border);
        ui.draw(cv, px, (d.x0 + pad) as f32, d.y0 + pad + iround(ui.line(px).ascent), t.text, &self.title);
        cv.fill_rect(Rect::new(d.x0 + 1, d.y0 + title_h, d.w() - 2, 1), t.border);
        self.list = Rect::new(d.x0 + 1, d.y0 + title_h + 1, d.w() - 2, d.h() - title_h - foot_h - 1);
        self.view.draw(cv, self.list, t, ui, true);
        // The footer: the name field and the buttons.
        let fy = self.list.y1;
        cv.fill_rect(Rect::new(d.x0 + 1, fy, d.w() - 2, 1), t.border);
        let bw = iround(ui.measure(px, "Cancel")) + 28;
        let bh = lh + 12;
        self.cancel = Rect::new(d.x1 - pad - bw, fy + pad, bw, bh);
        self.ok = Rect::new(self.cancel.x0 - 8 - bw, fy + pad, bw, bh);
        self.field = Rect::new(d.x0 + pad, fy + pad, self.ok.x0 - 12 - (d.x0 + pad), bh);
        cv.fill_round_rect(self.field, t.control_radius, t.window);
        cv.stroke_round_rect(self.field, t.control_radius, t.accent);
        let fbase = self.field.y0 + (bh + iround(ui.line(px).ascent) + iround(ui.line(px).descent)) / 2;
        // The name, scrolled left as far as the caret needs.
        let room = self.field.w() - 16;
        let caret = self.name.caret;
        let mut skip = 0;
        let before = |skip: usize| -> String { self.name.text.chars().skip(skip).take(caret - skip).collect() };
        while skip < caret && iround(ui.measure(px, &before(skip))) > room - 2 {
            skip += 1;
        }
        let shown: String = self.name.text.chars().skip(skip).collect();
        ui.draw(cv, px, (self.field.x0 + 8) as f32, fbase, t.text, &fit(ui, px, &shown, room));
        let cx = self.field.x0 + 8 + iround(ui.measure(px, &before(skip))).min(room);
        cv.fill_rect(Rect::new(cx, self.field.y0 + 5, 2, bh - 10), t.accent);
        let label = if self.mode == Mode::Open { "Open" } else { "Save" };
        let can = self.mode == Mode::Open || self.writable.get(self.view.b.place).copied().unwrap_or(false);
        cv.fill_round_rect(self.ok, t.control_radius, if can { t.accent } else { mix(t.window, t.border, 160) });
        let ow = iround(ui.measure(px, label));
        ui.draw(cv, px, (self.ok.x0 + (bw - ow) / 2) as f32, fbase, if can { t.on_accent } else { t.muted }, label);
        cv.stroke_round_rect(self.cancel, t.control_radius, t.border);
        let cw = iround(ui.measure(px, "Cancel"));
        ui.draw(cv, px, (self.cancel.x0 + (bw - cw) / 2) as f32, fbase, t.text, "Cancel");
        // What to say.
        let say = if !self.msg.is_empty() { self.msg.clone() } else { self.view.b.error.clone() };
        if !say.is_empty() {
            let y = self.field.y1 + 8 + iround(ui.line(px).ascent);
            ui.draw(cv, px, (d.x0 + pad) as f32, y, t.accent, &fit(ui, px, &say, d.w() - 2 * pad));
        }
        cv.mark(d);
    }

    /// An input event (positions in the canvas); the answer so far.
    pub fn event(&mut self, src: &mut dyn Source, e: &input::Event, now: u64) -> Poll {
        if let Some(p) = self.done.take() {
            return p;
        }
        match e.kind {
            input::KEY => {
                let c = self.keys.key(e.code, e.value != 0);
                if e.value != 0 {
                    self.key(src, e.code, c);
                }
            }
            input::BUTTON if e.code == 1 && e.value != 0 => self.press(src, e.x, e.y, now),
            input::WHEEL => {
                self.view.wheel(e.value);
            }
            display::FOCUS => {}
            _ => {}
        }
        self.done.take().unwrap_or(Poll::Pending)
    }

    fn press(&mut self, src: &mut dyn Source, x: i32, y: i32, now: u64) {
        let inside = |r: Rect| (r.x0..r.x1).contains(&x) && (r.y0..r.y1).contains(&y);
        self.msg.clear();
        self.confirm = None;
        if inside(self.ok) {
            return self.accept(src);
        }
        if inside(self.cancel) {
            return self.done = Some(Poll::Cancelled);
        }
        if inside(self.field) {
            return;
        }
        if inside(self.list) {
            let act = self.view.press(src, x, y, now);
            self.act(src, act);
        }
    }

    /// What the list said.
    fn act(&mut self, src: &mut dyn Source, act: Act) {
        match act {
            Act::Select(name) => self.name.set(&name),
            Act::Open(place, path) => {
                if self.mode == Mode::Open {
                    self.done = Some(Poll::Chosen(place, path));
                } else {
                    // A double click on a file in Save: ask about replacing it.
                    let name = browse::split(&path).1;
                    self.name.set(name);
                    self.accept(src);
                }
            }
            Act::Redraw | Act::Nothing => {}
        }
    }

    fn key(&mut self, src: &mut dyn Source, code: u16, c: Option<u8>) {
        let confirming = self.confirm.take();
        let alt = self.keys.mods & MOD_ALT != 0;
        self.msg.clear();
        let nav = match code {
            KEY_ESC => return self.done = Some(Poll::Cancelled),
            KEY_ENTER => {
                self.confirm = confirming;
                return self.accept(src);
            }
            KEY_UP if alt => Some(Key::Backspace),
            KEY_UP => Some(Key::Up),
            KEY_DOWN => Some(Key::Down),
            KEY_PGUP => Some(Key::PageUp),
            KEY_PGDN => Some(Key::PageDown),
            _ => None,
        };
        if let Some(k) = nav {
            let act = self.view.key(src, k);
            return self.act(src, act);
        }
        match code {
            KEY_BACKSPACE if self.name.text.is_empty() => {
                self.view.key(src, Key::Backspace);
            }
            KEY_BACKSPACE => self.name.backspace(),
            KEY_DELETE => self.name.delete(),
            KEY_LEFT => self.name.left(),
            KEY_RIGHT => self.name.right(),
            KEY_HOME => self.name.home(),
            KEY_END => self.name.end(),
            KEY_TAB => {}
            _ => {
                if let Some(c) = c.filter(|&c| (b' '..=b'~').contains(&c)) {
                    self.name.insert(c as char);
                }
            }
        }
    }

    /// Enter or the button: act on the name in the field.
    fn accept(&mut self, src: &mut dyn Source) {
        let name = String::from(self.name.text.trim());
        let b = &mut self.view.b;
        // Nothing typed: Open takes what is selected; a folder is entered.
        if name.is_empty() {
            if self.mode == Mode::Open {
                let act = self.view.activate(src);
                self.act(src, act);
            } else {
                self.msg = String::from("type a name to save under");
            }
            return;
        }
        if let Err(e) = check_name(&name) {
            self.msg = String::from(e);
            return;
        }
        let existing = b.entries.iter().find(|e| e.name == name).cloned();
        match (existing, self.mode) {
            (Some(e), _) if e.dir => {
                let path = join(&b.path, &name);
                if b.go(src, b.place, &path) {
                    self.name.set("");
                    self.view.top = 0;
                }
            }
            (Some(_), Mode::Open) | (None, Mode::Save) | (Some(_), Mode::Save) => {
                if self.mode == Mode::Save {
                    if !src.writable(b.place) {
                        self.msg = format!("{} is read-only: pick another place", b.places[b.place]);
                        return;
                    }
                    if b.entries.iter().any(|e| e.name == name) && self.confirm.as_deref() != Some(name.as_str()) {
                        self.msg = format!("{} exists: Enter again to replace it", name);
                        self.confirm = Some(name);
                        return;
                    }
                }
                self.done = Some(Poll::Chosen(b.place, join(&b.path, &name)));
            }
            (None, Mode::Open) => self.msg = format!("{}: no such file", name),
        }
    }
}
