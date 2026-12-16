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
//! two client, memory or task handles that carry `GRANT` (`check_pass`, then
//! `transfer` at delivery). Passing copies: the sender keeps its handle. Every
//! client copy starts a fresh protocol session in state 0; a task copy says
//! whether its task has ended, as the original does.

use crate::KCell;
use crate::boot::{self, BOOT};
use crate::task::{self, State};
use abi::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Free,
    Owner,
    Client,
    Reply,
    /// A spawned task or a thread: `object` is its slot, `badge` its serial
    /// number. `state` becomes 1 when it ends, with its exit status in `via`.
    /// Every copy, in any table, is marked (`task_ended`).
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
    /// What its task finds it by (`handle_name`; 0: no name). Only the
    /// boot manifest and a spawner name handles; a copy made or passed at
    /// run time has none.
    pub name: u64,
}

impl Handle {
    /// A new handle to task (or thread) `tid`, whose handles name serial
    /// `serial`.
    pub fn task(tid: usize, serial: u64, rights: u64) -> Handle {
        Handle { kind: Kind::Task, rights: rights as u16, object: tid as u16, badge: serial, state: 0, via: 0, name: 0 }
    }

    /// What a copy of this handle starts with: a client's fresh protocol
    /// session; a task handle keeps whether its task has ended.
    pub fn fresh_state(&self) -> u8 {
        if self.kind == Kind::Task { self.state } else { 0 }
    }

    pub const FREE: Handle = Handle { kind: Kind::Free, rights: 0, object: 0, badge: 0, state: 0, via: 0, name: 0 };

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
    pub irq_pending: u64,
    /// Notification bits posted (`notify`) and not yet received.
    pub notify: u64,
    /// Its timer (`timer`): when it next goes off (ns since boot; 0: off),
    /// its period (0: once), and the ticks not yet received.
    pub timer_at: u64,
    pub timer_period: u64,
    pub ticks: u64,
    /// When the last of those ticks was due (ns since boot): a frame's
    /// time by the schedule, not by when its owner got to run.
    pub last_tick: u64,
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
    Endpoint { owner, protocol, epoch: 0, irq_pending: 0, notify: 0, timer_at: 0, timer_period: 0, ticks: 0, last_tick: 0, traced: false, alive: true, kept: false }
}

/// An endpoint slot nobody has used yet.
const UNUSED: Endpoint =
    Endpoint { owner: 0, protocol: &proto::glaze::PROTOCOL, epoch: 0, irq_pending: 0, notify: 0, timer_at: 0, timer_period: 0, ticks: 0, last_tick: 0, traced: false, alive: false, kept: false };

/// Endpoints `0..BOOT_EPS` are the boot tasks' (boot.rs); from there on
/// they are made at run time (`ep_create`).
pub use boot::BOOT_EPS;
pub const MAX_ENDPOINTS: usize = abi::config::KERNEL_ENDPOINTS as usize;

/// The boot endpoints, in the order the boot tasks with a protocol come in
/// the manifest.
const BOOT_ENDPOINTS: [Endpoint; BOOT_EPS] = {
    let mut a = [UNUSED; BOOT_EPS];
    let mut i = 0;
    while i < BOOT_EPS {
        let tid = boot::owner(i);
        match BOOT[tid - 1].protocol {
            Some(p) => a[i] = ep(tid, p),
            None => panic!("a boot endpoint without a protocol"),
        }
        i += 1;
    }
    a
};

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

/// The message for kernel event `irq` on endpoint `e` (an interrupt, a
/// notification, timer ticks), taking what the event carries.
pub fn event_message(e: &mut Endpoint, irq: u64) -> Message {
    let mut m = Message::new(irq);
    m.badge = IRQ_BADGE | irq;
    if irq == NOTIFY_IRQ {
        m.args[0] = core::mem::take(&mut e.notify);
    } else if irq == TIMER_IRQ {
        m.args[0] = core::mem::take(&mut e.ticks);
        m.args[1] = e.last_tick;
        m.args[2] = e.timer_at;
    }
    e.irq_pending &= !(1 << irq);
    m
}

/// Count the ticks of endpoint timers due by `now` and post them; returns
/// when the next one is due (`u64::MAX`: none).
pub fn expire_timers(now: u64) -> u64 {
    let mut next = u64::MAX;
    for i in 0..MAX_ENDPOINTS {
        let e = endpoint(i);
        if e.timer_at == 0 || !e.alive {
            continue;
        }
        if e.timer_at <= now {
            if e.timer_period == 0 {
                e.ticks += 1;
                e.last_tick = e.timer_at;
                e.timer_at = 0;
            } else {
                let n = (now - e.timer_at) / e.timer_period + 1;
                e.ticks += n;
                e.last_tick = e.timer_at + (n - 1) * e.timer_period;
                e.timer_at += n * e.timer_period;
            }
            task::post(i as u16, TIMER_IRQ as u8, false);
        }
        if e.timer_at != 0 {
            next = next.min(e.timer_at);
        }
    }
    next
}

/// `tid` is gone: its run-time endpoints die, and with `all`, its boot and
/// kept endpoints too (it won't be restarted). Whoever is blocked sending
/// to one, or waiting for an answer through one, gets `E_DEAD`.
pub fn owner_gone(tid: usize, all: bool) {
    for (i, e) in ENDPOINTS.get().iter_mut().enumerate() {
        if e.owner == tid {
            // Its timer goes with this instance (a restarted owner arms its
            // own); pending notifications stay, like interrupts.
            e.timer_at = 0;
            e.ticks = 0;
        }
        if !e.alive || e.owner != tid || ((i < BOOT_EPS || e.kept) && !all) {
            continue;
        }
        e.alive = false;
        e.kept = false;
        e.irq_pending = 0;
        e.notify = 0;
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
    *endpoint(i) = Endpoint { owner: tid, protocol, epoch: 0, irq_pending: 0, notify: 0, timer_at: 0, timer_period: 0, ticks: 0, last_tick: 0, traced: false, alive: true, kept: false };
    crate::trace::forget(i as u16); // events of an earlier endpoint in this slot
    put(tid, Handle { kind: Kind::Owner, rights: (R_RECV | R_MINT) as u16, object: i as u16, badge: 0, state: 0, via: 0, name: 0 })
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

/// Reset `tid`'s handle table to what it starts with: what the boot
/// manifest gives it (its handles in slots from 1 on, in order), or for a
/// spawned task, what its spawner gave it (`spawn_handles[i]` in slot
/// `i + 1`).
pub fn install_handles(tid: usize) {
    clear(tid);
    let t = &mut task::k().tasks[tid];
    let given = if (1..=boot::BOOT_TASKS).contains(&tid) { BOOT[tid - 1].handles } else { &[] };
    for (i, g) in given.iter().enumerate() {
        let (kind, ep) = match g.to {
            boot::SELF => (Kind::Owner, boot::endpoint(tid)),
            to => (Kind::Client, boot::tid(to).and_then(boot::endpoint)),
        };
        let rights = if kind == Kind::Owner { R_RECV | R_MINT } else { g.rights };
        let ep = ep.expect("checked when the kernel was built");
        let name = handle_name(g.name);
        t.handles[i + 1] = Handle { kind, rights: rights as u16, object: ep as u16, badge: g.badge, state: 0, via: 0, name };
    }
    for (i, h) in t.spawn_handles.iter().enumerate().filter(|(_, h)| h.kind != Kind::Free) {
        t.handles[i + 1] = *h;
        if h.holds_memory() {
            crate::shm::hold(h.object as usize); // the copy is a reference
        }
    }
}

/// `tid`'s handle table: its task's, which its threads share.
fn table(tid: usize) -> &'static mut [Handle; MAX_HANDLES] {
    let k = task::k();
    &mut k.tasks[k.tasks[tid].leader].handles
}

pub fn clear(tid: usize) {
    for h in 1..MAX_HANDLES as u64 {
        free(tid, h);
    }
}

/// The slot of `tid`'s handle called `name` (`handle_name`).
pub fn find(tid: usize, name: u64) -> u64 {
    if name == 0 {
        return E_INVAL;
    }
    let table = &table(tid);
    (1..MAX_HANDLES).find(|&i| table[i].kind != Kind::Free && table[i].name == name).map_or(E_NOENT, |i| i as u64)
}

/// The handle in slot `h` of `tid`'s table, if there is one.
pub fn get(tid: usize, h: u64) -> Option<Handle> {
    if h == 0 || h >= MAX_HANDLES as u64 {
        return None;
    }
    let hd = table(tid)[h as usize];
    (hd.kind != Kind::Free).then_some(hd)
}

/// Empty slot `h` (a memory handle gives up its reference).
pub fn free(tid: usize, h: u64) {
    let slot = &mut table(tid)[h as usize];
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
pub fn mark_uncertain(tid: usize, h: u64, ep: u16) {
    let hd = &mut table(tid)[h as usize];
    if hd.kind == Kind::Client && hd.object == ep && endpoint(hd.object as usize).protocol.states.len() > 1 {
        hd.state = ST_UNCERTAIN;
    }
}

/// Move client handle `h` of `tid` (on endpoint `ep`) to state `st`. A thread
/// calls this once its message went: if another thread of its task closed
/// the handle meanwhile, whatever is in the slot now stays as it is.
pub fn set_state(tid: usize, h: u64, ep: u16, st: u8) {
    let hd = &mut table(tid)[h as usize];
    if hd.kind == Kind::Client && hd.object == ep {
        hd.state = st;
    }
}

/// Is the caller named by reply handle `hd` (held by `server`, or a thread
/// of its task) still waiting in the very call it was made for?
pub fn reply_live(server: usize, hd: &Handle) -> bool {
    let t = &task::k().tasks[hd.object as usize];
    t.state == State::WaitReply && t.target == task::owner(server) as u64 && t.call_seq == hd.badge
}

fn free_slots(tid: usize) -> usize {
    table(tid)[1..].iter().filter(|h| h.kind == Kind::Free).count()
}

/// Make sure `tid` has `n` free slots. If not, first drop reply handles whose
/// caller has stopped waiting (it timed out or died), so a server that never
/// answers some calls can't run out of slots.
pub fn reserve(tid: usize, n: usize) -> bool {
    if free_slots(tid) >= n {
        return true;
    }
    for i in 1..MAX_HANDLES {
        let h = table(tid)[i];
        if h.kind == Kind::Reply && !reply_live(tid, &h) {
            free(tid, i as u64);
        }
    }
    free_slots(tid) >= n
}

/// Put `hd` in a free slot of `tid`'s table (call `reserve` first).
pub fn put(tid: usize, hd: Handle) -> u64 {
    let table = &mut table(tid);
    let i = (1..MAX_HANDLES).find(|&i| table[i].kind == Kind::Free).expect("reserved slot");
    table[i] = hd;
    i as u64
}

pub fn alloc(tid: usize, hd: Handle) -> Option<u64> {
    reserve(tid, 1).then(|| put(tid, hd))
}

/// Check the handles message `msg` from `tid` passes: each nonzero slot must
/// hold a client, memory or task handle with `GRANT`. Done before anything
/// is delivered.
pub fn check_pass(tid: usize, msg: &Message) -> Result<(), u64> {
    for &h in msg.handles.iter().filter(|&&h| h != 0) {
        let hd = get(tid, h as u64).ok_or(E_BADHANDLE)?;
        if !matches!(hd.kind, Kind::Client | Kind::Memory | Kind::Task) {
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
        let hd = table(from)[*slot as usize];
        // Revoked while the sender waited (it was checked before): it
        // arrives revoked, holding nothing.
        let state = if hd.holds_memory() {
            crate::shm::hold(hd.object as usize);
            0
        } else if hd.revoked() {
            MEM_REVOKED as u8
        } else {
            hd.fresh_state()
        };
        *slot = put(to, Handle { state, name: 0, ..hd }) as u32;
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
    let new = Handle { kind: Kind::Client, rights: rights as u16, object: hd.object, badge, state: 0, via: 0, name: 0 };
    alloc(tid, new).unwrap_or(E_NOSPACE)
}

/// A copy of client, memory or task handle `h` with at most `rights`
/// (rights only shrink). A client copy keeps the badge and starts a fresh
/// protocol session; a task copy names the same task.
pub fn dup(tid: usize, h: u64, rights: u64) -> u64 {
    let Some(hd) = get(tid, h) else { return E_BADHANDLE };
    if !matches!(hd.kind, Kind::Client | Kind::Memory | Kind::Task) {
        return E_BADHANDLE;
    }
    if hd.revoked() {
        return E_DEAD;
    }
    let new = Handle { rights: hd.rights & rights as u16, state: hd.fresh_state(), name: 0, ..hd };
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
            put(tid, Handle { kind: Kind::Memory, rights, object: i as u16, badge: pages, state: 0, via: 0, name: 0 })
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
