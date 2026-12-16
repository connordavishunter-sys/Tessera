//! System calls and synchronous IPC.
//!
//! IPC is a rendezvous on endpoints, named through handles (see cap.rs):
//! `send` on a client handle blocks until the endpoint's owner takes the
//! message, `recv` on an owner handle blocks until a client sends. `call` =
//! send + wait for `reply`, as one operation, which is how clients talk to
//! servers; `recv` hands the server a reply handle for it. `reply` never
//! blocks. Messages are fixed-size (256 bytes) and copied by the kernel.
//!
//! send, recv and call take a timeout in milliseconds (`TIMEOUT_NEVER` to
//! wait forever, 0 to fail with `E_TIMEOUT` instead of blocking). For call it
//! covers the whole operation, including the wait for the reply.

use crate::arch;
use crate::cap::{self, Handle, Kind};
use crate::mm::{self, PAGE, PTE_DEVICE, PTE_U, PTE_W, PTE_WC};
use crate::task::{self, MAX_TASKS, State};
use crate::trace;
use crate::arch::TrapFrame;
use abi::*;
use core::mem::size_of;

const MSG_SIZE: u64 = size_of::<Message>() as u64;

pub fn dispatch(f: &mut TrapFrame) {
    task::k().syscalls += 1;
    let (a, b, c) = f.syscall_args();
    let (nr, cur) = (f.syscall_nr(), task::current());
    let ret = match nr {
        SYS_SEND => send(a, b, c, false),
        SYS_CALL => send(a, b, c, true),
        SYS_RECV => recv(a, b, c),
        SYS_REPLY => reply(a, b),
        SYS_YIELD => {
            task::schedule();
            0
        }
        SYS_EXIT => task::exit_current(a & 0xFF),
        SYS_IRQ_REGISTER => irq_register(a, b),
        SYS_TASK_INFO => task_info(a, b),
        SYS_SYSINFO => sysinfo(a),
        SYS_MAP_FRAMEBUFFER => map_framebuffer(a),
        SYS_SLEEP => sleep(a),
        SYS_HANDLE_MINT => cap::mint(task::me(), a, b, c),
        SYS_HANDLE_DUP => cap::dup(task::me(), a, b),
        SYS_HANDLE_CLOSE => handle_close(a),
        SYS_MEM_CREATE => cap::mem_create(task::me(), a),
        SYS_MEM_MAP => cap::mem_map(task::me(), a, b, c),
        SYS_MEM_UNMAP => crate::shm::unmap(task::me(), a),
        SYS_MEM_REVOKE => cap::mem_revoke(task::me(), a),
        SYS_HANDLE_INFO => handle_info(a, b),
        SYS_HANDLE_FIND => cap::find(task::me(), a),
        SYS_TRACE => trace_ctl(a, b),
        SYS_TRACE_READ => trace_read(a, b, c),
        SYS_POWER => power(a),
        SYS_KLOG_READ => klog_read(a, b, c),
        SYS_KLOG_SERIAL => klog_serial(a),
        SYS_NOTIFY => notify(a, b),
        SYS_TIMER => timer(a, b, c),
        SYS_PCI_INFO => pci_info(a, b),
        SYS_PCI_CLAIM => pci_call(|t| crate::pci::claim(t, a as usize)),
        SYS_PCI_CONFIG_READ => pci_call(|t| crate::pci::config_read(t, a as usize, b, c)),
        SYS_PCI_CONFIG_WRITE => pci_call(|t| crate::pci::config_write(t, a as usize, b, c)),
        SYS_PCI_MAP_BAR => pci_call(|t| crate::pci::map_bar(t, a as usize, b)),
        SYS_PCI_MSI => pci_call(|t| pci_msi(t, a as usize, b)),
        SYS_DMA_ALLOC => pci_call(|t| dma_alloc(t, a, b)),
        SYS_MEM_ALLOC => crate::firmware::mem_alloc(a),
        SYS_PHYS_MAP => crate::firmware::phys_map(a, b),
        SYS_PORT_IO => crate::firmware::port_io(a, b),
        SYS_PCI_ADDR_CONFIG => crate::firmware::pci_addr_config(a, b),
        SYS_IRQ_DONE => irq_done(a),
        SYS_EP_CREATE => cap::ep_create(task::me(), a),
        SYS_SPAWN => spawn(a),
        SYS_TASK_WAIT => task_wait(a, b),
        SYS_TASK_KILL => task_kill(a),
        SYS_TASK_ARGS => task_args(a, b),
        SYS_INITRD_READ => initrd_read(a, b, c),
        SYS_THREAD_CREATE => thread_create(a, b, c),
        SYS_THREAD_EXIT => task::exit_thread(a & 0xFF),
        _ => E_INVAL,
    };
    f.set_syscall_result(ret);
    // A verbose kernel log names every system call the kernel refused for
    // lack of a right, the protocol checks' included. (A server's own
    // refusals travel in its reply message, so they aren't counted.)
    if abi::config::KERNEL_LOG_VERBOSE && ret == E_PERM {
        let what = match nr {
            SYS_SEND => "send",
            SYS_CALL => "call",
            SYS_RECV => "recv",
            SYS_REPLY => "reply",
            _ => "syscall",
        };
        kprintln!("kiln: task {} '{}': {} {} (args {:#x}, {:#x}) refused: E_PERM", cur, task::name(cur), what, nr, a, b);
    }
}

fn cur_pml4() -> u64 {
    let k = task::k();
    k.tasks[k.current].pml4
}

/// Copy a `T` from user memory in the *current* address space. These two
/// functions are the main places the kernel touches user pages (SMAP); each
/// such access goes through `arch::user_addr`, where user mode finds the
/// task's memory (on x86_64 it is the address itself).
fn read_user<T: Copy>(ptr: u64) -> Option<T> {
    if !mm::user_range_ok(cur_pml4(), ptr, size_of::<T>() as u64, false) {
        return None;
    }
    let p = arch::user_addr(ptr) as *const T;
    Some(arch::user_access(|| unsafe { core::ptr::read_unaligned(p) }))
}

/// Copy `v` to user memory in the *current* address space.
fn write_user<T: Copy>(ptr: u64, v: T) -> bool {
    if !mm::user_range_ok(cur_pml4(), ptr, size_of::<T>() as u64, true) {
        return false;
    }
    let p = arch::user_addr(ptr) as *mut T;
    arch::user_access(|| unsafe { core::ptr::write_unaligned(p, v) });
    true
}

/// The time (ns since boot) at which a wait of `ms` milliseconds expires,
/// or 0 for never. The one-shot timer is set for it, so the wait ends as
/// soon after as the interrupt can be taken.
fn deadline(ms: u64) -> u64 {
    if ms == TIMEOUT_NEVER {
        return 0;
    }
    let d = arch::now_ns().saturating_add(ms.saturating_mul(1_000_000)).max(1);
    let k = task::k();
    k.next_deadline = k.next_deadline.min(d);
    d
}

fn valid_peer(tid: usize) -> bool {
    tid != 0 && tid < MAX_TASKS && !matches!(task::k().tasks[tid].state, State::Free | State::Zombie)
}

fn send(h: u64, uptr: u64, timeout: u64, is_call: bool) -> u64 {
    let k = task::k();
    let cur = k.current; // this thread; its task's handles
    let me = task::owner(cur);
    if is_call && timeout == 0 {
        return E_INVAL; // a call always waits for its reply
    }
    let Some(hd) = cap::get(cur, h) else { return E_BADHANDLE };
    if hd.kind != Kind::Client {
        return E_BADHANDLE;
    }
    if hd.rights as u64 & if is_call { R_CALL } else { R_SEND } == 0 {
        return E_PERM;
    }
    let ep = hd.object;
    if !cap::endpoint(ep as usize).alive {
        return E_DEAD; // its owner is gone for good
    }
    let dst = cap::endpoint(ep as usize).owner;
    if dst == me && k.tasks[me].threads == 0 {
        return E_INVAL; // only another thread of this task could receive it
    }
    // An owner that crashed and is being restarted still counts: the sender
    // blocks below and the new instance picks the message up.
    if !(valid_peer(dst) || task::restarting(dst)) {
        return E_DEAD;
    }
    if is_call && !mm::user_range_ok(cur_pml4(), uptr, MSG_SIZE, true) {
        return E_FAULT;
    }
    let Some(mut msg) = read_user::<Message>(uptr) else { return E_FAULT };
    if let Err(e) = cap::check_pass(cur, &msg) {
        return e;
    }
    // The protocol check: nothing it rejects ever reaches the server.
    let traced = trace::on(ep);
    let (next, replay) = match cap::check(&hd, msg.label, is_call) {
        Ok(r) => r,
        Err(e) => {
            if traced {
                trace::log(TraceEvent { result: e, ..client_event(TR_REJECT, cur, &hd, &msg, 0) });
            }
            return e;
        }
    };
    msg.badge = hd.badge;
    let call = if is_call { k.tasks[cur].call_seq + 1 } else { 0 };
    if traced {
        let kind = if is_call { TR_CALL } else { TR_SEND };
        trace::log(TraceEvent { after: next, ..client_event(kind, cur, &hd, &msg, call) });
    }
    k.tasks[cur].delivered = false;
    k.tasks[cur].blocked_ep = ep;

    let receiver = task::receiver(dst, ep);
    let receiving = receiver.is_some();
    if !receiving && timeout == 0 {
        return failed(traced, cur, h, &msg, call, E_TIMEOUT);
    }
    if is_call {
        let me = &mut k.tasks[cur];
        me.call_seq = call;
        me.replay_ok = replay;
        me.replays = 0;
        if replay && receiving {
            // Keep the call as sent, to deliver again if the server dies
            // (the queued path below keeps it anyway).
            me.msg = msg;
            me.is_call = true;
        }
    }
    if receiving {
        // The owner is already waiting: hand the message over directly, with
        // any passed handles and, for a call, a reply handle in its table.
        let r = receiver.unwrap();
        let reply = is_call.then(|| reply_handle(cur, ep));
        let ret = match cap::transfer(cur, r, &mut msg, reply) {
            Ok(r) => r,
            Err(e) => return failed(traced, cur, h, &msg, call, e),
        };
        if traced {
            trace::log(deliver_event(cur, r, ep, &msg, call, 0));
        }
        k.ipc_messages += 1;
        let d = &mut k.tasks[r];
        d.msg = msg;
        d.status = 0;
        d.recv_ret = ret;
        d.state = State::Ready;
        if !is_call {
            cap::set_state(cur, h, ep, next);
            return 0;
        }
        let me = &mut k.tasks[cur];
        me.state = State::WaitReply;
        me.target = dst as u64;
        me.delivered = true;
    } else {
        // Block until the owner receives on this endpoint.
        k.ipc_messages += 1;
        let me = &mut k.tasks[cur];
        me.msg = msg;
        me.state = State::Sending;
        me.target = dst as u64;
        me.is_call = is_call;
    }
    k.tasks[cur].status = 0;
    k.tasks[cur].deadline = deadline(timeout);
    task::schedule();

    // Woken: the message was taken (and, for call, replied to), the owner
    // died, or the timeout expired. Another thread of this task may have
    // closed slot `h` meanwhile (`set_state` checks).
    let me = &task::k().tasks[cur];
    if me.status != 0 {
        if me.delivered {
            cap::mark_uncertain(cur, h, ep); // the server has it, but no answer came
        }
        return failed(traced, cur, h, &msg, call, me.status);
    }
    if is_call {
        let reply = me.msg;
        // An error reply means the request didn't happen: the state stays.
        if !is_err(reply.label) {
            cap::set_state(cur, h, ep, next);
        }
        if !write_user(uptr, reply) {
            return E_FAULT;
        }
    } else {
        cap::set_state(cur, h, ep, next);
    }
    0
}

/// Receive on the endpoint behind owner handle `h`. Returns a reply handle
/// for a call, or 0 for a one-way send or an interrupt.
fn recv(h: u64, uptr: u64, timeout: u64) -> u64 {
    let k = task::k();
    let cur = k.current;
    let Some(hd) = cap::get(cur, h) else { return E_BADHANDLE };
    if hd.kind != Kind::Owner {
        return E_BADHANDLE;
    }
    if hd.rights as u64 & R_RECV == 0 {
        return E_PERM;
    }
    let ep = hd.object;
    if !mm::user_range_ok(cur_pml4(), uptr, MSG_SIZE, true) {
        return E_FAULT;
    }

    // 1. Interrupts pending on this endpoint.
    let e = cap::endpoint(ep as usize);
    if e.irq_pending != 0 {
        let irq = e.irq_pending.trailing_zeros() as u64;
        write_user(uptr, cap::event_message(e, irq));
        return 0;
    }

    // 2. A task already blocked sending to this endpoint (round-robin).
    for i in 1..MAX_TASKS {
        let s = (cur + i) % MAX_TASKS;
        if k.tasks[s].state != State::Sending || k.tasks[s].blocked_ep != ep || k.tasks[s].target != task::owner(cur) as u64 {
            continue;
        }
        let reply = k.tasks[s].is_call.then(|| reply_handle(s, ep));
        let mut m = k.tasks[s].msg;
        let ret = match cap::transfer(s, cur, &mut m, reply) {
            Ok(r) => r,
            Err(e) => {
                // No room here for what it passes: that message fails as a
                // whole, and we look for another.
                let t = &mut k.tasks[s];
                t.status = e;
                t.state = State::Ready;
                continue;
            }
        };
        let t = &mut k.tasks[s];
        if trace::on(ep) {
            trace::log(deliver_event(s, cur, ep, &m, if t.is_call { t.call_seq } else { 0 }, t.replays));
        }
        if t.is_call {
            t.state = State::WaitReply; // stays blocked until we reply
            t.delivered = true;
        } else {
            t.status = 0;
            t.state = State::Ready;
        }
        write_user(uptr, m);
        return ret;
    }

    if timeout == 0 {
        return E_TIMEOUT;
    }

    // 3. Block.
    let me = &mut k.tasks[cur];
    me.state = State::Receiving;
    me.blocked_ep = ep;
    me.target = task::NOBODY;
    me.status = 0;
    me.deadline = deadline(timeout);
    task::schedule();

    let me = &task::k().tasks[cur];
    if me.status != 0 {
        return me.status;
    }
    let m = me.msg;
    write_user(uptr, m);
    me.recv_ret
}

/// Answer the call behind reply handle `r`, which this uses up.
fn reply(r: u64, uptr: u64) -> u64 {
    let k = task::k();
    let cur = k.current;
    let Some(mut msg) = read_user::<Message>(uptr) else { return E_FAULT };
    let Some(hd) = cap::get(cur, r) else { return E_BADHANDLE };
    if hd.kind != Kind::Reply {
        return E_BADHANDLE;
    }
    // Errors up to the transfer leave the reply handle in place, so the
    // server can still answer (without the handles, say).
    if let Err(e) = cap::check_pass(cur, &msg) {
        return e;
    }
    if !cap::reply_live(cur, &hd) {
        cap::free(cur, r);
        if trace::on(hd.via) {
            trace::log(TraceEvent { result: E_NOT_WAITING, ..reply_event(TR_LATE, cur, &hd, &msg) });
        }
        return E_NOT_WAITING; // the caller timed out or died
    }
    if let Err(e) = cap::transfer(cur, hd.object as usize, &mut msg, None) {
        return e;
    }
    cap::free(cur, r);
    if trace::on(hd.via) {
        trace::log(reply_event(TR_REPLY, cur, &hd, &msg));
    }
    msg.badge = 0;
    k.ipc_messages += 1;
    let d = &mut k.tasks[hd.object as usize];
    d.msg = msg;
    d.status = 0;
    d.state = State::Ready;
    0
}

/// A reply handle for the call task `caller` is making now through
/// endpoint `ep`. Its state records how many times the call has been
/// replayed.
fn reply_handle(caller: usize, ep: u16) -> Handle {
    let t = &task::k().tasks[caller];
    Handle { kind: Kind::Reply, rights: 0, object: caller as u16, badge: t.call_seq, state: t.replays, via: ep, name: 0 }
}

// Trace events (built only when the endpoint is traced).

/// Message `msg`, number `call` (0 for a send), that `client` sends through
/// client handle `hd`.
fn client_event(kind: u8, client: usize, hd: &Handle, msg: &Message, call: u64) -> TraceEvent {
    TraceEvent {
        kind,
        before: hd.state,
        after: hd.state,
        client: client as u8,
        server: cap::endpoint(hd.object as usize).owner as u8,
        ep: hd.object,
        call,
        badge: hd.badge,
        label: msg.label,
        arg0: msg.args[0],
        ..TraceEvent::EMPTY
    }
}

/// `server` received `msg` from `client`.
fn deliver_event(client: usize, server: usize, ep: u16, msg: &Message, call: u64, replays: u8) -> TraceEvent {
    TraceEvent {
        kind: TR_DELIVER,
        replays,
        client: client as u8,
        server: server as u8,
        ep,
        call,
        badge: msg.badge,
        label: msg.label,
        arg0: msg.args[0],
        ..TraceEvent::EMPTY
    }
}

/// `server` answers with `msg` the call behind reply handle `hd`.
fn reply_event(kind: u8, server: usize, hd: &Handle, msg: &Message) -> TraceEvent {
    TraceEvent {
        kind,
        replays: hd.state,
        client: hd.object as u8,
        server: server as u8,
        ep: hd.via,
        call: hd.badge,
        label: msg.label,
        arg0: msg.args[0],
        ..TraceEvent::EMPTY
    }
}

/// The message `client` sent through handle `h` failed with `e`: trace it
/// (with the handle's state now) and return `e`.
fn failed(traced: bool, client: usize, h: u64, msg: &Message, call: u64, e: u64) -> u64 {
    if traced && let Some(hd) = cap::get(client, h) {
        trace::log(TraceEvent { result: e, ..client_event(TR_FAIL, client, &hd, msg, call) });
    }
    e
}

/// The endpoint behind handle `h`, if the handle may trace it.
fn trace_ep(h: u64) -> Result<u16, u64> {
    let hd = cap::get(task::me(), h).ok_or(E_BADHANDLE)?;
    if !matches!(hd.kind, Kind::Owner | Kind::Client) {
        return Err(E_BADHANDLE);
    }
    if hd.rights as u64 & R_TRACE == 0 {
        return Err(E_PERM);
    }
    Ok(hd.object)
}

/// Turn tracing of the endpoint behind `h` on (`on` != 0) or off. Returns
/// whether it was on.
fn trace_ctl(h: u64, on: u64) -> u64 {
    match trace_ep(h) {
        Ok(ep) => {
            let e = cap::endpoint(ep as usize);
            let was = e.traced;
            e.traced = on != 0;
            was as u64
        }
        Err(e) => e,
    }
}

/// Copy the endpoint's trace events from sequence number `cursor` on into
/// the `TraceRead` at `uptr`.
fn trace_read(h: u64, uptr: u64, cursor: u64) -> u64 {
    match trace_ep(h) {
        Ok(ep) => {
            if write_user(uptr, trace::read(ep, cursor)) { 0 } else { E_FAULT }
        }
        Err(e) => e,
    }
}

fn power(op: u64) -> u64 {
    if !task::k().tasks[task::me()].driver {
        return E_PERM;
    }
    match op {
        POWER_RESET => arch::power::reset(),
        POWER_OFF => arch::power::power_off(),
        _ => E_INVAL,
    }
}

/// Anyone may list the PCI devices.
fn pci_info(index: u64, uptr: u64) -> u64 {
    match crate::pci::info(index as usize) {
        Some(i) => {
            if write_user(uptr, i) { 0 } else { E_FAULT }
        }
        None => E_INVAL,
    }
}

/// The rest of the PCI calls are for PCI tasks only.
fn pci_call(f: impl FnOnce(usize) -> u64) -> u64 {
    let cur = task::me();
    if !task::k().tasks[cur].pci {
        return E_PERM;
    }
    f(cur)
}

fn pci_msi(cur: usize, index: usize, h: u64) -> u64 {
    let Some(hd) = cap::get(cur, h) else { return E_BADHANDLE };
    if hd.kind != Kind::Owner {
        return E_BADHANDLE;
    }
    if hd.rights as u64 & R_RECV == 0 {
        return E_PERM;
    }
    crate::pci::msi(cur, index, hd.object)
}

fn dma_alloc(cur: usize, pages: u64, uptr: u64) -> u64 {
    // Check the destination first, so a bad pointer doesn't leak pages.
    if !mm::user_range_ok(cur_pml4(), uptr, size_of::<hw::pci::DmaBuf>() as u64, true) {
        return E_FAULT;
    }
    match crate::pci::dma_alloc(cur, pages) {
        Ok(b) => {
            if write_user(uptr, b) { 0 } else { E_FAULT }
        }
        Err(e) => e,
    }
}

/// Copy the kernel log into user memory, a page-sized chunk at a time.
/// Hand the serial port over from the kernel's log (see `SYS_KLOG_SERIAL`).
fn klog_serial(h: u64) -> u64 {
    let k = task::k();
    let cur = task::me();
    if !k.tasks[cur].driver {
        return E_PERM;
    }
    if !crate::serial::present() {
        return E_INVAL; // no UART: nothing to hand over
    }
    let Some(hd) = cap::get(cur, h) else { return E_BADHANDLE };
    if hd.kind != Kind::Owner {
        return E_BADHANDLE;
    }
    if hd.rights as u64 & R_RECV == 0 {
        return E_PERM;
    }
    k.irq_ep[KLOG_IRQ as usize] = Some(hd.object);
    crate::serial::log_end()
}

/// Post notification bits on the endpoint behind client handle `h`.
fn notify(h: u64, bits: u64) -> u64 {
    let cur = task::me();
    let Some(hd) = cap::get(cur, h) else { return E_BADHANDLE };
    if hd.kind != Kind::Client {
        return E_BADHANDLE;
    }
    if hd.rights as u64 & R_SEND == 0 {
        return E_PERM;
    }
    if bits == 0 {
        return E_INVAL;
    }
    let e = cap::endpoint(hd.object as usize);
    if !e.alive {
        return E_DEAD;
    }
    e.notify |= bits;
    task::k().ipc_messages += 1;
    task::post(hd.object, NOTIFY_IRQ as u8, false);
    0
}

/// Arm (or disarm) the timer of the endpoint behind owner handle `h`.
fn timer(h: u64, first_us: u64, period_us: u64) -> u64 {
    let cur = task::me();
    let Some(hd) = cap::get(cur, h) else { return E_BADHANDLE };
    if hd.kind != Kind::Owner {
        return E_BADHANDLE;
    }
    if hd.rights as u64 & R_RECV == 0 {
        return E_PERM;
    }
    let e = cap::endpoint(hd.object as usize);
    e.ticks = 0;
    e.irq_pending &= !(1 << TIMER_IRQ);
    if first_us == TIMEOUT_NEVER {
        e.timer_at = 0;
        return 0;
    }
    // At least 100 us apart: a shorter period would keep the CPU in the
    // timer interrupt.
    if period_us != 0 && period_us < 100 {
        return E_INVAL;
    }
    let at = arch::now_ns().saturating_add(first_us.saturating_mul(1000)).max(1);
    e.timer_at = at;
    e.timer_period = period_us * 1000;
    let k = task::k();
    k.next_deadline = k.next_deadline.min(at);
    0
}

fn klog_read(cursor: u64, uptr: u64, len: u64) -> u64 {
    if !task::k().tasks[task::me()].driver {
        return E_PERM;
    }
    let mut chunk = [0u8; 512];
    let mut done = 0u64;
    let start = crate::serial::log_start(cursor);
    while done < len {
        let want = (len - done).min(chunk.len() as u64) as usize;
        let n = crate::serial::log_read(start + done, &mut chunk[..want]);
        if n == 0 {
            break;
        }
        if !mm::user_range_ok(cur_pml4(), uptr + done, n as u64, true) {
            return E_FAULT;
        }
        let dst = arch::user_addr(uptr + done) as *mut u8;
        arch::user_access(|| unsafe { core::ptr::copy_nonoverlapping(chunk.as_ptr(), dst, n) });
        done += n as u64;
        if n < want {
            break;
        }
    }
    done
}

fn handle_close(h: u64) -> u64 {
    let cur = task::me();
    if cap::get(cur, h).is_none() {
        return E_BADHANDLE;
    }
    cap::free(cur, h);
    0
}

fn handle_info(h: u64, uptr: u64) -> u64 {
    let Some(hd) = cap::get(task::me(), h) else { return E_BADHANDLE };
    let kind = match hd.kind {
        Kind::Free => HANDLE_FREE,
        Kind::Owner => HANDLE_OWNER,
        Kind::Client => HANDLE_CLIENT,
        Kind::Reply => HANDLE_REPLY,
        Kind::Task => HANDLE_TASK,
        Kind::Memory => HANDLE_MEMORY,
    };
    let mut protocol = [0u8; 16];
    if matches!(hd.kind, Kind::Owner | Kind::Client) {
        let name = cap::endpoint(hd.object as usize).protocol.name.as_bytes();
        let n = name.len().min(15);
        protocol[..n].copy_from_slice(&name[..n]);
    }
    let info = HandleInfo {
        kind,
        rights: hd.rights as u64,
        badge: hd.badge,
        object: hd.object as u64,
        protocol,
        state: hd.state as u64,
        name: hd.name,
        epoch: if matches!(hd.kind, Kind::Owner | Kind::Client) {
            cap::endpoint(hd.object as usize).epoch as u64
        } else {
            0
        },
        replays: if hd.kind == Kind::Reply { hd.state as u64 } else { 0 },
        dead: match hd.kind {
            Kind::Owner | Kind::Client => !cap::endpoint(hd.object as usize).alive as u64,
            Kind::Task => (hd.state == cap::TASK_ENDED) as u64,
            Kind::Reply => !cap::reply_live(task::me(), &hd) as u64,
            _ => 0,
        },
        exit: if hd.kind == Kind::Task && hd.state == cap::TASK_ENDED { hd.via as u64 } else { 0 },
    };
    if write_user(uptr, info) { 0 } else { E_FAULT }
}

/// Block for at least `ms` milliseconds; 0 just yields, and
/// `TIMEOUT_NEVER` sleeps for good (until the task is killed).
fn sleep(ms: u64) -> u64 {
    if ms != 0 {
        let k = task::k();
        let me = &mut k.tasks[k.current];
        me.state = State::Sleeping;
        me.deadline = deadline(ms); // 0 for never: no timeout wakes it
    }
    task::schedule();
    0
}

/// Bind IRQ `irq` to the endpoint behind owner handle `h`: it then arrives
/// there as a message with badge `IRQ_BADGE | irq`. Drivers only, and the
/// ACPI task for the SCI (level triggered: see `irq_done`).
fn irq_register(irq: u64, h: u64) -> u64 {
    let k = task::k();
    let cur = task::me();
    let sci = crate::acpi::fadt().map(|f| f.sci_irq as u64);
    let is_sci = k.tasks[cur].acpi && sci == Some(irq);
    if !k.tasks[cur].driver && !is_sci {
        return E_PERM;
    }
    if irq == 0 || irq == 2 || irq >= 16 {
        return E_INVAL;
    }
    let Some(hd) = cap::get(cur, h) else { return E_BADHANDLE };
    if hd.kind != Kind::Owner {
        return E_BADHANDLE;
    }
    if hd.rights as u64 & R_RECV == 0 {
        return E_PERM;
    }
    let routed = if is_sci { crate::arch::sci_enable(irq as u8) } else { crate::arch::irq_enable(irq as u8) };
    if !routed {
        return E_INVAL; // not routable (or level triggered, other than the SCI)
    }
    k.irq_ep[irq as usize] = Some(hd.object);
    0
}

/// The task that owns IRQ `irq`'s endpoint has dealt with it: unmask the
/// line if it is level triggered (the kernel masked it when it fired).
fn irq_done(irq: u64) -> u64 {
    let k = task::k();
    if irq >= 16 {
        return E_INVAL;
    }
    match k.irq_ep[irq as usize] {
        Some(ep) if cap::endpoint(ep as usize).owner == task::me() => {
            if crate::arch::irq_is_level(irq as u8) {
                crate::arch::irq_unmask(irq as u8);
            }
            0
        }
        _ => E_PERM,
    }
}

fn task_info(tid: u64, uptr: u64) -> u64 {
    let tid = if tid == TASK_SELF { task::k().current as u64 } else { tid };
    if tid as usize >= MAX_TASKS {
        return E_INVAL;
    }
    let th = &task::k().tasks[tid as usize];
    let t = &task::k().tasks[th.leader]; // its task
    let info = TaskInfo {
        state: match th.state {
            State::Free => TASK_FREE,
            State::Ready => TASK_READY,
            State::Running => TASK_RUNNING,
            State::Sending => TASK_SENDING,
            State::Receiving => TASK_RECEIVING,
            State::WaitReply => TASK_WAIT_REPLY,
            State::Zombie => TASK_ZOMBIE,
            State::Sleeping => TASK_SLEEPING,
            State::Waiting => TASK_WAITING,
        },
        name: th.name,
        cpu_ns: th.cpu_ns,
        restarts: t.restarts,
        user_pages: th.user_pages,
        base: t.base,
        privileges: t.driver as u64 * PRIV_DRIVER
            | t.pci as u64 * PRIV_PCI
            | t.acpi as u64 * PRIV_ACPI
            | t.may_spawn as u64 * PRIV_SPAWN,
        mem_pages: t.mem_used(),
        mem_limit: t.mem_limit,
        leader: th.leader as u64,
        thread: th.thread as u64,
    };
    if write_user(uptr, info) { 0 } else { E_FAULT }
}

fn sysinfo(uptr: u64) -> u64 {
    let k = task::k();
    let (free, total) = mm::frame_stats();
    let (mem_objects, mem_pages) = crate::shm::stats();
    let info = SysInfo {
        uptime_ns: arch::now_ns(),
        timer_irqs: k.timer_irqs,
        tsc_hz: arch::tsc_hz(),
        free_frames: free,
        total_frames: total,
        ctx_switches: k.ctx_switches,
        ipc_messages: k.ipc_messages,
        syscalls: k.syscalls,
        max_tasks: MAX_TASKS as u64,
        table_frames: k.tasks[1..].iter().filter(|t| t.pml4 != 0 && t.thread == 0).map(|t| mm::table_frames(t.pml4)).sum(),
        dma_used: crate::pci::dma_used() as u64,
        dma_pages: if mm::dma_pool() != 0 { mm::DMA_POOL_PAGES as u64 } else { 0 },
        rsdp: crate::acpi::rsdp(),
        sci_irqs: k.sci_irqs,
        spawned: k.spawned,
        mem_objects,
        mem_pages,
        rtc_secs: arch::wall().0,
        rtc_ns: arch::wall().1,
    };
    if write_user(uptr, info) { 0 } else { E_FAULT }
}

/// Map the GOP framebuffer into the calling driver's address space.
fn map_framebuffer(uptr: u64) -> u64 {
    let k = task::k();
    let cur = task::me();
    if !k.tasks[cur].driver {
        return E_PERM;
    }
    let Some(fb) = k.fb else { return E_INVAL };
    let pml4 = k.tasks[cur].pml4;
    // The framebuffer may start part-way into a page and may be anywhere in
    // physical memory (a GPU's BAR is often far above 4 GiB): it is mapped
    // page by page, write-combining, never through the direct map.
    let offset = fb.phys % PAGE;
    let base = fb.phys - offset;
    let pages = (offset + fb.size).div_ceil(PAGE);
    if pages > mm::FB_MAX_PAGES {
        return E_INVAL;
    }
    for i in 0..pages {
        let va = mm::FB_VADDR + i * PAGE;
        if mm::lookup(pml4, va).is_none()
            && !mm::map(pml4, va, base + i * PAGE, PTE_U | PTE_W | PTE_WC | PTE_DEVICE | mm::nx())
        {
            return E_INVAL;
        }
    }
    // The screen is the console's now; the kernel log goes back on it only
    // if the kernel panics.
    crate::fbcon::release();
    let m = FbMapping {
        vaddr: mm::FB_VADDR + offset,
        width: fb.width as u64,
        height: fb.height as u64,
        stride: fb.stride as u64,
        format: fb.format as u64,
    };
    if write_user(uptr, m) { 0 } else { E_FAULT }
}

// ---------------------------------------------------------------------------
// Spawning and waiting for tasks
// ---------------------------------------------------------------------------

/// Start a task from a KX image in the caller's memory (see `SpawnArgs`).
/// Everything is checked before anything is loaded, so a refused spawn
/// changes nothing.
fn spawn(uptr: u64) -> u64 {
    let cur = task::me();
    if !task::k().tasks[cur].may_spawn {
        return E_PERM;
    }
    let Some(a) = read_user::<SpawnArgs>(uptr) else { return E_FAULT };
    if a.image_len == 0 || a.image_len > SPAWN_MAX_IMAGE || a.args_len > ARGS_MAX as u64 {
        return E_INVAL;
    }
    if !mm::user_range_ok(cur_pml4(), a.image, a.image_len, false) {
        return E_FAULT;
    }
    let restart = a.flags & SPAWN_RESTART != 0;
    for (i, &h) in a.handles.iter().enumerate().filter(|(_, h)| **h != 0) {
        let Some(hd) = cap::get(cur, h as u64) else { return E_BADHANDLE };
        match hd.kind {
            Kind::Client if hd.rights as u64 & R_GRANT == 0 => return E_PERM,
            Kind::Client => {}
            Kind::Memory if hd.rights as u64 & R_GRANT == 0 => return E_PERM,
            Kind::Memory if hd.revoked() => return E_DEAD,
            // The kernel would have to keep the object for the restarts.
            Kind::Memory if restart => return E_INVAL,
            Kind::Memory => {}
            // A copy kept for the restarts wouldn't learn when its task ends.
            Kind::Task if hd.rights as u64 & R_GRANT == 0 => return E_PERM,
            Kind::Task if restart => return E_INVAL,
            Kind::Task => {}
            // Only a run-time endpoint changes hands: a boot endpoint's owner
            // gets it back from the manifest when it restarts, and a kept
            // one's from what it was spawned with.
            Kind::Owner if (hd.object as usize) < cap::BOOT_EPS || cap::endpoint(hd.object as usize).kept => {
                return E_PERM;
            }
            // Moved, so it can't go twice.
            Kind::Owner if a.handles[..i].contains(&h) => return E_INVAL,
            Kind::Owner => {}
            _ => return E_BADHANDLE,
        }
    }
    if !cap::reserve(cur, 1) {
        return E_NOSPACE; // no room for the task handle
    }
    let img = unsafe { core::slice::from_raw_parts(arch::user_addr(a.image) as *const u8, a.image_len as usize) };
    match task::spawn_task(cur, &a, img) {
        Ok(tid) => {
            let serial = task::k().tasks[tid].handle_serial;
            cap::put(cur, Handle::task(tid, serial, R_TASK_WAIT | R_TASK_KILL | R_GRANT))
        }
        Err(e) => e,
    }
}

/// The task handle in slot `h` of the current task, if it has `right`.
fn task_handle(h: u64, right: u64) -> Result<Handle, u64> {
    match cap::get(task::me(), h) {
        Some(hd) if hd.kind == Kind::Task && hd.rights as u64 & right == 0 => Err(E_PERM),
        Some(hd) if hd.kind == Kind::Task => Ok(hd),
        _ => Err(E_BADHANDLE),
    }
}

/// Wait up to `ms` milliseconds for the task behind task handle `h` to end;
/// returns its exit status.
fn task_wait(h: u64, ms: u64) -> u64 {
    let hd = match task_handle(h, R_TASK_WAIT) {
        Ok(hd) => hd,
        Err(e) => return e,
    };
    if hd.state == cap::TASK_ENDED {
        return hd.via as u64;
    }
    if ms == 0 {
        return E_TIMEOUT;
    }
    let k = task::k();
    let cur = k.current;
    let me = &mut k.tasks[cur];
    me.state = State::Waiting;
    me.target = hd.object as u64;
    me.wait_serial = hd.badge;
    me.status = 0;
    me.deadline = deadline(ms);
    task::schedule();
    task::k().tasks[cur].status
}

/// End the task behind task handle `h` (it may be the caller itself).
fn task_kill(h: u64) -> u64 {
    let hd = match task_handle(h, R_TASK_KILL) {
        Ok(hd) => hd,
        Err(e) => return e,
    };
    if hd.state == cap::TASK_ENDED {
        return 0; // already over
    }
    let tid = hd.object as usize;
    if tid == task::current() {
        task::k().tasks[task::me()].restart = false; // killed, not crashed
        if task::k().tasks[tid].thread != 0 {
            task::exit_thread(EXIT_KILLED);
        }
        task::exit_current(EXIT_KILLED);
    }
    task::kill(tid);
    if task::k().tasks[task::current()].state == State::Zombie {
        task::schedule(); // a thread killed its own task
        unreachable!("zombie thread was rescheduled");
    }
    0
}

/// Start a thread in the calling task (see `SYS_THREAD_CREATE`): returns a
/// task handle naming it.
fn thread_create(entry: u64, arg: u64, pages: u64) -> u64 {
    let me = task::me();
    if !cap::reserve(me, 1) {
        return E_NOSPACE; // no room for its handle
    }
    match task::thread_create(entry, arg, pages) {
        Ok(tid) => {
            let serial = task::k().tasks[tid].handle_serial;
            cap::put(me, Handle::task(tid, serial, R_TASK_WAIT | R_TASK_KILL))
        }
        Err(e) => e,
    }
}

/// Copy the current task's argument string to `buf` (at most `len` bytes);
/// returns its length.
fn task_args(buf: u64, len: u64) -> u64 {
    let t = &task::k().tasks[task::me()];
    let n = (t.args_len as u64).min(len) as usize;
    if n > 0 {
        if !mm::user_range_ok(cur_pml4(), buf, n as u64, true) {
            return E_FAULT;
        }
        let (src, dst) = (t.args.as_ptr(), arch::user_addr(buf) as *mut u8);
        arch::user_access(|| unsafe { core::ptr::copy_nonoverlapping(src, dst, n) });
    }
    t.args_len as u64
}

/// Copy up to `len` bytes of the initial ramdisk from `offset` to `buf`.
fn initrd_read(offset: u64, buf: u64, len: u64) -> u64 {
    let img = task::k().initrd;
    let start = offset.min(img.len() as u64) as usize;
    let n = (img.len() - start).min(len as usize);
    if n == 0 {
        return 0;
    }
    if !mm::user_range_ok(cur_pml4(), buf, n as u64, true) {
        return E_FAULT;
    }
    let (src, dst) = (img[start..].as_ptr(), arch::user_addr(buf) as *mut u8);
    arch::user_access(|| unsafe { core::ptr::copy_nonoverlapping(src, dst, n) });
    n as u64
}
