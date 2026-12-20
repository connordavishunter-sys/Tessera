//! Scheduling: picking the next task, the one-shot timer and timeouts,
//! and delivering interrupts and kernel events to tasks.

use super::*;

/// Pick the next ready task and switch to it. The caller sets its own state
/// first (a still-`Running` caller is just preempted and stays runnable).
pub fn schedule() {
    reap();
    notify_klog(false);
    let kk = k();
    let cur = kk.current;
    let now = arch::now_ns();
    kk.tasks[cur].cpu_ns += now - kk.switched_at;
    kk.switched_at = now;
    if kk.tasks[cur].state == State::Running {
        kk.tasks[cur].state = State::Ready;
    }
    let mut next = 0; // idle if nothing else is ready
    let prefer = core::mem::take(&mut kk.prefer);
    if prefer != 0 && prefer != cur && kk.tasks[prefer].state == State::Ready {
        next = prefer;
    }
    for i in (1..=MAX_TASKS).take_while(|_| next == 0) {
        let t = (cur + i) % MAX_TASKS;
        if t != 0 && kk.tasks[t].state == State::Ready {
            next = t;
            break;
        }
    }
    kk.tasks[next].state = State::Running;
    if next != cur || now >= kk.slice_end {
        kk.slice_end = now + SLICE_NS;
    }
    if next == cur {
        return;
    }
    kk.ctx_switches += 1;
    arch::set_kernel_stack(kstack_top(next));
    arch::set_io_allowed(kk.tasks[next].driver);
    if kk.tasks[next].pml4 != kk.tasks[cur].pml4 {
        arch::write_cr3(kk.tasks[next].pml4);
    }
    kk.current = next;
    if kk.tasks[next].fresh {
        // It starts straight in user mode, not at the end of a trap (where
        // the timer is otherwise set), so set the timer for it here.
        kk.tasks[next].fresh = false;
        program_timer();
    }
    arch::fpu_switch(next);
    arch::tls_switch(next);
    let old = &mut kk.tasks[cur].ksp as *mut u64;
    let new = kk.tasks[next].ksp;
    unsafe { switch_context(old, new) };
}

/// The longest a task runs while another one is ready
/// (`KERNEL_TIMESLICE_MS` in kiln.kconfig).
pub(super) const SLICE_NS: u64 = abi::config::KERNEL_TIMESLICE_MS * 1_000_000;
pub(super) const NEVER: u64 = u64::MAX;

/// The one-shot timer went off: wake whoever's timeout or sleep is over,
/// and preempt the current task if its slice is used up.
pub fn timer_interrupt() {
    let kk = k();
    kk.timer_irqs += 1;
    kk.timer_at = NEVER;
    let now = arch::now_ns();
    expire_timeouts(now);
    if kk.current == 0 || now >= kk.slice_end || kk.prefer != 0 || core::mem::take(&mut kk.restart_due) {
        schedule();
    }
}

/// Make sure the one-shot timer goes off by the next moment the kernel must
/// act: the earliest timeout or sleep, and the end of the current slice if
/// another task is ready to take over. Called on the way out of every trap.
///
/// It only ever moves the alarm earlier. An alarm that is no longer needed
/// (the ready task got the CPU anyway, the timeout's call was answered) is
/// left to go off: it finds nothing due, and the timer then stays off until
/// something needs it, so the CPU sleeps in `hlt` until a device interrupt.
/// Cancelling it instead would cost a LAPIC write each time, and under
/// virtualization every LAPIC write is a VM exit: an IPC round trip would
/// arm and cancel the slice timer once each.
pub fn program_timer() {
    let kk = k();
    let mut at = kk.next_deadline;
    // The slice only matters if it ends before the alarm already set, so
    // the scan for a ready task is skipped on most traps.
    if kk.current != 0
        && kk.slice_end < at.min(kk.timer_at)
        && kk.tasks.iter().enumerate().any(|(i, t)| i != 0 && t.state == State::Ready)
    {
        at = kk.slice_end;
    }
    if at >= kk.timer_at {
        return; // it already goes off in time (`timer_at` is never later than the alarm)
    }
    kk.timer_at = at;
    arch::timer_arm(at.saturating_sub(arch::now_ns()));
}

/// Wake tasks whose IPC timeout or sleep has run out, and work out when
/// the next one ends.
pub(super) fn expire_timeouts(now: u64) {
    let kk = k();
    kk.next_deadline = cap::expire_timers(now);
    for t in kk.tasks.iter_mut().filter(|t| t.state == State::Zombie && t.restart && t.restart_at != 0) {
        if t.restart_at <= now {
            kk.restart_due = true;
        } else {
            kk.next_deadline = kk.next_deadline.min(t.restart_at);
        }
    }
    for t in kk.tasks.iter_mut() {
        let blocked = matches!(t.state, State::Sending | State::Receiving | State::WaitReply | State::Sleeping | State::Waiting | State::Futex);
        if t.deadline == 0 || !blocked {
            continue;
        }
        if t.deadline > now {
            kk.next_deadline = kk.next_deadline.min(t.deadline);
            continue;
        }
        match t.state {
            // The other side never sees it: a sender is simply no longer
            // blocked on it, and a late reply gets E_NOT_WAITING.
            State::Sending | State::Receiving | State::WaitReply | State::Waiting | State::Futex => t.status = E_TIMEOUT,
            State::Sleeping => t.status = 0,
            _ => continue,
        }
        t.state = State::Ready;
        t.deadline = 0;
    }
}

/// A hardware interrupt for a user driver: deliver it as a message on the
/// endpoint it is bound to, or leave it pending there until the owner next
/// receives on it (pending interrupts survive a driver restart).
pub fn deliver_irq(irq: u8) {
    deliver(irq, true);
}

/// Tell whoever took the serial port over (`klog_serial`) that the kernel's
/// log grew. The log is written from anywhere (the scheduler, a task's
/// death), so writing only marks it (`serial::take_grown`); the message goes
/// out here, from the end of a trap or the start of `schedule`, where
/// waking a task is safe. `may_schedule`: switch to the console now if the
/// idle task is running (not from inside `schedule` itself).
pub fn notify_klog(may_schedule: bool) {
    if crate::platform::serial::take_grown() {
        deliver(KLOG_IRQ as u8, may_schedule);
    }
}

pub(super) fn deliver(irq: u8, may_schedule: bool) {
    if let Some(ep) = k().irq_ep[irq as usize] {
        post(ep, irq, may_schedule);
    }
}

/// Kernel event `irq` (an interrupt, a notification, timer ticks) for
/// endpoint `ep`: a message to its owner if it is receiving there, or
/// pending until it next does. What the event carries (notification bits,
/// ticks) is already in the endpoint.
pub fn post(ep: u16, irq: u8, may_schedule: bool) {
    let kk = k();
    let e = cap::endpoint(ep as usize);
    if e.traced {
        let badge = IRQ_BADGE | irq as u64;
        trace::log(TraceEvent { kind: TR_IRQ, server: e.owner as u8, ep, badge, label: irq as u64, ..TraceEvent::EMPTY });
    }
    if let Some(r) = receiver(e.owner, ep) {
        let t = &mut kk.tasks[r];
        t.msg = cap::event_message(e, irq as u64);
        t.status = 0;
        t.recv_ret = 0;
        t.state = State::Ready;
        if irq as u64 == TIMER_IRQ {
            kk.prefer = r;
        }
        if kk.current == 0 && may_schedule {
            schedule(); // run the driver now (otherwise it waits for the slice to end)
        }
    } else {
        e.irq_pending |= 1 << irq;
    }
}
