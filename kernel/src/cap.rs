//! Handles and endpoints.
//!
//! A task names everything it talks to by a handle: an index into its own
//! handle table. Owner and client handles point at an endpoint; a reply
//! handle answers one call. For now the endpoints are fixed at boot and the
//! boot manifest below fills each boot task's table whenever it (re)starts,
//! so a restarted server gets the same endpoint back and its clients' handles
//! keep working. Protocols are only named here; enforcement comes later.

use crate::task::{self, State};
use abi::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Free,
    Owner,
    Client,
    Reply,
}

#[derive(Clone, Copy)]
pub struct Handle {
    pub kind: Kind,
    pub rights: u16,
    /// Endpoint index (owner, client) or caller task id (reply).
    pub object: u16,
    /// Client: the badge the server sees. Reply: the call sequence number of
    /// the call it answers.
    pub badge: u64,
}

impl Handle {
    pub const FREE: Handle = Handle { kind: Kind::Free, rights: 0, object: 0, badge: 0 };
}

pub struct Endpoint {
    /// The task that receives on it.
    pub owner: usize,
    pub protocol: [u8; 16],
}

const fn name16(s: &str) -> [u8; 16] {
    let b = s.as_bytes();
    let mut out = [0u8; 16];
    let mut i = 0;
    while i < b.len() && i < 15 {
        out[i] = b[i];
        i += 1;
    }
    out
}

pub const EP_CONSOLE: usize = 0;
pub const EP_PING: usize = 1;
pub const EP_GLAZE: usize = 2;

const ENDPOINTS: [Endpoint; 3] = [
    Endpoint { owner: TID_CONSOLE as usize, protocol: name16("console") },
    Endpoint { owner: TID_PING as usize, protocol: name16("ping") },
    Endpoint { owner: TID_GLAZE as usize, protocol: name16("glaze") },
];

pub fn endpoint(ep: usize) -> &'static Endpoint {
    &ENDPOINTS[ep]
}

/// One handle the boot manifest puts in a boot task's table.
struct Grant {
    tid: u64,
    slot: u64,
    kind: Kind,
    ep: usize,
    rights: u64,
    badge: u64,
}

const MANIFEST: &[Grant] = &[
    Grant { tid: TID_CONSOLE, slot: H_SERVICE, kind: Kind::Owner, ep: EP_CONSOLE, rights: R_RECV | R_MINT, badge: 0 },
    Grant { tid: TID_PING, slot: H_SERVICE, kind: Kind::Owner, ep: EP_PING, rights: R_RECV | R_MINT, badge: 0 },
    // glaze is the operator's shell, so it may reboot and power off.
    Grant {
        tid: TID_GLAZE,
        slot: H_CONSOLE,
        kind: Kind::Client,
        ep: EP_CONSOLE,
        rights: R_CALL | R_GRANT | R_CON_POWER,
        badge: BADGE_GLAZE,
    },
    Grant {
        tid: TID_GLAZE,
        slot: H_PING,
        kind: Kind::Client,
        ep: EP_PING,
        rights: R_CALL | R_SEND | R_GRANT,
        badge: BADGE_GLAZE,
    },
    Grant { tid: TID_GLAZE, slot: H_SELF, kind: Kind::Owner, ep: EP_GLAZE, rights: R_RECV | R_MINT, badge: 0 },
];

/// Reset `tid`'s handle table to what the boot manifest gives it.
pub fn install_boot_handles(tid: usize) {
    let table = &mut task::k().tasks[tid].handles;
    *table = [Handle::FREE; MAX_HANDLES];
    for g in MANIFEST.iter().filter(|g| g.tid as usize == tid) {
        table[g.slot as usize] =
            Handle { kind: g.kind, rights: g.rights as u16, object: g.ep as u16, badge: g.badge };
    }
}

pub fn clear(tid: usize) {
    task::k().tasks[tid].handles = [Handle::FREE; MAX_HANDLES];
}

/// The handle in slot `h` of `tid`'s table, if there is one.
pub fn get(tid: usize, h: u64) -> Option<Handle> {
    if h == 0 || h >= MAX_HANDLES as u64 {
        return None;
    }
    let hd = task::k().tasks[tid].handles[h as usize];
    (hd.kind != Kind::Free).then_some(hd)
}

pub fn free(tid: usize, h: u64) {
    task::k().tasks[tid].handles[h as usize] = Handle::FREE;
}

/// Is the caller named by reply handle `hd` (held by `server`) still
/// waiting in the very call it was made for?
pub fn reply_live(server: usize, hd: &Handle) -> bool {
    let t = &task::k().tasks[hd.object as usize];
    t.state == State::WaitReply && t.target == server as u64 && t.call_seq == hd.badge
}

/// Put `hd` in a free slot of `tid`'s table. If the table is full, first
/// drop reply handles whose caller has stopped waiting (it timed out or
/// died), so a server that never answers some calls can't run out of slots.
pub fn alloc(tid: usize, hd: Handle) -> Option<u64> {
    for pass in 0..2 {
        let table = &mut task::k().tasks[tid].handles;
        if let Some(i) = (1..MAX_HANDLES).find(|&i| table[i].kind == Kind::Free) {
            table[i] = hd;
            return Some(i as u64);
        }
        if pass == 0 {
            for i in 1..MAX_HANDLES {
                let h = task::k().tasks[tid].handles[i];
                if h.kind == Kind::Reply && !reply_live(tid, &h) {
                    free(tid, i as u64);
                }
            }
        }
    }
    None
}
