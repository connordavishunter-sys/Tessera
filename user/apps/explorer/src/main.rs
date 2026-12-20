//! explorer: a file explorer. `explorer [<w> <h> [<x> <y>]] [clay|ember]`,
//! the size of the window's content in pixels, given the display server
//! (`arg1`) and the root directory (`arg2`), as the shell's apps are, and
//! the documents folder and the disk if it was allowed.
//!
//! It shows the places it has (Documents, Disk, and the System's files,
//! which are read-only) and the folder in one of them as a list
//! (`toolkit::fileview`): click to select, double click or Enter to open
//! (a folder is entered; a file is opened in the editor, which it starts),
//! Backspace or "Up" to go up. A folder can be made (Ctrl+Shift+N, or the
//! button), and a file or folder renamed (F2) or removed (Delete, then y;
//! a folder must be empty). F5 lists the folder again, Ctrl+H shows or
//! hides names that begin with a dot, Ctrl+Q quits. Ctrl+C or Ctrl+X takes
//! the selected file or folder (a folder with all in it), and Ctrl+V puts it
//! in the folder being shown: a copy, or (cut) a move, under a new name if
//! the name is taken. Between places it copies and then removes; within one
//! it renames. (The copy is made while the window waits.)
#![no_std]
#![no_main]

use abi::keymap::{Keys, MOD_CTRL, MOD_SHIFT};
use toolkit::browse::Clip;
use toolkit::fileview::{Act, FileView, Key};
use toolkit::fsource::FsSource;
use toolkit::gfx::widget::mix;
use toolkit::gfx::{Rect, iround};
use toolkit::{App, Event};
use ulib::alloc::format;
use ulib::alloc::string::String;
use ulib::alloc::vec;
use ulib::alloc::vec::Vec;
use ulib::proto::{display, fs, input};
use ulib::*;

ulib::entry!(main);

/// Key repeat: after this long held, then every REPEAT_US.
const REPEAT_DELAY_NS: u64 = 500_000_000;
const REPEAT_US: u64 = 33_000;

const K_C: u16 = 0x06;
const K_H: u16 = 0x0B;
const K_N: u16 = 0x11;
const K_Q: u16 = 0x14;
const K_V: u16 = 0x19;
const K_X: u16 = 0x1B;
const K_ENTER: u16 = 0x28;
const K_ESC: u16 = 0x29;
const K_BACKSPACE: u16 = 0x2A;
const K_F2: u16 = 0x3B;
const K_F5: u16 = 0x3E;
const K_HOME: u16 = 0x4A;
const K_PGUP: u16 = 0x4B;
const K_DELETE: u16 = 0x4C;
const K_END: u16 = 0x4D;
const K_PGDN: u16 = 0x4E;
const K_RIGHT: u16 = 0x4F;
const K_LEFT: u16 = 0x50;
const K_DOWN: u16 = 0x51;
const K_UP: u16 = 0x52;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Place {
    Docs,
    Disk,
    Root,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Button {
    NewFolder,
    Rename,
    Copy,
    Cut,
    Paste,
    Delete,
}

const BUTTONS: [(Button, &str); 6] = [
    (Button::NewFolder, "New folder"),
    (Button::Rename, "Rename"),
    (Button::Copy, "Copy"),
    (Button::Cut, "Cut"),
    (Button::Paste, "Paste"),
    (Button::Delete, "Delete"),
];

struct Win {
    app: App,
    view: FileView,
    src: FsSource,
    kinds: Vec<Place>,
    handles: Handles,
    msg: String,
    /// The entry Delete asked about: y removes it.
    confirm: Option<String>,
    /// What Copy or Cut took, for Paste.
    clip: Option<Clip>,
    keys: Keys,
    held: Option<(u16, u64)>,
    in_flight: bool,
    dirty: bool,
    quit: bool,
    /// Where the buttons are, from the last draw.
    buttons: Vec<(Rect, Button)>,
}

struct Handles {
    disp: u64,
    root: u64,
    docs: u64,
    disk: u64,
}

impl Win {
    fn status_h(&self) -> i32 {
        let t = &self.app.theme;
        iround(self.app.ui.line(t.text_px).height) + 16
    }

    fn view_rect(&self) -> Rect {
        let c = self.app.content();
        Rect::new(c.x0, c.y0, c.w(), c.h() - self.status_h())
    }

    fn draw(&mut self) {
        let t = self.app.theme;
        let c = self.app.content();
        let area = self.view_rect();
        self.view.follow();
        let focused = self.app.focused;
        self.view.draw(&mut self.app.canvas, area, &t, &mut self.app.ui, focused);
        // The status bar: what to say, and the buttons.
        let s = Rect::new(c.x0, area.y1, c.w(), c.y1 - area.y1);
        let px = t.text_px;
        let cv = &mut self.app.canvas;
        let ui = &mut self.app.ui;
        cv.fill_rect(s, mix(t.window, t.border, 90));
        cv.fill_rect(Rect::new(s.x0, s.y0, s.w(), 1), t.border);
        let line = ui.line(px);
        let base = s.y0 + (s.h() + iround(line.ascent) + iround(line.descent)) / 2;
        self.buttons.clear();
        let mut x = s.x1 - 8;
        for &(b, label) in BUTTONS.iter().rev() {
            let w = iround(ui.measure(px, label)) + 20;
            let r = Rect::new(x - w, s.y0 + 4, w, s.h() - 8);
            x = r.x0 - 6;
            let on = match b {
                Button::NewFolder => true,
                Button::Paste => self.clip.is_some(),
                _ => self.view.b.sel.is_some(),
            };
            cv.stroke_round_rect(r, t.control_radius, t.border);
            ui.draw(cv, px, (r.x0 + 10) as f32, base, if on { t.text } else { t.muted }, label);
            self.buttons.push((r, b));
        }
        let text = if let Some(name) = &self.confirm {
            format!("Delete {}?  (y / n)", name)
        } else if !self.msg.is_empty() {
            self.msg.clone()
        } else if !self.view.b.error.is_empty() {
            self.view.b.error.clone()
        } else {
            let n = self.view.b.entries.len();
            match self.view.b.selected() {
                Some(e) if e.dir => format!("{}: a folder with {} items", e.name, e.size),
                Some(e) => format!("{}: {}", e.name, browse_size(e.size)),
                None => format!("{} item{}", n, if n == 1 { "" } else { "s" }),
            }
        };
        let room = (x - s.x0 - 16).max(0);
        ui.draw(cv, px, (s.x0 + 10) as f32, base, if self.confirm.is_some() { t.accent } else { t.text }, &toolkit::fileview::fit(ui, px, &text, room));
        cv.mark(s);
    }

    fn show(&mut self) {
        if self.in_flight || !self.dirty {
            return;
        }
        self.dirty = false;
        self.draw();
        match self.app.present() {
            Ok(()) => self.in_flight = true,
            Err(e) => println!("explorer: {}", err_name(e)),
        }
    }

    fn say(&mut self, s: &str) {
        self.msg = String::from(s);
        self.dirty = true;
    }

    /// The path of `path` in `place`, as the editor spells it.
    fn editor_path(&self, place: usize, path: &str) -> String {
        match self.kinds[place] {
            Place::Docs => String::from(path),
            Place::Disk => format!("/disk/{}", path),
            Place::Root => format!("/{}", path),
        }
    }

    /// Start the editor on a file.
    fn open_file(&mut self, place: usize, path: &str) {
        let target = self.editor_path(place, path);
        match start_editor(&self.handles, &target) {
            Ok(()) => {
                println!("explorer: opened {} in the editor", target);
                self.say(&format!("opened {} in the editor", path));
            }
            Err(e) => self.say(&format!("can't start the editor: {}", e)),
        }
    }

    fn act(&mut self, act: Act) {
        self.dirty = true;
        match act {
            Act::Open(place, path) => self.open_file(place, &path),
            Act::Select(_) | Act::Redraw => self.msg.clear(),
            Act::Nothing => {}
        }
    }

    fn new_folder(&mut self) {
        match self.view.b.new_folder(&mut self.src) {
            Ok(_) => {
                self.view.follow();
                self.view.start_rename(); // name it right away
                self.msg.clear();
            }
            Err(e) => self.say(&e),
        }
        self.dirty = true;
    }

    fn paste(&mut self) {
        let Some(clip) = self.clip.clone() else { return self.say("nothing was copied or cut") };
        match self.view.b.paste(&mut self.src, &clip) {
            Ok(name) => {
                self.view.follow();
                if clip.cut {
                    self.clip = None; // moved: it isn't where it was
                }
                println!("explorer: {} {}", if clip.cut { "moved" } else { "copied" }, name);
                self.say(&format!("{} {}", if clip.cut { "moved" } else { "pasted" }, name));
            }
            Err(e) => self.say(&format!("can't paste: {}", e)),
        }
    }

    fn delete(&mut self) {
        match self.view.b.selected() {
            Some(e) => self.confirm = Some(e.name.clone()),
            None => self.say("nothing is selected"),
        }
        self.dirty = true;
    }

    fn command(&mut self, b: Button) {
        self.msg.clear();
        match b {
            Button::NewFolder => self.new_folder(),
            Button::Rename => {
                if !self.view.start_rename() {
                    self.say("nothing is selected");
                }
            }
            Button::Copy | Button::Cut => {
                let cut = b == Button::Cut;
                match self.view.b.sel.and_then(|i| self.view.b.take(i, cut)) {
                    Some(c) => {
                        let name = toolkit::browse::split(&c.path).1;
                        let what = if cut { "cut" } else { "copied" };
                        let msg = format!("{} {}: open a folder and Paste", what, name);
                        self.clip = Some(c);
                        self.say(&msg);
                    }
                    None => self.say("nothing is selected"),
                }
            }
            Button::Paste => self.paste(),
            Button::Delete => self.delete(),
        }
        self.dirty = true;
    }

    // ---- Keys

    fn key(&mut self, code: u16, down: bool) {
        let c = self.keys.key(code, down);
        if !down {
            if self.held.is_some_and(|(k, _)| k == code) {
                self.held = None;
                self.app.set_tick(0);
            }
            return;
        }
        if self.press(code, c) && matches!(code, K_UP | K_DOWN | K_PGUP | K_PGDN) {
            self.held = Some((code, now_ns() + REPEAT_DELAY_NS));
            self.app.set_tick(REPEAT_US);
        }
    }

    fn tick(&mut self) {
        let now = now_ns();
        if let Some((k, due)) = self.held
            && now >= due
        {
            self.press(k, None);
            self.held = Some((k, now + REPEAT_US * 1000));
        }
    }

    /// A key went down; whether it was used.
    fn press(&mut self, code: u16, c: Option<u8>) -> bool {
        self.dirty = true;
        let ctrl = self.keys.mods & MOD_CTRL != 0;
        let shift = self.keys.mods & MOD_SHIFT != 0;
        if let Some(name) = self.confirm.take() {
            if matches!(c, Some(b'y' | b'Y')) {
                match self.view.b.sel {
                    Some(i) if self.view.b.entries.get(i).is_some_and(|e| e.name == name) => match self.view.b.remove(&mut self.src, i) {
                        Ok(()) => self.say(&format!("removed {}", name)),
                        Err(e) => self.say(&format!("can't remove {}: {}", name, e)),
                    },
                    _ => self.say("the selection changed: nothing removed"),
                }
            }
            return true;
        }
        self.msg.clear();
        if self.view.rename.is_some() {
            let key = match code {
                K_ENTER => Some(Key::Enter),
                K_ESC => Some(Key::Escape),
                K_BACKSPACE => Some(Key::Backspace),
                K_DELETE => Some(Key::Delete),
                K_LEFT => Some(Key::Left),
                K_RIGHT => Some(Key::Right),
                K_HOME => Some(Key::Home),
                K_END => Some(Key::End),
                _ => c.filter(|&c| (b' '..=b'~').contains(&c) && !ctrl).map(|c| Key::Char(c as char)),
            };
            if let Some(k) = key {
                let act = self.view.key(&mut self.src, k);
                self.act(act);
            }
            return true;
        }
        let nav = match code {
            K_UP => Some(Key::Up),
            K_DOWN => Some(Key::Down),
            K_PGUP => Some(Key::PageUp),
            K_PGDN => Some(Key::PageDown),
            K_HOME => Some(Key::Home),
            K_END => Some(Key::End),
            K_ENTER => Some(Key::Enter),
            K_BACKSPACE => Some(Key::Backspace),
            K_LEFT => Some(Key::Left),
            K_RIGHT => Some(Key::Right),
            _ => None,
        };
        if let Some(k) = nav {
            let act = self.view.key(&mut self.src, k);
            self.act(act);
            return true;
        }
        match code {
            K_F2 => self.command(Button::Rename),
            K_DELETE => self.command(Button::Delete),
            K_F5 => self.view.b.refresh(&mut self.src),
            K_N if ctrl && shift => self.command(Button::NewFolder),
            K_H if ctrl => {
                self.view.b.hidden = !self.view.b.hidden;
                self.view.b.refresh(&mut self.src);
            }
            K_Q if ctrl => self.quit = true,
            K_C if ctrl => self.command(Button::Copy),
            K_X if ctrl => self.command(Button::Cut),
            K_V if ctrl => self.command(Button::Paste),
            _ => return false,
        }
        true
    }

    fn input(&mut self, e: input::Event) {
        let c = self.app.content();
        let (x, y) = (e.x + c.x0, e.y + c.y0);
        match e.kind {
            input::KEY => self.key(e.code, e.value != 0),
            input::BUTTON if e.code == 1 && e.value != 0 => {
                if let Some(&(_, b)) = self.buttons.iter().find(|(r, _)| (r.x0..r.x1).contains(&x) && (r.y0..r.y1).contains(&y)) {
                    self.confirm = None;
                    return self.command(b);
                }
                self.confirm = None;
                let act = self.view.press(&mut self.src, x, y, now_ns());
                self.act(act);
            }
            input::WHEEL => {
                let act = self.view.wheel(e.value);
                self.act(act);
            }
            display::FOCUS => {
                if e.value == 0 {
                    self.held = None;
                    self.app.set_tick(0);
                }
                self.dirty = true;
            }
            _ => {}
        }
    }
}

fn browse_size(n: u64) -> String {
    toolkit::browse::human_size(n)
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

/// Start the editor on `path` (as it spells paths), with the handles it
/// needs: the display server, the root (read-only), and the folders it was
/// given.
fn start_editor(h: &Handles, path: &str) -> Result<(), &'static str> {
    let image = read_file(h.root, "bin/edit.kx").map_err(|_| "bin/edit.kx isn't there")?;
    let args = format!("90 28 220 110 -- {}", path);
    let mut a = spawn_args(&image, "edit", args.as_bytes());
    let ro = R_CLIENT & !proto::fs::R_WRITE;
    // (And my console, so what the editor prints goes where mine does.)
    let mine = [(h.disp, R_CLIENT, "display"), (h.root, ro, "root"), (h.docs, R_CLIENT, "documents"), (h.disk, R_CLIENT, "disk"), (handle("console"), R_CALL | R_GRANT, "console")];
    let mut dups = Vec::new();
    for (k, &(src, rights, name)) in mine.iter().enumerate() {
        if src == 0 {
            continue;
        }
        let d = handle_dup(src, rights);
        if is_err(d) {
            continue;
        }
        a.handles[k] = d as u32;
        a.names[k] = handle_name(name);
        dups.push(d);
    }
    let t = spawn(&a);
    for d in dups {
        handle_close(d);
    }
    if is_err(t) {
        return Err("it wouldn't start");
    }
    handle_close(t);
    Ok(())
}

fn main() {
    let mut buf = [0u8; ARGS_MAX];
    let args = core::str::from_utf8(task_args(&mut buf)).unwrap_or("");
    let nums: Vec<i32> = args.split_whitespace().filter_map(|s| s.parse().ok()).collect();
    let name = args.split_whitespace().find(|s| s.parse::<i32>().is_err()).unwrap_or("clay");
    let Some(t) = toolkit::gfx::Theme::by_name(name) else { return println!("explorer: no theme {}", name) };
    let (w, h) = match nums[..] {
        [w, h, ..] if w >= 320 && h >= 200 => (w, h),
        [] => (720, 460),
        _ => return println!("usage: explorer [<w> <h> [<x> <y>]] [clay|ember]"),
    };
    let (x, y) = match nums[..] {
        [_, _, x, y, ..] => (x, y),
        _ => (140, 90),
    };
    let (disp, root) = (app_handle("display", 1), app_handle("root", 2));
    let docs = permission("documents").unwrap_or(0);
    let disk = permission("disk").unwrap_or(0);
    let ui = match toolkit::load_font(root, "fonts/inter.ttf") {
        Ok(f) => f,
        Err(e) => return println!("explorer: {}", e),
    };
    let mut app = match App::new(disp, t, ui, "Files", w, h, x, y) {
        Ok(app) => app,
        Err(e) => return println!("explorer: {}", err_name(e)),
    };
    app.set_min(320, 200);
    let mut kinds = Vec::new();
    let mut places = Vec::new();
    let mut names = Vec::new();
    for (kind, handle, writable, label) in [(Place::Docs, docs, true, "Documents"), (Place::Disk, disk, true, "Disk"), (Place::Root, root, false, "System")] {
        if handle != 0 {
            kinds.push(kind);
            places.push((handle, writable));
            names.push(String::from(label));
        }
    }
    let mut src = FsSource { places };
    let mut view = FileView::new(names);
    view.b.go(&mut src, 0, "");
    let mut win = Win {
        app,
        view,
        src,
        kinds,
        handles: Handles { disp, root, docs, disk },
        msg: String::new(),
        confirm: None,
        clip: None,
        keys: Keys::default(),
        held: None,
        in_flight: false,
        dirty: true,
        quit: false,
        buttons: Vec::new(),
    };
    win.show();
    let (fx, fy) = win.app.place();
    println!("explorer: surface {}, {}x{} at {},{} ({})", win.app.id(), w, h, fx, fy, t.name);
    loop {
        match win.app.next() {
            Event::Frame | Event::Shown => win.in_flight = false,
            Event::Resized => win.dirty = true,
            Event::Tick => win.tick(),
            Event::Close => win.quit = true,
            Event::Input(e) => win.input(e),
            Event::Call(_) => {}
        }
        if win.quit {
            win.app.close();
            return println!("explorer: closed");
        }
        win.show();
    }
}
