//! Tasks, the round-robin scheduler, KX loading and task death/restart.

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
const KSTACK_SIZE: usize = arch::KSTACK_SIZE;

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

static K: KCell<Kernel> = KCell::new(Kernel {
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
fn init_kstack(tid: usize, tf: TrapFrame) -> u64 {
    arch::fpu_reset(tid);
    arch::init_user_kstack(kstack_top(tid), tf)
}

// ---------------------------------------------------------------------------
// KX loading
// ---------------------------------------------------------------------------

/// Images go between `USER_BASE` and the lowest a stack can reach (256
/// pages below its top), so the largest image KX allows fits.
const IMAGE_LIMIT: u64 = mm::USER_STACK_TOP - 0x10_0000;
const _: () = assert!(IMAGE_LIMIT - mm::USER_BASE == kx::MAX_IMAGE as u64);

/// What loading an image produced.
struct Loaded {
    base: u64,
    entry: u64,
    stack_pages: u64,
}

/// Validate a KX image and load it into `pml4` at a random page-aligned
/// base. Everything allocated is mapped into `pml4`, so on failure the
/// caller frees it all at once.
fn load_kx(pml4: u64, img: &[u8], pages: &mut u64, limit: u64) -> Result<Loaded, &'static str> {
    let k = kx::validate(img).map_err(|e| e.message())?;
    if (k.image_size as u64).div_ceil(PAGE) + k.stack_pages as u64 > limit {
        return Err(OVER_LIMIT);
    }
    let slots = (IMAGE_LIMIT - mm::USER_BASE - k.image_size as u64) / PAGE + 1;
    let base = mm::USER_BASE + arch::random() % slots * PAGE;
    for s in k.segments() {
        let data = k.segment_data(&s);
        let flags = PTE_U
            | match s.perm {
                kx::PERM_RX => 0,
                kx::PERM_RW => PTE_W | mm::nx(),
                _ => mm::nx(),
            };
        // Validation guarantees page-aligned segments that don't overlap.
        for off in (0..s.mem_size as usize).step_by(PAGE as usize) {
            let pa = mm::alloc_frame().ok_or("out of memory")?;
            if !mm::map(pml4, base + s.addr as u64 + off as u64, pa, flags) {
                mm::free_frame(pa);
                return Err("out of memory");
            }
            *pages += 1;
            if off < data.len() {
                let src = &data[off..data.len().min(off + PAGE as usize)];
                unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), mm::p2v::<u8>(pa), src.len()) };
            }
        }
    }
    // Each relocation adds the base to the 8 bytes at an image offset.
    // Validation put each inside a segment's file bytes, so their pages are
    // mapped; they're written through the direct map, read-only or not.
    for off in k.relocs() {
        let va = base + off as u64;
        let byte = |i: u64| -> *mut u8 {
            let at = va + i;
            let pte = mm::lookup(pml4, at & !(PAGE - 1)).expect("relocation outside the image");
            mm::p2v::<u8>(mm::pte_addr(pte) + (at & (PAGE - 1)))
        };
        let mut v = [0u8; 8];
        for i in 0..8 {
            v[i] = unsafe { *byte(i as u64) };
        }
        let v = u64::from_le_bytes(v).wrapping_add(base).to_le_bytes();
        for i in 0..8 {
            unsafe { *byte(i as u64) = v[i] };
        }
    }
    Ok(Loaded { base, entry: base + k.entry as u64, stack_pages: k.stack_pages as u64 })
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
    t.ksp = arch::init_kernel_kstack(kstack_top(0), idle_loop);
    t.state = State::Ready;
}

/// Runs when no other task is ready. With no periodic tick, idle itself
/// hands the CPU to anything that became ready, then sleeps until an
/// interrupt (`arch::idle`).
extern "C" fn idle_loop() -> ! {
    loop {
        arch::disable_interrupts();
        schedule();
        arch::idle();
    }
}

/// (Re)create boot task `tid` from its KX image, at a new random base. On
/// failure nothing is left allocated and `pml4` is 0.
fn load_user(tid: usize) -> bool {
    let img = k().tasks[tid].image;
    match load_image(tid, img) {
        Ok(()) => true,
        Err(why) => {
            kprintln!("kiln: could not load '{}': {}", name(tid), why);
            false
        }
    }
}

/// Load task `tid` from KX image `img` (which may be in the current task's
/// memory: the caller lifts SMAP) and make it ready, with the handles the
/// boot manifest gives it (or its spawner gave it: `spawn_handles`). On
/// failure nothing is left allocated.
fn load_image(tid: usize, img: &[u8]) -> Result<(), &'static str> {
    let kk = k();
    kk.serial += 1;
    let serial = kk.serial;
    let t = &mut kk.tasks[tid];
    t.serial = serial;
    t.exit_code = 0;
    t.msg = Message::new(0);
    t.target = NOBODY;
    t.cpu_ns = 0;
    t.user_pages = 0;
    t.obj_pages = 0; // what the last instance made is no longer counted
    t.pml4 = 0;
    t.base = 0;
    t.mmio_used = 0;
    t.dma_used = 0;
    t.heap_used = 0;
    t.phys_used = 0;
    t.leader = tid;
    t.thread = 0;
    t.threads = 0;
    debug_assert!(t.shm_maps.iter().all(|m| m.obj == 0));
    let Some(pml4) = mm::new_address_space() else { return Err("out of memory") };
    let entry = match build_user_image(pml4, img, &mut t.user_pages, t.mem_limit) {
        Ok(l) => {
            t.base = l.base;
            l.entry
        }
        Err(why) => {
            mm::free_address_space(pml4);
            t.user_pages = 0;
            return Err(why);
        }
    };
    t.pml4 = pml4;
    let tf = arch::user_frame(entry, mm::USER_STACK_TOP - 8);
    t.ksp = init_kstack(tid, tf);
    t.fresh = true;
    t.state = State::Ready;
    t.started_ns = arch::now_ns();
    t.restart_at = 0;
    cap::install_handles(tid);
    Ok(())
}

/// Why an image wasn't loaded: it and its stack are more than the task's
/// memory limit.
const OVER_LIMIT: &str = "over its memory limit";

/// Load the program and its stack into `pml4`. Everything allocated is
/// mapped into `pml4`, so on failure the caller frees it all at once.
fn build_user_image(pml4: u64, img: &[u8], pages: &mut u64, limit: u64) -> Result<Loaded, &'static str> {
    let l = load_kx(pml4, img, pages, limit)?;
    // From the bottom up, so the pages are usually contiguous (see mm::init).
    for i in (1..=l.stack_pages).rev() {
        let f = mm::alloc_frame().ok_or("out of memory")?;
        if !mm::map(pml4, mm::USER_STACK_TOP - i * PAGE, f, PTE_U | PTE_W | mm::nx()) {
            mm::free_frame(f);
            return Err("out of memory");
        }
        *pages += 1;
    }
    Ok(l)
}

/// Load a task without saying so (`announce` does).
fn load_task(tid: usize, name: &str, image: &'static [u8], driver: bool, pci: bool, restart: bool) {
    let t = &mut k().tasks[tid];
    set_name(t, name);
    t.image = image;
    t.driver = driver;
    t.pci = pci;
    t.restart = restart;
    if !load_user(tid) {
        panic!("failed to start task '{}'", name);
    }
}

/// Spawn a task for `parent` from the image at `img` (in `parent`'s memory,
/// checked to be mapped), as `a` describes. The caller has checked the
/// handles `a` passes; this installs them in the new task (with the rights
/// `a.strip` names taken away). Returns its slot.
pub fn spawn_task(parent: usize, a: &SpawnArgs, img: &[u8]) -> Result<usize, u64> {
    let kk = k();
    let Some(tid) = (FIRST_SPAWNED..MAX_TASKS).find(|&i| kk.tasks[i].state == State::Free) else { return Err(E_NOSPACE) };
    let may_spawn = kk.tasks[parent].may_spawn && a.flags & abi::SPAWN_MAY_SPAWN != 0;
    let restart = a.flags & abi::SPAWN_RESTART != 0;
    // A restartable task is loaded from the kernel's own copy, kept for
    // its restarts: the parent's may change or go.
    let image: &'static [u8] = if restart {
        let Some(copy) = mm::image_alloc(tid, img.len() as u64) else { return Err(E_FULL) };
        // The image is user memory: read it with SMAP lifted (interrupts
        // are off in a system call, so nothing changes it meanwhile).
        arch::user_access(|| copy.copy_from_slice(img));
        copy
    } else {
        &[] // never restarted
    };
    let t = &mut kk.tasks[tid];
    t.name = a.name;
    t.name[15] = 0;
    t.image = image;
    t.own_image = restart;
    t.driver = false;
    t.pci = false;
    t.acpi = false;
    t.restart = restart;
    t.may_spawn = may_spawn;
    t.args_len = (a.args_len as usize).min(ARGS_MAX);
    t.args = a.args;
    t.restarts = 0;
    t.backoff_ms = 0;
    // As much memory as asked for, or the default; never more than the
    // spawner's own limit.
    let asked = if a.mem_pages == 0 { abi::SPAWN_MEM_PAGES } else { a.mem_pages };
    t.mem_limit = asked.min(k().tasks[parent].mem_limit);
    for (i, &h) in a.handles.iter().enumerate() {
        let given = match h {
            0 => Handle::FREE,
            h => {
                let hd = k().tasks[parent].handles[h as usize];
                Handle { state: hd.fresh_state(), rights: hd.rights & !a.strip[i], name: a.names[i], ..hd }
            }
        };
        k().tasks[tid].spawn_handles[i] = given;
    }
    let r = if restart { load_image(tid, image) } else { arch::user_access(|| load_image(tid, img)) };
    if let Err(why) = r {
        kprintln!("kiln: task {} '{}' could not spawn '{}': {}", parent, name(parent), name(tid), why);
        let t = &mut k().tasks[tid];
        t.state = State::Free;
        t.spawn_handles = [Handle::FREE; SPAWN_HANDLES];
        if t.own_image {
            mm::image_free(tid, image.len() as u64);
            t.own_image = false;
        }
        t.image = &[];
        return Err(match why {
            "out of memory" => E_FULL,
            OVER_LIMIT => abi::E_LIMIT,
            _ => E_INVAL,
        });
    }
    let kk = k();
    kk.tasks[tid].handle_serial = kk.tasks[tid].serial;
    // Owner handles move: the child receives on the endpoint now (and a
    // restartable child's endpoint outlives its instances).
    for (i, &h) in a.handles.iter().enumerate().filter(|(_, h)| **h != 0) {
        let hd = kk.tasks[tid].spawn_handles[i];
        if hd.kind == cap::Kind::Owner {
            cap::free(parent, h as u64);
            let e = cap::endpoint(hd.object as usize);
            e.owner = tid;
            e.kept = restart;
        }
    }
    if !restart {
        // Given once (`install_handles` took the references it needs).
        kk.tasks[tid].spawn_handles = [Handle::FREE; SPAWN_HANDLES];
    }
    kk.spawned += 1;
    let t = &kk.tasks[tid];
    kinfo!("kiln: task {} '{}' spawned task {} '{}' ({} pages) at {:#x}", parent, name(parent), tid, name(tid), t.user_pages, t.base);
    Ok(tid)
}

/// A boot program's KX image: the module the loader read from
/// `\kiln\<name>.kx`, seen through the direct map. The loader's pages are
/// never reused, so the slice lives as long as the kernel (restarts reload
/// from it).
fn module(bi: &BootInfo, name: &str) -> &'static [u8] {
    let n = (bi.module_count as usize).min(MAX_MODULES);
    match bi.modules[..n].iter().find(|m| m.name() == name.as_bytes()) {
        Some(m) => unsafe { core::slice::from_raw_parts(mm::p2v::<u8>(m.phys), m.size as usize) },
        None => panic!("boot program '{}' is missing: no \\kiln\\{}.kx on the boot volume", name, name),
    }
}

/// The initial ramdisk image, if the loader read one.
fn initrd(bi: &BootInfo) -> &'static [u8] {
    let n = (bi.module_count as usize).min(MAX_MODULES);
    match bi.modules[..n].iter().find(|m| m.name() == b"initrd") {
        Some(m) => unsafe { core::slice::from_raw_parts(mm::p2v::<u8>(m.phys), m.size as usize) },
        None => &[],
    }
}

pub fn init(bi: &BootInfo) {
    init_guard_pages();
    // No framebuffer (user mode has none): map_framebuffer says so.
    k().fb = (bi.fb.size != 0).then_some(bi.fb);
    k().initrd = initrd(bi);
    spawn_idle();
    // The boot tasks, a line of the boot log at a time (`ps` has the
    // details). Those that are off aren't loaded (or looked for): calls to
    // their endpoints get E_DEAD.
    use crate::boot::BOOT;
    for line in 1..=2 {
        for (i, b) in BOOT.iter().enumerate().filter(|(_, b)| b.line == line && b.on) {
            let tid = i + 1;
            k().tasks[tid].acpi = b.acpi;
            k().tasks[tid].may_spawn = b.spawn;
            load_task(tid, b.name, module(bi, b.program), b.driver, b.pci, true);
        }
        announce(line);
    }
}

/// The boot log line for the boot tasks on line `line`: their numbers (all
/// of them, as ranges), then the name and base of each one loaded.
fn announce(line: u8) {
    use crate::boot::BOOT;
    let on_line = |tid: usize| tid >= 1 && tid <= BOOT.len() && BOOT[tid - 1].line == line;
    kinfo_print!("kiln: started tasks ");
    let mut first = true;
    let mut tid = 1;
    while tid <= BOOT.len() {
        if !on_line(tid) {
            tid += 1;
            continue;
        }
        let mut last = tid;
        while on_line(last + 1) {
            last += 1;
        }
        kinfo_print!("{}{}", if first { "" } else { ", " }, tid);
        if last > tid {
            kinfo_print!("-{}", last);
        }
        first = false;
        tid = last + 1;
    }
    for tid in (1..=BOOT.len()).filter(|&t| on_line(t) && k().tasks[t].state != State::Free) {
        kinfo_print!(" '{}' at {:#x}", name(tid), k().tasks[tid].base);
    }
    kinfo!();
}

/// Enter the first task (idle); interrupts take it from there.
pub fn start() -> ! {
    let kk = k();
    kk.current = 0;
    kk.tasks[0].state = State::Running;
    arch::set_kernel_stack(kstack_top(0));
    kinfo!("kiln: starting scheduler");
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
    let old = &mut kk.tasks[cur].ksp as *mut u64;
    let new = kk.tasks[next].ksp;
    unsafe { switch_context(old, new) };
}

/// The longest a task runs while another one is ready
/// (`KERNEL_TIMESLICE_MS` in kiln.kconfig).
const SLICE_NS: u64 = abi::config::KERNEL_TIMESLICE_MS * 1_000_000;
const NEVER: u64 = u64::MAX;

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
fn expire_timeouts(now: u64) {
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
        let blocked = matches!(t.state, State::Sending | State::Receiving | State::WaitReply | State::Sleeping | State::Waiting);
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
            State::Sending | State::Receiving | State::WaitReply | State::Waiting => t.status = E_TIMEOUT,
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
    if crate::serial::take_grown() {
        deliver(KLOG_IRQ as u8, may_schedule);
    }
}

fn deliver(irq: u8, may_schedule: bool) {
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

// ---------------------------------------------------------------------------
// Task death
// ---------------------------------------------------------------------------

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
fn thread_died(tid: usize, status: u64) {
    let t = &mut k().tasks[tid];
    t.state = State::Zombie;
    t.exit_code = status;
    ended(tid);
}

/// Task `tid`'s threads (other than its first) end with `status`.
fn threads_died(tid: usize, status: u64) {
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
fn ended(tid: usize) {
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
fn died(tid: usize, status: u64) {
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
const BACKOFF_FIRST_MS: u64 = abi::config::RESTART_BACKOFF_MS;
const BACKOFF_MAX_MS: u64 = abi::config::RESTART_BACKOFF_MAX_MS;
const STABLE_NS: u64 = abi::config::RESTART_STABLE_MS * 1_000_000;

/// Task `tid` died and will be restarted: when. An instance that ran for
/// `RESTART_STABLE_MS` is restarted at once; one that died sooner waits
/// `RESTART_BACKOFF_MS`, then twice as long each time, up to
/// `RESTART_BACKOFF_MAX_MS`. Senders and replayed calls wait meanwhile, as
/// they do for any restart.
fn back_off(tid: usize) {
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
fn gone_for_good(tid: usize) {
    wake_blocked_on(tid, true);
    release_irqs(tid);
    cap::owner_gone(tid, true);
    ended(tid);
}

/// Clean up zombies (never the current task, whose stack we are on).
fn reap() {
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
            crate::pci::release(tid);
            crate::pci::dma_release(tid);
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
fn reap_thread(tid: usize) {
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

/// Start a thread in the current task at `entry`, with `arg` in its first
/// argument register and a new stack of `pages` pages. Returns its slot.
pub fn thread_create(entry: u64, arg: u64, pages: u64) -> Result<usize, u64> {
    // Threads that just ended (killed, then joined without the caller
    // blocking) give their slots and stacks back first.
    reap();
    let kk = k();
    let me = me();
    if pages == 0 || pages > abi::THREAD_STACK_MAX_PAGES || entry >= mm::USER_TOP {
        return Err(E_INVAL);
    }
    let used = kk.tasks[me].threads;
    let idx = used.trailing_ones() as u64; // the lowest free stack
    if idx as usize >= abi::MAX_THREADS {
        return Err(E_NOSPACE);
    }
    let Some(tid) = (FIRST_SPAWNED..MAX_TASKS).find(|&i| kk.tasks[i].state == State::Free) else { return Err(E_NOSPACE) };
    if !kk.tasks[me].mem_fits(pages) {
        return Err(abi::E_LIMIT);
    }
    // Thread i + 1's stack ends at the top of stride i + 1; stride 0 stays
    // unmapped, under the first stack.
    let pml4 = kk.tasks[me].pml4;
    let top = mm::THREAD_STACKS_VADDR + (idx + 1) * mm::THREAD_STRIDE;
    for i in 1..=pages {
        let va = top - i * PAGE;
        let ok = match mm::alloc_frame() {
            Some(f) if mm::map(pml4, va, f, PTE_U | PTE_W | mm::nx()) => true,
            Some(f) => {
                mm::free_frame(f);
                false
            }
            None => false,
        };
        if !ok {
            for j in 1..i {
                let va = top - j * PAGE;
                let pte = mm::lookup(pml4, va).expect("just mapped");
                mm::unmap_user_page(pml4, va);
                mm::free_frame(mm::pte_addr(pte));
            }
            return Err(E_FULL);
        }
    }
    kk.serial += 1;
    let serial = kk.serial;
    let leader_serial = kk.tasks[me].serial;
    let (name, base, driver) = (kk.tasks[me].name, kk.tasks[me].base, kk.tasks[me].driver);
    kk.tasks[me].user_pages += pages;
    kk.tasks[me].threads |= 1 << idx;
    let t = &mut kk.tasks[tid];
    debug_assert!(t.handles.iter().all(|h| h.kind == cap::Kind::Free));
    t.name = name;
    t.pml4 = pml4;
    t.base = base;
    t.driver = driver; // its I/O port access: the TSS follows the running slot
    t.pci = false;
    t.acpi = false;
    t.may_spawn = false;
    t.restart = false;
    t.restarts = 0;
    t.image = &[];
    t.own_image = false;
    t.args_len = 0;
    t.leader = me;
    t.thread = idx as u8 + 1;
    t.leader_serial = leader_serial;
    t.serial = serial;
    t.handle_serial = serial;
    t.exit_code = 0;
    t.msg = Message::new(0);
    t.target = NOBODY;
    t.call_seq = 0;
    t.deadline = 0;
    t.cpu_ns = 0;
    t.user_pages = pages; // its stack (counted in its task's)
    t.obj_pages = 0;
    t.mem_limit = 0;
    let mut tf = arch::user_frame(entry, top - 8);
    tf.rdi = arg;
    t.ksp = init_kstack(tid, tf);
    t.fresh = true;
    t.state = State::Ready;
    Ok(tid)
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
    for (irq, b) in k().irq_ep.iter_mut().enumerate() {
        if b.is_some_and(|ep| cap::endpoint(ep as usize).owner == tid) {
            *b = None;
            if crate::arch::irq_is_level(irq as u8) {
                crate::arch::irq_mask(irq as u8); // nobody left to service it
            }
        }
    }
}
