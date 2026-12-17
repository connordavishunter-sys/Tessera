//! Widgets: labels, buttons and text fields, laid out in rows by a `Ui`,
//! which takes the window's input and says what happened (a button
//! clicked, a field changed or submitted). It knows nothing of the system:
//! the toolkit turns key codes into `Input` (`toolkit::keys`), and the host
//! drives the same code to draw the same pixels (`gfxref`).
//!
//! Layout: a column of rows within the area, `PAD` from its edges and
//! `GAP` apart. A row's height is its tallest widget's; a `Fill` row
//! shares its width among its widgets, a `Start` or `End` row packs them
//! at their own widths at its left or right. The layout is worked out
//! again for each new area (a resized window).
//!
//! Focus: the widget that gets the keys. A press on a field or a button
//! gives it the focus, Tab and Shift+Tab move it along the focusable
//! ones. It shows (an accent ring on a button, an accent border and a
//! caret in a field) only while the window has the keyboard.
//!
//! Drawing: `draw` draws it all; after that, `draw_changed` draws only the
//! widgets whose look changed (and marks only them as damage).

use alloc::string::String;
use alloc::vec::Vec;

use crate::{Canvas, Font, Rect, Rgb, Theme, iround};

/// What the window gets, as the widgets need it. Positions are in the
/// canvas.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Input {
    /// The pointer is at (x, y).
    Move(i32, i32),
    /// The (left) button went down, or up, at (x, y).
    Press(i32, i32),
    Release(i32, i32),
    /// The pointer left the window.
    Leave,
    /// A character typed (printable ASCII).
    Char(char),
    Key(Key),
    /// The window got, or lost, the keyboard.
    Focus(bool),
    /// A letter (`a` to `z`) typed with Ctrl held. The widgets ignore it;
    /// a program that has shortcuts takes it.
    Ctrl(char),
    /// The wheel turned by this many notches (positive: up, away from the
    /// user), with the pointer at (x, y). The widgets ignore it.
    Wheel(i32, i32, i32),
}

/// The keys that do something other than type.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Tab,
    BackTab,
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Home,
    End,
    Up,
    Down,
    PageUp,
    PageDown,
    Escape,
}

/// What came of an input.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Action {
    /// Button `id` was clicked (or pressed with Enter or Space).
    Clicked(usize),
    /// Field `id`'s text changed.
    Changed(usize),
    /// Enter in field `id`.
    Submitted(usize),
}

/// A label's look.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Style {
    Heading,
    Body,
    Muted,
}

pub struct Label {
    pub text: String,
    pub style: Style,
}

pub struct Button {
    pub text: String,
    /// The accent's colour (the one to press), or the window's with a
    /// border.
    pub primary: bool,
}

pub struct TextField {
    pub text: String,
    /// Shown, muted, while it is empty and has no caret.
    pub placeholder: String,
    /// The caret, as a byte (and char: ASCII only) index into `text`.
    pub cursor: usize,
}

/// The longest text a field takes.
pub const FIELD_MAX: usize = 64;

pub enum Widget {
    Label(Label),
    Button(Button),
    Field(TextField),
}

impl Widget {
    pub fn label(text: &str, style: Style) -> Widget {
        Widget::Label(Label { text: String::from(text), style })
    }
    pub fn button(text: &str, primary: bool) -> Widget {
        Widget::Button(Button { text: String::from(text), primary })
    }
    pub fn field(placeholder: &str) -> Widget {
        Widget::Field(TextField { text: String::new(), placeholder: String::from(placeholder), cursor: 0 })
    }

    fn focusable(&self) -> bool {
        !matches!(self, Widget::Label(_))
    }

    /// Its size at rest, (w, h).
    fn size(&self, ui: &Font, t: &Theme) -> (i32, i32) {
        let g = t.grid;
        match self {
            Widget::Label(l) => {
                let px = label_px(l.style, t);
                (iround(ui.measure(px, &l.text)).max(1), iround(ui.line(px).height))
            }
            Widget::Button(b) => ((iround(ui.measure(t.text_px, &b.text)) + 8 * g).max(20 * g), 9 * g),
            Widget::Field(_) => (60 * g, 9 * g),
        }
    }
}

/// The room around the rows, and between rows and between the widgets in
/// a row.
pub const PAD: i32 = 24;
pub const GAP: i32 = 12;
/// A field's text is this far in from its edge.
const INSET: i32 = 12;

fn label_px(s: Style, t: &Theme) -> f32 {
    if s == Style::Heading { t.heading_px } else { t.text_px }
}

/// How a row places its widgets.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Fill,
    Start,
    End,
    /// The widgets at their own widths, except the first, which takes
    /// what is left of the row (a field with buttons beside it).
    Stretch,
}

struct Row {
    items: Vec<usize>,
    align: Align,
    /// Room above it, besides `GAP` (0 for the first row).
    space: i32,
}

/// `a` mixed toward `b` by `f` (0-255).
pub fn mix(a: Rgb, b: Rgb, f: u32) -> Rgb {
    let ch = |s: u32| (((a >> s & 0xFF) * (255 - f) + (b >> s & 0xFF) * f + 127) / 255) << s;
    ch(16) | ch(8) | ch(0)
}

pub struct Ui {
    pub widgets: Vec<Widget>,
    /// The room around the rows (`PAD`, unless set).
    pub pad: i32,
    rects: Vec<Rect>,
    rows: Vec<Row>,
    area: Rect,
    /// The widget under the pointer, the one the button went down on, and
    /// the one with the focus.
    hover: Option<usize>,
    pressed: Option<usize>,
    focus: Option<usize>,
    /// The window has the keyboard.
    active: bool,
    /// Widgets to draw again (bit i: widget i).
    changed: u64,
}

impl Default for Ui {
    fn default() -> Self {
        Self::new()
    }
}

impl Ui {
    pub fn new() -> Ui {
        Ui {
            widgets: Vec::new(),
            pad: PAD,
            rects: Vec::new(),
            rows: Vec::new(),
            area: Rect::new(0, 0, 0, 0),
            hover: None,
            pressed: None,
            focus: None,
            active: false,
            changed: 0,
        }
    }

    /// A new row of `widgets` (at most 64 in all), `space` more pixels
    /// below the last; returns their ids, in order.
    pub fn row(&mut self, align: Align, space: i32, widgets: impl IntoIterator<Item = Widget>) -> Vec<usize> {
        let mut ids = Vec::new();
        for w in widgets {
            assert!(self.widgets.len() < 64, "at most 64 widgets");
            ids.push(self.widgets.len());
            self.widgets.push(w);
            self.rects.push(Rect::new(0, 0, 0, 0));
        }
        self.rows.push(Row { items: ids.clone(), align, space });
        ids
    }

    /// Lay the rows out in `area`.
    pub fn layout(&mut self, area: Rect, ui: &Font, t: &Theme) {
        self.area = area;
        let (x0, x1) = (area.x0 + self.pad, area.x1 - self.pad);
        let mut y = area.y0 + self.pad;
        for (n, row) in self.rows.iter().enumerate() {
            if n > 0 {
                y += GAP + row.space;
            }
            let sizes: Vec<(i32, i32)> = row.items.iter().map(|&i| self.widgets[i].size(ui, t)).collect();
            let h = sizes.iter().map(|s| s.1).max().unwrap_or(0);
            let k = row.items.len() as i32;
            match row.align {
                Align::Fill => {
                    let w = ((x1 - x0 - GAP * (k - 1)) / k.max(1)).max(0);
                    for (j, &i) in row.items.iter().enumerate() {
                        self.rects[i] = Rect::new(x0 + j as i32 * (w + GAP), y, w, h);
                    }
                }
                Align::Stretch => {
                    let rest: i32 = sizes.iter().skip(1).map(|s| s.0 + GAP).sum();
                    let mut x = x0;
                    for (j, &i) in row.items.iter().enumerate() {
                        let w = if j == 0 { (x1 - x0 - rest).max(0) } else { sizes[j].0 };
                        self.rects[i] = Rect::new(x, y, w, h);
                        x += w + GAP;
                    }
                }
                Align::Start | Align::End => {
                    let total: i32 = sizes.iter().map(|s| s.0).sum::<i32>() + GAP * (k - 1);
                    let mut x = if row.align == Align::Start { x0 } else { x1 - total };
                    for (j, &i) in row.items.iter().enumerate() {
                        self.rects[i] = Rect::new(x, y, sizes[j].0, h);
                        x += sizes[j].0 + GAP;
                    }
                }
            }
            y += h;
        }
    }

    /// The least content size the rows need: (w, h).
    pub fn min_size(&self, ui: &Font, t: &Theme) -> (i32, i32) {
        let mut w = 0;
        let mut h = 2 * self.pad;
        for (n, row) in self.rows.iter().enumerate() {
            let sizes: Vec<(i32, i32)> = row.items.iter().map(|&i| self.widgets[i].size(ui, t)).collect();
            w = w.max(sizes.iter().map(|s| s.0).sum::<i32>() + GAP * (sizes.len() as i32 - 1));
            h += sizes.iter().map(|s| s.1).max().unwrap_or(0) + if n > 0 { GAP + row.space } else { 0 };
        }
        (w + 2 * self.pad, h)
    }

    /// Widget `id`'s place.
    pub fn rect(&self, id: usize) -> Rect {
        self.rects[id]
    }

    /// The widget with the focus.
    pub fn focus(&self) -> Option<usize> {
        self.focus
    }

    /// Give widget `id` the focus (`None`: none).
    pub fn set_focus(&mut self, id: Option<usize>) {
        if self.focus != id {
            self.touch(self.focus);
            self.focus = id.filter(|&i| self.widgets[i].focusable());
            self.touch(self.focus);
        }
    }

    /// A field's text (empty for anything else).
    pub fn text(&self, id: usize) -> &str {
        match &self.widgets[id] {
            Widget::Field(f) => &f.text,
            Widget::Label(l) => &l.text,
            Widget::Button(b) => &b.text,
        }
    }

    /// Set a label's, a button's or a field's text (a field's caret goes
    /// to its end).
    pub fn set_text(&mut self, id: usize, s: &str) {
        match &mut self.widgets[id] {
            Widget::Field(f) => {
                f.text = s.chars().filter(|c| (' '..='~').contains(c)).take(FIELD_MAX).collect();
                f.cursor = f.text.len();
            }
            Widget::Label(l) => l.text = String::from(s),
            Widget::Button(b) => b.text = String::from(s),
        }
        self.touch(Some(id));
    }

    fn touch(&mut self, id: Option<usize>) {
        if let Some(i) = id {
            self.changed |= 1 << i;
        }
    }

    fn at(&self, x: i32, y: i32) -> Option<usize> {
        (0..self.widgets.len()).find(|&i| {
            let r = self.rects[i];
            self.widgets[i].focusable() && x >= r.x0 && x < r.x1 && y >= r.y0 && y < r.y1
        })
    }

    /// Take an input; what came of it.
    pub fn input(&mut self, e: Input, ui: &Font, t: &Theme) -> Option<Action> {
        match e {
            Input::Move(x, y) => {
                let h = self.at(x, y);
                if h != self.hover {
                    self.touch(self.hover);
                    self.hover = h;
                    self.touch(h);
                }
                None
            }
            Input::Leave => {
                self.touch(self.hover);
                self.hover = None;
                None
            }
            Input::Press(x, y) => {
                let h = self.at(x, y);
                self.pressed = h;
                self.touch(h);
                self.set_focus(h);
                if let Some(i) = h
                    && let Widget::Field(f) = &mut self.widgets[i]
                {
                    f.cursor = caret_at(f, ui, t, self.rects[i], x);
                }
                None
            }
            Input::Release(x, y) => {
                let p = self.pressed.take();
                self.touch(p);
                match p {
                    Some(i) if matches!(self.widgets[i], Widget::Button(_)) && self.at(x, y) == Some(i) => Some(Action::Clicked(i)),
                    _ => None,
                }
            }
            Input::Focus(on) => {
                self.active = on;
                self.touch(self.focus);
                None
            }
            Input::Ctrl(_) | Input::Wheel(..) => None,
            Input::Key(Key::Tab) => {
                self.move_focus(true);
                None
            }
            Input::Key(Key::BackTab) => {
                self.move_focus(false);
                None
            }
            Input::Key(k) => {
                let i = self.focus?;
                match &mut self.widgets[i] {
                    Widget::Button(_) if k == Key::Enter => Some(Action::Clicked(i)),
                    Widget::Field(_) if k == Key::Enter => Some(Action::Submitted(i)),
                    Widget::Field(f) => {
                        let before = (f.text.len(), f.cursor);
                        let edited = edit(f, k);
                        if (f.text.len(), f.cursor) != before {
                            self.touch(Some(i));
                        }
                        edited.then_some(Action::Changed(i))
                    }
                    _ => None,
                }
            }
            Input::Char(c) => {
                let i = self.focus?;
                match &mut self.widgets[i] {
                    Widget::Button(_) if c == ' ' => Some(Action::Clicked(i)),
                    Widget::Field(f) if (' '..='~').contains(&c) && f.text.len() < FIELD_MAX => {
                        f.text.insert(f.cursor, c);
                        f.cursor += 1;
                        self.touch(Some(i));
                        Some(Action::Changed(i))
                    }
                    _ => None,
                }
            }
        }
    }

    /// The next (or previous) focusable widget gets the focus, round.
    fn move_focus(&mut self, forward: bool) {
        let n = self.widgets.len();
        let start = self.focus.unwrap_or(if forward { n - 1 } else { 0 });
        let next = (1..=n)
            .map(|k| if forward { (start + k) % n } else { (start + n - k % n) % n })
            .find(|&i| self.widgets[i].focusable());
        self.set_focus(next);
    }

    /// Draw it all: the area in the window's colour, then every widget.
    pub fn draw(&mut self, cv: &mut Canvas, ui: &mut Font, t: &Theme) {
        cv.fill_rect(self.area, t.window);
        for i in 0..self.widgets.len() {
            self.draw_one(cv, ui, t, i);
        }
        self.changed = 0;
    }

    /// Draw the widgets that changed since the last draw; whether any had.
    pub fn draw_changed(&mut self, cv: &mut Canvas, ui: &mut Font, t: &Theme) -> bool {
        let changed = core::mem::take(&mut self.changed);
        for i in (0..self.widgets.len()).filter(|i| changed & 1 << i != 0) {
            let r = self.rects[i];
            // Its ring included.
            cv.fill_rect(Rect { x0: r.x0 - RING, y0: r.y0 - RING, x1: r.x1 + RING, y1: r.y1 + RING }.intersect(self.area), t.window);
            self.draw_one(cv, ui, t, i);
        }
        changed != 0
    }

    fn draw_one(&self, cv: &mut Canvas, ui: &mut Font, t: &Theme, i: usize) {
        let r = self.rects[i];
        if r.is_empty() {
            return;
        }
        let focused = self.active && self.focus == Some(i);
        let (hover, pressed) = (self.hover == Some(i), self.pressed == Some(i) && self.hover == Some(i));
        let line = ui.line(t.text_px);
        let mid = r.y0 + iround((r.h() as f32 + line.ascent + line.descent) / 2.0);
        match &self.widgets[i] {
            Widget::Label(l) => {
                let px = label_px(l.style, t);
                let c = match l.style {
                    Style::Heading => t.accent,
                    Style::Body => t.text,
                    Style::Muted => t.muted,
                };
                ui.draw(cv, px, r.x0 as f32, r.y0 + iround(ui.line(px).ascent), c, &l.text);
            }
            Widget::Button(b) => {
                let (fill, ink) = match (b.primary, pressed, hover) {
                    (true, true, _) => (mix(t.accent, t.text, 64), t.on_accent),
                    (true, false, true) => (mix(t.accent, t.text, 32), t.on_accent),
                    (true, false, false) => (t.accent, t.on_accent),
                    (false, true, _) => (t.border, t.text),
                    (false, false, true) => (mix(t.window, t.border, 128), t.text),
                    (false, false, false) => (t.window, t.text),
                };
                cv.fill_round_rect(r, t.control_radius, fill);
                if !b.primary {
                    cv.stroke_round_rect(r, t.control_radius, t.border);
                }
                if focused {
                    ring(cv, r, t);
                }
                let x = r.x0 as f32 + (r.w() as f32 - ui.measure(t.text_px, &b.text)) / 2.0;
                ui.draw(cv, t.text_px, iround(x) as f32, mid, ink, &b.text);
            }
            Widget::Field(f) => {
                cv.fill_round_rect(r, t.control_radius, t.window);
                cv.stroke_round_rect(r, t.control_radius, if focused { t.accent } else { t.border });
                let x0 = r.x0 + INSET;
                if f.text.is_empty() && !focused {
                    let room = (r.w() - 2 * INSET) as f32;
                    draw_fitting(cv, ui, t.text_px, x0 as f32, mid, t.muted, &f.placeholder, room);
                } else {
                    let first = first_shown(f, ui, t, r);
                    let room = (r.w() - 2 * INSET) as f32;
                    draw_fitting(cv, ui, t.text_px, x0 as f32, mid, t.text, &f.text[first..], room);
                    if focused {
                        let cx = x0 + iround(ui.measure(t.text_px, &f.text[first..f.cursor]));
                        let top = mid - iround(line.ascent);
                        cv.fill_rect(Rect::new(cx, top, 2, mid - iround(line.descent) - top), t.accent);
                    }
                }
            }
        }
        cv.mark(Rect { x0: r.x0 - RING, y0: r.y0 - RING, x1: r.x1 + RING, y1: r.y1 + RING });
    }
}

/// How far outside a focused button its ring is drawn.
const RING: i32 = 3;

fn ring(cv: &mut Canvas, r: Rect, t: &Theme) {
    let o = Rect { x0: r.x0 - RING, y0: r.y0 - RING, x1: r.x1 + RING, y1: r.y1 + RING };
    cv.stroke_round_rect(o, t.control_radius + RING as f32, t.accent);
}

/// Draw the characters of `s` that fit in `room` pixels from `x`.
#[allow(clippy::too_many_arguments)]
fn draw_fitting(cv: &mut Canvas, ui: &mut Font, px: f32, x: f32, base: i32, c: Rgb, s: &str, room: f32) {
    let n = (0..=s.len()).rev().find(|&n| ui.measure(px, &s[..n]) <= room).unwrap_or(0);
    ui.draw(cv, px, x, base, c, &s[..n]);
}

/// The first character a field shows: as many as fit before the caret.
fn first_shown(f: &TextField, ui: &Font, t: &Theme, r: Rect) -> usize {
    let room = (r.w() - 2 * INSET - 2) as f32;
    (0..=f.cursor).find(|&s| ui.measure(t.text_px, &f.text[s..f.cursor]) <= room).unwrap_or(f.cursor)
}

/// The caret position nearest x, in field `f` at `r`.
fn caret_at(f: &TextField, ui: &Font, t: &Theme, r: Rect, x: i32) -> usize {
    let first = first_shown(f, ui, t, r);
    let x = (x - r.x0 - INSET) as f32;
    (first..=f.text.len())
        .min_by_key(|&i| iround((ui.measure(t.text_px, &f.text[first..i]) - x).abs() * 16.0))
        .unwrap_or(f.text.len())
}

/// An editing key in field `f`; whether its text changed.
fn edit(f: &mut TextField, k: Key) -> bool {
    match k {
        Key::Backspace if f.cursor > 0 => {
            f.cursor -= 1;
            f.text.remove(f.cursor);
            true
        }
        Key::Delete if f.cursor < f.text.len() => {
            f.text.remove(f.cursor);
            true
        }
        Key::Left => {
            f.cursor = f.cursor.saturating_sub(1);
            false
        }
        Key::Right => {
            f.cursor = (f.cursor + 1).min(f.text.len());
            false
        }
        Key::Home => {
            f.cursor = 0;
            false
        }
        Key::End => {
            f.cursor = f.text.len();
            false
        }
        _ => false,
    }
}
