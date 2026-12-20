//! Tasks: the task table and the kernel's state, kernel stacks, and (in
//! the files below) making tasks (`load`), scheduling them (`sched`) and
//! their death and restart (`exit`).

mod exit;
mod load;
mod sched;

pub use exit::*;
pub use load::*;
pub use sched::*;

use crate::KCell;
use crate::arch::{self, TrapFrame};
use crate::mm::{self, PAGE, PTE_U, PTE_W};
use crate::cap::{self, Handle};
use crate::trace;
use abi::{BootInfo, Framebuffer, MAX_MODULES, Message, SpawnArgs, TraceEvent, ARGS_MAX, E_DEAD, E_FULL, E_INVAL, E_NOSPACE, E_TIMEOUT, IRQ_BADGE, KLOG_IRQ, TIMER_IRQ, MAX_HANDLES, MAX_REPLAYS, SPAWN_HANDLES, TR_IRQ, TR_REPLAY};

pub const MAX_TASKS: usize = abi::config::KERNEL_TASKS as usize;

// The boot tasks are tasks 1 to `boot::BOOT_TASKS`, in the order the boot
// manifest (boot.rs) lists them. Only the kernel knows the numbers: tasks
// reach each other through handles, never by task id.
/// Slots from here on are for spawned tasks. (A boot task's slot is never
/// given to one, even if it couldn't be restarted: its endpoints name it.)
pub const FIRST_SPAWNED: usize = crate::boot::BOOT_TASKS + 1;
/// `Task::target` when the task waits on nobody in particular.
pub const NOBODY: u64 = u64::MAX;
pub(super) const KSTACK_SIZE: usize = arch::KSTACK_SIZE;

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
    /// In `task_wait` until task `target` (serial `wait_serial`) ends.
    Waiting,
    /// In `futex_wait` on `futex_addr` until woken or `deadline`.
    Futex,
}

pub struct Task {
    pub state: State,
    pub name: [u8; 16],
    pub pml4: u64,
    /// Saved kernel stack pointer while switched out.
    pub ksp: u64,
    /// Driver task: gets I/O ports, IRQs and the framebuffer.
    pub driver: bool,
    /// PCI task: may claim PCI devices, map their BARs, get their MSI and
    /// allocate DMA memory.
    pub pci: bool,
    /// ACPI task: may map firmware memory, use I/O ports outside the
    /// kernel's and the console's, reach any PCI function's configuration
    /// space and take the SCI.
    pub acpi: bool,
    /// Bytes used in its BAR, DMA, heap and firmware windows
    /// (mm::MMIO_VADDR, DMA_VADDR, HEAP_VADDR, PHYS_VADDR).
    pub mmio_used: u64,
    pub dma_used: u64,
    pub heap_used: u64,
    pub phys_used: u64,
    /// Memory objects it has mapped (shm.rs).
    pub shm_maps: [crate::shm::Mapping; abi::MEM_MAPS],
    /// Respawn automatically when it dies.
    pub restart: bool,
    /// May spawn tasks.
    pub may_spawn: bool,
    /// Numbers each load of a task (boot or spawned) uniquely.
    pub serial: u64,
    /// The serial number of its first load: what its task handles name,
    /// so they can't come to name whatever later runs in the same slot, and
    /// still name it after a restart.
    pub handle_serial: u64,
    /// How it ended (`exit`'s code, `EXIT_FAULT`, `EXIT_KILLED`).
    pub exit_code: u64,
    /// The serial number of the task this one waits for (`Waiting`).
    pub wait_serial: u64,
    /// The address (in its task's memory) a `Futex` thread waits on.
    pub futex_addr: u64,
    /// The argument string it was spawned with.
    pub args: [u8; ARGS_MAX],
    pub args_len: usize,
    pub image: &'static [u8],
    /// `image` is the kernel's copy (mm::image_alloc), of a task spawned
    /// with `SPAWN_RESTART`: freed when the task ends for good.
    pub own_image: bool,
    /// What a spawned task was given (slot `i + 1`), to give it again when
    /// it is restarted: so only for `SPAWN_RESTART` tasks, once started.
    pub spawn_handles: [Handle; SPAWN_HANDLES],
    /// Where this load of the image went.
    pub base: u64,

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
    /// When this instance was loaded (ns since boot).
    pub started_ns: u64,
    /// The delay before its last restart, in ms (0: it was restarted at
    /// once). It doubles each time an instance dies before it has run for
    /// `RESTART_STABLE_MS`: a crash loop slows down instead of spinning.
    pub backoff_ms: u64,
    /// A zombie to be restarted: not before this (ns since boot; 0: at once).
    pub restart_at: u64,
    /// Pages mapped for it: its image, stack and heap.
    pub user_pages: u64,
    /// Pages of the memory objects this instance made that are alive.
    pub obj_pages: u64,
    /// The most `user_pages + obj_pages` may be (`u64::MAX`: no limit, a
    /// boot task's).
    pub mem_limit: u64,

    // Threads. A thread is a slot of its own (its registers, kernel stack,
    // FPU state, IPC state and CPU time are here) that runs in its task's
    // address space, with its task's handles, memory and privileges: those
    // fields are only looked at in the task's own slot, `leader`.
    /// The slot of the task this thread belongs to: its own, for a task.
    pub leader: usize,
    /// 0 for a task's first thread; else which thread stack is its (1 to
    /// `MAX_THREADS`, `mm::THREAD_STACKS_VADDR`).
    pub thread: u8,
    /// A thread: the serial number of its task's load it belongs to, so
    /// it is never mistaken for a thread of a later one.
    pub leader_serial: u64,
    /// A task: the thread stacks in use (bit `i` for thread `i + 1`).
    pub threads: u32,
}

impl Task {
    /// Pages counted against `mem_limit`.
    pub fn mem_used(&self) -> u64 {
        self.user_pages + self.obj_pages
    }

    /// Whether `pages` more fit within the limit.
    pub fn mem_fits(&self, pages: u64) -> bool {
        self.mem_used().checked_add(pages).is_some_and(|n| n <= self.mem_limit)
    }

    const EMPTY: Task = Task {
        state: State::Free,
        name: [0; 16],
        pml4: 0,
        ksp: 0,
        driver: false,
        pci: false,
        acpi: false,
        mmio_used: 0,
        dma_used: 0,
        heap_used: 0,
        phys_used: 0,
        shm_maps: [crate::shm::Mapping::NONE; abi::MEM_MAPS],
        restart: false,
        may_spawn: false,
        serial: 0,
        handle_serial: 0,
        exit_code: 0,
        wait_serial: 0,
        futex_addr: 0,
        args: [0; ARGS_MAX],
        args_len: 0,
        image: &[],
        own_image: false,
        spawn_handles: [Handle::FREE; SPAWN_HANDLES],
        base: 0,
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
        started_ns: 0,
        backoff_ms: 0,
        restart_at: 0,
        user_pages: 0,
        obj_pages: 0,
        mem_limit: u64::MAX,
        leader: 0,
        thread: 0,
        leader_serial: 0,
        threads: 0,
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
    /// A task its endpoint's timer just woke: it runs next, ahead of the
    /// round, so a frame tick isn't kept waiting by a busy task's slice.
    /// (Only a task blocked in `recv` is woken this way, so a task that
    /// keeps the CPU busy never gets ahead by it.)
    pub prefer: usize,
    /// A restart a crash loop put off is due: `reap` it at the next
    /// interrupt, not when the running task next blocks.
    pub restart_due: bool,
    pub timer_irqs: u64,
    /// Interrupts on the ACPI SCI's line (a storm shows here).
    pub sci_irqs: u64,
    pub ctx_switches: u64,
    pub ipc_messages: u64,
    pub syscalls: u64,
    /// The endpoint each IRQ is bound to: ISA IRQs 0-15, then the MSI
    /// slots (pci::MSI_IRQ_BASE).
    pub irq_ep: [Option<u16>; 33],
    pub fb: Option<Framebuffer>,
    /// The last serial number handed out.
    pub serial: u64,
    /// Tasks spawned since boot.
    pub spawned: u64,
    /// The initial ramdisk image the loader read, if there was one.
    pub initrd: &'static [u8],
}

pub(super) static K: KCell<Kernel> = KCell::new(Kernel {
    tasks: [Task::EMPTY; MAX_TASKS],
    current: 0,
    slice_end: 0,
    switched_at: 0,
    timer_at: NEVER,
    next_deadline: NEVER,
    prefer: 0,
    restart_due: false,
    timer_irqs: 0,
        sci_irqs: 0,
    ctx_switches: 0,
    ipc_messages: 0,
    syscalls: 0,
    irq_ep: [None; 33],
    fb: None,
    serial: 0,
    spawned: 0,
    initrd: &[],
});

pub fn k() -> &'static mut Kernel {
    K.get()
}

/// The running thread's slot.
pub fn current() -> usize {
    k().current
}

/// The task thread `tid` belongs to (`tid` itself for a task's first
/// thread): whose handles, memory and privileges it uses.
pub fn owner(tid: usize) -> usize {
    k().tasks[tid].leader
}

/// The running thread's task.
pub fn me() -> usize {
    owner(current())
}

/// The thread of task `task` receiving on endpoint `ep`, if one is.
pub fn receiver(task: usize, ep: u16) -> Option<usize> {
    let kk = k();
    let on = |t: &Task| t.state == State::Receiving && t.blocked_ep == ep;
    if on(&kk.tasks[task]) {
        return Some(task);
    }
    if kk.tasks[task].threads == 0 {
        return None;
    }
    (FIRST_SPAWNED..MAX_TASKS).find(|&i| i != task && kk.tasks[i].leader == task && kk.tasks[i].thread != 0 && on(&kk.tasks[i]))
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
/// and reports the overflow; see `arch::trap`.)
#[repr(C, align(4096))]
pub(super) struct KStack {
    guard: [u8; PAGE as usize],
    stack: [u8; KSTACK_SIZE],
}
pub(super) static KSTACKS: KCell<[KStack; MAX_TASKS]> = KCell::new(
    [const { KStack { guard: [0; PAGE as usize], stack: [0; KSTACK_SIZE] } }; MAX_TASKS],
);

pub(super) fn kstack_top(tid: usize) -> u64 {
    KSTACKS.get()[tid].stack.as_ptr() as u64 + KSTACK_SIZE as u64
}

pub(super) fn init_guard_pages() {
    for s in KSTACKS.get().iter() {
        arch::guard_page(s.guard.as_ptr() as u64);
    }
    kinfo!("kiln: {} kernel stacks of {} KiB, each above an unmapped guard page", MAX_TASKS, KSTACK_SIZE / 1024);
}

/// The task whose kernel-stack guard page contains `addr`, if any.
pub fn stack_guard_owner(addr: u64) -> Option<usize> {
    KSTACKS.get().iter().position(|s| {
        let g = s.guard.as_ptr() as u64;
        (g..g + PAGE).contains(&addr)
    })
}

use arch::switch_context;

/// A kernel stack for task `tid` that enters user mode with `tf` when it is
/// first switched to, with clean FPU registers.
pub(super) fn init_kstack(tid: usize, tf: TrapFrame) -> u64 {
    arch::fpu_reset(tid);
    arch::tls_reset(tid);
    arch::init_user_kstack(kstack_top(tid), tf)
}
