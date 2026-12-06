//! System calls and synchronous IPC.
//!
//! IPC is a rendezvous: `send` blocks until the receiver takes the message,
//! `recv` blocks until someone sends. `call` = send + wait for `reply`, as one
//! operation, which is how clients talk to servers. `reply` never blocks.
//! Messages are fixed-size (256 bytes) and copied by the kernel.
//!
//! send, recv and call take a timeout in milliseconds (`TIMEOUT_NEVER` to
//! wait forever, 0 to fail with `E_TIMEOUT` instead of blocking). For call it
//! covers the whole operation, including the wait for the reply.

use crate::arch::{self, TIMER_HZ};
use crate::mm::{self, PAGE, PTE_DEVICE, PTE_PWT, PTE_U, PTE_W};
use crate::task::{self, MAX_TASKS, State};
use crate::trap::TrapFrame;
use abi::*;
use core::mem::size_of;

const MSG_SIZE: u64 = size_of::<Message>() as u64;

pub fn dispatch(f: &mut TrapFrame) {
    task::k().syscalls += 1;
    let (a, b, c) = (f.rdi, f.rsi, f.rdx);
    f.rax = match f.rax {
        SYS_SEND => send(a, b, c, false),
        SYS_CALL => send(a, b, c, true),
        SYS_RECV => recv(a, b, c),
        SYS_REPLY => reply(a, b),
        SYS_YIELD => {
            task::schedule();
            0
        }
        SYS_EXIT => task::exit_current(),
        SYS_IRQ_REGISTER => irq_register(a),
        SYS_TASK_INFO => task_info(a, b),
        SYS_SYSINFO => sysinfo(a),
        SYS_MAP_FRAMEBUFFER => map_framebuffer(a),
        SYS_SLEEP => sleep(a),
        _ => E_INVAL,
    };
}

fn cur_pml4() -> u64 {
    let k = task::k();
    k.tasks[k.current].pml4
}

/// Copy a `T` from user memory in the *current* address space. These two
/// functions are the only places the kernel touches user pages (SMAP).
fn read_user<T: Copy>(ptr: u64) -> Option<T> {
    if !mm::user_range_ok(cur_pml4(), ptr, size_of::<T>() as u64, false) {
        return None;
    }
    Some(arch::user_access(|| unsafe { core::ptr::read_unaligned(ptr as *const T) }))
}

/// Copy `v` to user memory in the *current* address space.
fn write_user<T: Copy>(ptr: u64, v: T) -> bool {
    if !mm::user_range_ok(cur_pml4(), ptr, size_of::<T>() as u64, true) {
        return false;
    }
    arch::user_access(|| unsafe { core::ptr::write_unaligned(ptr as *mut T, v) });
    true
}

/// The tick at which a wait of `ms` milliseconds expires (0: never). Rounds
/// up and adds one, because the current tick is already partly over: the
/// wait lasts at least `ms`, and at most one tick (10 ms) longer.
fn deadline(ms: u64) -> u64 {
    if ms == TIMEOUT_NEVER {
        return 0;
    }
    let ticks = ms.div_ceil(1000 / TIMER_HZ);
    task::k().ticks.saturating_add(ticks).saturating_add(1)
}

fn valid_peer(tid: u64) -> bool {
    tid != 0
        && (tid as usize) < MAX_TASKS
        && !matches!(task::k().tasks[tid as usize].state, State::Free | State::Zombie)
}

fn send(dst: u64, uptr: u64, timeout: u64, is_call: bool) -> u64 {
    let k = task::k();
    let cur = k.current;
    if is_call && timeout == 0 {
        return E_INVAL; // a call always waits for its reply
    }
    // A crashed task that is being restarted is still a valid destination:
    // the sender blocks below and the new instance picks the message up.
    let restarting = (dst as usize) < MAX_TASKS && task::restarting(dst as usize);
    if !(valid_peer(dst) || restarting) || dst as usize == cur {
        return E_INVAL;
    }
    if is_call && !mm::user_range_ok(cur_pml4(), uptr, MSG_SIZE, true) {
        return E_FAULT;
    }
    let Some(mut msg) = read_user::<Message>(uptr) else { return E_FAULT };
    msg.sender = cur as u64;

    let d = &mut k.tasks[dst as usize];
    let receiving = d.state == State::Receiving && (d.target == ANY || d.target == cur as u64);
    if !receiving && timeout == 0 {
        return E_TIMEOUT;
    }
    k.ipc_messages += 1;
    if receiving {
        // Receiver is already waiting: hand the message over directly.
        d.msg = msg;
        d.status = 0;
        d.state = State::Ready;
        if !is_call {
            return 0;
        }
        let me = &mut k.tasks[cur];
        me.state = State::WaitReply;
        me.target = dst;
    } else {
        // Block until the receiver picks the message up.
        let me = &mut k.tasks[cur];
        me.msg = msg;
        me.state = State::Sending;
        me.target = dst;
        me.is_call = is_call;
    }
    k.tasks[cur].status = 0;
    k.tasks[cur].deadline = deadline(timeout);
    task::schedule();

    // Woken: the message was taken (and, for call, replied to), the peer
    // died, or the timeout expired.
    let me = &task::k().tasks[cur];
    if me.status != 0 {
        return me.status;
    }
    if is_call && !write_user(uptr, me.msg) {
        return E_FAULT;
    }
    0
}

fn recv(from: u64, uptr: u64, timeout: u64) -> u64 {
    let k = task::k();
    let cur = k.current;
    if !mm::user_range_ok(cur_pml4(), uptr, MSG_SIZE, true) {
        return E_FAULT;
    }

    // Waiting for one specific interrupt: it must be a line we own.
    if from != ANY && from >= IRQ_SENDER_BASE {
        let irq = from - IRQ_SENDER_BASE;
        if irq >= 16 || k.irq_owner[irq as usize] != Some(cur) {
            return E_INVAL;
        }
    }

    // 1. Pending interrupts (only the requested one, unless from == ANY).
    let me = &mut k.tasks[cur];
    let wanted: u16 = match from {
        ANY => 0xFFFF,
        f if f >= IRQ_SENDER_BASE => 1 << (f - IRQ_SENDER_BASE),
        _ => 0,
    };
    if me.irq_pending & wanted != 0 {
        let irq = (me.irq_pending & wanted).trailing_zeros() as u64;
        me.irq_pending &= !(1 << irq);
        let mut m = Message::new(irq);
        m.sender = IRQ_SENDER_BASE + irq;
        write_user(uptr, m);
        return m.sender;
    }

    // 2. A task already blocked sending to us (round-robin from cur+1).
    for i in 1..MAX_TASKS {
        let s = (cur + i) % MAX_TASKS;
        let t = &mut k.tasks[s];
        if t.state == State::Sending && t.target == cur as u64 && (from == ANY || from == s as u64) {
            let m = t.msg;
            if t.is_call {
                t.state = State::WaitReply; // stays blocked until we reply
                t.target = cur as u64;
            } else {
                t.status = 0;
                t.state = State::Ready;
            }
            write_user(uptr, m);
            return s as u64;
        }
    }

    if from != ANY && from < IRQ_SENDER_BASE && !valid_peer(from) {
        return E_DEAD;
    }
    if timeout == 0 {
        return E_TIMEOUT;
    }

    // 3. Block.
    let me = &mut k.tasks[cur];
    me.state = State::Receiving;
    me.target = from;
    me.status = 0;
    me.deadline = deadline(timeout);
    task::schedule();

    let me = &task::k().tasks[cur];
    if me.status != 0 {
        return me.status;
    }
    let m = me.msg;
    write_user(uptr, m);
    m.sender
}

fn reply(dst: u64, uptr: u64) -> u64 {
    let k = task::k();
    let cur = k.current as u64;
    let Some(mut msg) = read_user::<Message>(uptr) else { return E_FAULT };
    if (dst as usize) >= MAX_TASKS {
        return E_INVAL;
    }
    let d = &mut k.tasks[dst as usize];
    if d.state != State::WaitReply || d.target != cur {
        return E_NOT_WAITING;
    }
    msg.sender = cur;
    k.ipc_messages += 1;
    d.msg = msg;
    d.status = 0;
    d.state = State::Ready;
    0
}

/// Block for at least `ms` milliseconds; 0 just yields.
fn sleep(ms: u64) -> u64 {
    if ms != 0 && ms != TIMEOUT_NEVER {
        let k = task::k();
        let me = &mut k.tasks[k.current];
        me.state = State::Sleeping;
        me.deadline = deadline(ms);
    }
    task::schedule();
    0
}

fn irq_register(irq: u64) -> u64 {
    let k = task::k();
    let cur = k.current;
    if !k.tasks[cur].driver {
        return E_PERM;
    }
    if irq == 0 || irq == 2 || irq >= 16 {
        return E_INVAL;
    }
    k.irq_owner[irq as usize] = Some(cur);
    crate::arch::pic_unmask(irq as u8);
    0
}

fn task_info(tid: u64, uptr: u64) -> u64 {
    if tid as usize >= MAX_TASKS {
        return E_INVAL;
    }
    let t = &task::k().tasks[tid as usize];
    let info = TaskInfo {
        state: match t.state {
            State::Free => TASK_FREE,
            State::Ready => TASK_READY,
            State::Running => TASK_RUNNING,
            State::Sending => TASK_SENDING,
            State::Receiving => TASK_RECEIVING,
            State::WaitReply => TASK_WAIT_REPLY,
            State::Zombie => TASK_ZOMBIE,
            State::Sleeping => TASK_SLEEPING,
        },
        name: t.name,
        cpu_ticks: t.cpu_ticks,
        restarts: t.restarts,
        user_pages: t.user_pages,
    };
    if write_user(uptr, info) { 0 } else { E_FAULT }
}

fn sysinfo(uptr: u64) -> u64 {
    let k = task::k();
    let (free, total) = mm::frame_stats();
    let info = SysInfo {
        ticks: k.ticks,
        hz: TIMER_HZ,
        free_frames: free,
        total_frames: total,
        ctx_switches: k.ctx_switches,
        ipc_messages: k.ipc_messages,
        syscalls: k.syscalls,
        max_tasks: MAX_TASKS as u64,
    };
    if write_user(uptr, info) { 0 } else { E_FAULT }
}

/// Map the GOP framebuffer into the calling driver's address space.
fn map_framebuffer(uptr: u64) -> u64 {
    let k = task::k();
    let cur = k.current;
    if !k.tasks[cur].driver {
        return E_PERM;
    }
    let Some(fb) = k.fb else { return E_INVAL };
    let pml4 = k.tasks[cur].pml4;
    let pages = fb.size.div_ceil(PAGE);
    for i in 0..pages {
        let va = mm::FB_VADDR + i * PAGE;
        if mm::lookup(pml4, va).is_none()
            && !mm::map(pml4, va, fb.phys + i * PAGE, PTE_U | PTE_W | PTE_PWT | PTE_DEVICE | mm::nx())
        {
            return E_INVAL;
        }
    }
    let m = FbMapping {
        vaddr: mm::FB_VADDR,
        width: fb.width as u64,
        height: fb.height as u64,
        stride: fb.stride as u64,
        format: fb.format as u64,
    };
    if write_user(uptr, m) { 0 } else { E_FAULT }
}
