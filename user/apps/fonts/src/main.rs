//! fonts: the toolkit's first program. `fonts <x> <y> [clay|ember]`, given
//! the display server (`arg1`) and a directory with `fonts/` in it
//! (`arg2`, the root): reads Inter and JetBrains Mono, draws gfx's sample
//! scene (text at several sizes, a button and a field) in a window, its
//! frame's corner at (x, y), and keeps it there until killed, shown again if the display
//! server restarts. A key pressed while it has the keyboard switches the
//! theme (Clay and Ember) and draws it all again. Resized or maximized, it
//! draws the scene again in the new size; its close button ends it.
#![no_std]
#![no_main]

use toolkit::gfx::{Theme, sample, theme};
use toolkit::{App, Event};
use ulib::proto::input;
use ulib::*;

ulib::entry!(main);

fn main() {
    let mut buf = [0u8; ARGS_MAX];
    let args = core::str::from_utf8(task_args(&mut buf)).unwrap_or("");
    let mut words = args.split_whitespace();
    let mut num = || words.next().and_then(|s| s.parse::<i32>().ok());
    let (Some(x), Some(y)) = (num(), num()) else {
        return println!("usage: fonts <x> <y> [clay|ember]");
    };
    let name = args.split_whitespace().nth(2).unwrap_or("clay");
    let Some(mut t) = Theme::by_name(name) else { return println!("fonts: no theme {}", name) };
    let start = now_ns();
    let fonts = (toolkit::load_font(app_handle("root", 2), "fonts/inter.ttf"), toolkit::load_font(app_handle("root", 2), "fonts/mono.ttf"));
    let (ui, mut mono) = match fonts {
        (Ok(a), Ok(b)) => (a, b),
        (Err(e), _) | (_, Err(e)) => return println!("fonts: {}", e),
    };
    let loaded = now_ns();
    let mut app = match App::new(app_handle("display", 1), t, ui, sample::TITLE, sample::W, sample::H, x, y) {
        Ok(app) => app,
        Err(e) => return println!("fonts: {}", err_name(e)),
    };
    let area = app.content();
    sample::draw(&mut app.canvas, area, &mut app.ui, &mut mono, &t);
    let drawn = now_ns();
    if let Err(e) = app.present() {
        return println!("fonts: {}", err_name(e));
    }
    println!(
        "fonts: surface {}, {}x{} at {},{} ({}; fonts read in {} ms, drawn in {} ms)",
        app.id(),
        sample::W,
        sample::H,
        x,
        y,
        t.name,
        (loaded - start) / 1_000_000,
        (drawn - loaded) / 1_000_000
    );
    loop {
        match app.next() {
            Event::Shown => {
                let (x, y) = app.place();
                println!("fonts: shown again as {}, at {},{}", app.id(), x, y);
            }
            Event::Resized => {
                let area = app.content();
                sample::draw(&mut app.canvas, area, &mut app.ui, &mut mono, &t);
                match app.present() {
                    Ok(()) => {
                        let (x, y) = app.place();
                        let how = if app.maximized() { ", maximized" } else { "" };
                        println!("fonts: {}x{} at {},{}{}", area.w(), area.h(), x, y, how)
                    }
                    Err(e) => println!("fonts: {}", err_name(e)),
                }
            }
            Event::Close => {
                app.close();
                return println!("fonts: closed");
            }
            Event::Input(e) if e.kind == input::KEY && e.value == 1 => {
                t = if t.name == "clay" { theme::EMBER } else { theme::CLAY };
                app.set_theme(t);
                let area = app.content();
                sample::draw(&mut app.canvas, area, &mut app.ui, &mut mono, &t);
                match app.present() {
                    Ok(()) => println!("fonts: theme {}", t.name),
                    Err(e) => println!("fonts: {}", err_name(e)),
                }
            }
            _ => {}
        }
    }
}
