//! User mode: kiln as an ordinary Linux process, the way Linux's own
//! `arch/um` runs Linux on Linux.
//!
//! The kernel is a Linux program (this one), and runs the same as on a PC:
//! the same scheduler, IPC, handles, page tables and task restarts. What
//! the hardware did, Linux does here:
//!
//!   * Physical memory is a memfd, mapped into this process at
//!     `PHYS_OFFSET` (the kernel's direct map) and, page by page as the
//!     page tables say, into each task's process (`process.rs`).
//!   * A task runs in a Linux process of its own, the same x86_64 KX image
//!     as on a PC. Its `syscall` instructions, faults and port I/O come back
//!     here over a socket as traps (`task.rs` is that process's side).
//!   * Each task has a kernel stack, and switching between them is the same
//!     few instructions as on x86_64 (`switch.s`): a task blocked in the
//!     kernel waits on its kernel stack, while another runs.
//!   * The timer is `poll`'s timeout, and the clock `CLOCK_MONOTONIC`.
//!   * The PC devices the kernel and the console driver use are emulated on
//!     I/O ports (`ports.rs`): a 16550 UART on COM1, on the terminal, and
//!     QEMU's exit device. There is no PCI, ACPI, USB or disk, so those
//!     drivers aren't started (`BARE_METAL` is false).
//!
//! The trap frame and the trap handler are x86_64's (`../x86_64/trap.rs`):
//! the tasks are x86_64 programs, and their traps are x86_64 traps.

use crate::KCell;

mod boot;
mod ports;
pub mod power;
mod process;
/// The early console is COM1 here too: the emulated one, on the terminal.
#[path = "../x86_64/serial.rs"]
mod serial;
mod task;
#[path = "../x86_64/trap.rs"]
pub mod trap;
mod uart;

pub use boot::main;
pub use ports::{inb, inl, inw, outb, outl, outw};
pub use serial::{console_init, console_putc};
pub use trap::TrapFrame;

core::arch::global_asm!(include_str!("switch.s"));

/// No real devices: the drivers for PCI and ACPI devices stay off.
pub const BARE_METAL: bool = false;

/// Where this process maps all of physical memory (the memfd).
pub const PHYS_OFFSET: u64 = 0x1000_0000_0000;
/// Where it maps the kernel's copies of restartable tasks' images.
pub const IMAGE_VIRT: u64 = 0x1100_0000_0000;
/// The part of every address space that is the task's: from the program
/// (`mm.rs`'s layout) up to the end of the shared-memory window (`shm.rs`).
/// The kernel's view of the current task, and each task's process, map it.
pub const USER_WINDOW: (u64, u64) =
    (crate::mm::USER_BASE, crate::shm::SHM_VADDR + crate::shm::SHM_WINDOW);
const _: () = assert!(crate::shm::SHM_VADDR >= crate::mm::PHYS_VADDR + crate::mm::WINDOW_SIZE);

// The same segment selectors as on x86_64: the trap handler tells user from
// kernel frames by `cs`.
pub const KCODE: u64 = 0x08;
pub const KDATA: u64 = 0x10;
pub const UDATA: u64 = 0x18 | 3;
pub const UCODE: u64 = 0x20 | 3;

// ---------------------------------------------------------------------------
// Start-up
// ---------------------------------------------------------------------------

pub fn init() {
    init_clock();
    kinfo!(
        "kiln: user mode: a Linux process (pid {}), {} MiB of memory in a memfd",
        std::process::id(),
        boot::memory_bytes() >> 20
    );
    kinfo!(
        "kiln: tickless: CLOCK_MONOTONIC, timer through poll; TSC {} MHz (measured)",
        tsc_hz() / 1_000_000
    );
}

// ---------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------

struct Clock {
    /// CLOCK_MONOTONIC at boot, in ns.
    base: u64,
    tsc_hz: u64,
    /// Wall clock at boot: (seconds since 1970, now_ns then).
    wall: (i64, u64),
}
static CLOCK: KCell<Clock> = KCell::new(Clock { base: 0, tsc_hz: 0, wall: (0, 0) });

fn monotonic_ns() -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

fn init_clock() {
    let c = CLOCK.get();
    c.base = monotonic_ns();
    // Tasks read the TSC themselves (rdtsc works in a Linux process), so
    // measure its rate: 20 ms is plenty for `ping`'s cycle counts.
    let (t0, n0) = (rdtsc(), monotonic_ns());
    while monotonic_ns() - n0 < 20_000_000 {}
    let (t1, n1) = (rdtsc(), monotonic_ns());
    c.tsc_hz = ((t1 - t0) as u128 * 1_000_000_000 / (n1 - n0) as u128) as u64;
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    c.wall = (secs, now_ns().max(1));
}

/// Nanoseconds since boot.
pub fn now_ns() -> u64 {
    monotonic_ns() - CLOCK.get().base
}

pub fn rdtsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

pub fn tsc_hz() -> u64 {
    CLOCK.get().tsc_hz
}

/// The host's clock at boot: (seconds since 1970, `now_ns` then).
pub fn wall() -> (i64, u64) {
    CLOCK.get().wall
}

/// When the one-shot timer goes off (`now_ns`), if it is armed.
static TIMER_AT: KCell<Option<u64>> = KCell::new(None);

pub fn timer_arm(ns: u64) {
    *TIMER_AT.get() = Some(now_ns().saturating_add(ns));
}

pub fn random() -> u64 {
    let mut v = 0u64;
    unsafe { libc::getrandom(&mut v as *mut u64 as *mut libc::c_void, 8, 0) };
    v
}

// ---------------------------------------------------------------------------
// Interrupts: a little PIC for the 16 ISA lines (only the UART's is ever
// raised), and the timer
// ---------------------------------------------------------------------------

pub const IRQ_BASE: u64 = 32;
pub const TIMER_VECTOR: u64 = 48;

struct Pic {
    /// Bit n: IRQ n is masked.
    mask: u16,
}
static PIC: KCell<Pic> = KCell::new(Pic { mask: 0xFFFF });

pub fn irq_enable(irq: u8) -> bool {
    if irq >= 16 {
        return false;
    }
    irq_unmask(irq);
    true
}
pub fn sci_enable(_irq: u8) -> bool {
    false
}
pub fn irq_is_level(_irq: u8) -> bool {
    false
}
pub fn irq_mask(irq: u8) {
    PIC.get().mask |= 1 << irq;
}
pub fn irq_unmask(irq: u8) {
    PIC.get().mask &= !(1 << irq);
}
pub fn irq_spurious(_irq: u8) -> bool {
    false
}
pub fn irq_eoi(_irq: u8) {}
pub fn lapic_eoi() {}
pub fn lapic_id() -> u32 {
    0
}

/// The interrupt to take now, if any: the timer if it is due, else an
/// unmasked device line that is raised.
fn pending_interrupt() -> Option<u64> {
    let t = TIMER_AT.get();
    if t.is_some_and(|at| now_ns() >= at) {
        *t = None;
        return Some(TIMER_VECTOR);
    }
    // A masked line stays raised until it is unmasked.
    let irq = uart::IRQ;
    if PIC.get().mask & (1 << irq) != 0 || !uart::take_irq() {
        return None;
    }
    Some(IRQ_BASE + irq as u64)
}

/// Wait for something to happen: a message from `proc` (the running task's
/// process, if one is running), an interrupt, or input. Returns the
/// interrupt vector if it was an interrupt, None if `proc` has something.
fn wait_event(proc: Option<i32>) -> Option<u64> {
    loop {
        if let Some(v) = pending_interrupt() {
            return Some(v);
        }
        uart::flush();
        let timeout = match *TIMER_AT.get() {
            Some(at) => (at.saturating_sub(now_ns()).div_ceil(1_000_000)).min(i32::MAX as u64) as i32,
            None => -1,
        };
        let mut fds = [libc::pollfd { fd: -1, events: libc::POLLIN, revents: 0 }; 2];
        fds[0].fd = proc.unwrap_or(-1);
        fds[1].fd = uart::input_fd();
        let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, timeout) };
        if n < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            panic!("poll: {}", std::io::Error::last_os_error());
        }
        if n > 0 && fds[1].revents != 0 {
            uart::input_ready();
        }
        if n > 0 && fds[0].revents != 0 {
            return None;
        }
    }
}

/// The idle task's wait: handle the next interrupt, as the CPU would after
/// `hlt`.
pub fn idle() {
    let vector = wait_event(None).expect("no task process to wait for");
    let mut tf = TrapFrame { vector, cs: KCODE, ss: KDATA, ..Default::default() };
    trap::trap_handler(&mut tf);
}

/// The kernel never runs with "interrupts on": they are only taken while
/// waiting (`idle`, or while a task runs).
pub fn disable_interrupts() {}

#[allow(dead_code)] // the panic hook exits (boot.rs)
pub fn halt() -> ! {
    uart::flush();
    boot::exit(1)
}

/// QEMU's `isa-debug-exit` convention: the process exits with
/// `(code << 1) | 1`, as QEMU would (the tests look for it).
pub fn qemu_exit(code: u8) {
    uart::flush();
    boot::exit(((code as i32) << 1) | 1)
}

// ---------------------------------------------------------------------------
// Tasks, kernel stacks
// ---------------------------------------------------------------------------

/// Kernel code here calls into the C library, so it gets more stack than
/// on the bare machine.
pub const KSTACK_SIZE: usize = 64 * 1024;

unsafe extern "C" {
    fn um_trap_return();
    pub fn switch_context(old_rsp: *mut u64, new_rsp: u64);
}

pub fn user_frame(entry: u64, rsp: u64) -> TrapFrame {
    TrapFrame { rip: entry, cs: UCODE, rflags: 0x202, rsp, ss: UDATA, ..Default::default() }
}

/// A kernel stack that `switch_context` "returns" from into
/// `um_trap_return`, which runs the task (`process::run_user`) with `tf`.
pub fn init_user_kstack(top: u64, tf: TrapFrame) -> u64 {
    let tf_addr = top - size_of::<TrapFrame>() as u64;
    unsafe {
        (tf_addr as *mut TrapFrame).write(tf);
        push_switch_frame(tf_addr, um_trap_return as *const () as u64)
    }
}

/// A kernel stack that starts `f` (the idle task).
pub fn init_kernel_kstack(top: u64, f: extern "C" fn() -> !) -> u64 {
    // `f` is entered as if called: the stack 16-byte aligned before the
    // return address.
    unsafe { push_switch_frame(top - 8, f as *const () as u64) }
}

/// Below `sp`: the return address `switch_context` returns to, and the six
/// callee-saved registers it pops.
unsafe fn push_switch_frame(sp: u64, ret: u64) -> u64 {
    let mut sp = sp - 8;
    unsafe {
        (sp as *mut u64).write(ret);
        for _ in 0..6 {
            sp -= 8;
            (sp as *mut u64).write(0);
        }
    }
    sp
}

/// `um_trap_return` lands here, on the task's kernel stack: run the task
/// until it traps, handle the trap, again. Never returns: the task's
/// end is a context switch away for good.
#[unsafe(no_mangle)]
extern "C" fn um_user_loop(tf: &mut TrapFrame) -> ! {
    loop {
        process::run_user(tf);
        trap::trap_handler(tf);
    }
}

/// Which task's address space is current (its top page table), as CR3
/// would say.
static CR3: KCell<u64> = KCell::new(0);

pub fn read_cr3() -> u64 {
    *CR3.get()
}
pub fn write_cr3(v: u64) {
    *CR3.get() = v;
}

/// The address of the last fault, for the trap handler.
static CR2: KCell<u64> = KCell::new(0);
pub fn read_cr2() -> u64 {
    *CR2.get()
}

/// Port I/O by the running task: allowed for drivers, as the TSS bitmap
/// allows it on x86_64.
static IO_ALLOWED: KCell<bool> = KCell::new(false);
pub fn set_io_allowed(allowed: bool) {
    *IO_ALLOWED.get() = allowed;
}
pub fn set_kernel_stack(_top: u64) {}

pub fn guard_page(va: u64) {
    unsafe { libc::mprotect(va as *mut libc::c_void, crate::mm::PAGE as usize, libc::PROT_NONE) };
}

// ---------------------------------------------------------------------------
// Memory
// ---------------------------------------------------------------------------

pub fn nx_enabled() -> bool {
    true
}
pub const RFLAGS_AC: u64 = 1 << 18;
pub fn smap_enabled() -> bool {
    false
}
#[inline(always)]
pub fn clac_on_entry() {}

/// Where the kernel finds user address `va` of the current task: in this
/// process's view of its address space (`process`).
pub fn user_addr(va: u64) -> u64 {
    process::user_addr(read_cr3(), va)
}

/// Nothing to lift: the views are the kernel's own memory.
#[inline(always)]
pub fn user_access<R>(f: impl FnOnce() -> R) -> R {
    f()
}

pub fn invlpg(va: u64) {
    // A page of an image copy went away: unmap it here too.
    if va >= IMAGE_VIRT {
        process::unmap_kernel_page(va);
    }
}
pub fn page_table_changed(pml4: u64) {
    process::page_table_changed(pml4);
}
pub fn kernel_page_mapped(va: u64, pa: u64) {
    process::map_kernel_page(va, pa);
}
/// Each task runs in a Linux process of its own, which Linux gives its own
/// FPU and SSE registers (and a restarted task a new process): nothing to
/// do here.
pub fn fpu_reset(_tid: usize) {}
pub fn fpu_switch(_to: usize) {}
pub fn tls_reset(_tid: usize) {}
pub fn tls_switch(_to: usize) {}
pub fn tls_set(_tid: usize, _base: u64) -> bool {
    false
}

pub fn thread_gone(pml4: u64, tid: usize) {
    process::thread_gone(pml4, tid);
}

pub fn address_space_freed(pml4: u64) {
    process::address_space_freed(pml4);
}
