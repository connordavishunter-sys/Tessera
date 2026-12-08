//! Ping server (task 2). Speaks the two-state test protocol `PROTO_PING`:
//! ECHO replies with `args[0] + 1` (glaze's `ping` command uses it to measure
//! IPC round-trip cost), DROP gets no reply (so the caller can test its
//! timeout), and BEGIN, END and RESET just succeed. The kernel enforces the
//! order of BEGIN and END, so this server never checks it.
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
        match m.label {
            PING_ECHO => {
                m.label = 0;
                m.args[0] = m.args[0].wrapping_add(1);
            }
            PING_DROP => {
                handle_close(r);
                continue;
            }
            PING_BEGIN | PING_END | PING_RESET => m.label = 0,
            _ => m.label = E_INVAL, // the kernel lets nothing else through
        }
        reply(r, &m);
    }
}
