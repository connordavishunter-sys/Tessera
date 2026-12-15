//! Ping server. Speaks the test protocol `proto::ping::PROTOCOL`:
//! - ECHO replies with `args[0] + 1` (glaze's `ping` command uses it to
//!   measure IPC round-trip cost);
//! - DROP gets no reply, so the caller can test its timeout;
//! - BEGIN, END and RESET just succeed. The kernel enforces their order, so
//!   this server never checks it;
//! - PRINT writes a line through a console handle passed with it, and
//!   replies with the name that handle arrived with (`args[0]`; 0, since
//!   the kernel names no handle passed in a message);
//! - KEEP holds on to the handles passed with it, and FREE lets them go;
//! - CRASH makes it fault, to show that its endpoint and its clients'
//!   handles survive the restart;
//! - FLAKY faults until the kernel has replayed the call `args[0]` times,
//!   to show replay after a restart.
//!
//! Handles passed with any other label are closed.
#![no_std]
#![no_main]

use ulib::*;

ulib::entry!(main);

fn main() {
    let mut m = Message::new(0);
    let mut kept = [0u64; MAX_HANDLES];
    let mut nkept = 0;
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) {
            continue;
        }
        let passed = m.handles;
        m.handles = [0, 0];
        let mut keep = false;
        match m.label {
            proto::ping::ECHO => {
                m.label = 0;
                m.args[0] = m.args[0].wrapping_add(1);
            }
            proto::ping::DROP => {
                handle_close(r);
                r_close(passed);
                continue;
            }
            proto::ping::BEGIN | proto::ping::END | proto::ping::RESET => m.label = 0,
            proto::ping::CRASH => unsafe {
                core::ptr::read_volatile(0x10 as *const u8); // page 0 is never mapped
            },
            proto::ping::FLAKY => {
                let mut hi = HandleInfo::default();
                handle_info(r, &mut hi);
                if hi.replays < m.args[0] {
                    unsafe { core::ptr::read_volatile(0x10 as *const u8) };
                }
                m.label = 0;
                m.args[0] = hi.replays;
            }
            proto::ping::PRINT => {
                m.label = if passed[0] == 0 {
                    E_INVAL
                } else {
                    let mut line = [0u8; MSG_DATA + 7];
                    let text = m.bytes();
                    let n = text.len().min(MSG_DATA);
                    line[..6].copy_from_slice(b"ping: ");
                    line[6..6 + n].copy_from_slice(&text[..n]);
                    line[6 + n] = b'\n';
                    let mut hi = HandleInfo::default();
                    handle_info(passed[0] as u64, &mut hi);
                    m.args[0] = hi.name;
                    console::write_to(passed[0] as u64, &line[..7 + n])
                };
                m.len = 0;
            }
            proto::ping::KEEP => {
                for h in passed.iter().filter(|&&h| h != 0) {
                    kept[nkept] = *h as u64;
                    nkept += 1;
                }
                keep = true;
                m.label = 0;
                m.args[0] = nkept as u64;
            }
            proto::ping::FREE => {
                for &h in &kept[..nkept] {
                    handle_close(h);
                }
                m.label = 0;
                m.args[0] = nkept as u64;
                nkept = 0;
            }
            _ => m.label = E_INVAL, // the kernel lets nothing else through
        }
        if !keep {
            r_close(passed);
        }
        if r != 0 {
            reply(r, &m);
        }
    }
}

fn r_close(passed: [u32; 2]) {
    for h in passed.iter().filter(|&&h| h != 0) {
        handle_close(*h as u64);
    }
}
