//! A folder as a list: the file explorer's window and the file picker's
//! dialog are both this, a `browse::Browser` drawn and driven.
//!
//! From the top: a bar with an `Up` button and the path (each part of it a
//! place to go to), then, if there is more than one place, a column of
//! them on the left, and the entries (folders first) with their size and
//! when they changed. A click selects, a second click soon after opens
//! (a folder is entered, a file is handed to the owner: `Act::Open`), the
//! wheel and the keys move through the list. A name can be edited in its
//! row (`start_rename`).

use ulib::alloc::string::String;
use ulib::alloc::vec::Vec;
use browse::{Browser, LineEdit, Source, human_size};
use gfx::widget::mix;
use gfx::{Canvas, Font, Rect, Theme, iround};

/// Two presses this close (ns) are a double click.
const DOUBLE_NS: u64 = 450_000_000;
/// Lines a notch of the wheel scrolls.
const WHEEL_ROWS: i32 = 3;

/// The keys a list takes (the owner translates keyboard events to these).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Escape,
    Backspace,
    Delete,
    Left,
    Right,
    Char(char),
}

/// What the owner should do after an event.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Act {
    /// Nothing changed.
    Nothing,
    /// Draw again.
    Redraw,
    /// A file (in this place, at this path) was clicked once.
    Select(String),
    /// A file was opened: place, path.
    Open(usize, String),
}

pub struct FileView {
    pub b: Browser,
    /// The first row shown.
    pub top: usize,
    /// The entry being renamed, and the new name so far.
    pub rename: Option<(usize, LineEdit)>,
    area: Rect,
    row_h: i32,
    bar: Rect,
    up: Rect,
    crumbs: Vec<(Rect, usize, String)>,
    side: Rect,
    body: Rect,
    size_x: i32,
    time_x: i32,
    last_click: (u64, i32, i32),
}

/// `s` cut with "..." to fit in `w` pixels.
pub fn fit(font: &Font, px: f32, s: &str, w: i32) -> String {
    if iround(font.measure(px, s)) <= w {
        return String::from(s);
    }
    let mut out: String = s.into();
    while !out.is_empty() {
        out.pop();
        let t = ulib::alloc::format!("{}...", out);
        if iround(font.measure(px, &t)) <= w {
            return t;
        }
    }
    String::new()
}

impl FileView {
    pub fn new(places: Vec<String>) -> FileView {
        let none = Rect::new(0, 0, 0, 0);
        FileView {
            b: Browser::new(places),
            top: 0,
            rename: None,
            area: none,
            row_h: 24,
            bar: none,
            up: none,
            crumbs: Vec::new(),
            side: none,
            body: none,
            size_x: 0,
            time_x: 0,
            last_click: (0, -100, -100),
        }
    }

    /// Rows that fit in the list.
    pub fn rows(&self) -> usize {
        ((self.body.h() - self.row_h) / self.row_h).max(1) as usize
    }

    /// Where everything goes, in `area`.
    fn layout(&mut self, area: Rect, ui: &Font, t: &Theme) {
        let lh = iround(ui.line(t.text_px).height);
        self.area = area;
        self.row_h = lh + 8;
        let pad = 6;
        self.bar = Rect::new(area.x0, area.y0, area.w(), self.row_h + 2 * pad);
        let up_w = iround(ui.measure(t.text_px, "Up")) + 20;
        self.up = Rect::new(area.x0 + pad, self.bar.y0 + pad, up_w, self.row_h);
        self.crumbs.clear();
        let mut x = self.up.x1 + 12;
        let crumbs = self.b.crumbs();
        let last = crumbs.len() - 1;
        for (i, (label, place, path)) in crumbs.into_iter().enumerate() {
            let w = iround(ui.measure(t.text_px, &label)) + 12;
            self.crumbs.push((Rect::new(x, self.bar.y0 + pad, w, self.row_h), place, path));
            x += w + if i < last { iround(ui.measure(t.text_px, "/")) + 4 } else { 0 };
        }
        let below = area.y0 + self.bar.h();
        let side_w = if self.b.places.len() > 1 { (area.w() / 4).clamp(90, 150) } else { 0 };
        self.side = Rect::new(area.x0, below, side_w, area.y1 - below);
        self.body = Rect::new(area.x0 + side_w, below, area.w() - side_w, area.y1 - below);
        let time_w = iround(ui.measure(t.text_px, "0000-00-00 00:00")) + 16;
        let size_w = iround(ui.measure(t.text_px, "000.0 MiB")) + 16;
        let wide = self.body.w() > time_w + size_w + 160;
        self.time_x = if wide { self.body.x1 - time_w } else { self.body.x1 };
        self.size_x = self.time_x - size_w;
        let rows = self.rows();
        let max_top = self.b.entries.len().saturating_sub(rows);
        self.top = self.top.min(max_top);
    }

    /// Scroll so that the selected row shows.
    pub fn follow(&mut self) {
        let rows = self.rows();
        if let Some(i) = self.b.sel {
            if i < self.top {
                self.top = i;
            } else if i >= self.top + rows {
                self.top = i + 1 - rows;
            }
        }
    }

    fn row_rect(&self, i: usize) -> Rect {
        Rect::new(self.body.x0, self.body.y0 + self.row_h + (i - self.top) as i32 * self.row_h, self.body.w(), self.row_h)
    }

    pub fn draw(&mut self, cv: &mut Canvas, area: Rect, t: &Theme, ui: &mut Font, focused: bool) {
        self.layout(area, ui, t);
        let px = t.text_px;
        let line = ui.line(px);
        let base = |r: Rect| r.y0 + (r.h() + iround(line.ascent) + iround(line.descent)) / 2;
        let side_bg = mix(t.window, t.border, 90);
        cv.fill_rect(area, t.window);
        // The bar.
        cv.fill_rect(Rect::new(self.bar.x0, self.bar.y1 - 1, self.bar.w(), 1), t.border);
        let can_up = !self.b.path.is_empty();
        cv.stroke_round_rect(self.up, t.control_radius, t.border);
        let uw = iround(ui.measure(px, "Up"));
        ui.draw(cv, px, (self.up.x0 + (self.up.w() - uw) / 2) as f32, base(self.up), if can_up { t.text } else { t.muted }, "Up");
        let last = self.crumbs.len() - 1;
        for (i, (r, _, _)) in self.crumbs.clone().iter().enumerate() {
            let label = &self.b.crumbs()[i].0;
            let col = if i == last { t.text } else { t.accent };
            ui.draw(cv, px, (r.x0 + 6) as f32, base(*r), col, &fit(ui, px, label, r.w()));
            if i < last {
                ui.draw(cv, px, (r.x1 + 2) as f32, base(*r), t.muted, "/");
            }
        }
        // The places.
        if self.side.w() > 0 {
            cv.fill_rect(self.side, side_bg);
            cv.fill_rect(Rect::new(self.side.x1 - 1, self.side.y0, 1, self.side.h()), t.border);
            for (i, name) in self.b.places.clone().iter().enumerate() {
                let r = Rect::new(self.side.x0 + 4, self.side.y0 + 6 + i as i32 * (self.row_h + 2), self.side.w() - 9, self.row_h);
                let here = i == self.b.place;
                if here {
                    cv.fill_round_rect(r, t.control_radius, mix(side_bg, t.accent, 70));
                }
                ui.draw(cv, px, (r.x0 + 8) as f32, base(r), t.text, &fit(ui, px, name, r.w() - 12));
            }
        }
        // The header, then the rows.
        let head = Rect::new(self.body.x0, self.body.y0, self.body.w(), self.row_h);
        ui.draw(cv, px, (head.x0 + 34) as f32, base(head), t.muted, "Name");
        if self.size_x < self.body.x1 {
            let w = iround(ui.measure(px, "Size"));
            ui.draw(cv, px, (self.time_x - 12 - w) as f32, base(head), t.muted, "Size");
            ui.draw(cv, px, (self.time_x + 4) as f32, base(head), t.muted, "Modified");
        }
        cv.fill_rect(Rect::new(head.x0, head.y1 - 1, head.w(), 1), t.border);
        let rows = self.rows();
        let entries = self.b.entries.clone();
        for (i, e) in entries.iter().enumerate().skip(self.top).take(rows) {
            let r = self.row_rect(i);
            let selected = self.b.sel == Some(i);
            let (fg, sub) = if selected && focused {
                cv.fill_rect(r, t.accent);
                (t.on_accent, t.on_accent)
            } else {
                if selected {
                    cv.fill_rect(r, mix(t.window, t.border, 200));
                }
                (t.text, t.muted)
            };
            // The icon: a folder is a filled tab, a file an outline.
            let ic = Rect::new(r.x0 + 10, r.y0 + (r.h() - 12) / 2, 16, 12);
            if e.dir {
                cv.fill_round_rect(ic, 2.0, if selected && focused { t.on_accent } else { mix(t.window, t.accent, 200) });
            } else {
                cv.stroke_round_rect(Rect::new(ic.x0 + 2, ic.y0 - 1, 11, 14), 2.0, sub);
            }
            let name_w = (self.size_x.min(self.body.x1) - r.x0 - 34 - 16 - 56).max(40);
            match &self.rename {
                Some((ri, ed)) if *ri == i => {
                    let f = Rect::new(r.x0 + 30, r.y0 + 1, name_w + 40, r.h() - 2);
                    cv.fill_rect(f, t.window);
                    cv.stroke_round_rect(f, t.control_radius, t.accent);
                    let before: String = ed.text.chars().take(ed.caret).collect();
                    let end = ui.draw(cv, px, (f.x0 + 6) as f32, base(f), t.text, &fit(ui, px, &ed.text, f.w() - 12));
                    let cx = f.x0 + 6 + iround(ui.measure(px, &before)).min(f.w() - 12);
                    let _ = end;
                    cv.fill_rect(Rect::new(cx, f.y0 + 3, 2, f.h() - 6), t.accent);
                }
                _ => {
                    ui.draw(cv, px, (r.x0 + 34) as f32, base(r), fg, &fit(ui, px, &e.name, name_w));
                }
            }
            if self.size_x < self.body.x1 {
                let s = if e.dir { ulib::alloc::format!("{} items", e.size) } else { human_size(e.size) };
                let w = iround(ui.measure(px, &s));
                ui.draw(cv, px, (self.time_x - 12 - w) as f32, base(r), sub, &s);
                ui.draw(cv, px, (self.time_x + 4) as f32, base(r), sub, &browse::format_time(e.mtime));
            }
        }
        if entries.is_empty() {
            let msg = if self.b.error.is_empty() { "This folder is empty" } else { self.b.error.as_str() };
            ui.draw(cv, px, (self.body.x0 + 34) as f32, base(self.row_rect(0)), t.muted, msg);
        }
        // A scroll thumb, if it doesn't all fit.
        if entries.len() > rows {
            let track = Rect::new(self.body.x1 - 4, self.body.y0 + self.row_h, 3, self.body.h() - self.row_h);
            let th = (track.h() * rows as i32 / entries.len() as i32).max(16);
            let ty = track.y0 + (track.h() - th) * self.top as i32 / (entries.len() - rows) as i32;
            cv.fill_round_rect(Rect::new(track.x0, ty, track.w(), th), 1.5, t.border);
        }
        cv.mark(area);
    }

    // ---- Input

    /// A press of the left button at (`x`, `y`) in the canvas, at `now` (ns).
    pub fn press(&mut self, src: &mut dyn Source, x: i32, y: i32, now: u64) -> Act {
        let inside = |r: Rect| (r.x0..r.x1).contains(&x) && (r.y0..r.y1).contains(&y);
        let double = now.saturating_sub(self.last_click.0) < DOUBLE_NS && (x - self.last_click.1).abs() < 5 && (y - self.last_click.2).abs() < 5;
        self.last_click = (now, x, y);
        if self.rename.is_some() {
            self.rename = None;
        }
        if inside(self.up) {
            self.b.up(src);
            self.top = 0;
            self.follow();
            return Act::Redraw;
        }
        for (r, place, path) in self.crumbs.clone() {
            if inside(r) {
                self.b.go(src, place, &path);
                self.top = 0;
                return Act::Redraw;
            }
        }
        if inside(self.side) {
            let i = (y - self.side.y0 - 6).div_euclid(self.row_h + 2);
            if i >= 0 && (i as usize) < self.b.places.len() {
                self.b.go(src, i as usize, "");
                self.top = 0;
            }
            return Act::Redraw;
        }
        if inside(self.body) && y >= self.body.y0 + self.row_h {
            let i = self.top + ((y - self.body.y0 - self.row_h) / self.row_h) as usize;
            if i < self.b.entries.len() {
                let was = self.b.sel == Some(i);
                self.b.sel = Some(i);
                if double && was {
                    return self.activate(src);
                }
                let e = &self.b.entries[i];
                return if e.dir { Act::Redraw } else { Act::Select(e.name.clone()) };
            }
            self.b.sel = None;
            return Act::Redraw;
        }
        Act::Nothing
    }

    /// Open the selected entry: a folder is entered, a file is handed over.
    pub fn activate(&mut self, src: &mut dyn Source) -> Act {
        let Some(i) = self.b.sel else { return Act::Nothing };
        match self.b.open(src, i) {
            Some(path) => Act::Open(self.b.place, path),
            None => {
                self.top = 0;
                Act::Redraw
            }
        }
    }

    pub fn wheel(&mut self, notches: i32) -> Act {
        let max_top = self.b.entries.len().saturating_sub(self.rows()) as i32;
        let top = (self.top as i32 - notches * WHEEL_ROWS).clamp(0, max_top) as usize;
        if top == self.top {
            return Act::Nothing;
        }
        self.top = top;
        Act::Redraw
    }

    /// A key: moves in the list, or edits the name being renamed.
    pub fn key(&mut self, src: &mut dyn Source, k: Key) -> Act {
        if self.rename.is_some() {
            return self.rename_key(src, k);
        }
        let page = self.rows() as i32;
        match k {
            Key::Up => self.b.move_sel(-1),
            Key::Down => self.b.move_sel(1),
            Key::PageUp => self.b.move_sel(-page),
            Key::PageDown => self.b.move_sel(page),
            Key::Home => self.b.select_edge(false),
            Key::End => self.b.select_edge(true),
            Key::Enter => return self.activate(src),
            Key::Backspace | Key::Left => {
                self.b.up(src);
                self.top = 0;
            }
            Key::Right => {
                if self.b.selected().is_some_and(|e| e.dir) {
                    return self.activate(src);
                }
            }
            _ => return Act::Nothing,
        }
        self.follow();
        match self.b.selected() {
            Some(e) if !e.dir && matches!(k, Key::Up | Key::Down | Key::PageUp | Key::PageDown | Key::Home | Key::End) => Act::Select(e.name.clone()),
            _ => Act::Redraw,
        }
    }

    // ---- Renaming

    /// Edit the selected entry's name where it is.
    pub fn start_rename(&mut self) -> bool {
        match self.b.sel.and_then(|i| self.b.entries.get(i).map(|e| (i, LineEdit::new(&e.name)))) {
            Some(r) => {
                self.follow();
                self.rename = Some(r);
                true
            }
            None => false,
        }
    }

    fn rename_key(&mut self, src: &mut dyn Source, k: Key) -> Act {
        let Some((i, ed)) = self.rename.as_mut() else { return Act::Nothing };
        match k {
            Key::Escape => self.rename = None,
            Key::Enter => {
                let (i, new) = (*i, ed.text.clone());
                match self.b.rename(src, i, &new) {
                    Ok(()) => {
                        self.rename = None;
                        self.b.error.clear();
                        self.follow();
                    }
                    Err(e) => self.b.error = e, // stays open, so it can be fixed
                }
            }
            Key::Backspace => ed.backspace(),
            Key::Delete => ed.delete(),
            Key::Left => ed.left(),
            Key::Right => ed.right(),
            Key::Home => ed.home(),
            Key::End => ed.end(),
            Key::Char(c) => ed.insert(c),
            _ => return Act::Nothing,
        }
        Act::Redraw
    }
}
