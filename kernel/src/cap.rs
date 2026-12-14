//! Handles and endpoints.
//!
//! A task names everything it talks to by a handle: an index into its own
//! handle table. Owner and client handles point at an endpoint; a reply
//! handle answers one call; a task handle names a spawned task. The boot
//! tasks' endpoints are fixed, and the boot manifest below fills each boot
//! task's table whenever it (re)starts; more endpoints are made at run time
//! (`ep_create`) and die with their owner.
//! Endpoints outlive the instances of their owner: a restarted server gets
//! the same endpoint back, with its epoch one higher, and its clients'
//! handles keep working. Interrupts are bound to an endpoint, and pending
//! ones wait there, so they survive a driver restart too. Every message a
//! client sends is checked against the protocol of the endpoint (`check`);
//! state is kept per client handle.
//!
//! An owner mints badged client handles (`handle_mint`), a client handle can
//! be copied with fewer rights (`handle_dup`), and a message can pass up to
//! two client handles that carry `GRANT` (`check_pass`, then `transfer` at
//! delivery). Passing copies: the sender keeps its handle. Every copy starts
//! a fresh protocol session in state 0.

use crate::KCell;
use crate::task::{self, State, TID_CONSOLE, TID_EDU, TID_XHCI, TID_ACPI, TID_RAMDISK, TID_FS, TID_NVME, TID_NAMES, TID_INIT, TID_DISKFS, TID_RNG, TID_VBLK};
use abi::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Free,
    Owner,
    Client,
    Reply,
    /// A spawned task: `object` is its slot, `badge` its serial number.
    /// `state` becomes 1 when it ends, with its exit status in `via`.
    Task,
    /// A memory object (shm.rs): `object` is its number, `badge` its size
    /// in pages. Each one holds a reference to the object, unless `state`
    /// is `MEM_REVOKED`.
    Memory,
}

/// `Handle::state` of a task handle whose task has ended.
pub const TASK_ENDED: u8 = 1;

#[derive(Clone, Copy)]
pub struct Handle {
    pub kind: Kind,
    pub rights: u16,
    /// Endpoint index (owner, client) or caller task id (reply).
    pub object: u16,
    /// Client: the badge the server sees. Reply: the call sequence number of
    /// the call it answers.
    pub badge: u64,
    /// Client: protocol state (0 at first, or `ST_UNCERTAIN`). Reply: how
    /// many times the call has been replayed. Task: `TASK_ENDED` or 0.
    pub state: u8,
    /// Reply: the endpoint the call came through (for the trace). Task: the
    /// exit status, once it has ended.
    pub via: u16,
}

impl Handle {
    pub const FREE: Handle = Handle { kind: Kind::Free, rights: 0, object: 0, badge: 0, state: 0, via: 0 };

    /// A memory handle that holds a reference (one `mem_revoke` hasn't
    /// revoked).
    pub fn holds_memory(&self) -> bool {
        self.kind == Kind::Memory && self.state as u64 != MEM_REVOKED
    }

    /// A memory handle that `mem_revoke` revoked.
    pub fn revoked(&self) -> bool {
        self.kind == Kind::Memory && self.state as u64 == MEM_REVOKED
    }
}

#[derive(Clone, Copy)]
pub struct Endpoint {
    /// The task that receives on it.
    pub owner: usize,
    pub protocol: &'static Protocol,
    /// Bumped each time the owner is restarted.
    pub epoch: u32,
    /// Interrupts bound here that arrived while the owner wasn't receiving
    /// on this endpoint (bit n: IRQ n; MSI slots from bit 16).
    pub irq_pending: u32,
    /// Its messages are recorded in the trace ring (see trace.rs).
    pub traced: bool,
    /// It has an owner. A run-time endpoint dies with its owner; its slot
    /// is reused once no handle names it any more.
    pub alive: bool,
    /// A run-time endpoint that, like a boot endpoint, outlives instances
    /// of its owner: it was given to a task spawned with `SPAWN_RESTART`.
    pub kept: bool,
}

const fn ep(owner: usize, protocol: &'static Protocol) -> Endpoint {
    Endpoint { owner, protocol, epoch: 0, irq_pending: 0, traced: false, alive: true, kept: false }
}

/// An endpoint slot nobody has used yet.
const UNUSED: Endpoint =
    Endpoint { owner: 0, protocol: &PROTO_GLAZE, epoch: 0, irq_pending: 0, traced: false, alive: false, kept: false };

pub const EP_CONSOLE: usize = 0;
pub const EP_EDU: usize = 1;
pub const EP_XHCI: usize = 2;
pub const EP_ACPI: usize = 3;
pub const EP_RAMDISK: usize = 4;
pub const EP_FS: usize = 5;
pub const EP_DISK: usize = 6;
pub const EP_NAMES: usize = 7;
pub const EP_DISKFS: usize = 8;
pub const EP_RNG: usize = 9;
pub const EP_VBLK: usize = 10;
/// Endpoints from here on are made at run time (`ep_create`).
pub const BOOT_EPS: usize = 11;
pub const MAX_ENDPOINTS: usize = 65;

const BOOT_ENDPOINTS: [Endpoint; BOOT_EPS] = [
    ep(TID_CONSOLE, &PROTO_CONSOLE),
    ep(TID_EDU, &PROTO_EDU),
    ep(TID_XHCI, &PROTO_USB),
    ep(TID_ACPI, &PROTO_ACPI),
    ep(TID_RAMDISK, &PROTO_BLOCK),
    ep(TID_FS, &PROTO_FS),
    ep(TID_NVME, &PROTO_DISK),
    ep(TID_NAMES, &PROTO_NAMES),
    ep(TID_DISKFS, &PROTO_FS),
    ep(TID_RNG, &PROTO_RNG),
    ep(TID_VBLK, &PROTO_DISK),
];

static ENDPOINTS: KCell<[Endpoint; MAX_ENDPOINTS]> = KCell::new({
    let mut a = [UNUSED; MAX_ENDPOINTS];
    let mut i = 0;
    while i < BOOT_EPS {
        a[i] = BOOT_ENDPOINTS[i];
        i += 1;
    }
    a
});

/// Where the search for a free run-time endpoint slot starts: slots are
/// handed out round robin, so a dead endpoint's slot is reused late.
static NEXT_EP: KCell<usize> = KCell::new(BOOT_EPS);

pub fn endpoint(ep: usize) -> &'static mut Endpoint {
    &mut ENDPOINTS.get()[ep]
}

/// `tid` was restarted: its boot endpoints, and the kept ones it was
/// spawned with, carry on under a new epoch. (Its other run-time endpoints
/// died with the old instance: `owner_gone`.)
pub fn owner_restarted(tid: usize) {
    for e in ENDPOINTS.get().iter_mut().filter(|e| e.alive && e.owner == tid) {
        e.epoch = e.epoch.wrapping_add(1);
    }
}

/// `tid` is gone: its run-time endpoints die, and with `all`, its boot and
/// kept endpoints too (it won't be restarted). Whoever is blocked sending
/// to one, or waiting for an answer through one, gets `E_DEAD`.
pub fn owner_gone(tid: usize, all: bool) {
    for (i, e) in ENDPOINTS.get().iter_mut().enumerate() {
        if !e.alive || e.owner != tid || ((i < BOOT_EPS || e.kept) && !all) {
            continue;
        }
        e.alive = false;
        e.kept = false;
        e.irq_pending = 0;
        for t in task::k().tasks.iter_mut() {
            if t.blocked_ep as usize == i && t.target == tid as u64 && matches!(t.state, State::Sending | State::WaitReply) {
                t.status = E_DEAD;
                t.state = State::Ready;
            }
        }
    }
}

/// Does any handle (or a handle the kernel keeps to give a restarted task),
/// or interrupt binding, still name endpoint `ep`?
fn referenced(ep: usize) -> bool {
    let names = |h: &Handle| matches!(h.kind, Kind::Owner | Kind::Client) && h.object as usize == ep;
    let named = task::k().tasks.iter().any(|t| t.handles.iter().chain(t.spawn_handles.iter()).any(names));
    named || task::k().irq_ep.iter().any(|b| *b == Some(ep as u16))
}

/// A new endpoint owned by `tid`, speaking `PROTOCOLS[proto]`, and an owner
/// handle to it in `tid`'s table.
pub fn ep_create(tid: usize, proto: u64) -> u64 {
    let Some(&protocol) = PROTOCOLS.get(proto as usize) else { return E_INVAL };
    if !reserve(tid, 1) {
        return E_NOSPACE;
    }
    let n = MAX_ENDPOINTS - BOOT_EPS;
    let start = *NEXT_EP.get();
    let Some(i) = (0..n).map(|k| BOOT_EPS + (start - BOOT_EPS + k) % n).find(|&i| !endpoint(i).alive && !referenced(i))
    else {
        return E_NOSPACE;
    };
    *NEXT_EP.get() = BOOT_EPS + (i + 1 - BOOT_EPS) % n;
    *endpoint(i) = Endpoint { owner: tid, protocol, epoch: 0, irq_pending: 0, traced: false, alive: true, kept: false };
    crate::trace::forget(i as u16); // events of an earlier endpoint in this slot
    put(tid, Handle { kind: Kind::Owner, rights: (R_RECV | R_MINT) as u16, object: i as u16, badge: 0, state: 0, via: 0 })
}

/// The task with serial number `serial` in slot `tid` ended with `status`:
/// mark every task handle to it.
pub fn task_ended(tid: usize, serial: u64, status: u64) {
    for t in task::k().tasks.iter_mut() {
        for h in t.handles.iter_mut() {
            if h.kind == Kind::Task && h.object as usize == tid && h.badge == serial {
                h.state = TASK_ENDED;
                h.via = status as u16;
            }
        }
    }
}

/// One handle the boot manifest puts in a boot task's table.
struct Grant {
    tid: usize,
    slot: u64,
    kind: Kind,
    ep: usize,
    rights: u64,
    badge: u64,
}

const MANIFEST: &[Grant] = &[
    Grant { tid: TID_CONSOLE, slot: H_SERVICE, kind: Kind::Owner, ep: EP_CONSOLE, rights: R_RECV | R_MINT, badge: 0 },
    // glaze, the operator's shell, is not a boot task: init starts it (and
    // the servers only it talks to: ping, the filters, the wasm runtime),
    // with handles it holds for the purpose, `shell(..)` below. Its console
    // handle lets it reboot and power off, and trace the servers.
    shell(0, EP_CONSOLE, R_CALL | R_GRANT | R_TRACE | R_CON_POWER, BADGE_GLAZE),
    // The edu driver owns its endpoint (its MSI arrives there too); glaze
    // may run its self-test.
    Grant { tid: TID_EDU, slot: H_SERVICE, kind: Kind::Owner, ep: EP_EDU, rights: R_RECV | R_MINT, badge: 0 },
    shell(1, EP_EDU, R_CALL | R_TRACE, BADGE_GLAZE),
    // The USB driver owns its endpoint (MSI arrives there) and may write to
    // the console and type into it; glaze may ask it what it found.
    Grant { tid: TID_XHCI, slot: H_SERVICE, kind: Kind::Owner, ep: EP_XHCI, rights: R_RECV | R_MINT, badge: 0 },
    Grant {
        tid: TID_XHCI,
        slot: H_USB_CONSOLE,
        kind: Kind::Client,
        ep: EP_CONSOLE,
        rights: R_CALL | R_CON_INPUT,
        badge: BADGE_USB,
    },
    shell(2, EP_XHCI, R_CALL | R_TRACE, BADGE_GLAZE),
    // The ACPI server owns its endpoint (the SCI arrives there) and may
    // write to the console; glaze may ask it for its report, and to power off.
    Grant { tid: TID_ACPI, slot: H_SERVICE, kind: Kind::Owner, ep: EP_ACPI, rights: R_RECV | R_MINT, badge: 0 },
    Grant { tid: TID_ACPI, slot: H_ACPI_CONSOLE, kind: Kind::Client, ep: EP_CONSOLE, rights: R_CALL, badge: BADGE_ACPI },
    shell(3, EP_ACPI, R_CALL | R_TRACE | R_ACPI_POWER, BADGE_GLAZE),
    // The file system. The ramdisk owns its endpoint and nothing else. The
    // fs server owns its endpoint, may read and write the ramdisk, and write
    // to the console. glaze gets the root directory (its badge is the
    // root's inode number), and may read the ramdisk but not write it.
    Grant { tid: TID_RAMDISK, slot: H_SERVICE, kind: Kind::Owner, ep: EP_RAMDISK, rights: R_RECV | R_MINT, badge: 0 },
    Grant { tid: TID_FS, slot: H_SERVICE, kind: Kind::Owner, ep: EP_FS, rights: R_RECV | R_MINT, badge: 0 },
    Grant {
        tid: TID_FS,
        slot: H_FS_BLOCK,
        kind: Kind::Client,
        ep: EP_RAMDISK,
        rights: R_CALL | R_BLK_WRITE,
        badge: BADGE_FS,
    },
    Grant { tid: TID_FS, slot: H_FS_CONSOLE, kind: Kind::Client, ep: EP_CONSOLE, rights: R_CALL, badge: BADGE_FS },
    shell(4, EP_FS, R_CALL | R_GRANT | R_TRACE | R_FS_WRITE, fs::ROOT as u64),
    shell(5, EP_RAMDISK, R_CALL | R_TRACE, BADGE_GLAZE),
    // The NVMe driver owns its endpoint (its interrupt arrives there) and
    // may write to the console; glaze may read the disk through it.
    Grant { tid: TID_NVME, slot: H_SERVICE, kind: Kind::Owner, ep: EP_DISK, rights: R_RECV | R_MINT, badge: 0 },
    Grant { tid: TID_NVME, slot: H_NVME_CONSOLE, kind: Kind::Client, ep: EP_CONSOLE, rights: R_CALL, badge: BADGE_NVME },
    shell(6, EP_DISK, R_CALL | R_TRACE, BADGE_GLAZE),
    // The name server owns its endpoint and may write to the console. glaze
    // and init may register names and look them up; init's handles carry
    // GRANT, so it can hand them to the tasks it starts (it narrows them
    // first), and so does its read-only root directory, which it reads the
    // programs from.
    Grant { tid: TID_NAMES, slot: H_SERVICE, kind: Kind::Owner, ep: EP_NAMES, rights: R_RECV | R_MINT, badge: 0 },
    Grant { tid: TID_NAMES, slot: H_NAMES_CONSOLE, kind: Kind::Client, ep: EP_CONSOLE, rights: R_CALL, badge: BADGE_NAMES },
    shell(7, EP_NAMES, R_CALL | R_GRANT | R_TRACE | R_NAMES_REGISTER, BADGE_GLAZE),
    Grant { tid: TID_INIT, slot: H_INIT_CONSOLE, kind: Kind::Client, ep: EP_CONSOLE, rights: R_CALL | R_GRANT, badge: BADGE_INIT },
    Grant {
        tid: TID_INIT,
        slot: H_INIT_NAMES,
        kind: Kind::Client,
        ep: EP_NAMES,
        rights: R_CALL | R_GRANT | R_NAMES_REGISTER,
        badge: BADGE_INIT,
    },
    Grant { tid: TID_INIT, slot: H_INIT_FS, kind: Kind::Client, ep: EP_FS, rights: R_CALL | R_GRANT, badge: fs::ROOT as u64 },
    // The disk fs owns its endpoint, may read and write the kiln partition
    // of either disk (and only that: the right is for the PART labels, and
    // the drivers write nowhere else), and write to the console. glaze gets
    // its root directory, which it shows as /disk; init gets it read-only,
    // to start programs from /disk/bin.
    Grant { tid: TID_DISKFS, slot: H_SERVICE, kind: Kind::Owner, ep: EP_DISKFS, rights: R_RECV | R_MINT, badge: 0 },
    Grant {
        tid: TID_DISKFS,
        slot: H_FS_BLOCK,
        kind: Kind::Client,
        ep: EP_DISK,
        rights: R_CALL | R_DISK_WRITE,
        badge: BADGE_DISKFS,
    },
    Grant {
        tid: TID_DISKFS,
        slot: H_FS_VBLK,
        kind: Kind::Client,
        ep: EP_VBLK,
        rights: R_CALL | R_DISK_WRITE,
        badge: BADGE_DISKFS,
    },
    Grant { tid: TID_DISKFS, slot: H_FS_CONSOLE, kind: Kind::Client, ep: EP_CONSOLE, rights: R_CALL, badge: BADGE_DISKFS },
    shell(8, EP_DISKFS, R_CALL | R_GRANT | R_TRACE | R_FS_WRITE, fs::ROOT as u64),
    Grant { tid: TID_INIT, slot: H_INIT_DISK, kind: Kind::Client, ep: EP_DISKFS, rights: R_CALL, badge: fs::ROOT as u64 },
    // The virtio entropy driver owns its endpoint (its interrupt arrives
    // there); glaze may read from it and run its self-test.
    Grant { tid: TID_RNG, slot: H_SERVICE, kind: Kind::Owner, ep: EP_RNG, rights: R_RECV | R_MINT, badge: 0 },
    shell(9, EP_RNG, R_CALL | R_TRACE, BADGE_GLAZE),
    // The virtio block driver: as the NVMe driver.
    Grant { tid: TID_VBLK, slot: H_SERVICE, kind: Kind::Owner, ep: EP_VBLK, rights: R_RECV | R_MINT, badge: 0 },
    Grant { tid: TID_VBLK, slot: H_VBLK_CONSOLE, kind: Kind::Client, ep: EP_CONSOLE, rights: R_CALL, badge: BADGE_VBLK },
    shell(10, EP_VBLK, R_CALL | R_TRACE, BADGE_GLAZE),
];

/// Shell handle `i` (`INIT_GRANTS[i]`): what glaze gets, held by init with
/// `R_GRANT` so it can pass it on (narrowed to `rights` in `/etc/init`).
const fn shell(i: usize, ep: usize, rights: u64, badge: u64) -> Grant {
    Grant { tid: TID_INIT, slot: H_INIT_SHELL + i as u64, kind: Kind::Client, ep, rights: rights | R_GRANT, badge }
}

/// Reset `tid`'s handle table to what it starts with: what the boot
/// manifest gives it, or for a spawned task, what its spawner gave it
/// (`spawn_handles[i]` in slot `i + 1`).
pub fn install_handles(tid: usize) {
    clear(tid);
    let t = &mut task::k().tasks[tid];
    for g in MANIFEST.iter().filter(|g| g.tid == tid) {
        t.handles[g.slot as usize] =
            Handle { kind: g.kind, rights: g.rights as u16, object: g.ep as u16, badge: g.badge, state: 0, via: 0 };
    }
    for (i, h) in t.spawn_handles.iter().enumerate().filter(|(_, h)| h.kind != Kind::Free) {
        t.handles[i + 1] = *h;
        if h.holds_memory() {
            crate::shm::hold(h.object as usize); // the copy is a reference
        }
    }
}

pub fn clear(tid: usize) {
    for h in 1..MAX_HANDLES as u64 {
        free(tid, h);
    }
}

/// The handle in slot `h` of `tid`'s table, if there is one.
pub fn get(tid: usize, h: u64) -> Option<Handle> {
    if h == 0 || h >= MAX_HANDLES as u64 {
        return None;
    }
    let hd = task::k().tasks[tid].handles[h as usize];
    (hd.kind != Kind::Free).then_some(hd)
}

/// Empty slot `h` (a memory handle gives up its reference).
pub fn free(tid: usize, h: u64) {
    let slot = &mut task::k().tasks[tid].handles[h as usize];
    if slot.holds_memory() {
        crate::shm::release(slot.object as usize);
    }
    *slot = Handle::FREE;
}

/// May client handle `hd` send `label` now, as a call or a one-way send?
/// Returns the state the handle moves to once the message is delivered (a
/// send) or answered without an error (a call), and whether the rule allows
/// the call to be replayed after a server restart.
///
/// The scan is linear: protocols have a handful of rules. In the uncertain
/// state only `ST_ANY` rules match.
#[inline]
pub fn check(hd: &Handle, label: u64, is_call: bool) -> Result<(u8, bool), u64> {
    let proto = endpoint(hd.object as usize).protocol;
    let op = if is_call { OP_CALL } else { OP_SEND };
    let Some(rule) = proto.rules.iter().find(|r| r.label == label && (r.state == ST_ANY || r.state == hd.state))
    else {
        return Err(E_PROTOCOL);
    };
    if rule.op & op == 0 {
        return Err(E_PROTOCOL);
    }
    if rule.right & !(hd.rights as u64) != 0 {
        return Err(E_PERM);
    }
    let next = if rule.next == ST_SAME { hd.state } else { rule.next };
    Ok((next, is_call && rule.op & OP_REPLAY != 0))
}

/// A call through client handle `h` of `tid` was delivered but never
/// answered. In a protocol with more than one state the server may or may not
/// have acted on it, so the handle's state is no longer known.
pub fn mark_uncertain(tid: usize, h: u64) {
    let hd = &mut task::k().tasks[tid].handles[h as usize];
    if hd.kind == Kind::Client && endpoint(hd.object as usize).protocol.states.len() > 1 {
        hd.state = ST_UNCERTAIN;
    }
}

pub fn set_state(tid: usize, h: u64, st: u8) {
    task::k().tasks[tid].handles[h as usize].state = st;
}

/// Is the caller named by reply handle `hd` (held by `server`) still
/// waiting in the very call it was made for?
pub fn reply_live(server: usize, hd: &Handle) -> bool {
    let t = &task::k().tasks[hd.object as usize];
    t.state == State::WaitReply && t.target == server as u64 && t.call_seq == hd.badge
}

fn free_slots(tid: usize) -> usize {
    task::k().tasks[tid].handles[1..].iter().filter(|h| h.kind == Kind::Free).count()
}

/// Make sure `tid` has `n` free slots. If not, first drop reply handles whose
/// caller has stopped waiting (it timed out or died), so a server that never
/// answers some calls can't run out of slots.
pub fn reserve(tid: usize, n: usize) -> bool {
    if free_slots(tid) >= n {
        return true;
    }
    for i in 1..MAX_HANDLES {
        let h = task::k().tasks[tid].handles[i];
        if h.kind == Kind::Reply && !reply_live(tid, &h) {
            free(tid, i as u64);
        }
    }
    free_slots(tid) >= n
}

/// Put `hd` in a free slot of `tid`'s table (call `reserve` first).
pub fn put(tid: usize, hd: Handle) -> u64 {
    let table = &mut task::k().tasks[tid].handles;
    let i = (1..MAX_HANDLES).find(|&i| table[i].kind == Kind::Free).expect("reserved slot");
    table[i] = hd;
    i as u64
}

pub fn alloc(tid: usize, hd: Handle) -> Option<u64> {
    reserve(tid, 1).then(|| put(tid, hd))
}

/// Check the handles message `msg` from `tid` passes: each nonzero slot must
/// hold a client or memory handle with `GRANT`. Done before anything is
/// delivered.
pub fn check_pass(tid: usize, msg: &Message) -> Result<(), u64> {
    for &h in msg.handles.iter().filter(|&&h| h != 0) {
        let hd = get(tid, h as u64).ok_or(E_BADHANDLE)?;
        if !matches!(hd.kind, Kind::Client | Kind::Memory) {
            return Err(E_BADHANDLE);
        }
        if hd.rights as u64 & R_GRANT == 0 {
            return Err(E_PERM);
        }
        if hd.revoked() {
            return Err(E_DEAD);
        }
    }
    Ok(())
}

/// Deliver the handles `msg` passes from `from` to `to`, plus a reply handle
/// if `reply` is given, all or nothing: if `to` lacks room for every one of
/// them, nothing is copied and the message fails with `E_NOSPACE`, so a
/// handle is never half-passed. Rewrites `msg.handles` to `to`'s slots and
/// returns the reply handle's slot (or 0). `from`'s table hasn't changed since
/// `check_pass`: a task blocked in IPC can't touch its own table.
pub fn transfer(from: usize, to: usize, msg: &mut Message, reply: Option<Handle>) -> Result<u64, u64> {
    let passed = msg.handles.iter().filter(|&&h| h != 0).count();
    if passed == 0 && reply.is_none() {
        return Ok(0);
    }
    if !reserve(to, passed + reply.is_some() as usize) {
        return Err(E_NOSPACE);
    }
    for slot in msg.handles.iter_mut().filter(|h| **h != 0) {
        let hd = task::k().tasks[from].handles[*slot as usize];
        // Revoked while the sender waited (it was checked before): it
        // arrives revoked, holding nothing.
        let state = if hd.holds_memory() {
            crate::shm::hold(hd.object as usize);
            0
        } else if hd.revoked() {
            MEM_REVOKED as u8
        } else {
            0
        };
        *slot = put(to, Handle { state, ..hd }) as u32;
    }
    Ok(reply.map_or(0, |r| put(to, r)))
}

/// A new client handle for the endpoint behind owner handle `h`, with the
/// given rights and badge, in `tid`'s own table.
pub fn mint(tid: usize, h: u64, rights: u64, badge: u64) -> u64 {
    let Some(hd) = get(tid, h) else { return E_BADHANDLE };
    if hd.kind != Kind::Owner {
        return E_BADHANDLE;
    }
    if hd.rights as u64 & R_MINT == 0 {
        return E_PERM;
    }
    if rights & !R_CLIENT != 0 || badge & IRQ_BADGE != 0 {
        return E_INVAL; // not client rights, or a badge reserved for interrupts
    }
    let new = Handle { kind: Kind::Client, rights: rights as u16, object: hd.object, badge, state: 0, via: 0 };
    alloc(tid, new).unwrap_or(E_NOSPACE)
}

/// A copy of client or memory handle `h` with at most `rights` (rights only
/// shrink). A client copy keeps the badge and starts a fresh protocol
/// session.
pub fn dup(tid: usize, h: u64, rights: u64) -> u64 {
    let Some(hd) = get(tid, h) else { return E_BADHANDLE };
    if !matches!(hd.kind, Kind::Client | Kind::Memory) {
        return E_BADHANDLE;
    }
    if hd.revoked() {
        return E_DEAD;
    }
    let new = Handle { rights: hd.rights & rights as u16, state: 0, ..hd };
    match alloc(tid, new) {
        Some(slot) => {
            if hd.kind == Kind::Memory {
                crate::shm::hold(hd.object as usize);
            }
            slot
        }
        None => E_NOSPACE,
    }
}

/// A new memory object of `pages` pages and a handle to it, in `tid`'s
/// table.
pub fn mem_create(tid: usize, pages: u64) -> u64 {
    if !reserve(tid, 1) {
        return E_NOSPACE;
    }
    match crate::shm::create(tid, pages) {
        Ok(i) => {
            let rights = (R_GRANT | R_MEM_WRITE | R_MEM_REVOKE) as u16;
            put(tid, Handle { kind: Kind::Memory, rights, object: i as u16, badge: pages, state: 0, via: 0 })
        }
        Err(e) => e,
    }
}

/// Map pages `first..first + pages` of the object behind memory handle `h`
/// into `tid`.
pub fn mem_map(tid: usize, h: u64, first: u64, pages: u64) -> u64 {
    match get(tid, h) {
        Some(hd) if hd.revoked() => E_DEAD,
        Some(hd) if hd.kind == Kind::Memory => {
            crate::shm::map(tid, hd.object as usize, first, pages, hd.rights as u64 & R_MEM_WRITE != 0)
        }
        _ => E_BADHANDLE,
    }
}

/// Take the object behind memory handle `h` back from everyone but `tid`:
/// unmap it from every other task, and revoke every other handle to it, in
/// any table, `tid`'s own included. Returns the mappings taken back.
/// (Memory handles are never kept for a restart, so the tables hold them
/// all.)
pub fn mem_revoke(tid: usize, h: u64) -> u64 {
    let hd = match get(tid, h) {
        Some(hd) if hd.revoked() => return E_DEAD,
        Some(hd) if hd.kind == Kind::Memory => hd,
        _ => return E_BADHANDLE,
    };
    if hd.rights as u64 & R_MEM_REVOKE == 0 {
        return E_PERM;
    }
    let obj = hd.object as usize;
    for (other, t) in task::k().tasks.iter_mut().enumerate() {
        for (slot, x) in t.handles.iter_mut().enumerate() {
            if x.holds_memory() && x.object as usize == obj && !(other == tid && slot as u64 == h) {
                x.state = MEM_REVOKED as u8;
                crate::shm::release(obj); // never the last: `h` holds one
            }
        }
    }
    crate::shm::revoke_maps(obj, tid)
}
