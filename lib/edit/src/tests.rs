extern crate std;

use super::*;

fn ed(s: &str) -> Editor {
    Editor::from_bytes(s.as_bytes()).unwrap()
}

fn text(e: &Editor) -> String {
    String::from_utf8(e.to_bytes()).unwrap()
}

fn type_str(e: &mut Editor, s: &str) {
    for c in s.chars() {
        e.insert_char(c);
    }
}

fn at(e: &Editor) -> (usize, usize) {
    (e.cursor().line, e.cursor().col)
}

#[test]
fn columns_and_tabs() {
    assert_eq!(vcol("a\tb", 0), 0);
    assert_eq!(vcol("a\tb", 1), 1);
    assert_eq!(vcol("a\tb", 2), 4);
    assert_eq!(vcol("a\tb", 3), 5);
    assert_eq!(vcol("\t\t", 2), 8);
    // Nearest boundary: inside a tab, the closer end.
    assert_eq!(col_at_vcol("a\tb", 0), 0);
    assert_eq!(col_at_vcol("a\tb", 1), 1);
    assert_eq!(col_at_vcol("a\tb", 2), 1);
    assert_eq!(col_at_vcol("a\tb", 3), 2);
    assert_eq!(col_at_vcol("a\tb", 4), 2);
    assert_eq!(col_at_vcol("a\tb", 99), 3);
    assert_eq!(col_at_vcol("", 5), 0);
}

#[test]
fn files_round_trip() {
    for s in ["", "\n", "a", "a\n", "a\nb", "a\nb\n", "\n\n", "a\r\nb\r\n", "a\r\nb", "mixed\r\nlines\n", "tab\there\n", "héllo wörld\n"] {
        let e = ed(s);
        assert_eq!(text(&e), s, "{s:?}");
    }
    assert!(ed("a\r\nb\r\n").crlf);
    assert!(!ed("a\r\nb\n").crlf);
    assert_eq!(ed("a\r\nb\n").line(0), "a\r"); // mixed: the CRs stay
    assert!(!ed("a").final_newline);
    assert!(ed("a\n").final_newline);
    assert_eq!(ed("a\nb\n").line_count(), 2);
    assert_eq!(ed("").line_count(), 1);
}

#[test]
fn refused_files() {
    assert_eq!(Editor::from_bytes(b"a\0b").err(), Some(LoadError::Binary));
    assert_eq!(Editor::from_bytes(&alloc::vec![b'x'; MAX_BYTES + 1]).err(), Some(LoadError::TooBig));
    assert!(Editor::from_bytes(&alloc::vec![b'x'; MAX_BYTES]).is_ok());
    // Not UTF-8: loads, but can't be edited (saving would change it).
    let mut e = Editor::from_bytes(b"caf\xE9\n").unwrap();
    assert!(e.lossy && e.readonly);
    assert!(e.line(0).contains('\u{FFFD}'));
    assert!(!e.insert_char('x'));
    assert!(!e.backspace());
}

#[test]
fn typing_and_newlines() {
    let mut e = Editor::new();
    type_str(&mut e, "hello");
    e.insert_char('\n');
    type_str(&mut e, "world");
    assert_eq!(text(&e), "hello\nworld\n");
    assert_eq!(at(&e), (1, 5));
    assert!(!e.insert_char('\u{7}'), "control characters aren't typed");
    assert!(!e.insert_char('\t'), "Tab goes through tab(), not as a character");
    // Typing inside a line.
    e.set_cursor(Pos::new(0, 2), false);
    e.insert_char('X');
    assert_eq!(e.line(0), "heXllo");
    assert_eq!(at(&e), (0, 3));
    // Unicode is one column a character.
    let mut u = Editor::new();
    type_str(&mut u, "añb");
    assert_eq!(at(&u), (0, 3));
    u.left(false);
    u.left(false);
    u.insert_char('é');
    assert_eq!(u.line(0), "aéñb");
}

#[test]
fn auto_indent() {
    let mut e = ed("    fn x() {\n");
    e.set_cursor(Pos::new(0, 12), false);
    e.newline();
    assert_eq!(e.line(1), "    ");
    assert_eq!(at(&e), (1, 4));
    // Only the whitespace before the cursor is carried.
    let mut e = ed("    abc");
    e.set_cursor(Pos::new(0, 2), false);
    e.newline();
    assert_eq!(e.line(0), "  ");
    assert_eq!(e.line(1), "    abc");
    assert_eq!(at(&e), (1, 2));
    // Tabs are carried as tabs.
    let mut e = ed("\t\tx");
    e.set_cursor(Pos::new(0, 3), false);
    e.newline();
    assert_eq!(e.line(1), "\t\t");
}

#[test]
fn backspace_and_delete() {
    let mut e = ed("abc\ndef\n");
    e.set_cursor(Pos::new(1, 0), false);
    assert!(e.backspace()); // joins the lines
    assert_eq!(e.line(0), "abcdef");
    assert_eq!(at(&e), (0, 3));
    assert!(e.backspace());
    assert_eq!(e.line(0), "abdef");
    assert!(e.delete());
    assert_eq!(e.line(0), "abef");
    e.doc_end(false);
    assert!(!e.delete(), "nothing after the end");
    e.doc_start(false);
    assert!(!e.backspace(), "nothing before the start");
    // Delete joins the next line.
    let mut e = ed("ab\ncd\n");
    e.end(false);
    assert!(e.delete());
    assert_eq!(text(&e), "abcd\n");
}

#[test]
fn moving() {
    let mut e = ed("one\ntwo three\n\nfour\n");
    e.right(false);
    e.right(false);
    e.right(false);
    assert_eq!(at(&e), (0, 3));
    e.right(false); // over the line end
    assert_eq!(at(&e), (1, 0));
    e.left(false);
    assert_eq!(at(&e), (0, 3));
    e.doc_start(false);
    e.left(false);
    assert_eq!(at(&e), (0, 0), "no further left");
    e.doc_end(false);
    assert_eq!(at(&e), (3, 4));
    e.right(false);
    assert_eq!(at(&e), (3, 4), "no further right");
    e.up(false);
    assert_eq!(at(&e), (2, 0), "the empty line");
    e.up(false);
    assert_eq!(at(&e), (1, 4), "the column wanted, 4, comes back");
}

#[test]
fn up_and_down_remember_the_column() {
    let mut e = ed("a long line\nx\nanother long\n");
    e.set_cursor(Pos::new(0, 8), false);
    e.down(false);
    assert_eq!(at(&e), (1, 1), "a short line");
    e.down(false);
    assert_eq!(at(&e), (2, 8), "the column comes back");
    e.up(false);
    e.up(false);
    assert_eq!(at(&e), (0, 8));
    // Up on the first line goes to its start; down on the last, its end.
    e.up(false);
    assert_eq!(at(&e), (0, 0));
    e.doc_end(false);
    e.left(false);
    e.down(false);
    assert_eq!(at(&e), (2, 12));
}

#[test]
fn up_and_down_with_tabs() {
    let mut e = ed("\tx\nabcdefgh\n");
    e.end(false);
    assert_eq!(vcol(e.line(0), 2), 5);
    e.down(false);
    assert_eq!(at(&e), (1, 5), "display column 5");
    e.up(false);
    assert_eq!(at(&e), (0, 2));
    e.set_cursor(Pos::new(1, 2), false);
    e.up(false);
    assert_eq!(at(&e), (0, 0), "display column 2 is the middle of the tab: the tie goes to its start");
}

#[test]
fn home_toggles() {
    let mut e = ed("    indented\n");
    e.set_cursor(Pos::new(0, 9), false);
    e.home(false);
    assert_eq!(at(&e), (0, 4));
    e.home(false);
    assert_eq!(at(&e), (0, 0));
    e.home(false);
    assert_eq!(at(&e), (0, 4));
    e.end(false);
    assert_eq!(at(&e), (0, 12));
    let mut blank = ed("   \n");
    blank.end(false);
    blank.home(false);
    assert_eq!(at(&blank), (0, 0));
}

#[test]
fn paging() {
    let body: String = (0..100).map(|i| std::format!("line {i}\n")).collect();
    let mut e = ed(&body);
    e.page_down(20, false);
    assert_eq!(at(&e).0, 20);
    e.page_down(20, false);
    assert_eq!(at(&e).0, 40);
    e.page_up(20, false);
    assert_eq!(at(&e).0, 20);
    e.page_up(50, false);
    assert_eq!(at(&e), (0, 0));
    e.page_down(1000, false);
    assert_eq!(at(&e), (99, 7), "past the end: the end");
}

#[test]
fn words() {
    let mut e = ed("foo_bar  baz.qux(1)\nnext\n");
    e.word_right(false);
    assert_eq!(at(&e), (0, 7), "foo_bar");
    e.word_right(false);
    assert_eq!(at(&e), (0, 12), "baz");
    e.word_right(false);
    assert_eq!(at(&e), (0, 13), "the dot is its own word");
    e.word_right(false);
    assert_eq!(at(&e), (0, 16), "qux");
    e.end(false);
    e.word_right(false);
    assert_eq!(at(&e), (1, 0), "over the line end");
    e.word_left(false);
    assert_eq!(at(&e), (0, 19));
    e.word_left(false);
    assert_eq!(at(&e), (0, 18), "the ) alone");
    e.word_left(false);
    assert_eq!(at(&e), (0, 17));
    e.word_left(false);
    assert_eq!(at(&e), (0, 16));
    e.doc_start(false);
    e.word_left(false);
    assert_eq!(at(&e), (0, 0));
    e.set_cursor(Pos::new(0, 3), false);
    assert!(e.delete_word_left());
    assert_eq!(e.line(0), "_bar  baz.qux(1)");
    e.set_cursor(Pos::new(0, 0), false);
    assert!(e.delete_word_right());
    assert_eq!(e.line(0), "  baz.qux(1)");
}

#[test]
fn selecting() {
    let mut e = ed("hello world\nsecond\n");
    e.set_cursor(Pos::new(0, 2), false);
    e.right(true);
    e.right(true);
    assert_eq!(e.selection(), Some((Pos::new(0, 2), Pos::new(0, 4))));
    assert_eq!(e.selected_text().as_deref(), Some("ll"));
    e.left(true);
    assert_eq!(e.selected_text().as_deref(), Some("l"));
    e.left(true);
    assert_eq!(e.selection(), None, "back to where it began");
    // A backwards selection is the same range.
    e.set_cursor(Pos::new(1, 3), false);
    e.set_cursor(Pos::new(0, 6), true);
    assert_eq!(e.selection(), Some((Pos::new(0, 6), Pos::new(1, 3))));
    assert_eq!(e.selected_text().as_deref(), Some("world\nsec"));
    // Left and right with a selection collapse it to its edge.
    e.right(false);
    assert_eq!(at(&e), (1, 3));
    assert_eq!(e.selection(), None);
    e.set_cursor(Pos::new(0, 6), false);
    e.set_cursor(Pos::new(1, 3), true);
    e.left(false);
    assert_eq!(at(&e), (0, 6));
    e.select_all();
    assert_eq!(e.selected_text().unwrap(), "hello world\nsecond");
}

#[test]
fn double_click_selects_a_word() {
    let mut e = ed("foo bar_baz  +\n");
    e.select_word(Pos::new(0, 5));
    assert_eq!(e.selected_text().as_deref(), Some("bar_baz"));
    e.select_word(Pos::new(0, 3));
    assert_eq!(e.selected_text().as_deref(), Some(" "));
    e.select_word(Pos::new(0, 99));
    assert_eq!(e.selected_text().as_deref(), Some("+"));
    let mut empty = ed("\n");
    empty.select_word(Pos::new(0, 0));
    assert_eq!(empty.selection(), None);
}

#[test]
fn typing_replaces_the_selection() {
    let mut e = ed("hello world\n");
    e.set_cursor(Pos::new(0, 0), false);
    e.word_right(true);
    e.insert_char('J');
    assert_eq!(e.line(0), "J world");
    e.select_all();
    e.backspace();
    assert_eq!(text(&e), "\n");
    let mut e = ed("a\nb\nc\n");
    e.set_cursor(Pos::new(0, 1), false);
    e.set_cursor(Pos::new(2, 0), true);
    e.newline();
    assert_eq!(text(&e), "a\nc\n");
}

#[test]
fn clipboard() {
    let mut e = ed("one two three\n");
    e.set_cursor(Pos::new(0, 4), false);
    e.word_right(true);
    assert!(e.copy());
    assert_eq!(e.clipboard(), "two");
    e.end(false);
    assert!(e.paste());
    assert_eq!(e.line(0), "one two threetwo");
    e.set_cursor(Pos::new(0, 0), false);
    e.word_right(true);
    assert!(e.cut());
    assert_eq!(e.line(0), " two threetwo");
    assert_eq!(e.clipboard(), "one");
    assert!(!e.copy(), "nothing selected");
    assert!(e.paste());
    assert_eq!(e.line(0), "one two threetwo");
    // Multi-line, and CRLF pasted from outside.
    let mut e = ed("");
    e.set_clipboard("a\r\nb\rc");
    assert!(e.paste());
    assert_eq!(e.line_count(), 3);
    assert_eq!((e.line(0), e.line(1), e.line(2)), ("a", "b", "c"));
    assert_eq!(at(&e), (2, 1));
    let mut none = Editor::new();
    assert!(!none.paste());
}

#[test]
fn undo_redo() {
    let mut e = ed("abc\n");
    e.end(false);
    type_str(&mut e, "def");
    assert_eq!(e.line(0), "abcdef");
    assert!(e.undo());
    assert_eq!(e.line(0), "abc", "the typing was one step");
    assert_eq!(at(&e), (0, 3));
    assert!(e.redo());
    assert_eq!(e.line(0), "abcdef");
    assert_eq!(at(&e), (0, 6));
    assert!(!e.redo());
    assert!(e.undo());
    assert!(!e.undo());
    assert!(!e.can_undo() && e.can_redo());
}

#[test]
fn undo_steps_are_words() {
    let mut e = Editor::new();
    type_str(&mut e, "one two  three");
    assert!(e.undo());
    assert_eq!(text(&e), "one two  \n", "'three' went");
    assert!(e.undo());
    assert_eq!(text(&e), "one \n", "'two  ' went");
    assert!(e.undo());
    assert_eq!(text(&e), "\n");
}

#[test]
fn undo_groups_backspaces_and_deletes() {
    let mut e = ed("abcdef\n");
    e.end(false);
    for _ in 0..4 {
        e.backspace();
    }
    assert_eq!(e.line(0), "ab");
    assert!(e.undo());
    assert_eq!(e.line(0), "abcdef", "four backspaces: one step");
    assert_eq!(at(&e), (0, 6));
    assert!(e.redo());
    assert_eq!(e.line(0), "ab");

    let mut e = ed("abcdef\n");
    e.doc_start(false);
    for _ in 0..3 {
        e.delete();
    }
    assert_eq!(e.line(0), "def");
    assert!(e.undo());
    assert_eq!(e.line(0), "abcdef", "three deletes: one step");
    assert_eq!(at(&e), (0, 0));

    // A move in between starts a new step.
    let mut e = ed("abcdef\n");
    e.end(false);
    e.backspace();
    e.backspace();
    e.left(false);
    e.backspace();
    assert_eq!(e.line(0), "abd");
    e.undo();
    assert_eq!(e.line(0), "abcd", "only the last, separate one");
}

#[test]
fn undo_selection_edits_and_newlines() {
    let mut e = ed("alpha beta\ngamma\n");
    e.set_cursor(Pos::new(0, 6), false);
    e.set_cursor(Pos::new(1, 2), true);
    e.insert_char('#');
    assert_eq!(text(&e), "alpha #mma\n");
    e.undo();
    assert_eq!(text(&e), "alpha beta\ngamma\n");
    assert_eq!(e.selection(), Some((Pos::new(0, 6), Pos::new(1, 2))), "the selection comes back");
    e.redo();
    assert_eq!(text(&e), "alpha #mma\n");
    e.set_cursor(Pos::new(0, 2), false);
    e.newline();
    e.undo();
    assert_eq!(text(&e), "alpha #mma\n");
    assert_eq!(at(&e), (0, 2));
}

#[test]
fn a_new_edit_drops_the_redo_steps() {
    let mut e = Editor::new();
    type_str(&mut e, "abc");
    e.undo();
    type_str(&mut e, "x");
    assert!(!e.can_redo());
    assert_eq!(text(&e), "x\n");
}

#[test]
fn modified_tracks_the_saved_text() {
    let mut e = ed("abc\n");
    assert!(!e.modified());
    e.end(false);
    type_str(&mut e, "d");
    assert!(e.modified());
    e.undo();
    assert!(!e.modified(), "back to what was loaded");
    e.redo();
    assert!(e.modified());
    e.mark_saved();
    assert!(!e.modified());
    type_str(&mut e, "e"); // joins the saved step: it can't be got back
    assert!(e.modified());
    e.undo();
    assert!(e.modified(), "the saved text is gone: the step held it and the change");
    // Saved, undone, then a new edit: the saved text can't be reached again.
    let mut e = ed("x\n");
    e.end(false);
    type_str(&mut e, "a b");
    e.mark_saved();
    e.undo();
    assert!(e.modified());
    e.insert_char('!');
    e.undo();
    assert!(e.modified());
    e.undo();
    e.undo();
    assert!(e.modified(), "the saved text can't be reached any more");
}

#[test]
fn undo_limit() {
    let mut e = Editor::new();
    for i in 0..UNDO_LIMIT + 50 {
        e.insert_str(&std::format!("{i} "));
        e.left(false);
        e.right(false);
    }
    assert!(e.undo.len() <= UNDO_LIMIT);
    let mut n = 0;
    while e.undo() {
        n += 1;
    }
    assert_eq!(n, UNDO_LIMIT);
    assert!(e.modified());
}

#[test]
fn tab_inserts_to_the_stop() {
    let mut e = ed("ab\n");
    e.end(false);
    e.tab(false);
    assert_eq!(e.line(0), "ab  ");
    e.tab(false);
    assert_eq!(e.line(0), "ab      ");
    let mut e = ed("\tx\n");
    e.end(false);
    e.tab(false);
    assert_eq!(e.line(0), "\tx   ", "display column 5 to the stop at 8: three spaces");
}

#[test]
fn indenting_lines() {
    let mut e = ed("a\nb\n\nc\nd\n");
    e.set_cursor(Pos::new(0, 1), false);
    e.set_cursor(Pos::new(3, 1), true);
    assert!(e.tab(false));
    assert_eq!(text(&e), "    a\n    b\n\n    c\nd\n");
    assert_eq!(e.selection(), Some((Pos::new(0, 5), Pos::new(3, 5))), "the selection stays on the same text");
    assert!(e.tab(true));
    assert_eq!(text(&e), "a\nb\n\nc\nd\n");
    assert_eq!(e.selection(), Some((Pos::new(0, 1), Pos::new(3, 1))));
    assert!(!e.tab(true), "nothing to take out");
    // One undo step each.
    e.tab(false);
    e.undo();
    assert_eq!(text(&e), "a\nb\n\nc\nd\n");
    // A selection ending at the start of a line leaves that line alone.
    let mut e = ed("a\nb\nc\n");
    e.set_cursor(Pos::new(0, 0), false);
    e.set_cursor(Pos::new(2, 0), true);
    e.tab(false);
    assert_eq!(text(&e), "    a\n    b\nc\n");
    // Shift+Tab on a line with no selection, tabs and partial indents.
    let mut e = ed("\tx\n  y\n");
    e.tab(true);
    assert_eq!(e.line(0), "x");
    e.set_cursor(Pos::new(1, 4), false);
    e.tab(true);
    assert_eq!(e.line(1), "y");
    assert_eq!(at(&e), (1, 1), "the cursor was at the end, 3; two columns in from it");
}

#[test]
fn find_forward_and_back() {
    let mut e = ed("one two one\nThree one\nTWO\n");
    assert!(e.find("one", true));
    assert_eq!(e.selection(), Some((Pos::new(0, 0), Pos::new(0, 3))));
    assert!(e.find("one", true));
    assert_eq!(e.selection(), Some((Pos::new(0, 8), Pos::new(0, 11))));
    assert!(e.find("one", true));
    assert_eq!(e.selection(), Some((Pos::new(1, 6), Pos::new(1, 9))));
    assert!(e.find("one", true), "wraps to the first");
    assert_eq!(e.selection(), Some((Pos::new(0, 0), Pos::new(0, 3))));
    assert!(e.find("one", false), "backwards wraps to the last");
    assert_eq!(e.selection(), Some((Pos::new(1, 6), Pos::new(1, 9))));
    assert!(e.find("one", false));
    assert_eq!(e.selection(), Some((Pos::new(0, 8), Pos::new(0, 11))));
    // Lowercase ignores case; a capital is exact.
    assert!(e.find("two", true));
    assert_eq!(e.selection(), Some((Pos::new(2, 0), Pos::new(2, 3))));
    assert!(e.find("Two", true) == false);
    assert!(e.find("TWO", true));
    assert!(!e.find("absent", true));
    assert!(!e.find("", true));
    assert!(!e.find("a\nb", true));
}

#[test]
fn find_a_single_match_finds_itself_again() {
    let mut e = ed("only here\n");
    assert!(e.find("here", true));
    assert!(e.find("here", true));
    assert_eq!(e.selection(), Some((Pos::new(0, 5), Pos::new(0, 9))));
    assert!(e.find("here", false));
    assert_eq!(e.selection(), Some((Pos::new(0, 5), Pos::new(0, 9))));
}

#[test]
fn find_after_the_cursor_not_before() {
    let mut e = ed("ab ab ab\n");
    e.set_cursor(Pos::new(0, 4), false);
    assert!(e.find("ab", true));
    assert_eq!(e.selection(), Some((Pos::new(0, 6), Pos::new(0, 8))));
    e.set_cursor(Pos::new(0, 4), false);
    assert!(e.find("ab", false));
    // (A match that starts before the cursor but runs past it doesn't count.)
    assert_eq!(e.selection(), Some((Pos::new(0, 0), Pos::new(0, 2))));
}

#[test]
fn goto() {
    let mut e = ed("a\nb\nc\n");
    e.goto_line(2);
    assert_eq!(at(&e), (1, 0));
    e.goto_line(0);
    assert_eq!(at(&e), (0, 0));
    e.goto_line(99);
    assert_eq!(at(&e), (2, 0));
}

#[test]
fn readonly_refuses_everything_that_changes() {
    let mut e = ed("abc\n");
    e.readonly = true;
    e.end(false);
    assert!(!e.insert_char('x'));
    assert!(!e.insert_str("x"));
    assert!(!e.newline());
    assert!(!e.tab(false));
    assert!(!e.tab(true));
    assert!(!e.backspace());
    e.doc_start(false);
    assert!(!e.delete());
    e.select_all();
    assert!(!e.cut());
    assert!(!e.delete_selection());
    assert_eq!(text(&e), "abc\n");
    assert!(!e.modified());
    // Looking is allowed: copying, moving, finding.
    assert!(e.copy());
    assert!(e.find("b", true));
}

#[test]
fn view_follows_the_cursor() {
    let body: String = (0..100).map(|i| std::format!("line {i}\n")).collect();
    let mut e = ed(&body);
    let mut v = View::default();
    v.follow(&e, 10, 20);
    assert_eq!(v, View { top: 0, left: 0 });
    e.set_cursor(Pos::new(15, 0), false);
    v.follow(&e, 10, 20);
    assert_eq!(v.top, 6, "the cursor on the last row");
    e.set_cursor(Pos::new(7, 0), false);
    v.follow(&e, 10, 20);
    assert_eq!(v.top, 6, "still inside: no scrolling");
    e.set_cursor(Pos::new(2, 0), false);
    v.follow(&e, 10, 20);
    assert_eq!(v.top, 2);
    // Sideways, in display columns.
    let mut e = ed(&"x".repeat(100));
    let mut v = View::default();
    e.end(false);
    v.follow(&e, 10, 20);
    assert_eq!(v.left, 81);
    e.doc_start(false);
    v.follow(&e, 10, 20);
    assert_eq!(v.left, 0);
    // Scrolling by the wheel stays inside the text.
    let e = ed(&body);
    let mut v = View::default();
    v.scroll(&e, -5);
    assert_eq!(v.top, 0);
    v.scroll(&e, 30);
    assert_eq!(v.top, 30);
    v.scroll(&e, 1000);
    assert_eq!(v.top, 99, "the last line stays in view");
}

/// A small deterministic generator, so a failure can be replayed.
struct Rng(u64);

impl Rng {
    fn next(&mut self, n: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % n as u64) as usize
    }
}

fn valid(e: &Editor) {
    let c = e.cursor();
    assert!(c.line < e.line_count(), "cursor line {c:?}");
    assert!(c.col <= e.line(c.line).chars().count(), "cursor col {c:?}");
    if let Some((a, b)) = e.selection() {
        assert!(a < b && b.line < e.line_count());
    }
    for i in 0..e.line_count() {
        assert!(!e.line(i).contains('\n'), "newline inside line {i}");
    }
}

/// Any run of operations leaves the cursor in the text, and undoing every
/// step gives back the text it began with; redoing them all, the text it
/// ended with.
#[test]
fn random_operations_undo_and_redo_exactly() {
    for seed in 1..=300u64 {
        let mut rng = Rng(seed * 0x9E37_79B9_7F4A_7C15 | 1);
        let start = ["", "one\ntwo\nthree\n", "  indented\n\tand tabs\n\n", "a b c d e f\n", "x"][rng.next(5)];
        let mut e = ed(start);
        let original = text(&e);
        for _ in 0..200 {
            match rng.next(24) {
                0 => {
                    e.insert_char(b"ab  .\t_Z"[rng.next(8)] as char);
                }
                1 => {
                    e.insert_char('\n');
                }
                2 => {
                    e.backspace();
                }
                3 => {
                    e.delete();
                }
                4 => e.left(rng.next(2) == 0),
                5 => e.right(rng.next(2) == 0),
                6 => e.up(rng.next(2) == 0),
                7 => e.down(rng.next(2) == 0),
                8 => e.home(rng.next(2) == 0),
                9 => e.end(rng.next(2) == 0),
                10 => e.word_left(rng.next(2) == 0),
                11 => e.word_right(rng.next(2) == 0),
                12 => {
                    e.tab(rng.next(2) == 0);
                }
                13 => {
                    e.delete_word_left();
                }
                14 => {
                    e.delete_word_right();
                }
                15 => {
                    e.copy();
                }
                16 => {
                    e.cut();
                }
                17 => {
                    e.paste();
                }
                18 => e.select_all(),
                19 => e.set_cursor(Pos::new(rng.next(8), rng.next(12)), rng.next(2) == 0),
                20 => e.page_down(rng.next(4), rng.next(2) == 0),
                21 => {
                    e.find(["a", "b", "one", "x"][rng.next(4)], rng.next(2) == 0);
                }
                22 => {
                    e.insert_str("p\nq\r\nr");
                }
                _ => e.select_word(Pos::new(rng.next(5), rng.next(8))),
            }
            valid(&e);
        }
        let last = text(&e);
        let mut steps = 0;
        while e.undo() {
            steps += 1;
            valid(&e);
        }
        assert_eq!(text(&e), original, "seed {seed}: undone after {steps} steps");
        assert!(!e.modified(), "seed {seed}");
        while e.redo() {
            valid(&e);
        }
        assert_eq!(text(&e), last, "seed {seed}: redone");
    }
}

#[test]
fn set_clipboard_cuts_at_a_character() {
    let mut e = Editor::new();
    let big = "é".repeat(MAX_CLIP); // two bytes each
    e.set_clipboard(&big);
    assert!(e.clipboard().len() <= MAX_CLIP);
    assert!(e.clipboard().chars().all(|c| c == 'é'));
    e.set_clipboard("from elsewhere");
    assert!(e.paste());
    assert_eq!(e.line(0), "from elsewhere");
}
