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
        let r = recv(H_SERVICE, &mut m);
        if is_err(r) || r == 0 {
            continue; // an error, or a one-way send: nothing to answer
        }
        if m.label == PING_NO_REPLY {
            handle_close(r);
            continue;
        }
        m.label = m.label.wrapping_add(1);
        reply(r, &m);
    }
}
