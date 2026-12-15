//! The USB driver: `usb`.

use crate::*;

pub(crate) fn usb(what: Option<&str>) {
    let h = handle("usb");
    if what == Some("poke") {
        println!("usb poke: {}", proto::outcome(&proto::usb::poke(h)));
        return;
    }
    if !report("usb", |n| proto::usb::list(h, n)) {
        println!("usb: no xHCI controllers");
    }
}
