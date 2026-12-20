//! Spawning tasks and threads, waiting for and killing them, their
//! arguments, and the initial ramdisk.

use super::*;

/// Start a task from a KX image in the caller's memory (see `SpawnArgs`).
/// Everything is checked before anything is loaded, so a refused spawn
/// changes nothing.
pub(super) fn spawn(uptr: u64) -> u64 {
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
pub(super) fn task_handle(h: u64, right: u64) -> Result<Handle, u64> {
    match cap::get(task::me(), h) {
        Some(hd) if hd.kind == Kind::Task && hd.rights as u64 & right == 0 => Err(E_PERM),
        Some(hd) if hd.kind == Kind::Task => Ok(hd),
        _ => Err(E_BADHANDLE),
    }
}

/// Wait up to `ms` milliseconds for the task behind task handle `h` to end;
/// returns its exit status.
pub(super) fn task_wait(h: u64, ms: u64) -> u64 {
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

/// Block the calling thread on the word at `addr` if it still holds
/// `expected` (see `SYS_FUTEX_WAIT`). One CPU and no preemption inside a
/// system call: nothing can change the word or call `futex_wake` between
/// the check and the block.
pub(super) fn futex_wait(addr: u64, expected: u64, ms: u64) -> u64 {
    if addr & 3 != 0 {
        return E_INVAL;
    }
    match read_user::<u32>(addr) {
        None => return E_FAULT,
        Some(v) if v as u64 != expected as u32 as u64 => return E_AGAIN,
        Some(_) => {}
    }
    if ms == 0 {
        return E_TIMEOUT;
    }
    let k = task::k();
    let cur = k.current;
    let me = &mut k.tasks[cur];
    me.state = State::Futex;
    me.futex_addr = addr;
    me.status = 0;
    me.deadline = deadline(ms);
    task::schedule();
    task::k().tasks[cur].status
}

/// Set the calling thread's thread pointer (see `SYS_SET_TLS`).
pub(super) fn set_tls(base: u64) -> u64 {
    if base >= 1 << 47 {
        return E_INVAL; // not canonical user space: the register would fault
    }
    if arch::tls_set(task::current(), base) { 0 } else { E_UNSUPPORTED }
}

/// Wake up to `count` threads of this task waiting on `addr`.
pub(super) fn futex_wake(addr: u64, count: u64) -> u64 {
    let k = task::k();
    let leader = k.tasks[k.current].leader;
    let mut woken = 0;
    for t in k.tasks.iter_mut() {
        if woken >= count {
            break;
        }
        if t.state == State::Futex && t.leader == leader && t.futex_addr == addr {
            t.status = 0;
            t.deadline = 0;
            t.state = State::Ready;
            woken += 1;
        }
    }
    woken
}

/// End the task behind task handle `h` (it may be the caller itself).
pub(super) fn task_kill(h: u64) -> u64 {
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
pub(super) fn thread_create(entry: u64, arg: u64, pages: u64) -> u64 {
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
pub(super) fn task_args(buf: u64, len: u64) -> u64 {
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
pub(super) fn initrd_read(offset: u64, buf: u64, len: u64) -> u64 {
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
