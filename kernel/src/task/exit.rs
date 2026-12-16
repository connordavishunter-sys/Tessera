//! Task and thread death: zombies, reaping, restarts and their backoff,
//! and failing or replaying what waited on the dead.

use super::*;

/// End the current task with exit status `status`. Never returns: the
/// task's resources are released later (by `reap`, running on another
/// task's stack).
pub fn exit_current(status: u64) -> ! {
    died(me(), status);
    schedule();
    unreachable!("zombie task was rescheduled");
}

/// End the current thread alone (from a task's first thread: the task).
pub fn exit_thread(status: u64) -> ! {
    let cur = current();
    if k().tasks[cur].thread == 0 {
        exit_current(status);
    }
    thread_died(cur, status);
    schedule();
    unreachable!("zombie thread was rescheduled");
}

/// End task `tid` with `EXIT_KILLED`, or only thread `tid` if it is one
/// that `thread_create` made. Its threads are parked inside `schedule`
/// (only the current thread runs), so they hold nothing: their kernel
/// stacks are just abandoned. If the current thread is one of them, the
/// caller must `schedule` away. A killed task is not restarted.
pub fn kill(tid: usize) {
    if k().tasks[tid].thread != 0 {
        thread_died(tid, abi::EXIT_KILLED);
        return;
    }
    k().tasks[tid].restart = false;
    died(tid, abi::EXIT_KILLED);
}

/// Thread `tid` (one `thread_create` made) ended with `status`: it becomes a
/// zombie, for `reap`, and its task handles, and whoever waits on one,
/// learn how it ended. Nothing else waits on a thread: IPC waits on its
/// task (a call it received may be answered by any of the task's threads).
pub(super) fn thread_died(tid: usize, status: u64) {
    let t = &mut k().tasks[tid];
    t.state = State::Zombie;
    t.exit_code = status;
    ended(tid);
}

/// Task `tid`'s threads (other than its first) end with `status`.
pub(super) fn threads_died(tid: usize, status: u64) {
    if k().tasks[tid].threads == 0 {
        return;
    }
    for i in FIRST_SPAWNED..MAX_TASKS {
        let t = &k().tasks[i];
        if i != tid && t.leader == tid && t.thread != 0 && !matches!(t.state, State::Free | State::Zombie) {
            thread_died(i, status);
        }
    }
}

/// Slot `tid` won't run again: its task handles record how it ended, and
/// whoever waits on one wakes up with it.
pub(super) fn ended(tid: usize) {
    let kk = k();
    let (serial, status) = (kk.tasks[tid].handle_serial, kk.tasks[tid].exit_code);
    cap::task_ended(tid, serial, status);
    for w in kk.tasks.iter_mut() {
        if w.state == State::Waiting && w.target == tid as u64 && w.wait_serial == serial {
            w.status = status;
            w.state = State::Ready;
        }
    }
}

/// Task `tid` ended with `status`: it becomes a zombie, for `reap`. Callers
/// whose message the dead instance took get E_DEAD, or are replayed if it
/// will be restarted; senders it never got to keep waiting for the new
/// instance (as do tasks that send to it from now on; see `send`). If it
/// won't be, they get E_DEAD too, and so does anyone who sends to one of
/// its endpoints from now on; its task handles record the status, and
/// whoever waits for it wakes up with it. A restartable spawned task that
/// exits with 0 is done: it is not restarted.
pub(super) fn died(tid: usize, status: u64) {
    threads_died(tid, status); // not restarted: a new instance starts with one
    let t = &mut k().tasks[tid];
    t.state = State::Zombie;
    t.exit_code = status;
    if t.own_image && status == 0 {
        t.restart = false;
    }
    if t.restart {
        back_off(tid);
        wake_blocked_on(tid, false);
        cap::owner_gone(tid, false); // its other run-time endpoints don't come back
        return;
    }
    gone_for_good(tid);
}

/// Restart backoff (kiln.kconfig): the first delay, the longest, and how
/// long an instance must run for its death not to count as a crash loop.
pub(super) const BACKOFF_FIRST_MS: u64 = abi::config::RESTART_BACKOFF_MS;
pub(super) const BACKOFF_MAX_MS: u64 = abi::config::RESTART_BACKOFF_MAX_MS;
pub(super) const STABLE_NS: u64 = abi::config::RESTART_STABLE_MS * 1_000_000;

/// Task `tid` died and will be restarted: when. An instance that ran for
/// `RESTART_STABLE_MS` is restarted at once; one that died sooner waits
/// `RESTART_BACKOFF_MS`, then twice as long each time, up to
/// `RESTART_BACKOFF_MAX_MS`. Senders and replayed calls wait meanwhile, as
/// they do for any restart.
pub(super) fn back_off(tid: usize) {
    let kk = k();
    let now = arch::now_ns();
    let t = &mut kk.tasks[tid];
    t.backoff_ms = if now.saturating_sub(t.started_ns) >= STABLE_NS || BACKOFF_FIRST_MS == 0 {
        0
    } else if t.backoff_ms == 0 {
        BACKOFF_FIRST_MS
    } else {
        (t.backoff_ms * 2).min(BACKOFF_MAX_MS)
    };
    if t.backoff_ms == 0 {
        t.restart_at = 0;
        return;
    }
    t.restart_at = now + t.backoff_ms * 1_000_000;
    kk.next_deadline = kk.next_deadline.min(t.restart_at);
    kprintln!("kiln: task {} '{}' died within {} ms of starting; restarting it in {} ms", tid, name(tid), STABLE_NS / 1_000_000, t.backoff_ms);
}

/// Task `tid` (a zombie) won't run again: fail what waits on it, and let
/// its task handles, and whoever waits on one, know how it ended.
pub(super) fn gone_for_good(tid: usize) {
    wake_blocked_on(tid, true);
    release_irqs(tid);
    cap::owner_gone(tid, true);
    ended(tid);
}

/// Clean up zombies (never the current task, whose stack we are on).
pub(super) fn reap() {
    let kk = k();
    for tid in 1..MAX_TASKS {
        // Not the current thread's task either: its address space is the
        // current one (a thread that ended its task is still on it).
        if tid == kk.current || tid == owner(kk.current) || kk.tasks[tid].state != State::Zombie {
            continue;
        }
        if kk.tasks[tid].thread != 0 {
            reap_thread(tid);
            continue;
        }
        // Its devices first: once they can't write to memory any more, its
        // DMA pages can go back to the pool. (Done already if it is waiting
        // out a restart backoff.)
        if kk.tasks[tid].pml4 != 0 {
            crate::platform::pci::release(tid);
            crate::platform::pci::dma_release(tid);
            crate::shm::task_gone(tid);
            mm::free_address_space(kk.tasks[tid].pml4);
            kk.tasks[tid].pml4 = 0;
            cap::clear(tid); // reinstalled on restart
        }
        if kk.tasks[tid].restart && kk.tasks[tid].restart_at > arch::now_ns() {
            continue; // a crash loop: not yet (`expire_timeouts` says when)
        }
        if kk.tasks[tid].restart {
            kk.tasks[tid].restart_at = 0;
            kk.tasks[tid].restarts += 1;
            if load_user(tid) {
                cap::owner_restarted(tid);
                kprintln!("kiln: restarted task {} '{}' at {:#x}", tid, name(tid), kk.tasks[tid].base);
                continue;
            }
            kprintln!("kiln: could not restart task {} '{}'", tid, name(tid));
            // Senders that were waiting for the restart won't get one.
            kk.tasks[tid].restart = false;
            gone_for_good(tid);
        }
        let t = &mut kk.tasks[tid];
        t.spawn_handles = [Handle::FREE; SPAWN_HANDLES];
        if t.own_image {
            mm::image_free(tid, t.image.len() as u64);
            t.own_image = false;
            t.image = &[];
        }
        t.state = State::Free;
    }
}

/// Free thread `tid`'s slot and its stack. If its task ended (or was
/// restarted) the stack went with the address space.
pub(super) fn reap_thread(tid: usize) {
    let kk = k();
    let t = &kk.tasks[tid];
    let (l, idx, pages, of) = (t.leader, t.thread as u64, t.user_pages, t.leader_serial);
    let task = &mut kk.tasks[l];
    if task.serial == of && !matches!(task.state, State::Free | State::Zombie) {
        let top = mm::THREAD_STACKS_VADDR + idx * mm::THREAD_STRIDE;
        for i in 1..=pages {
            let va = top - i * PAGE;
            if let Some(pte) = mm::lookup(task.pml4, va) {
                mm::unmap_user_page(task.pml4, va);
                mm::free_frame(mm::pte_addr(pte));
            }
        }
        task.user_pages -= pages;
        task.threads &= !(1 << (idx - 1));
    }
    arch::thread_gone(kk.tasks[tid].pml4, tid);
    let t = &mut kk.tasks[tid];
    t.pml4 = 0;
    t.user_pages = 0;
    t.thread = 0;
    t.leader = tid;
    t.state = State::Free;
}

/// Is `tid` dead but about to be restarted by `reap`?
pub fn restarting(tid: usize) -> bool {
    let t = &k().tasks[tid];
    t.state == State::Zombie && t.restart
}

/// `tid` died. Fail IPC operations blocked on it with E_DEAD: calls waiting
/// for its reply, and also senders it never received from if `senders`
/// (it won't be restarted). If it will be (`!senders`), a call waiting for
/// its reply that may be replayed, and has replays left, goes back to
/// waiting for the endpoint's owner to receive it, so the new instance gets
/// it again. It stays marked delivered: if it fails after all, the first
/// instance may have acted on it.
pub(super) fn wake_blocked_on(tid: usize, senders: bool) {
    let dead = name(tid);
    for (i, t) in k().tasks.iter_mut().enumerate() {
        if i == tid || t.target != tid as u64 {
            continue;
        }
        if !senders && t.state == State::WaitReply && t.replay_ok && (t.replays as u64) < MAX_REPLAYS {
            t.replays += 1;
            t.state = State::Sending;
            if trace::on(t.blocked_ep) {
                trace::log(TraceEvent {
                    kind: TR_REPLAY,
                    replays: t.replays,
                    client: i as u8,
                    server: tid as u8,
                    ep: t.blocked_ep,
                    call: t.call_seq,
                    badge: t.msg.badge,
                    label: t.msg.label,
                    arg0: t.msg.args[0],
                    ..TraceEvent::EMPTY
                });
            }
            kprintln!("kiln: task {} '{}' died in a call from task {}; replaying it", tid, dead, i);
            continue;
        }
        let blocked = t.state == State::WaitReply || (senders && t.state == State::Sending);
        if blocked {
            t.status = E_DEAD;
            t.state = State::Ready;
        }
    }
}

/// Unbind the interrupts bound to `tid`'s endpoints (it won't come back).
pub(super) fn release_irqs(tid: usize) {
    for (irq, b) in k().irq_ep.iter_mut().enumerate() {
        if b.is_some_and(|ep| cap::endpoint(ep as usize).owner == tid) {
            *b = None;
            if crate::arch::irq_is_level(irq as u8) {
                crate::arch::irq_mask(irq as u8); // nobody left to service it
            }
        }
    }
}
