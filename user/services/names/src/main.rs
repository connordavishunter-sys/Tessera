//! The name server: a directory of services, spoken over `proto::names::PROTOCOL`.
//!
//! A service registers a client handle to itself under a name (REGISTER,
//! which needs `proto::names::R_REGISTER`); anyone with a handle to this server can
//! look a name up (LOOKUP) and gets a copy of that handle, with the rights
//! and badge the service gave it. Nothing else connects the two: the name
//! server never talks to the services, it only keeps their handles.
//!
//! A name whose endpoint has died (its owner ended) is dropped the next
//! time anyone asks. The registrations live only in this task's handle
//! table, so a restart loses them: whoever registered has to again. A
//! registrar learns of a restart by a WATCH call, which is never answered:
//! when this instance dies the kernel fails it with `E_DEAD` (init watches,
//! and registers its services again).
#![no_std]
#![no_main]

use ulib::*;

ulib::entry!(main);

/// A handle table holds 32 slots: slot 0 is never used, 1 is our endpoint,
/// 2 the console, and a REGISTER needs two free (the handle it brings and
/// the reply handle).
const MAX_NAMES: usize = 24;

#[derive(Clone, Copy)]
struct Entry {
    name: [u8; proto::names::NAME_LEN],
    len: usize,
    handle: u64,
    protocol: u64,
}

impl Entry {
    const EMPTY: Entry = Entry { name: [0; proto::names::NAME_LEN], len: 0, handle: 0, protocol: 0 };
    fn name(&self) -> &[u8] {
        &self.name[..self.len]
    }
}

struct Names {
    entries: [Entry; MAX_NAMES],
    count: usize,
}

impl Names {
    /// Drop the entries whose endpoint has died.
    fn prune(&mut self) {
        let mut i = 0;
        while i < self.count {
            let mut hi = HandleInfo::default();
            if is_err(handle_info(self.entries[i].handle, &mut hi)) || hi.dead != 0 {
                println!("names: dropped '{}': its server is gone", text(self.entries[i].name()));
                handle_close(self.entries[i].handle);
                self.entries.copy_within(i + 1..self.count, i);
                self.count -= 1;
            } else {
                i += 1;
            }
        }
    }

    fn find(&self, name: &[u8]) -> Option<usize> {
        self.entries[..self.count].iter().position(|e| e.name() == name)
    }

    /// Answer `m` in place. Returns a handle to pass back with the reply,
    /// or 0. Takes the handle a REGISTER brings, if it keeps it.
    fn serve(&mut self, m: &mut Message) -> u64 {
        self.prune();
        let passed = m.handles[0] as u64;
        m.handles = [0, 0];
        let name = m.bytes();
        let mut give = 0;
        let r = match m.label {
            proto::names::REGISTER => self.register(name, passed),
            proto::names::LOOKUP => match self.find(name) {
                Some(i) => {
                    give = self.entries[i].handle;
                    m.args[0] = self.entries[i].protocol;
                    0
                }
                None => E_NOENT,
            },
            proto::names::LIST => match self.entries[..self.count].get(m.args[0] as usize) {
                Some(e) => {
                    let e = *e;
                    m.set_bytes(e.name());
                    m.args[1] = e.protocol;
                    m.label = 0;
                    return 0;
                }
                None => E_NOENT,
            },
            proto::names::CRASH => unsafe {
                core::ptr::read_volatile(0x10 as *const u8); // page 0 is never mapped
                0
            },
            _ => E_INVAL,
        };
        // A handle we didn't keep goes back.
        if passed != 0 && (r != 0 || m.label != proto::names::REGISTER) {
            handle_close(passed);
        }
        m.label = r;
        m.len = 0;
        give
    }

    fn register(&mut self, name: &[u8], h: u64) -> u64 {
        if !proto::names::valid_service_name(name) || h == 0 {
            return E_INVAL;
        }
        let mut hi = HandleInfo::default();
        if is_err(handle_info(h, &mut hi)) || hi.kind != HANDLE_CLIENT || hi.rights & R_GRANT == 0 {
            return E_INVAL; // it couldn't be handed on
        }
        if self.find(name).is_some() {
            return E_EXIST;
        }
        if self.count == MAX_NAMES {
            return E_NOSPACE;
        }
        let pname = hi.protocol.iter().position(|&c| c == 0).map_or(&hi.protocol[..], |n| &hi.protocol[..n]);
        let protocol = PROTOCOLS.iter().position(|p| p.name.as_bytes() == pname).unwrap_or(0) as u64;
        let mut e = Entry { handle: h, protocol, len: name.len(), ..Entry::EMPTY };
        e.name[..name.len()].copy_from_slice(name);
        self.entries[self.count] = e;
        self.count += 1;
        0
    }
}

fn text(b: &[u8]) -> &str {
    core::str::from_utf8(b).unwrap_or("?")
}

fn main() {
    let mut names = Names { entries: [Entry::EMPTY; MAX_NAMES], count: 0 };
    // The reply handles of WATCH calls, held unanswered. A watcher that
    // stopped waiting leaves a dead one, which a new WATCH replaces.
    let mut watchers = [0u64; proto::names::WATCHERS];
    let mut m = Message::new(0);
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) {
            continue;
        }
        if r == 0 {
            for &h in m.handles.iter().filter(|&&h| h != 0) {
                handle_close(h as u64); // only calls come here
            }
            continue;
        }
        if m.label == proto::names::WATCH {
            for &h in m.handles.iter().filter(|&&h| h != 0) {
                handle_close(h as u64);
            }
            let mut hi = HandleInfo::default();
            let free = watchers.iter().position(|&w| w == 0 || handle_info(w, &mut hi) != 0 || hi.dead != 0);
            match free {
                Some(i) => {
                    if watchers[i] != 0 {
                        handle_close(watchers[i]);
                    }
                    watchers[i] = r;
                }
                None => {
                    m = Message::new(E_NOSPACE);
                    reply(r, &m);
                }
            }
            continue;
        }
        let give = names.serve(&mut m);
        m.handles[0] = give as u32;
        if reply(r, &m) == E_NOSPACE {
            // The caller's handle table is full: say so, without the handle.
            m.handles[0] = 0;
            m.label = E_NOSPACE;
            reply(r, &m);
        }
    }
}
