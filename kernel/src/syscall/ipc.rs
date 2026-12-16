//! IPC: send, call, recv and reply, their trace events, and the
//! endpoint's notification bits and timer.

use super::*;

pub(super) fn valid_peer(tid: usize) -> bool {
    tid != 0 && tid < MAX_TASKS && !matches!(task::k().tasks[tid].state, State::Free | State::Zombie)
}

pub(super) fn send(h: u64, uptr: u64, timeout: u64, is_call: bool) -> u64 {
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
pub(super) fn recv(h: u64, uptr: u64, timeout: u64) -> u64 {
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
pub(super) fn reply(r: u64, uptr: u64) -> u64 {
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
pub(super) fn reply_handle(caller: usize, ep: u16) -> Handle {
    let t = &task::k().tasks[caller];
    Handle { kind: Kind::Reply, rights: 0, object: caller as u16, badge: t.call_seq, state: t.replays, via: ep, name: 0 }
}

// Trace events (built only when the endpoint is traced).

/// Message `msg`, number `call` (0 for a send), that `client` sends through
/// client handle `hd`.
pub(super) fn client_event(kind: u8, client: usize, hd: &Handle, msg: &Message, call: u64) -> TraceEvent {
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
pub(super) fn deliver_event(client: usize, server: usize, ep: u16, msg: &Message, call: u64, replays: u8) -> TraceEvent {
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
pub(super) fn reply_event(kind: u8, server: usize, hd: &Handle, msg: &Message) -> TraceEvent {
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
pub(super) fn failed(traced: bool, client: usize, h: u64, msg: &Message, call: u64, e: u64) -> u64 {
    if traced && let Some(hd) = cap::get(client, h) {
        trace::log(TraceEvent { result: e, ..client_event(TR_FAIL, client, &hd, msg, call) });
    }
    e
}

/// The endpoint behind handle `h`, if the handle may trace it.
pub(super) fn trace_ep(h: u64) -> Result<u16, u64> {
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
pub(super) fn trace_ctl(h: u64, on: u64) -> u64 {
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
pub(super) fn trace_read(h: u64, uptr: u64, cursor: u64) -> u64 {
    match trace_ep(h) {
        Ok(ep) => {
            if write_user(uptr, trace::read(ep, cursor)) { 0 } else { E_FAULT }
        }
        Err(e) => e,
    }
}

/// Post notification bits on the endpoint behind client handle `h`.
pub(super) fn notify(h: u64, bits: u64) -> u64 {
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
pub(super) fn timer(h: u64, first_us: u64, period_us: u64) -> u64 {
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
