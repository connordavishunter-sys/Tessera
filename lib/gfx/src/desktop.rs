//! The shell's desktop, behind the windows: the desktop's colour and an
//! icon for each app, in columns from the top left: a tile in the accent
//! colour with the app's initial, and its name below; the selected one
//! (clicked once) on a lit square. Its canvas is the whole screen.

use crate::{Canvas, Clip, Font, Rect, Theme, iround};

/// An icon's cell, its tile, and the room around the columns.
pub const CELL_W: i32 = 96;
pub const CELL_H: i32 = 100;
const TILE: i32 = 56;
const PAD: i32 = 16;

/// Icon `i`'s cell, on a desktop `h` high with `bottom` kept free at the
/// bottom (the taskbar's).
pub fn icon_rect(h: i32, bottom: i32, i: usize) -> Rect {
    let rows = ((h - bottom - 2 * PAD) / CELL_H).max(1) as usize;
    let (col, row) = ((i / rows) as i32, (i % rows) as i32);
    Rect::new(PAD + col * CELL_W, PAD + row * CELL_H, CELL_W, CELL_H)
}

/// The icon at (x, y) of `n`, if any.
pub fn icon_at(h: i32, bottom: i32, n: usize, x: i32, y: i32) -> Option<usize> {
    (0..n).find(|&i| {
        let r = icon_rect(h, bottom, i);
        x >= r.x0 && x < r.x1 && y >= r.y0 && y < r.y1
    })
}

/// Draw it all: the background, and the icons (`selected` lit).
pub fn draw(cv: &mut Canvas, t: &Theme, font: &mut Font, bottom: i32, names: &[&str], selected: Option<usize>) {
    let (w, h) = (cv.w(), cv.h());
    cv.fill_rect(Rect::new(0, 0, w, h), t.desktop);
    for (i, name) in names.iter().enumerate() {
        icon(cv, t, font, icon_rect(h, bottom, i), name, selected == Some(i));
    }
    cv.mark(Rect::new(0, 0, w, h));
}

/// Draw icon `i` again (selected or not).
pub fn redraw(cv: &mut Canvas, t: &Theme, font: &mut Font, bottom: i32, names: &[&str], i: usize, selected: bool) {
    let r = icon_rect(cv.h(), bottom, i);
    cv.fill_rect(r, t.desktop);
    icon(cv, t, font, r, names[i], selected);
    cv.mark(r);
}

fn icon(cv: &mut Canvas, t: &Theme, font: &mut Font, cell: Rect, name: &str, selected: bool) {
    if selected {
        cv.fill_round_rect(Rect { x0: cell.x0 + 4, y0: cell.y0 + 2, x1: cell.x1 - 4, y1: cell.y1 - 2 }, t.control_radius, t.border);
    }
    let tile = Rect::new(cell.x0 + (CELL_W - TILE) / 2, cell.y0 + 8, TILE, TILE);
    cv.fill_round_rect(tile, 12.0, t.accent);
    // The initial, centred on the tile.
    let mut buf = [0u8; 4];
    let initial: &str = name.chars().next().map_or("", |c| c.to_ascii_uppercase().encode_utf8(&mut buf));
    let big = font.line(t.heading_px);
    let x = tile.x0 as f32 + (TILE as f32 - font.measure(t.heading_px, initial)) / 2.0;
    font.draw(cv, t.heading_px, x, tile.y0 + iround((TILE as f32 + big.ascent + big.descent) / 2.0), t.on_accent, initial);
    // The name, centred below it, cut at the cell's edges.
    let line = font.line(t.text_px);
    let x = cell.x0 as f32 + ((CELL_W as f32 - font.measure(t.text_px, name)) / 2.0).max(4.0);
    let text = Rect { x0: cell.x0 + 4, x1: cell.x1 - 4, ..cell };
    cv.set_clip(Clip::round_rect(cv.w() as u32, cv.h() as u32, text, 0.0, 0));
    font.draw(cv, t.text_px, x, tile.y1 + 8 + iround(line.ascent), t.text, name);
    cv.set_clip(None);
}
