//! Handles, the kernel log, sleeping, and what the kernel says about its
//! tasks and itself.

use super::*;

/// Copy the kernel log into user memory, a page-sized chunk at a time.
pub(super) fn klog_read(cursor: u64, uptr: u64, len: u64) -> u64 {
    if !task::k().tasks[task::me()].driver {
        return E_PERM;
    }
    let mut chunk = [0u8; 512];
    let mut done = 0u64;
    let start = crate::platform::serial::log_start(cursor);
    while done < len {
        let want = (len - done).min(chunk.len() as u64) as usize;
        let n = crate::platform::serial::log_read(start + done, &mut chunk[..want]);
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

pub(super) fn handle_close(h: u64) -> u64 {
    let cur = task::me();
    if cap::get(cur, h).is_none() {
        return E_BADHANDLE;
    }
    cap::free(cur, h);
    0
}

pub(super) fn handle_info(h: u64, uptr: u64) -> u64 {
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
pub(super) fn sleep(ms: u64) -> u64 {
    if ms != 0 {
        let k = task::k();
        let me = &mut k.tasks[k.current];
        me.state = State::Sleeping;
        me.deadline = deadline(ms); // 0 for never: no timeout wakes it
    }
    task::schedule();
    0
}

pub(super) fn task_info(tid: u64, uptr: u64) -> u64 {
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
            State::Futex => TASK_FUTEX,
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

pub(super) fn sysinfo(uptr: u64) -> u64 {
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
        dma_used: crate::platform::pci::dma_used() as u64,
        dma_pages: if mm::dma_pool() != 0 { mm::DMA_POOL_PAGES as u64 } else { 0 },
        rsdp: crate::platform::acpi::rsdp(),
        sci_irqs: k.sci_irqs,
        spawned: k.spawned,
        mem_objects,
        mem_pages,
        rtc_secs: arch::wall().0,
        rtc_ns: arch::wall().1,
    };
    if write_user(uptr, info) { 0 } else { E_FAULT }
}
