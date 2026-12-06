//! Ping server (task 2): replies to every message with `label + 1`.
//! Used by glaze's `ping` command to measure IPC round-trip cost. A message
//! labelled `PING_NO_REPLY` is dropped, so the caller can test its timeout.
#![no_std]
#![no_main]

use ulib::*;

ulib::entry!(main);

fn main() {
    let mut m = Message::new(0);
    loop {
        let sender = recv(ANY, &mut m);
        if is_err(sender) {
            continue;
        }
        if m.label == PING_NO_REPLY {
            continue;
        }
        m.label = m.label.wrapping_add(1);
        reply(sender, &m);
    }
}
