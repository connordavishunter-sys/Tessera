//! Tasks, the round-robin scheduler, ELF loading and task death/restart.

use crate::KCell;
use crate::arch::{self, KCODE, KDATA, UCODE, UDATA};
use crate::mm::{self, PAGE, PTE_NX, PTE_U, PTE_W};
use crate::trap::TrapFrame;
use crate::cap::{self, Handle};
use crate::trace;
use abi::{Framebuffer, Message, TraceEvent, E_DEAD, E_TIMEOUT, IRQ_BADGE, MAX_HANDLES, MAX_REPLAYS, TR_IRQ, TR_REPLAY};
use core::mem::size_of;

pub const MAX_TASKS: usize = 16;

// Where the boot tasks go in the task table. Only the kernel knows these:
// tasks reach each other through handles, never by task id.
pub const TID_CONSOLE: usize = 1;
pub const TID_PING: usize = 2;
pub const TID_GLAZE: usize = 3;
/// The filter servers, all running the `filter` program: (task, name).
pub const TID_FILTERS: [(usize, &str); 4] = [(4, "upper"), (5, "rev"), (6, "grep"), (7, "wc")];
pub const TID_WASM: usize = 8;
/// `Task::target` when the task waits on nobody in particular.
pub const NOBODY: u64 = u64::MAX;
const KSTACK_SIZE: usize = 16 * 1024;

static CONSOLE_ELF: &[u8] = include_bytes!(concat!(env!("USER_BIN_DIR"), "/console"));
static PING_ELF: &[u8] = include_bytes!(concat!(env!("USER_BIN_DIR"), "/ping"));
static GLAZE_ELF: &[u8] = include_bytes!(concat!(env!("USER_BIN_DIR"), "/glaze"));
static FILTER_ELF: &[u8] = include_bytes!(concat!(env!("USER_BIN_DIR"), "/filter"));
static WASM_ELF: &[u8] = include_bytes!(concat!(env!("USER_BIN_DIR"), "/wasm"));

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Free,
    Ready,
    Running,
    /// Blocked in send/call on endpoint `blocked_ep` (owned by `target`)
    /// until its owner receives.
    Sending,
    /// Blocked in recv on endpoint `blocked_ep`.
    Receiving,
    /// Blocked in call after the message was taken, until `target` replies.
    WaitReply,
    /// Dead, waiting to be cleaned up (and possibly restarted).
    Zombie,
    /// In `sleep` until `deadline`.
    Sleeping,
}

pub struct Task {
    pub state: State,
    pub name: [u8; 16],
    pub pml4: u64,
    /// Saved kernel stack pointer while switched out.
    pub ksp: u64,
    /// Driver task: gets I/O ports, IRQs and the framebuffer.
    pub driver: bool,
    /// Respawn automatically when it dies.
    pub restart: bool,
    pub image: &'static [u8],

    // IPC state
    pub handles: [Handle; MAX_HANDLES],
    pub msg: Message,
    /// The task this one waits on (the endpoint owner while Sending, the
    /// server while WaitReply), so its death can wake us. NOBODY otherwise.
    pub target: u64,
    /// The endpoint of the current send, call (also while WaitReply) or recv.
    pub blocked_ep: u16,
    pub is_call: bool,
    /// Set when this task's call reaches the server (enters WaitReply), so a
    /// call that then fails is known to have been delivered.
    pub delivered: bool,
    /// Counts this task's calls; a reply handle records the number of the
    /// call it answers.
    pub call_seq: u64,
    /// The current call may be replayed (its rule has `OP_REPLAY`); `msg`,
    /// `blocked_ep` and `is_call` then keep the call as it was sent.
    pub replay_ok: bool,
    /// How many times the current call has been replayed.
    pub replays: u8,
    pub status: u64,
    /// What a woken `recv` returns: a reply handle, or 0.
    pub recv_ret: u64,
    /// Time (ns since boot) at which a blocked send/recv/call fails with
    /// E_TIMEOUT, or a sleep ends; 0 = no timeout. Set every time the task blocks, and only
    /// looked at while it is blocked, so a stale value is harmless.
    pub deadline: u64,

    // Accounting
    /// CPU time used, in nanoseconds.
    pub cpu_ns: u64,
    /// Loaded but not yet run: its first entry is straight into user mode.
    pub fresh: bool,
    pub restarts: u64,
    pub user_pages: u64,
}

impl Task {
    const EMPTY: Task = Task {
        state: State::Free,
        name: [0; 16],
        pml4: 0,
        ksp: 0,
        driver: false,
        restart: false,
        image: &[],
        handles: [Handle::FREE; MAX_HANDLES],
        msg: Message::new(0),
        target: NOBODY,
        blocked_ep: 0,
        is_call: false,
        delivered: false,
        call_seq: 0,
        replay_ok: false,
        replays: 0,
        status: 0,
        recv_ret: 0,
        deadline: 0,
        cpu_ns: 0,
        fresh: false,
        restarts: 0,
        user_pages: 0,
    };
}

pub struct Kernel {
    pub tasks: [Task; MAX_TASKS],
    pub current: usize,
    /// When the current task's time slice ends (ns since boot).
    pub slice_end: u64,
    /// When the current task was switched in, for CPU accounting.
    pub switched_at: u64,
    /// When the one-shot timer goes off at the latest, or `NEVER` if it is
    /// off.
    pub timer_at: u64,
    /// No timeout or sleep ends before this (`NEVER` if none is set). It may
    /// be earlier than any that is left (the task was woken some other way):
    /// the timer then just goes off early, and `expire_timeouts` recomputes it.
    pub next_deadline: u64,
    pub timer_irqs: u64,
    pub ctx_switches: u64,
    pub ipc_messages: u64,
    pub syscalls: u64,
    /// The endpoint each IRQ is bound to.
    pub irq_ep: [Option<u16>; 16],
    pub fb: Option<Framebuffer>,
}

static K: KCell<Kernel> = KCell::new(Kernel {
    tasks: [Task::EMPTY; MAX_TASKS],
    current: 0,
    slice_end: 0,
    switched_at: 0,
    timer_at: NEVER,
    next_deadline: NEVER,
    timer_irqs: 0,
    ctx_switches: 0,
    ipc_messages: 0,
    syscalls: 0,
    irq_ep: [None; 16],
    fb: None,
});

pub fn k() -> &'static mut Kernel {
    K.get()
}

pub fn current() -> usize {
    k().current
}

pub fn name(tid: usize) -> &'static str {
    let n = &k().tasks[tid].name;
    let len = n.iter().position(|&c| c == 0).unwrap_or(n.len());
    core::str::from_utf8(&n[..len]).unwrap_or("?")
}

/// A kernel stack with a guard page below it. `init_guard_pages` unmaps the
/// guard, so running off the bottom of the stack faults instead of silently
/// overwriting the neighbouring task's stack. (That #PF can't be delivered on
/// the same stack, so it becomes a double fault, which has its own IST stack
/// and reports the overflow; see `trap::exception`.)
#[repr(C, align(4096))]
struct KStack {
    guard: [u8; PAGE as usize],
    stack: [u8; KSTACK_SIZE],
}
static KSTACKS: KCell<[KStack; MAX_TASKS]> = KCell::new(
    [const { KStack { guard: [0; PAGE as usize], stack: [0; KSTACK_SIZE] } }; MAX_TASKS],
);

fn kstack_top(tid: usize) -> u64 {
    KSTACKS.get()[tid].stack.as_ptr() as u64 + KSTACK_SIZE as u64
}

fn init_guard_pages() {
    for s in KSTACKS.get().iter() {
        mm::unmap_kernel_page(s.guard.as_ptr() as u64);
    }
    kprintln!("kiln: {} kernel stacks of {} KiB, each above an unmapped guard page", MAX_TASKS, KSTACK_SIZE / 1024);
}

/// The task whose kernel-stack guard page contains `addr`, if any.
pub fn stack_guard_owner(addr: u64) -> Option<usize> {
    KSTACKS.get().iter().position(|s| {
        let g = s.guard.as_ptr() as u64;
        (g..g + PAGE).contains(&addr)
    })
}

unsafe extern "C" {
    fn trap_return();
    fn switch_context(old_rsp: *mut u64, new_rsp: u64);
}

/// Build a kernel stack that `switch_context` will "return" from into
/// `trap_return`, which then `iretq`s with the given frame.
fn init_kstack(tid: usize, tf: TrapFrame) -> u64 {
    let top = kstack_top(tid);
    let tf_addr = top - size_of::<TrapFrame>() as u64;
    unsafe {
        (tf_addr as *mut TrapFrame).write(tf);
        let mut sp = tf_addr - 8;
        (sp as *mut u64).write(trap_return as *const () as u64);
        for _ in 0..6 {
            sp -= 8;
            (sp as *mut u64).write(0); // rbp rbx r12..r15
        }
        sp
    }
}

// ---------------------------------------------------------------------------
// ELF loading
// ---------------------------------------------------------------------------

fn rd<T: Copy>(b: &[u8], off: usize) -> Option<T> {
    if off + size_of::<T>() > b.len() {
        return None;
    }
    Some(unsafe { core::ptr::read_unaligned(b.as_ptr().add(off) as *const T) })
}

/// Load a static ELF executable into `pml4`. Returns the entry point.
fn load_elf(pml4: u64, img: &[u8], pages: &mut u64) -> Option<u64> {
    if img.get(0..4)? != b"\x7fELF" || img[4] != 2 || rd::<u16>(img, 18)? != 0x3E {
        return None;
    }
    let entry: u64 = rd(img, 24)?;
    let phoff: u64 = rd(img, 32)?;
    let phentsize: u16 = rd(img, 54)?;
    let phnum: u16 = rd(img, 56)?;
    for i in 0..phnum as usize {
        let ph = phoff as usize + i * phentsize as usize;
        if rd::<u32>(img, ph)? != 1 {
            continue; // not PT_LOAD
        }
        let flags: u32 = rd(img, ph + 4)?;
        let off: u64 = rd(img, ph + 8)?;
        let va: u64 = rd(img, ph + 16)?;
        let filesz: u64 = rd(img, ph + 32)?;
        let memsz: u64 = rd(img, ph + 40)?;
        if va < mm::USER_BASE || va.checked_add(memsz)? > mm::USER_STACK_TOP - 0x10_0000 {
            return None;
        }
        let (writable, exec) = (flags & 2 != 0, flags & 1 != 0);
        let data = img.get(off as usize..(off + filesz) as usize)?;

        let mut page = va & !(PAGE - 1);
        while page < va + memsz {
            let pa = match mm::lookup(pml4, page) {
                // A page shared with an earlier segment gets both segments'
                // permissions.
                Some(pte) => {
                    let pa = mm::pte_addr(pte);
                    let mut f = pte & (0xFFF | PTE_NX);
                    if writable {
                        f |= PTE_W;
                    }
                    if exec {
                        f &= !PTE_NX;
                    }
                    mm::map(pml4, page, pa, f);
                    pa
                }
                None => {
                    let pa = mm::alloc_frame()?;
                    let f = PTE_U | if writable { PTE_W } else { 0 } | if exec { 0 } else { mm::nx() };
                    if !mm::map(pml4, page, pa, f) {
                        mm::free_frame(pa);
                        return None;
                    }
                    *pages += 1;
                    pa
                }
            };
            // Copy the part of the file data that falls into this page.
            let start = page.max(va);
            let end = (page + PAGE).min(va + filesz);
            if start < end {
                let src = &data[(start - va) as usize..(end - va) as usize];
                let dst = mm::p2v::<u8>(pa + (start - page));
                unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len()) };
            }
            page += PAGE;
        }
    }
    Some(entry)
}

// ---------------------------------------------------------------------------
// Creating tasks
// ---------------------------------------------------------------------------

fn set_name(t: &mut Task, name: &str) {
    t.name = [0; 16];
    let n = name.len().min(15);
    t.name[..n].copy_from_slice(&name.as_bytes()[..n]);
}

fn spawn_idle() {
    let t = &mut k().tasks[0];
    set_name(t, "idle");
    t.pml4 = mm::kernel_pml4();
    let tf = TrapFrame {
        rip: idle_loop as *const () as u64,
        cs: KCODE,
        rflags: 0x202,
        rsp: kstack_top(0) - 8,
        ss: KDATA,
        ..Default::default()
    };
    t.ksp = init_kstack(0, tf);
    t.state = State::Ready;
}

/// Runs when no other task is ready. With no periodic tick, idle itself
/// hands the CPU to anything that became ready, then sleeps until an
/// interrupt. `sti` takes effect only after the next instruction, so an
/// interrupt can't slip in between it and `hlt` and be slept through.
extern "C" fn idle_loop() -> ! {
    loop {
        unsafe { core::arch::asm!("cli") };
        schedule();
        unsafe { core::arch::asm!("sti", "hlt") };
    }
}

/// (Re)create user task `tid` from its ELF image. On failure nothing is
/// left allocated and `pml4` is 0.
fn load_user(tid: usize) -> bool {
    let t = &mut k().tasks[tid];
    t.msg = Message::new(0);
    t.target = NOBODY;
    t.cpu_ns = 0;
    t.user_pages = 0;
    t.pml4 = 0;
    let Some(pml4) = mm::new_address_space() else { return false };
    let Some(entry) = build_user_image(pml4, t.image, &mut t.user_pages) else {
        kprintln!("kiln: could not load '{}' (bad ELF image or out of memory)", name(tid));
        mm::free_address_space(pml4);
        t.user_pages = 0;
        return false;
    };
    t.pml4 = pml4;
    let tf = TrapFrame {
        rip: entry,
        cs: UCODE,
        rflags: 0x202, // IF set; IOPL 0 (port access comes from the TSS bitmap)
        rsp: mm::USER_STACK_TOP - 8,
        ss: UDATA,
        ..Default::default()
    };
    t.ksp = init_kstack(tid, tf);
    t.fresh = true;
    t.state = State::Ready;
    cap::install_boot_handles(tid);
    true
}

/// Load the program and its stack into `pml4`. Everything allocated is
/// mapped into `pml4`, so on failure the caller frees it all at once.
fn build_user_image(pml4: u64, img: &[u8], pages: &mut u64) -> Option<u64> {
    let entry = load_elf(pml4, img, pages)?;
    for i in 1..=mm::USER_STACK_PAGES {
        let f = mm::alloc_frame()?;
        if !mm::map(pml4, mm::USER_STACK_TOP - i * PAGE, f, PTE_U | PTE_W | mm::nx()) {
            mm::free_frame(f);
            return None;
        }
        *pages += 1;
    }
    Some(entry)
}

fn spawn(tid: usize, name: &str, image: &'static [u8], driver: bool, restart: bool) {
    let t = &mut k().tasks[tid];
    set_name(t, name);
    t.image = image;
    t.driver = driver;
    t.restart = restart;
    if !load_user(tid) {
        panic!("failed to start task '{}'", name);
    }
    kprintln!("kiln: started task {} '{}' ({} pages)", tid, name, t.user_pages);
}

pub fn init(fb: Framebuffer) {
    init_guard_pages();
    k().fb = Some(fb);
    spawn_idle();
    spawn(TID_CONSOLE, "console", CONSOLE_ELF, true, true);
    spawn(TID_PING, "ping", PING_ELF, false, true);
    spawn(TID_GLAZE, "glaze", GLAZE_ELF, false, true);
    for (tid, name) in TID_FILTERS {
        spawn(tid, name, FILTER_ELF, false, true);
    }
    spawn(TID_WASM, "wasm", WASM_ELF, false, true);
}

/// Enter the first task (idle); interrupts take it from there.
pub fn start() -> ! {
    let kk = k();
    kk.current = 0;
    kk.tasks[0].state = State::Running;
    arch::set_kernel_stack(kstack_top(0));
    kprintln!("kiln: starting scheduler");
    let mut boot_rsp = 0u64;
    unsafe { switch_context(&mut boot_rsp, kk.tasks[0].ksp) };
    unreachable!()
}

// ---------------------------------------------------------------------------
// Scheduling
// ---------------------------------------------------------------------------

/// Pick the next ready task and switch to it. The caller sets its own state
/// first (a still-`Running` caller is just preempted and stays runnable).
pub fn schedule() {
    reap();
    let kk = k();
    let cur = kk.current;
    let now = arch::now_ns();
    kk.tasks[cur].cpu_ns += now - kk.switched_at;
    kk.switched_at = now;
    if kk.tasks[cur].state == State::Running {
        kk.tasks[cur].state = State::Ready;
    }
    let mut next = 0; // idle if nothing else is ready
    for i in 1..=MAX_TASKS {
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
    let old = &mut kk.tasks[cur].ksp as *mut u64;
    let new = kk.tasks[next].ksp;
    unsafe { switch_context(old, new) };
}

/// The longest a task runs while another one is ready.
const SLICE_NS: u64 = 10_000_000;
const NEVER: u64 = u64::MAX;

/// The one-shot timer went off: wake whoever's timeout or sleep is over,
/// and preempt the current task if its slice is used up.
pub fn timer_interrupt() {
    let kk = k();
    kk.timer_irqs += 1;
    kk.timer_at = NEVER;
    let now = arch::now_ns();
    expire_timeouts(now);
    if kk.current == 0 || now >= kk.slice_end {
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
fn expire_timeouts(now: u64) {
    let kk = k();
    kk.next_deadline = NEVER;
    for t in kk.tasks.iter_mut() {
        let blocked = matches!(t.state, State::Sending | State::Receiving | State::WaitReply | State::Sleeping);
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
            State::Sending | State::Receiving | State::WaitReply => t.status = E_TIMEOUT,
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
    let kk = k();
    let Some(ep) = kk.irq_ep[irq as usize] else { return };
    let e = cap::endpoint(ep as usize);
    if e.traced {
        let badge = IRQ_BADGE | irq as u64;
        trace::log(TraceEvent { kind: TR_IRQ, server: e.owner as u8, ep, badge, label: irq as u64, ..TraceEvent::EMPTY });
    }
    let t = &mut kk.tasks[e.owner];
    if t.state == State::Receiving && t.blocked_ep == ep {
        t.msg = Message::new(irq as u64);
        t.msg.badge = IRQ_BADGE | irq as u64;
        t.status = 0;
        t.recv_ret = 0;
        t.state = State::Ready;
        if kk.current == 0 {
            schedule(); // run the driver now (otherwise it waits for the slice to end)
        }
    } else {
        e.irq_pending |= 1 << irq;
    }
}

// ---------------------------------------------------------------------------
// Task death
// ---------------------------------------------------------------------------

/// Kill the current task. Never returns: the task's resources are released
/// later (by `reap`, running on another task's stack).
pub fn exit_current() -> ! {
    let kk = k();
    let tid = kk.current;
    kk.tasks[tid].state = State::Zombie;
    if kk.tasks[tid].restart {
        // Callers whose message the dead instance took get E_DEAD, or are
        // replayed; senders it never got to keep waiting and go to the new
        // instance (as do tasks that send to it from now on; see `send`).
        wake_blocked_on(tid, false);
    } else {
        wake_blocked_on(tid, true);
        release_irqs(tid);
    }
    schedule();
    unreachable!("zombie task was rescheduled");
}

/// Clean up zombies (never the current task, whose stack we are on).
fn reap() {
    let kk = k();
    for tid in 1..MAX_TASKS {
        if tid == kk.current || kk.tasks[tid].state != State::Zombie {
            continue;
        }
        mm::free_address_space(kk.tasks[tid].pml4);
        kk.tasks[tid].pml4 = 0;
        cap::clear(tid); // reloaded from the boot manifest on restart
        if kk.tasks[tid].restart {
            kk.tasks[tid].restarts += 1;
            if load_user(tid) {
                cap::owner_restarted(tid);
                kprintln!("kiln: restarted task {} '{}'", tid, name(tid));
                continue;
            }
            kprintln!("kiln: could not restart task {} '{}'", tid, name(tid));
            // Senders that were waiting for the restart won't get one.
            wake_blocked_on(tid, true);
            release_irqs(tid);
        }
        kk.tasks[tid].state = State::Free;
    }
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
fn wake_blocked_on(tid: usize, senders: bool) {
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
fn release_irqs(tid: usize) {
    for b in k().irq_ep.iter_mut() {
        if b.is_some_and(|ep| cap::endpoint(ep as usize).owner == tid) {
            *b = None;
        }
    }
}
