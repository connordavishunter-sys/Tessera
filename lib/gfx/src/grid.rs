//! A text grid, the terminal's: cells of a character and a colour, written
//! as a console is (the bytes glaze and its programs print), drawn in a
//! monospaced font. It understands what kiln's console does: printable
//! ASCII, `\n` (a new line), `\r`, backspace, tab, and the escapes `ESC[..m`
//! (colours 30-37 and 90-97, bold, 39 and 0 to reset), `ESC[2J` (clear)
//! and `ESC[H` (home). Lines that scroll off the top are kept, up to
//! `SCROLLBACK`, and can be scrolled back to. The grid remembers which
//! rows changed, and `draw` draws only those.

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;

use crate::{Canvas, Font, Rect, Rgb, Theme, iround};

/// Lines kept above the screen.
pub const SCROLLBACK: usize = 500;
/// The colour index of the theme's text.
pub const DEFAULT: u8 = 16;
/// Space around the grid, in the terminal's window.
pub const PAD: i32 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: u8,
    /// 0-15: the palette's colours; `DEFAULT`: the theme's text.
    pub fg: u8,
}

const BLANK: Cell = Cell { ch: b' ', fg: DEFAULT };

/// A cell's size, and where the baseline is in it, for a font at a size.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metrics {
    pub w: i32,
    pub h: i32,
    pub ascent: i32,
}

impl Metrics {
    pub fn new(font: &Font, px: f32) -> Metrics {
        let l = font.line(px);
        Metrics { w: iround(font.advance('M', px)).max(1), h: iround(l.height).max(1), ascent: iround(l.ascent) }
    }

    /// The columns and rows that fit in `w` x `h` pixels, inside `PAD`.
    pub fn fit(&self, w: i32, h: i32) -> (usize, usize) {
        (((w - 2 * PAD) / self.w).max(1) as usize, ((h - 2 * PAD) / self.h).max(1) as usize)
    }

    /// The pixels `cols` x `rows` cells take, `PAD` around them.
    pub fn size(&self, cols: usize, rows: usize) -> (i32, i32) {
        (cols as i32 * self.w + 2 * PAD, rows as i32 * self.h + 2 * PAD)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Esc {
    None,
    Esc,
    Csi,
}

pub struct Grid {
    cols: usize,
    rows: usize,
    /// The scrollback, then the screen: its last `rows` lines. A line holds
    /// the cells written to it (blank past its end).
    lines: VecDeque<Vec<Cell>>,
    cx: usize,
    cy: usize,
    fg: u8,
    bold: bool,
    esc: Esc,
    params: [u16; 4],
    nparams: usize,
    /// Lines scrolled back from the bottom.
    view: usize,
    /// Rows of the view to draw again.
    dirty: Vec<bool>,
    /// Where the cursor was drawn (view row, column), if it was.
    drawn_cursor: Option<(usize, usize)>,
    /// The selection: (line, column) of where it began and where it is now,
    /// the lines counted from the oldest kept. Gone when the lines change
    /// under it (`write`, `clear`, `resize`).
    sel: Option<((usize, usize), (usize, usize))>,
}

impl Grid {
    pub fn new(cols: usize, rows: usize) -> Grid {
        let (cols, rows) = (cols.max(1), rows.max(1));
        Grid {
            cols,
            rows,
            lines: (0..rows).map(|_| Vec::new()).collect(),
            cx: 0,
            cy: 0,
            fg: DEFAULT,
            bold: false,
            esc: Esc::None,
            params: [0; 4],
            nparams: 0,
            view: 0,
            dirty: vec![true; rows],
            drawn_cursor: None,
            sel: None,
        }
    }

    pub fn cols(&self) -> usize {
        self.cols
    }
    pub fn rows(&self) -> usize {
        self.rows
    }
    /// The cursor: (column, row) on the screen.
    pub fn cursor(&self) -> (usize, usize) {
        (self.cx, self.cy)
    }
    /// Lines scrolled back.
    pub fn view(&self) -> usize {
        self.view
    }
    /// Lines in the scrollback.
    pub fn history(&self) -> usize {
        self.lines.len() - self.rows
    }

    /// Row `y` of the view, as text (blanks at the end left off).
    pub fn text(&self, y: usize) -> alloc::string::String {
        let line = &self.lines[self.lines.len() - self.rows - self.view + y];
        let s: alloc::string::String = line.iter().take(self.cols).map(|c| c.ch as char).collect();
        alloc::string::String::from(s.trim_end())
    }

    fn all_dirty(&mut self) {
        self.dirty.fill(true);
    }

    fn screen_line(&mut self, y: usize) -> &mut Vec<Cell> {
        let i = self.lines.len() - self.rows + y;
        &mut self.lines[i]
    }

    /// Mark screen row `y` changed (if it is in view).
    fn touch(&mut self, y: usize) {
        if y + self.view < self.rows {
            self.dirty[y + self.view] = true;
        }
    }

    pub fn write(&mut self, bytes: &[u8]) {
        self.clear_selection();
        for &b in bytes {
            self.put(b);
        }
    }

    /// Clear the screen (not the scrollback), the cursor to the top left.
    pub fn clear(&mut self) {
        self.clear_selection();
        for y in 0..self.rows {
            self.screen_line(y).clear();
        }
        self.cx = 0;
        self.cy = 0;
        self.view = 0;
        self.all_dirty();
    }

    fn newline(&mut self) {
        self.cx = 0;
        if self.cy + 1 < self.rows {
            self.cy += 1;
            return;
        }
        self.lines.push_back(Vec::new());
        if self.history() > SCROLLBACK {
            self.lines.pop_front();
            // Scrolled back as far as there is: the view moves with it.
            if self.view > self.history() {
                self.view = self.history();
            }
        }
        if self.view == 0 {
            self.all_dirty();
        } else if self.view < self.history() {
            self.view += 1; // the same lines stay in view
        } else {
            self.all_dirty();
        }
    }

    fn sgr(&mut self) {
        if self.nparams == 0 {
            self.fg = DEFAULT;
            self.bold = false;
        }
        for i in 0..self.nparams {
            match self.params[i] {
                0 => {
                    self.fg = DEFAULT;
                    self.bold = false;
                }
                1 => self.bold = true,
                p @ 30..=37 => self.fg = (p - 30) as u8,
                39 => self.fg = DEFAULT,
                p @ 90..=97 => self.fg = (p - 90 + 8) as u8,
                _ => {}
            }
        }
    }

    fn put(&mut self, c: u8) {
        match self.esc {
            Esc::Esc => {
                self.esc = if c == b'[' { Esc::Csi } else { Esc::None };
                self.params = [0; 4];
                self.nparams = 0;
                return;
            }
            Esc::Csi => {
                match c {
                    b'0'..=b'9' => {
                        if self.nparams == 0 {
                            self.nparams = 1;
                        }
                        let p = &mut self.params[self.nparams - 1];
                        *p = p.saturating_mul(10).saturating_add((c - b'0') as u16);
                        return;
                    }
                    b';' => {
                        self.nparams = (self.nparams + 1).min(4);
                        return;
                    }
                    b'm' => self.sgr(),
                    b'J' => self.clear(),
                    b'H' => {
                        self.touch(self.cy);
                        (self.cx, self.cy) = (0, 0);
                    }
                    _ => {}
                }
                self.esc = Esc::None;
                return;
            }
            Esc::None => {}
        }
        match c {
            0x1B => self.esc = Esc::Esc,
            b'\n' => self.newline(),
            b'\r' => self.cx = 0,
            8 => self.cx = self.cx.saturating_sub(1),
            b'\t' => {
                for _ in 0..(4 - self.cx % 4) {
                    self.put(b' ');
                }
            }
            0x20..=0x7E | 0x80..=0xFF => {
                let fg = if self.bold && self.fg < 8 { self.fg + 8 } else { self.fg };
                let ch = if c < 0x80 { c } else { b'?' };
                let (x, y) = (self.cx, self.cy);
                let line = self.screen_line(y);
                if line.len() <= x {
                    line.resize(x + 1, BLANK);
                }
                line[x] = Cell { ch, fg };
                self.touch(y);
                self.cx += 1;
                if self.cx == self.cols {
                    self.newline();
                }
            }
            _ => {}
        }
    }

    /// Scroll the view back (`n` > 0) or forward by `n` lines.
    pub fn scroll(&mut self, n: i32) {
        let v = (self.view as i64 + n as i64).clamp(0, self.history() as i64) as usize;
        if v != self.view {
            self.view = v;
            self.all_dirty();
        }
    }

    /// `cols` x `rows` now. Lines keep their cells (no rewrapping); the
    /// cursor's line stays on the screen, with the lines above it from
    /// the scrollback if there are more rows, or fewer of the ones below
    /// it if there are fewer.
    pub fn resize(&mut self, cols: usize, rows: usize) {
        let (cols, rows) = (cols.max(1), rows.max(1));
        self.clear_selection();
        let mut at = self.lines.len() - self.rows + self.cy;
        // At most rows - 1 lines below the cursor's.
        self.lines.truncate((at + rows).min(self.lines.len()));
        while self.lines.len() < rows {
            self.lines.push_front(Vec::new());
            at += 1;
        }
        self.rows = rows;
        self.cols = cols;
        while self.history() > SCROLLBACK {
            self.lines.pop_front();
            at -= 1;
        }
        self.cy = at - (self.lines.len() - rows);
        self.cx = self.cx.min(cols - 1);
        self.view = 0;
        self.dirty = vec![true; rows];
        self.drawn_cursor = None;
    }

    // ---- Selection

    /// The (line, column) of view row `row`, column `col`.
    fn at(&self, row: usize, col: usize) -> (usize, usize) {
        (self.lines.len() - self.rows - self.view + row.min(self.rows - 1), col.min(self.cols - 1))
    }

    /// Start selecting at view row `row`, column `col` (a press).
    pub fn select_start(&mut self, row: usize, col: usize) {
        let p = self.at(row, col);
        self.sel = Some((p, p));
        self.all_dirty();
    }

    /// Extend the selection to view row `row`, column `col` (a drag).
    pub fn select_to(&mut self, row: usize, col: usize) {
        let p = self.at(row, col);
        if let Some((a, _)) = self.sel {
            self.sel = Some((a, p));
            self.all_dirty();
        }
    }

    /// Select the word at view row `row`, column `col`: the run of cells
    /// that aren't blank (a blank selects itself).
    pub fn select_word(&mut self, row: usize, col: usize) {
        let (line, col) = self.at(row, col);
        let blank = |c: usize| self.lines[line].get(c).is_none_or(|x| x.ch == b' ');
        let (mut a, mut b) = (col, col);
        if !blank(col) {
            while a > 0 && !blank(a - 1) {
                a -= 1;
            }
            while b + 1 < self.cols && !blank(b + 1) {
                b += 1;
            }
        }
        self.sel = Some(((line, a), (line, b)));
        self.all_dirty();
    }

    /// Select the whole of view row `row`.
    pub fn select_line(&mut self, row: usize) {
        let (line, _) = self.at(row, 0);
        self.sel = Some(((line, 0), (line, self.cols - 1)));
        self.all_dirty();
    }

    pub fn clear_selection(&mut self) {
        if self.sel.take().is_some() {
            self.all_dirty();
        }
    }

    /// Something is selected, and it is more than the cell pressed on.
    pub fn has_selection(&self) -> bool {
        self.sel.is_some_and(|(a, b)| a != b)
    }

    /// The selection, first cell to last (both included).
    fn range(&self) -> Option<((usize, usize), (usize, usize))> {
        self.sel.map(|(a, b)| if a <= b { (a, b) } else { (b, a) })
    }

    /// The selected text: a line's blanks at its end left off, lines
    /// joined with `\n`.
    pub fn selected_text(&self) -> Option<alloc::string::String> {
        let ((l0, c0), (l1, c1)) = self.range()?;
        let mut out = alloc::string::String::new();
        for l in l0..=l1 {
            let from = if l == l0 { c0 } else { 0 };
            let to = if l == l1 { c1 } else { self.cols - 1 };
            let s: alloc::string::String = (from..=to).map(|c| self.lines[l].get(c).map_or(' ', |x| x.ch as char)).collect();
            if l != l0 {
                out.push('\n');
            }
            out.push_str(if l == l1 && c1 + 1 < self.cols { &s } else { s.trim_end() });
        }
        Some(out)
    }

    /// Back to the bottom (a key was typed).
    pub fn to_bottom(&mut self) {
        self.scroll(-(self.view as i32));
    }

    /// Mark all of it to be drawn again.
    pub fn redraw(&mut self) {
        self.all_dirty();
    }

    /// Draw the rows that changed into `cv`, the grid's top left cell at
    /// (`x`, `y`): the background, the characters in `font` at `px`, and
    /// the cursor (a block in the accent colour with the keyboard, an
    /// outline without; none when scrolled back). Whether anything was
    /// drawn.
    #[allow(clippy::too_many_arguments)]
    pub fn draw(&mut self, cv: &mut Canvas, t: &Theme, font: &mut Font, px: f32, m: Metrics, x: i32, y: i32, focused: bool) -> bool {
        let cursor = (self.view == 0).then_some((self.cy, self.cx));
        if cursor != self.drawn_cursor {
            for (r, _) in [self.drawn_cursor, cursor].into_iter().flatten() {
                self.dirty[r] = true;
            }
        }
        if !self.dirty.iter().any(|&d| d) {
            return false;
        }
        let pal = palette(t);
        let first = self.lines.len() - self.rows - self.view;
        let mut buf = [0u8; 1];
        for r in 0..self.rows {
            if !core::mem::take(&mut self.dirty[r]) {
                continue;
            }
            let ry = y + r as i32 * m.h;
            cv.fill_rect(Rect::new(x, ry, self.cols as i32 * m.w, m.h), t.window);
            let line = &self.lines[first + r];
            if let Some(((l0, c0), (l1, c1))) = self.range()
                && (l0..=l1).contains(&(first + r))
            {
                let from = if first + r == l0 { c0 } else { 0 };
                let to = if first + r == l1 { c1 } else { self.cols - 1 };
                let c = if focused { crate::widget::mix(t.window, t.accent, 90) } else { crate::widget::mix(t.window, t.muted, 60) };
                cv.fill_rect(Rect::new(x + from as i32 * m.w, ry, (to + 1 - from) as i32 * m.w, m.h), c);
            }
            let cur = cursor.filter(|&(cr, _)| cr == r).map(|(_, c)| c);
            if let Some(c) = cur {
                let cell = Rect::new(x + c as i32 * m.w, ry, m.w, m.h);
                if focused {
                    cv.fill_rect(cell, t.accent);
                } else {
                    cv.fill_rect(cell, t.accent);
                    cv.fill_rect(Rect::new(cell.x0 + 1, cell.y0 + 1, m.w - 2, m.h - 2), t.window);
                }
            }
            for (c, cell) in line.iter().enumerate().take(self.cols) {
                if cell.ch == b' ' {
                    continue;
                }
                let color = if cur == Some(c) && focused {
                    t.on_accent
                } else if cell.fg == DEFAULT {
                    t.text
                } else {
                    pal[cell.fg as usize]
                };
                buf[0] = cell.ch;
                let s = core::str::from_utf8(&buf).unwrap_or("?");
                font.draw(cv, px, (x + c as i32 * m.w) as f32, ry + m.ascent, color, s);
            }
        }
        self.drawn_cursor = cursor;
        true
    }
}

/// The 16 colours, for a light theme (dark ones on its paper) or a dark one.
pub fn palette(t: &Theme) -> [Rgb; 16] {
    let w = t.window;
    let light = ((w >> 16 & 0xFF) + (w >> 8 & 0xFF) + (w & 0xFF)) / 3 >= 128;
    if light {
        [
            0x2A2723, 0xB3261E, 0x3D7A2E, 0x8A6A00, 0x2F5DA8, 0x8E3B8E, 0x1F7A7A, 0x7A7168, //
            0x5A534C, 0xC4572B, 0x4F8F3A, 0xA07C00, 0x3F72C4, 0xA44CA4, 0x2A8E8E, 0x2A2723,
        ]
    } else {
        [
            0x3A3532, 0xE5534B, 0x8FBF6A, 0xE0B054, 0x6FA3E0, 0xC987C9, 0x6CC2C2, 0xC9C1BA, //
            0x6A625C, 0xF07A6E, 0xA8D484, 0xF0C674, 0x8DBAF0, 0xDCA4DC, 0x8ED8D8, 0xFFFFFF,
        ]
    }
}
