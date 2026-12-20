//! The display server: `display`.

use crate::*;

/// `display`: its state. `display on`: it takes the screen (F12 or
/// `display off` gives it back). `display crash`: it dies; the restarted
/// one takes the screen back if the dead one had it, and its clients show
/// their surfaces again. `display activate <surface>`: shown if minimized,
/// raised and given the keyboard. `display minimize <surface>`: hidden.
/// `display list`: the windows, bottom to top, with their titles.
/// `display clip [text]`: the shared clipboard, or put text on it.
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
        Some("minimize") => match parts.next().and_then(|s| s.parse::<u64>().ok()) {
            Some(id) => proto::display::minimize(h, id).map(|_| println!("display: surface {} minimized", id)),
            None => return println!("usage: display minimize <surface>"),
        },
        Some("list") => list(h),
        // `display clip`: the clipboard's text; `display clip <text>` sets it.
        Some("clip") => {
            let rest: ulib::alloc::vec::Vec<&str> = parts.collect();
            if rest.is_empty() {
                proto::display::clip_get(h).map(|s| println!("display: clipboard: {} bytes\n{}", s.len(), s))
            } else {
                let text = rest.join(" ");
                proto::display::clip_set(h, &text).map(|_| println!("display: clipboard set, {} bytes", text.len()))
            }
        }
        _ => return println!("usage: display [on|off|crash|activate <surface>|minimize <surface>|list|clip [text]]"),
    };
    if let Err(e) = r {
        println!("display: {}", e);
    }
}

/// `display list`: a line for each window, "surface <id> '<title>'" and
/// what it is (minimized, maximized, focused).
fn list(h: u64) -> proto::Result<()> {
    use proto::display::*;
    let mut ws = [(0u64, 0u32); MAX_SURFACES];
    let n = proto::display::list(h, &mut ws)?;
    if n == 0 {
        println!("display: no windows");
    }
    let mut buf = [0u8; TITLE_MAX];
    for &(id, f) in &ws[..n] {
        let len = title(h, id, &mut buf)?;
        let t = core::str::from_utf8(&buf[..len]).unwrap_or("?");
        let mut how = alloc::string::String::new();
        for (bit, word) in [(LIST_MINIMIZED, " minimized"), (LIST_MAXIMIZED, " maximized"), (LIST_FOCUSED, " focused")] {
            if f & bit != 0 {
                how.push_str(word);
            }
        }
        println!("display: surface {} '{}'{}", id, t, how);
    }
    Ok(())
}
