//! The display server: `display`.

use crate::*;

/// `display`: its state. `display on`: it takes the screen (F12 or
/// `display off` gives it back). `display crash`: it dies; the restarted
/// one takes the screen back if the dead one had it, and its clients show
/// their surfaces again. `display activate <surface>`: shown if minimized,
/// raised and given the keyboard.
pub(crate) fn display(mut parts: core::str::SplitWhitespace) {
    let h = handle("display");
    let r = match parts.next() {
        None => proto::display::info(h).map(|i| {
            println!(
                "display: {}, {}x{}, pointer at {},{}; {} surfaces, focus {}; {} frames drawn ({} with clients' damage), {} input events, {} ticks ({} idle)",
                if i.on { "on" } else { "off" },
                i.width,
                i.height,
                i.pointer.0,
                i.pointer.1,
                i.surfaces,
                i.focus,
                i.frames,
                i.composed,
                i.events,
                i.ticks,
                i.idle_ticks
            )
        }),
        Some("on") => proto::display::on(h).map(|_| println!("display: on (F12 or `display off` gives the screen back)")),
        Some("off") => proto::display::off(h).map(|_| println!("display: off")),
        Some("crash") => proto::display::crash(h),
        Some("activate") => match parts.next().and_then(|s| s.parse::<u64>().ok()) {
            Some(id) => proto::display::activate(h, id).map(|_| println!("display: surface {} activated", id)),
            None => return println!("usage: display activate <surface>"),
        },
        _ => return println!("usage: display [on|off|crash|activate <surface>]"),
    };
    if let Err(e) = r {
        println!("display: {}", e);
    }
}
