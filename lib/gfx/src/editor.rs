//! A text editor's buffer and view: lines of text, a caret, the keys that
//! move it and change the text, and drawing in a monospaced font with a
//! gutter of line numbers. It knows nothing of the system (the `edit`
//! program loads and saves the text, and turns the window's input into
//! `widget::Input`), so the host tests drive the same code.
//!
//! The text is lines of characters. A tab in a file is kept and shown
//! as the spaces up to the next multiple of `TAB` columns; typing Tab
//! inserts spaces. A file's last line is kept with or without its final
//! newline, as it was. Nothing is selected: the caret moves, and text is
//! typed, deleted and split or joined at it.
//!
//! The view: `layout` says where the editor is drawn (an area of the
//! canvas, and the font's cell); the first line and the first column
//! shown follow the caret, or the wheel. `input` takes what `Ui` takes
//! and says whether anything changed (the program then calls `draw`,
//! which draws all of the area).

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::grid::Metrics;
use crate::widget::{Input, Key, mix};
use crate::{Canvas, Font, Rect, Theme};

/// Columns a tab stop is apart.
pub const TAB: usize = 4;
/// The most text an editor takes, in bytes.
pub const MAX_BYTES: usize = 512 * 1024;
/// Lines a notch of the wheel scrolls.
pub const WHEEL_LINES: i32 = 3;
/// Space above the first line and between the gutter and the text.
const PAD: i32 = 6;

/// A column after `c`, from column `v`.
fn advance(v: usize, c: char) -> usize {
    if c == '\t' { (v / TAB + 1) * TAB } else { v + 1 }
}

/// The column `idx` characters into `line` are at.
fn column(line: &[char], idx: usize) -> usize {
    line[..idx].iter().fold(0, |v, &c| advance(v, c))
}

/// The character index whose edge is nearest column `v2 / 2` (so a click
/// on the left half of a character is before it, on the right half after).
fn index_at(line: &[char], v2: usize) -> usize {
    let mut v = 0;
    for (i, &c) in line.iter().enumerate() {
        let nv = advance(v, c);
        if v2 < v + nv {
            return i;
        }
        v = nv;
    }
    line.len()
}

pub struct Editor {
    lines: Vec<Vec<char>>,
    /// The caret: a line, and a character index in it (`0..=len`).
    row: usize,
    col: usize,
    /// The column up and down try to keep.
    goal: usize,
    /// The first line and the first column shown.
    top: usize,
    left: usize,
    /// The last line has a newline after it.
    final_newline: bool,
    /// Where it is drawn, the font's cell, and so how many lines and
    /// columns of text show.
    area: Rect,
    m: Metrics,
    /// Changed since it was loaded or saved.
    pub modified: bool,
}

impl Default for Editor {
    fn default() -> Self {
        Self::new()
    }
}

impl Editor {
    /// An empty text.
    pub fn new() -> Editor {
        Editor {
            lines: alloc::vec![Vec::new()],
            row: 0,
            col: 0,
            goal: 0,
            top: 0,
            left: 0,
            final_newline: true,
            area: Rect::new(0, 0, 0, 0),
            m: Metrics { w: 8, h: 16, ascent: 12 },
            modified: false,
        }
    }

    /// `text` as an unmodified buffer, the caret at its start. An editor
    /// of the old text goes (its view with it); keep the area with
    /// `layout` again.
    pub fn load(&mut self, text: &str) {
        // A lone newline is two empty lines, the last without one.
        let body = if text.len() > 1 { text.strip_suffix('\n').unwrap_or(text) } else { text };
        let final_newline = text.is_empty() || (text.len() > 1 && text.ends_with('\n'));
        let mut lines: Vec<Vec<char>> = body.split('\n').map(|l| l.chars().collect()).collect();
        if lines.is_empty() {
            lines.push(Vec::new());
        }
        *self = Editor { lines, final_newline, area: self.area, m: self.m, ..Editor::new() };
    }

    /// All of the text, as a file.
    pub fn text(&self) -> String {
        let mut s = String::new();
        for (i, l) in self.lines.iter().enumerate() {
            if i > 0 {
                s.push('\n');
            }
            s.extend(l.iter());
        }
        if self.final_newline && !self.is_empty() {
            s.push('\n');
        }
        s
    }

    /// There is no text at all.
    pub fn is_empty(&self) -> bool {
        self.lines.len() == 1 && self.lines[0].is_empty()
    }

    /// The text's size as a file.
    pub fn len_bytes(&self) -> usize {
        let chars: usize = self.lines.iter().flatten().map(|c| c.len_utf8()).sum();
        let newlines = self.lines.len() - 1 + (self.final_newline && !self.is_empty()) as usize;
        chars + newlines
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    /// Line `i`'s text.
    pub fn line(&self, i: usize) -> String {
        self.lines[i].iter().collect()
    }

    /// The caret's line and column, from 1 (a tab counts to its stop).
    pub fn position(&self) -> (usize, usize) {
        (self.row + 1, column(&self.lines[self.row], self.col) + 1)
    }

    /// The first line and column shown, from 0.
    pub fn scroll_pos(&self) -> (usize, usize) {
        (self.top, self.left)
    }

    /// The lines and columns of text that show.
    pub fn size(&self) -> (usize, usize) {
        (self.rows(), self.cols())
    }

    /// Where the editor is drawn, and the font's cell: the view follows
    /// the caret again.
    pub fn layout(&mut self, area: Rect, m: Metrics) {
        self.area = area;
        self.m = m;
        self.reveal();
    }

    /// The size an editor needs to show `cols` x `rows` of text (with
    /// the room for line numbers up to 999).
    pub fn size_for(cols: usize, rows: usize, m: Metrics) -> (i32, i32) {
        ((3 + 1) * m.w + PAD + PAD + cols as i32 * m.w + PAD, rows as i32 * m.h + PAD)
    }

    /// The width of the gutter: the line numbers and the room around them.
    fn gutter(&self) -> i32 {
        let digits = self.lines.len().to_string().len().max(3) as i32;
        (digits + 1) * self.m.w + PAD
    }

    /// Where the text starts, across.
    fn text_x(&self) -> i32 {
        self.area.x0 + self.gutter() + PAD
    }

    fn rows(&self) -> usize {
        (((self.area.h() - PAD) / self.m.h).max(1)) as usize
    }

    fn cols(&self) -> usize {
        (((self.area.x1 - self.text_x() - PAD) / self.m.w).max(1)) as usize
    }

    /// Scroll so the caret shows.
    fn reveal(&mut self) {
        let (rows, cols) = (self.rows(), self.cols());
        if self.row < self.top {
            self.top = self.row;
        } else if self.row >= self.top + rows {
            self.top = self.row + 1 - rows;
        }
        self.top = self.top.min(self.lines.len() - 1);
        let v = column(&self.lines[self.row], self.col);
        if v < self.left {
            self.left = v;
        } else if v >= self.left + cols {
            self.left = v + 1 - cols;
        }
    }

    /// Scroll `n` lines (positive: down); the caret stays where it is.
    pub fn scroll(&mut self, n: i32) -> bool {
        let top = (self.top as i64 + n as i64).clamp(0, self.lines.len() as i64 - 1) as usize;
        let moved = top != self.top;
        self.top = top;
        moved
    }

    fn set_goal(&mut self) {
        self.goal = column(&self.lines[self.row], self.col);
    }

    /// Type `c` at the caret.
    fn insert(&mut self, c: char) -> bool {
        if self.len_bytes() + c.len_utf8() > MAX_BYTES {
            return false;
        }
        self.lines[self.row].insert(self.col, c);
        self.col += 1;
        self.edited();
        true
    }

    fn newline(&mut self) -> bool {
        if self.len_bytes() + 1 > MAX_BYTES {
            return false;
        }
        // The new line starts with the indent the old one has before the
        // caret.
        let line = &self.lines[self.row];
        let indent: Vec<char> = line[..self.col].iter().take_while(|c| **c == ' ' || **c == '\t').copied().collect();
        let rest = self.lines[self.row].split_off(self.col);
        let mut next = indent;
        let n = next.len();
        next.extend(rest);
        self.row += 1;
        self.lines.insert(self.row, next);
        self.col = n;
        self.edited();
        true
    }

    fn backspace(&mut self) -> bool {
        if self.col > 0 {
            self.col -= 1;
            self.lines[self.row].remove(self.col);
        } else if self.row > 0 {
            let line = self.lines.remove(self.row);
            self.row -= 1;
            self.col = self.lines[self.row].len();
            self.lines[self.row].extend(line);
        } else {
            return false;
        }
        self.edited();
        true
    }

    fn delete(&mut self) -> bool {
        if self.col < self.lines[self.row].len() {
            self.lines[self.row].remove(self.col);
        } else if self.row + 1 < self.lines.len() {
            let line = self.lines.remove(self.row + 1);
            self.lines[self.row].extend(line);
        } else {
            return false;
        }
        self.edited();
        true
    }

    fn edited(&mut self) {
        self.modified = true;
        self.set_goal();
        self.reveal();
    }

    /// Move the caret to line `row`, as near column `self.goal` as it goes.
    fn go_row(&mut self, row: usize) {
        self.row = row;
        self.col = index_at(&self.lines[row], self.goal * 2);
    }

    /// Take an input; whether the editor (its text, caret or view) changed
    /// and wants drawing again.
    pub fn input(&mut self, i: Input) -> bool {
        let before = (self.row, self.col, self.top, self.left);
        let last = self.lines.len() - 1;
        let page = self.rows().saturating_sub(1).max(1);
        let changed = match i {
            Input::Char(c) if (' '..='~').contains(&c) => self.insert(c),
            Input::Key(Key::Enter) => self.newline(),
            Input::Key(Key::Backspace) => self.backspace(),
            Input::Key(Key::Delete) => self.delete(),
            Input::Key(Key::Tab) => {
                let n = TAB - column(&self.lines[self.row], self.col) % TAB;
                (0..n).fold(false, |any, _| self.insert(' ') || any)
            }
            Input::Key(Key::Left) => {
                if self.col > 0 {
                    self.col -= 1;
                } else if self.row > 0 {
                    self.row -= 1;
                    self.col = self.lines[self.row].len();
                }
                self.set_goal();
                false
            }
            Input::Key(Key::Right) => {
                if self.col < self.lines[self.row].len() {
                    self.col += 1;
                } else if self.row < last {
                    self.row += 1;
                    self.col = 0;
                }
                self.set_goal();
                false
            }
            Input::Key(Key::Up) => {
                if self.row > 0 {
                    self.go_row(self.row - 1);
                } else {
                    (self.col, self.goal) = (0, 0);
                }
                false
            }
            Input::Key(Key::Down) => {
                if self.row < last {
                    self.go_row(self.row + 1);
                } else {
                    self.col = self.lines[self.row].len();
                    self.set_goal();
                }
                false
            }
            Input::Key(Key::PageUp) => {
                self.top = self.top.saturating_sub(page);
                self.go_row(self.row.saturating_sub(page));
                false
            }
            Input::Key(Key::PageDown) => {
                self.top = (self.top + page).min(last);
                self.go_row((self.row + page).min(last));
                false
            }
            Input::Key(Key::Home) => {
                self.col = 0;
                self.set_goal();
                false
            }
            Input::Key(Key::End) => {
                self.col = self.lines[self.row].len();
                self.set_goal();
                false
            }
            Input::Press(x, y) => {
                self.click(x, y);
                false
            }
            Input::Wheel(_, _, n) => {
                self.scroll(-n * WHEEL_LINES);
                // Only the view moved: the caret stays, even off screen.
                return (self.row, self.col, self.top, self.left) != before;
            }
            _ => return false,
        };
        // Moving the caret brings it into view; a page key moved the view
        // with it, and `reveal` keeps what it left.
        self.reveal();
        changed || (self.row, self.col, self.top, self.left) != before
    }

    /// Put the caret where the pointer pressed, at (x, y) in the canvas.
    fn click(&mut self, x: i32, y: i32) {
        let a = self.area;
        if x < a.x0 || x >= a.x1 || y < a.y0 || y >= a.y1 {
            return;
        }
        let row = (self.top as i32 + (y - a.y0 - PAD / 2).max(0) / self.m.h) as usize;
        self.row = row.min(self.lines.len() - 1);
        let half_cells = ((x - self.text_x()).max(0) * 2 / self.m.w) as usize;
        self.col = index_at(&self.lines[self.row], self.left * 2 + half_cells);
        self.set_goal();
    }

    /// Whether (x, y) is in the editor.
    pub fn contains(&self, x: i32, y: i32) -> bool {
        (self.area.x0..self.area.x1).contains(&x) && (self.area.y0..self.area.y1).contains(&y)
    }

    /// Draw all of it: the gutter, the lines that show, the caret (an
    /// accent bar when the window has the keyboard, a muted one when it
    /// hasn't).
    pub fn draw(&self, cv: &mut Canvas, t: &Theme, font: &mut Font, focused: bool) {
        let (a, m) = (self.area, self.m);
        let gutter = self.gutter();
        cv.fill_rect(a, t.window);
        cv.fill_rect(Rect { x1: a.x0 + gutter, ..a }, mix(t.window, t.border, 90));
        cv.fill_rect(Rect::new(a.x0 + gutter, a.y0, 1, a.h()), t.border);
        let (x0, cols) = (self.text_x(), self.cols());
        let px = t.mono_px;
        for i in 0..self.rows() {
            let n = self.top + i;
            if n >= self.lines.len() {
                break;
            }
            let y = a.y0 + PAD / 2 + i as i32 * m.h;
            if n == self.row {
                cv.fill_rect(Rect::new(a.x0 + gutter + 1, y, a.x1 - a.x0 - gutter - 1, m.h), mix(t.window, t.border, 110));
            }
            let base = y + m.ascent;
            // The line number, against the gutter's right edge.
            let num = alloc::format!("{}", n + 1);
            let nx = a.x0 + gutter - PAD - num.len() as i32 * m.w;
            font.draw(cv, px, nx as f32, base, if n == self.row { t.text } else { t.muted }, &num);
            // The columns that show, tabs as spaces.
            let mut shown = String::new();
            let mut v = 0;
            for &c in &self.lines[n] {
                let nv = advance(v, c);
                for col in v..nv {
                    if (self.left..self.left + cols).contains(&col) {
                        shown.push(if c == '\t' { ' ' } else { c });
                    }
                }
                v = nv;
                if v >= self.left + cols {
                    break;
                }
            }
            font.draw(cv, px, x0 as f32, base, t.text, &shown);
        }
        if (self.top..self.top + self.rows()).contains(&self.row) {
            let v = column(&self.lines[self.row], self.col);
            if (self.left..=self.left + cols).contains(&v) {
                let cx = x0 + (v - self.left) as i32 * m.w;
                let cy = a.y0 + PAD / 2 + (self.row - self.top) as i32 * m.h;
                cv.fill_rect(Rect::new(cx, cy, 2, m.h), if focused { t.accent } else { t.muted });
            }
        }
    }
}
