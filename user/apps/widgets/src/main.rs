//! widgets: the toolkit's widgets (`gfx::widget`) in a window: gfx's guest
//! book (`gfx::gallery`), with two text fields, two buttons and labels.
//! `widgets <x> <y> [clay|ember]`, given the display server (`arg1`) and a
//! directory with `fonts/` in it (`arg2`, the root), its frame's corner at
//! (x, y). The name field has the focus; Tab moves it, a click on a field
//! or a button takes it there. Each signature, and Clear, is said on its
//! console. Resized, it lays the widgets out again; its close button ends
//! it.
#![no_std]
#![no_main]

use toolkit::gfx::gallery::{self, Done, Gallery};
use toolkit::gfx::Theme;
use toolkit::{App, Event, Keyboard};
use ulib::*;

ulib::entry!(main);

fn main() {
    let mut buf = [0u8; ARGS_MAX];
    let args = core::str::from_utf8(task_args(&mut buf)).unwrap_or("");
    let mut words = args.split_whitespace();
    let mut num = || words.next().and_then(|s| s.parse::<i32>().ok());
    let (Some(x), Some(y)) = (num(), num()) else {
        return println!("usage: widgets <x> <y> [clay|ember]");
    };
    let name = args.split_whitespace().nth(2).unwrap_or("clay");
    let Some(t) = Theme::by_name(name) else { return println!("widgets: no theme {}", name) };
    let ui = match toolkit::load_font(app_handle("root", 2), "fonts/inter.ttf") {
        Ok(f) => f,
        Err(e) => return println!("widgets: {}", e),
    };
    let mut g = Gallery::new();
    let (w, h) = g.size(&ui, &t);
    let mut app = match App::new(app_handle("display", 1), t, ui, gallery::TITLE, w, h, x, y) {
        Ok(app) => app,
        Err(e) => return println!("widgets: {}", err_name(e)),
    };
    app.set_min(w, h);
    let area = app.content();
    g.layout(area, &app.ui, &app.theme);
    g.ui.draw(&mut app.canvas, &mut app.ui, &t);
    if let Err(e) = app.present() {
        return println!("widgets: {}", err_name(e));
    }
    println!("widgets: surface {}, {}x{} at {},{} ({})", app.id(), w, h, x, y, t.name);
    let mut kb = Keyboard::default();
    loop {
        match app.next() {
            Event::Shown => {
                let (x, y) = app.place();
                println!("widgets: shown again as {}, at {},{}", app.id(), x, y);
            }
            Event::Resized => {
                let area = app.content();
                g.layout(area, &app.ui, &app.theme);
                g.ui.draw(&mut app.canvas, &mut app.ui, &t);
                if app.present().is_ok() {
                    println!("widgets: {}x{}", area.w(), area.h());
                }
            }
            Event::Close => {
                app.close();
                return println!("widgets: closed");
            }
            Event::Input(e) => {
                let Some(i) = kb.input(&e, app.content()) else { continue };
                match g.input(i, &app.ui, &app.theme) {
                    Some(Done::Signed(n)) => println!("widgets: signed by '{}' ({} so far)", n, g.signatures),
                    Some(Done::Cleared) => println!("widgets: cleared"),
                    Some(Done::NoName) => println!("widgets: no name"),
                    None => {}
                }
                if g.ui.draw_changed(&mut app.canvas, &mut app.ui, &t) {
                    let _ = app.present();
                }
            }
            _ => {}
        }
    }
}
