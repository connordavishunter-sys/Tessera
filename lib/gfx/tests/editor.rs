//! The editor's buffer and view on the host: what typing, the caret keys
//! and the mouse do to the text and the caret, how a file's text comes
//! back out as it went in, and what gets drawn.

use gfx::editor::{Editor, MAX_BYTES, TAB};
use gfx::grid::Metrics;
use gfx::widget::{Input, Key};
use gfx::{Canvas, Font, Rect, theme};

const M: Metrics = Metrics { w: 8, h: 16, ascent: 12 };

fn font() -> Font {
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../third_party/fonts/JetBrainsMono-Regular.ttf");
    Font::from_bytes(&std::fs::read(path).unwrap()).unwrap()
}

/// An editor 400 x 100 pixels (5 lines and, with the gutter, 40 columns).
fn editor(text: &str) -> Editor {
    let mut e = Editor::new();
    e.load(text);
    e.layout(Rect::new(0, 0, 400, 100), M);
    e
}

fn typ(e: &mut Editor, s: &str) {
    for c in s.chars() {
        e.input(if c == '\n' { Input::Key(Key::Enter) } else { Input::Char(c) });
    }
}

fn key(e: &mut Editor, k: Key) -> bool {
    e.input(Input::Key(k))
}

#[test]
fn typing_and_lines() {
    let mut e = editor("");
    assert!(!e.modified);
    typ(&mut e, "ab\ncd");
    assert_eq!(e.text(), "ab\ncd\n");
    assert_eq!(e.position(), (2, 3));
    assert!(e.modified);
    key(&mut e, Key::Left);
    key(&mut e, Key::Left);
    key(&mut e, Key::Left);
    assert_eq!(e.position(), (1, 3), "Left at the start of a line goes to the end of the one above");
    key(&mut e, Key::Enter);
    assert_eq!(e.text(), "ab\n\ncd\n");
    key(&mut e, Key::Backspace);
    assert_eq!(e.text(), "ab\ncd\n", "Backspace at the start of a line joins it to the one above");
    assert_eq!(e.position(), (1, 3));
    key(&mut e, Key::Delete);
    assert_eq!(e.text(), "abcd\n", "Delete at the end of a line joins the next");
    key(&mut e, Key::Home);
    assert!(!key(&mut e, Key::Backspace), "nothing before the start");
    key(&mut e, Key::End);
    assert!(!key(&mut e, Key::Delete), "nothing after the end");
    assert!(!e.input(Input::Char('\u{e9}')), "ASCII only");
    assert!(!e.input(Input::Ctrl('s')));
}

#[test]
fn files_come_back_as_they_were() {
    for text in ["", "one", "one\n", "a\n\nb\n", "a\n\n", "\n", "tab\there\n"] {
        let mut e = editor(text);
        assert_eq!(e.text(), text, "{text:?}");
        assert_eq!(e.len_bytes(), text.len(), "{text:?}");
        assert!(!e.modified);
        // Looking around changes nothing.
        key(&mut e, Key::Down);
        key(&mut e, Key::End);
        assert_eq!(e.text(), text);
    }
    let e = editor("é\n");
    assert_eq!(e.len_bytes(), 3);
    assert_eq!(editor("a\nb").line_count(), 2);
    assert_eq!(editor("a\nb\n").line_count(), 2);
}

#[test]
fn indent_follows_the_line() {
    let mut e = editor("");
    typ(&mut e, "  if x:\n");
    assert_eq!(e.position(), (2, 3), "the new line starts under the old one's text");
    typ(&mut e, "y");
    assert_eq!(e.text(), "  if x:\n  y\n");
    // Enter inside the indent carries only what is before the caret.
    let mut e = editor("    x");
    key(&mut e, Key::Right);
    key(&mut e, Key::Right);
    key(&mut e, Key::Enter);
    assert_eq!(e.text(), "  \n    x", "what is before the caret, as the new line's indent");
}

#[test]
fn tab_inserts_to_the_next_stop() {
    let mut e = editor("");
    key(&mut e, Key::Tab);
    assert_eq!(e.text(), "    \n");
    typ(&mut e, "a");
    key(&mut e, Key::Tab);
    assert_eq!(e.line(0), "    a   ", "to the stop at 8");
    assert_eq!(TAB, 4);
    // A tab in a file is one character, several columns.
    let mut e = editor("\tx");
    assert_eq!(e.position(), (1, 1));
    key(&mut e, Key::Right);
    assert_eq!(e.position(), (1, 5));
    key(&mut e, Key::Right);
    assert_eq!(e.position(), (1, 6));
    assert_eq!(e.text(), "\tx", "no newline was there, none is added");
}

#[test]
fn up_and_down_keep_their_column() {
    let mut e = editor("abcdef\nab\nabcdef\n");
    for _ in 0..5 {
        key(&mut e, Key::Right);
    }
    assert_eq!(e.position(), (1, 6));
    key(&mut e, Key::Down);
    assert_eq!(e.position(), (2, 3), "a short line: its end");
    key(&mut e, Key::Down);
    assert_eq!(e.position(), (3, 6), "and back to the column asked for");
    key(&mut e, Key::Down);
    assert_eq!(e.position(), (3, 7), "Down on the last line goes to its end");
    key(&mut e, Key::Up);
    key(&mut e, Key::Up);
    key(&mut e, Key::Up);
    assert_eq!(e.position().0, 1);
    key(&mut e, Key::Up);
    assert_eq!(e.position(), (1, 1), "Up on the first line goes to its start");
}

#[test]
fn the_view_follows_the_caret() {
    let text: String = (0..30).map(|i| format!("line {i}\n")).collect();
    let mut e = editor(&text);
    let (rows, cols) = e.size();
    assert_eq!((rows, cols), (5, 43), "the size is what fits: the gutter and its room are 44 pixels");
    assert_eq!(e.scroll_pos(), (0, 0));
    for _ in 0..rows {
        key(&mut e, Key::Down);
    }
    assert_eq!(e.scroll_pos().0, 1, "one line past the bottom scrolls one line");
    key(&mut e, Key::PageDown);
    let top = e.scroll_pos().0;
    assert!(top > 1 && e.position().0 > top, "a page down moves both");
    for _ in 0..40 {
        key(&mut e, Key::PageUp);
    }
    assert_eq!((e.position().0, e.scroll_pos().0), (1, 0), "and back to the start");
    // The wheel moves the view and leaves the caret.
    assert!(e.input(Input::Wheel(10, 10, -1)));
    assert_eq!(e.scroll_pos().0, 3);
    assert_eq!(e.position().0, 1);
    assert!(e.input(Input::Wheel(10, 10, 5)));
    assert_eq!(e.scroll_pos().0, 0);
    assert!(!e.input(Input::Wheel(10, 10, 5)), "at the top already");
    // Typing brings the caret back into view.
    e.input(Input::Wheel(10, 10, -3));
    typ(&mut e, "x");
    assert_eq!(e.scroll_pos().0, 0);
}

#[test]
fn long_lines_scroll_across() {
    let long = "x".repeat(100);
    let mut e = editor(&long);
    let (_, cols) = e.size();
    key(&mut e, Key::End);
    assert_eq!(e.scroll_pos().1, 101 - cols, "the caret at the end is the last column");
    key(&mut e, Key::Home);
    assert_eq!(e.scroll_pos().1, 0);
}

#[test]
fn clicks_place_the_caret() {
    // The gutter: 4 digits' room (3 and one) and 6, then 6 before the text.
    let mut e = editor("abcd\nxy\n");
    let x0 = 4 * 8 + 6 + 6;
    e.input(Input::Press(x0 + 2 * 8 + 1, 3));
    assert_eq!(e.position(), (1, 3), "after two characters");
    e.input(Input::Press(x0 + 2 * 8 + 5, 3));
    assert_eq!(e.position(), (1, 4), "the right half of the third: after it");
    e.input(Input::Press(x0 + 7 * 8, 20));
    assert_eq!(e.position(), (2, 3), "past a line's end: its end");
    e.input(Input::Press(x0, 90));
    assert_eq!(e.position(), (2, 1), "below the text: the last line");
    e.input(Input::Press(2, 3));
    assert_eq!(e.position(), (1, 1), "in the gutter: the line's start");
    e.input(Input::Press(500, 3));
    assert_eq!(e.position(), (1, 1), "outside it: nothing");
    key(&mut e, Key::Down);
    typ(&mut e, "!");
    assert_eq!(e.text(), "abcd\n!xy\n");
}

#[test]
fn it_stops_at_its_size() {
    let mut e = editor(&"x".repeat(MAX_BYTES - 1));
    assert!(e.input(Input::Char('y')));
    assert_eq!(e.len_bytes(), MAX_BYTES);
    assert!(!e.input(Input::Char('z')));
    assert!(!key(&mut e, Key::Enter));
    assert_eq!(e.len_bytes(), MAX_BYTES);
}

#[test]
fn drawn_with_a_caret() {
    let t = theme::CLAY;
    let mut f = font();
    let e = editor("hi\n\tthere\n");
    let mut cv = Canvas::new(400, 100).unwrap();
    cv.clear(0);
    e.draw(&mut cv, &t, &mut f, true);
    let x0 = 4 * 8 + 6 + 6;
    assert_eq!(cv.get(x0, 3), t.accent, "the caret, an accent bar at the start of the first line");
    assert_eq!(cv.get(x0 + 1, 3 + 8), t.accent);
    assert_eq!(cv.get(398, 98), t.window, "the page is the window's colour");
    assert_eq!(cv.get(0, 98), gfx::widget::mix(t.window, t.border, 90), "the gutter's");
    let hl = gfx::widget::mix(t.window, t.border, 110);
    let ink = |cv: &Canvas, r: Rect| (r.y0..r.y1).any(|y| (r.x0..r.x1).any(|x| ![t.window, hl].contains(&cv.get(x, y))));
    assert!(ink(&cv, Rect::new(x0 + 8, 3, 8, 14)), "the 'i' is drawn");
    assert!(!ink(&cv, Rect::new(x0 + 16, 3, 100, 14)), "nothing after the line's end");
    assert!(!ink(&cv, Rect::new(x0, 19, 4 * 8, 14)), "the tab is blank");
    assert!(ink(&cv, Rect::new(x0 + 4 * 8, 19, 8, 14)), "'t' is after it");
    // Without the keyboard the caret is muted.
    e.draw(&mut cv, &t, &mut f, false);
    assert_eq!(cv.get(x0, 3), t.muted);
    // Drawing marks the area, and nothing outside.
    cv.take_damage();
    e.draw(&mut cv, &t, &mut f, true);
    assert_eq!(cv.take_damage(), Some(Rect::new(0, 0, 400, 100)));
}
