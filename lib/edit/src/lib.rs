//! The model of a text editor, with no idea of windows or files: a text as
//! lines, a cursor and a selection, the edits that change them, and undo.
//! `user/apps/edit` draws it and reads and writes the files; this crate is
//! what the host tests exercise.
//!
//! - **Positions** are (line, column) with the column counted in characters,
//!   not bytes. A tab is one character that is drawn as spaces up to the
//!   next multiple of `TAB`: `vcol` and `col_at_vcol` convert between the
//!   two kinds of column. Every character is one cell wide.
//! - **Every change is one primitive**: replace the text between two
//!   positions (`edit`). Undo and redo apply it backwards and forwards, and
//!   consecutive typing, backspaces or deletes join into one undo step.
//! - **Files**: `from_bytes` and `to_bytes` keep a file's conventions, so
//!   saving what was loaded gives the same bytes: CRLF line ends (when every
//!   line has one), and whether the last line ended with a newline. A file
//!   that isn't valid UTF-8 loads with replacement characters and is
//!   read-only (`lossy`: saving would change it).
#![no_std]
extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

/// Tab stops, in columns.
pub const TAB: usize = 4;
/// The largest file `from_bytes` takes.
pub const MAX_BYTES: usize = 4 << 20;
/// The largest thing the editor's own clipboard holds.
pub const MAX_CLIP: usize = 1 << 20;
/// Undo steps kept.
pub const UNDO_LIMIT: usize = 1000;

/// A place in the text: a line, and a column in characters (0 is before
/// the first; the line's length is after the last).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
    pub line: usize,
    pub col: usize,
}

impl Pos {
    pub const fn new(line: usize, col: usize) -> Pos {
        Pos { line, col }
    }
}

/// Why a file can't be opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// Over `MAX_BYTES`.
    TooBig,
    /// It has NUL bytes: not text.
    Binary,
}

/// The display column of the character at `col` in `s`: tabs take the
/// space to the next stop.
pub fn vcol(s: &str, col: usize) -> usize {
    let mut v = 0;
    for c in s.chars().take(col) {
        v = if c == '\t' { (v / TAB + 1) * TAB } else { v + 1 };
    }
    v
}

/// The character column whose boundary is nearest display column `v` (what
/// a click at the edge of a cell means); the line's length past its end.
pub fn col_at_vcol(s: &str, v: usize) -> usize {
    let (mut cur, mut n) = (0, 0);
    for c in s.chars() {
        let next = if c == '\t' { (cur / TAB + 1) * TAB } else { cur + 1 };
        if v <= cur {
            return n;
        }
        if v < next {
            return if v - cur <= next - v { n } else { n + 1 };
        }
        cur = next;
        n += 1;
    }
    n
}

fn byte(s: &str, col: usize) -> usize {
    s.char_indices().nth(col).map_or(s.len(), |(i, _)| i)
}

fn nchars(s: &str) -> usize {
    s.chars().count()
}

/// Where the end of `text` is when it starts at `start`.
fn end_of(start: Pos, text: &str) -> Pos {
    match text.rfind('\n') {
        None => Pos::new(start.line, start.col + nchars(text)),
        Some(i) => Pos::new(start.line + text.matches('\n').count(), nchars(&text[i + 1..])),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Class {
    Space,
    Word,
    Other,
}

fn class(c: char) -> Class {
    if c.is_whitespace() {
        Class::Space
    } else if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Other
    }
}

/// What kind of edit this is, for joining consecutive ones into one undo
/// step: typing, backspacing and deleting forwards each do.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Group {
    None,
    Typing,
    Backspace,
    Delete,
}

#[derive(Clone, Copy, Debug)]
struct Sel {
    cursor: Pos,
    anchor: Option<Pos>,
}

/// One change: `removed` was at `at`, and `inserted` took its place.
struct Edit {
    at: Pos,
    removed: String,
    inserted: String,
    before: Sel,
    after: Sel,
    group: Group,
}

pub struct Editor {
    /// Always at least one line; none has a newline in it.
    lines: Vec<String>,
    cursor: Pos,
    /// The other end of the selection, if there is one.
    anchor: Option<Pos>,
    /// The display column up and down try to keep.
    want: usize,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    /// How many undo steps the saved text has (`None`: it can't be got back).
    saved: Option<usize>,
    clip: String,
    /// Edits are refused.
    pub readonly: bool,
    /// The file's lines ended with CRLF; so they do when saved.
    pub crlf: bool,
    /// The last line ends with a newline (when saved).
    pub final_newline: bool,
    /// The file wasn't valid UTF-8 (it is `readonly`).
    pub lossy: bool,
}

impl Default for Editor {
    fn default() -> Editor {
        Editor::new()
    }
}

impl Editor {
    /// An empty text.
    pub fn new() -> Editor {
        Editor {
            lines: vec![String::new()],
            cursor: Pos::default(),
            anchor: None,
            want: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            saved: Some(0),
            clip: String::new(),
            readonly: false,
            crlf: false,
            final_newline: true,
            lossy: false,
        }
    }

    /// The text of a file.
    pub fn from_bytes(b: &[u8]) -> Result<Editor, LoadError> {
        if b.len() > MAX_BYTES {
            return Err(LoadError::TooBig);
        }
        if b.contains(&0) {
            return Err(LoadError::Binary);
        }
        let (text, lossy) = match core::str::from_utf8(b) {
            Ok(s) => (String::from(s), false),
            Err(_) => (String::from_utf8_lossy(b).into_owned(), true),
        };
        let newlines = text.matches('\n').count();
        let crlf = newlines > 0 && text.matches("\r\n").count() == newlines;
        let text = if crlf { text.replace("\r\n", "\n") } else { text };
        let final_newline = text.ends_with('\n');
        let body = text.strip_suffix('\n').unwrap_or(&text);
        let mut ed = Editor::new();
        ed.lines = body.split('\n').map(String::from).collect();
        ed.crlf = crlf;
        ed.final_newline = final_newline;
        ed.lossy = lossy;
        ed.readonly = lossy;
        Ok(ed)
    }

    /// The text as a file holds it.
    pub fn to_bytes(&self) -> Vec<u8> {
        let eol = if self.crlf { "\r\n" } else { "\n" };
        let mut out = String::new();
        for (i, l) in self.lines.iter().enumerate() {
            if i > 0 {
                out.push_str(eol);
            }
            out.push_str(l);
        }
        if self.final_newline {
            out.push_str(eol);
        }
        out.into_bytes()
    }

    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    pub fn line(&self, i: usize) -> &str {
        self.lines.get(i).map_or("", |s| s.as_str())
    }

    pub fn cursor(&self) -> Pos {
        self.cursor
    }

    /// The selected range, in order, if anything is selected.
    pub fn selection(&self) -> Option<(Pos, Pos)> {
        let a = self.anchor?;
        if a == self.cursor {
            None
        } else if a < self.cursor {
            Some((a, self.cursor))
        } else {
            Some((self.cursor, a))
        }
    }

    pub fn selected_text(&self) -> Option<String> {
        self.selection().map(|(a, b)| self.text_in(a, b))
    }

    /// Changed since it was loaded or saved.
    pub fn modified(&self) -> bool {
        self.saved != Some(self.undo.len())
    }

    /// The text is on disk now.
    pub fn mark_saved(&mut self) {
        self.saved = Some(self.undo.len());
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    /// The editor's own clipboard.
    pub fn clipboard(&self) -> &str {
        &self.clip
    }

    fn clamp(&self, p: Pos) -> Pos {
        let line = p.line.min(self.lines.len() - 1);
        Pos::new(line, p.col.min(nchars(&self.lines[line])))
    }

    fn sel(&self) -> Sel {
        Sel { cursor: self.cursor, anchor: self.anchor }
    }

    fn set_sel(&mut self, s: Sel) {
        self.cursor = s.cursor;
        self.anchor = s.anchor;
        self.want = vcol(&self.lines[self.cursor.line], self.cursor.col);
    }

    /// The text from `a` to `b` (in order), lines joined with `\n`.
    fn text_in(&self, a: Pos, b: Pos) -> String {
        if a.line == b.line {
            let l = &self.lines[a.line];
            return String::from(&l[byte(l, a.col)..byte(l, b.col)]);
        }
        let first = &self.lines[a.line];
        let mut s = String::from(&first[byte(first, a.col)..]);
        for l in &self.lines[a.line + 1..b.line] {
            s.push('\n');
            s.push_str(l);
        }
        s.push('\n');
        let last = &self.lines[b.line];
        s.push_str(&last[..byte(last, b.col)]);
        s
    }

    /// Put `with` where the text from `a` to `b` is; where it ends.
    fn replace(&mut self, a: Pos, b: Pos, with: &str) -> Pos {
        let head = String::from(&self.lines[a.line][..byte(&self.lines[a.line], a.col)]);
        let tail = String::from(&self.lines[b.line][byte(&self.lines[b.line], b.col)..]);
        let mut new: Vec<String> = with.split('\n').map(String::from).collect();
        new[0].insert_str(0, &head);
        new.last_mut().unwrap().push_str(&tail);
        self.lines.splice(a.line..=b.line, new);
        end_of(a, with)
    }

    /// The one way the text changes: `with` replaces what is between `a`
    /// and `b`, the cursor goes after it and the selection ends. False if
    /// nothing changes (or the text is read-only).
    fn edit(&mut self, a: Pos, b: Pos, with: &str, group: Group) -> bool {
        if self.readonly || (a == b && with.is_empty()) {
            return false;
        }
        let before = self.sel();
        let removed = self.text_in(a, b);
        let end = self.replace(a, b, with);
        self.set_sel(Sel { cursor: end, anchor: None });
        let e = Edit { at: a, removed, inserted: String::from(with), before, after: self.sel(), group };
        self.push(e);
        true
    }

    fn push(&mut self, e: Edit) {
        self.redo.clear();
        if self.saved.is_some_and(|d| d > self.undo.len()) {
            self.saved = None; // the saved text was one of the steps just dropped
        }
        if let Some(last) = self.undo.last_mut()
            && mergeable(last, &e)
        {
            match e.group {
                Group::Typing => last.inserted.push_str(&e.inserted),
                Group::Backspace => {
                    last.removed.insert_str(0, &e.removed);
                    last.at = e.at;
                }
                _ => last.removed.push_str(&e.removed),
            }
            last.after = e.after;
            if self.saved == Some(self.undo.len()) {
                self.saved = None; // the step that was saved has changed
            }
            return;
        }
        self.undo.push(e);
        if self.undo.len() > UNDO_LIMIT {
            self.undo.remove(0);
            self.saved = match self.saved {
                Some(0) | None => None,
                Some(d) => Some(d - 1),
            };
        }
    }

    pub fn undo(&mut self) -> bool {
        let Some(e) = self.undo.pop() else { return false };
        let end = end_of(e.at, &e.inserted);
        self.replace(e.at, end, &e.removed);
        self.set_sel(e.before);
        self.redo.push(e);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(e) = self.redo.pop() else { return false };
        let end = end_of(e.at, &e.removed);
        self.replace(e.at, end, &e.inserted);
        self.set_sel(e.after);
        self.undo.push(e);
        true
    }

    // ---- Moving

    /// Move the cursor to `p`; with `extend` the selection grows to it,
    /// else it ends. Up and down keep the preferred column (`keep_want`).
    fn move_to(&mut self, p: Pos, extend: bool, keep_want: bool) {
        let p = self.clamp(p);
        if extend {
            self.anchor.get_or_insert(self.cursor);
        } else {
            self.anchor = None;
        }
        self.cursor = p;
        if !keep_want {
            self.want = vcol(&self.lines[p.line], p.col);
        }
    }

    /// The cursor to `p` (a click); with `extend`, a drag or Shift-click.
    pub fn set_cursor(&mut self, p: Pos, extend: bool) {
        self.move_to(p, extend, false);
    }

    pub fn left(&mut self, extend: bool) {
        if !extend && let Some((s, _)) = self.selection() {
            return self.move_to(s, false, false);
        }
        let c = self.cursor;
        let p = if c.col > 0 {
            Pos::new(c.line, c.col - 1)
        } else if c.line > 0 {
            Pos::new(c.line - 1, nchars(&self.lines[c.line - 1]))
        } else {
            c
        };
        self.move_to(p, extend, false);
    }

    pub fn right(&mut self, extend: bool) {
        if !extend && let Some((_, e)) = self.selection() {
            return self.move_to(e, false, false);
        }
        let c = self.cursor;
        let p = if c.col < nchars(&self.lines[c.line]) {
            Pos::new(c.line, c.col + 1)
        } else if c.line + 1 < self.lines.len() {
            Pos::new(c.line + 1, 0)
        } else {
            c
        };
        self.move_to(p, extend, false);
    }

    /// `n` lines up (`up`) or down, to the preferred column; the first or
    /// last line's start or end when there aren't that many.
    fn vertical(&mut self, n: usize, up: bool, extend: bool) {
        let c = self.cursor;
        let target = if up { c.line.checked_sub(n) } else { Some(c.line + n).filter(|&l| l < self.lines.len()) };
        match target {
            Some(l) => {
                let col = col_at_vcol(&self.lines[l], self.want);
                self.move_to(Pos::new(l, col), extend, true);
            }
            None if up => self.move_to(Pos::new(0, 0), extend, false),
            None => {
                let last = self.lines.len() - 1;
                self.move_to(Pos::new(last, nchars(&self.lines[last])), extend, false);
            }
        }
    }

    pub fn up(&mut self, extend: bool) {
        self.vertical(1, true, extend);
    }

    pub fn down(&mut self, extend: bool) {
        self.vertical(1, false, extend);
    }

    pub fn page_up(&mut self, rows: usize, extend: bool) {
        self.vertical(rows.max(1), true, extend);
    }

    pub fn page_down(&mut self, rows: usize, extend: bool) {
        self.vertical(rows.max(1), false, extend);
    }

    /// Home: the first character that isn't blank, or the line's start if
    /// the cursor is there already.
    pub fn home(&mut self, extend: bool) {
        let c = self.cursor;
        let first = self.lines[c.line].chars().take_while(|&ch| ch == ' ' || ch == '\t').count();
        self.move_to(Pos::new(c.line, if c.col == first { 0 } else { first }), extend, false);
    }

    pub fn end(&mut self, extend: bool) {
        let l = self.cursor.line;
        self.move_to(Pos::new(l, nchars(&self.lines[l])), extend, false);
    }

    pub fn doc_start(&mut self, extend: bool) {
        self.move_to(Pos::new(0, 0), extend, false);
    }

    pub fn doc_end(&mut self, extend: bool) {
        let last = self.lines.len() - 1;
        self.move_to(Pos::new(last, nchars(&self.lines[last])), extend, false);
    }

    /// Where Ctrl+Left goes from `p`: the start of the word before it
    /// (across line starts).
    fn word_left_of(&self, p: Pos) -> Pos {
        if p.col == 0 {
            return if p.line > 0 { Pos::new(p.line - 1, nchars(&self.lines[p.line - 1])) } else { p };
        }
        let chars: Vec<char> = self.lines[p.line].chars().collect();
        let mut i = p.col;
        while i > 0 && class(chars[i - 1]) == Class::Space {
            i -= 1;
        }
        if i > 0 {
            let k = class(chars[i - 1]);
            while i > 0 && class(chars[i - 1]) == k {
                i -= 1;
            }
        }
        Pos::new(p.line, i)
    }

    /// Where Ctrl+Right goes: the end of the next word.
    fn word_right_of(&self, p: Pos) -> Pos {
        let chars: Vec<char> = self.lines[p.line].chars().collect();
        if p.col >= chars.len() {
            return if p.line + 1 < self.lines.len() { Pos::new(p.line + 1, 0) } else { p };
        }
        let mut i = p.col;
        while i < chars.len() && class(chars[i]) == Class::Space {
            i += 1;
        }
        if i < chars.len() {
            let k = class(chars[i]);
            while i < chars.len() && class(chars[i]) == k {
                i += 1;
            }
        }
        Pos::new(p.line, i)
    }

    pub fn word_left(&mut self, extend: bool) {
        self.move_to(self.word_left_of(self.cursor), extend, false);
    }

    pub fn word_right(&mut self, extend: bool) {
        self.move_to(self.word_right_of(self.cursor), extend, false);
    }

    /// Select the word (or run of blanks or symbols) at `p`: a double click.
    pub fn select_word(&mut self, p: Pos) {
        let p = self.clamp(p);
        let chars: Vec<char> = self.lines[p.line].chars().collect();
        if chars.is_empty() {
            return self.move_to(p, false, false);
        }
        let at = p.col.min(chars.len() - 1);
        let k = class(chars[at]);
        let (mut s, mut e) = (at, at + 1);
        while s > 0 && class(chars[s - 1]) == k {
            s -= 1;
        }
        while e < chars.len() && class(chars[e]) == k {
            e += 1;
        }
        self.move_to(Pos::new(p.line, s), false, false);
        self.move_to(Pos::new(p.line, e), true, false);
    }

    pub fn select_all(&mut self) {
        self.move_to(Pos::new(0, 0), false, false);
        self.doc_end(true);
    }

    /// Go to line `n` (counted from 1; clamped), at its first character.
    pub fn goto_line(&mut self, n: usize) {
        self.move_to(Pos::new(n.saturating_sub(1), 0), false, false);
    }

    // ---- Changing

    /// Type `c` (over the selection, if there is one).
    pub fn insert_char(&mut self, c: char) -> bool {
        if c == '\n' {
            return self.newline();
        }
        if c.is_control() {
            return false;
        }
        let (a, b, group) = match self.selection() {
            Some((a, b)) => (a, b, Group::None),
            None => (self.cursor, self.cursor, Group::Typing),
        };
        let mut buf = [0u8; 4];
        self.edit(a, b, c.encode_utf8(&mut buf), group)
    }

    /// Insert text (a paste), over the selection; its line ends may be
    /// CRLF or CR.
    pub fn insert_str(&mut self, s: &str) -> bool {
        let s = s.replace("\r\n", "\n").replace('\r', "\n");
        let (a, b) = self.selection().unwrap_or((self.cursor, self.cursor));
        self.edit(a, b, &s, Group::None)
    }

    /// Enter: a new line, indented as this one is.
    pub fn newline(&mut self) -> bool {
        let (a, b) = self.selection().unwrap_or((self.cursor, self.cursor));
        let indent: String = self.lines[a.line].chars().take(a.col).take_while(|&c| c == ' ' || c == '\t').collect();
        let mut s = String::from("\n");
        s.push_str(&indent);
        self.edit(a, b, &s, Group::None)
    }

    /// Tab: spaces to the next stop; with a selection over several lines,
    /// every line moves in a stop. `back` (Shift+Tab) moves lines out.
    pub fn tab(&mut self, back: bool) -> bool {
        match self.selection() {
            Some((s, e)) if s.line != e.line => {
                let last = if e.col == 0 { e.line - 1 } else { e.line };
                self.indent_lines(s.line, last, back)
            }
            _ if back => self.indent_lines(self.cursor.line, self.cursor.line, true),
            sel => {
                let (a, b) = sel.unwrap_or((self.cursor, self.cursor));
                let n = TAB - vcol(&self.lines[a.line], a.col) % TAB;
                self.edit(a, b, &" ".repeat(n), Group::None)
            }
        }
    }

    /// Move lines `l0..=l1` one stop in (or out): one undo step, the
    /// selection kept on the same text.
    fn indent_lines(&mut self, l0: usize, l1: usize, back: bool) -> bool {
        if self.readonly {
            return false;
        }
        let mut text = String::new();
        let mut delta = Vec::new();
        for (i, l) in self.lines[l0..=l1].iter().enumerate() {
            if i > 0 {
                text.push('\n');
            }
            if back {
                let n = if l.starts_with('\t') { 1 } else { l.chars().take(TAB).take_while(|&c| c == ' ').count() };
                text.push_str(&l[n..]);
                delta.push(-(n as isize));
            } else if l.is_empty() {
                delta.push(0);
            } else {
                text.push_str(&" ".repeat(TAB));
                text.push_str(l);
                delta.push(TAB as isize);
            }
        }
        let (cursor, anchor) = (self.cursor, self.anchor);
        let a = Pos::new(l0, 0);
        let b = Pos::new(l1, nchars(&self.lines[l1]));
        if self.text_in(a, b) == text || !self.edit(a, b, &text, Group::None) {
            return false;
        }
        let shift = |p: Pos| {
            if (l0..=l1).contains(&p.line) {
                Pos::new(p.line, (p.col as isize + delta[p.line - l0]).max(0) as usize)
            } else {
                p
            }
        };
        self.cursor = self.clamp(shift(cursor));
        self.anchor = anchor.map(|p| self.clamp(shift(p)));
        self.want = vcol(&self.lines[self.cursor.line], self.cursor.col);
        let after = self.sel();
        if let Some(last) = self.undo.last_mut() {
            last.after = after;
        }
        true
    }

    /// Delete the selection.
    pub fn delete_selection(&mut self) -> bool {
        match self.selection() {
            Some((a, b)) => self.edit(a, b, "", Group::None),
            None => false,
        }
    }

    pub fn backspace(&mut self) -> bool {
        if self.selection().is_some() {
            return self.delete_selection();
        }
        let c = self.cursor;
        if c.col > 0 {
            self.edit(Pos::new(c.line, c.col - 1), c, "", Group::Backspace)
        } else if c.line > 0 {
            self.edit(Pos::new(c.line - 1, nchars(&self.lines[c.line - 1])), c, "", Group::None)
        } else {
            false
        }
    }

    pub fn delete(&mut self) -> bool {
        if self.selection().is_some() {
            return self.delete_selection();
        }
        let c = self.cursor;
        if c.col < nchars(&self.lines[c.line]) {
            self.edit(c, Pos::new(c.line, c.col + 1), "", Group::Delete)
        } else if c.line + 1 < self.lines.len() {
            self.edit(c, Pos::new(c.line + 1, 0), "", Group::None)
        } else {
            false
        }
    }

    /// Ctrl+Backspace: back to the start of the word.
    pub fn delete_word_left(&mut self) -> bool {
        if self.selection().is_some() {
            return self.delete_selection();
        }
        let a = self.word_left_of(self.cursor);
        self.edit(a, self.cursor, "", Group::None)
    }

    /// Ctrl+Delete: forward to the end of the word.
    pub fn delete_word_right(&mut self) -> bool {
        if self.selection().is_some() {
            return self.delete_selection();
        }
        let b = self.word_right_of(self.cursor);
        self.edit(self.cursor, b, "", Group::None)
    }

    // ---- The clipboard

    /// Copy the selection to the editor's clipboard; false if nothing is
    /// selected (or it is too big).
    pub fn copy(&mut self) -> bool {
        match self.selected_text() {
            Some(t) if t.len() <= MAX_CLIP => {
                self.clip = t;
                true
            }
            _ => false,
        }
    }

    pub fn cut(&mut self) -> bool {
        self.copy() && self.delete_selection()
    }

    pub fn paste(&mut self) -> bool {
        if self.clip.is_empty() {
            return false;
        }
        let s = self.clip.clone();
        self.insert_str(&s)
    }

    /// Put text on the clipboard (from outside).
    pub fn set_clipboard(&mut self, s: &str) {
        let mut end = s.len().min(MAX_CLIP);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        self.clip = String::from(&s[..end]);
    }

    // ---- Finding

    /// Select the next (or previous) place `query` is, from the cursor,
    /// wrapping round at the ends. A query with a capital letter matches
    /// exactly; an all-lowercase one ignores case. False if it isn't there.
    pub fn find(&mut self, query: &str, forward: bool) -> bool {
        if query.is_empty() || query.contains('\n') {
            return false;
        }
        let exact = query.chars().any(|c| c.is_uppercase());
        let q = if exact { String::from(query) } else { query.to_ascii_lowercase() };
        let qlen = nchars(&q);
        let n = self.lines.len();
        let sel = self.selection();
        let (from, to) = sel.unwrap_or((self.cursor, self.cursor));
        let hay = |i: usize| -> String { if exact { self.lines[i].clone() } else { self.lines[i].to_ascii_lowercase() } };
        let col_of = |h: &str, b: usize| nchars(&h[..b]);
        let found = if forward {
            // From the end of the selection: this line's rest, the lines
            // after, wrapping, and this line's start.
            let mut hit = None;
            'f: for k in 0..=n {
                let i = (to.line + k) % n;
                let h = hay(i);
                let start = if k == 0 { byte(&h, to.col) } else { 0 };
                let end = if k == n { byte(&h, to.col).min(h.len()) } else { h.len() };
                if start > end {
                    continue;
                }
                if let Some(b) = h[start..end].find(&q) {
                    hit = Some(Pos::new(i, col_of(&h, start + b)));
                    break 'f;
                }
            }
            hit
        } else {
            let mut hit = None;
            'b: for k in 0..=n {
                let i = (from.line + n - k % n) % n;
                let h = hay(i);
                let end = if k == 0 { byte(&h, from.col) } else { h.len() };
                let start = if k == n { byte(&h, from.col) } else { 0 };
                if start > end {
                    continue;
                }
                if let Some(b) = h[start..end].rfind(&q) {
                    hit = Some(Pos::new(i, col_of(&h, start + b)));
                    break 'b;
                }
            }
            hit
        };
        match found {
            Some(p) => {
                self.move_to(p, false, false);
                self.move_to(Pos::new(p.line, p.col + qlen), true, false);
                true
            }
            None => false,
        }
    }
}

fn mergeable(last: &Edit, e: &Edit) -> bool {
    if e.group == Group::None || last.group != e.group || last.after.cursor != e.before.cursor {
        return false;
    }
    let single = |s: &str| !s.contains('\n');
    match e.group {
        Group::Typing => {
            last.removed.is_empty()
                && e.removed.is_empty()
                && single(&last.inserted)
                && end_of(last.at, &last.inserted) == e.at
                // A word at a time: a new word starts a new step.
                && !(last.inserted.ends_with(' ') && !e.inserted.starts_with(' '))
        }
        Group::Backspace => {
            last.inserted.is_empty() && e.inserted.is_empty() && single(&last.removed) && single(&e.removed) && end_of(e.at, &e.removed) == last.at
        }
        Group::Delete => last.inserted.is_empty() && e.inserted.is_empty() && single(&last.removed) && single(&e.removed) && e.at == last.at,
        Group::None => false,
    }
}

/// What part of the text a window shows: the first line, and the first
/// display column.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct View {
    pub top: usize,
    pub left: usize,
}

impl View {
    /// Scroll as little as it takes to show the cursor in a window of
    /// `rows` lines and `cols` columns.
    pub fn follow(&mut self, ed: &Editor, rows: usize, cols: usize) {
        let (rows, cols) = (rows.max(1), cols.max(1));
        let c = ed.cursor();
        if c.line < self.top {
            self.top = c.line;
        } else if c.line >= self.top + rows {
            self.top = c.line + 1 - rows;
        }
        let v = vcol(ed.line(c.line), c.col);
        if v < self.left {
            self.left = v;
        } else if v >= self.left + cols {
            self.left = v + 1 - cols;
        }
    }

    /// Scroll by `lines` (negative: up), keeping at least the last line in
    /// view.
    pub fn scroll(&mut self, ed: &Editor, lines: i32) {
        let top = self.top as i64 + lines as i64;
        self.top = top.clamp(0, ed.line_count() as i64 - 1) as usize;
    }

    /// The text got shorter: keep the view inside it.
    pub fn clamp(&mut self, ed: &Editor) {
        self.top = self.top.min(ed.line_count() - 1);
    }
}

#[cfg(test)]
mod tests;
