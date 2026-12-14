//! A task's Linux process: `kiln --um-task <socket> <memfd>`, started by the
//! kernel (`process.rs`) for each address space.
//!
//! It runs the task's x86_64 code as it is, in the window of addresses kiln
//! gives user space, and hands every trap back to the kernel:
//!
//!   * system calls: Linux's syscall user dispatch makes each `syscall`
//!     instruction outside one small region (`um_sigreturn`, below) raise
//!     SIGSYS instead of reaching Linux;
//!   * faults: SIGSEGV, SIGBUS, SIGILL, SIGFPE and SIGTRAP, with the x86
//!     trap number, error code and fault address Linux saw;
//!   * port I/O (`in`, `out`): a #GP (SIGSEGV), decoded here, which the
//!     kernel emulates for drivers (`ports.rs`).
//!
//! The handlers run on their own stack. Each sends the trap and the
//! registers, waits for the registers to go on with (and new mappings, if
//! the page tables changed), and returns into the task with them.

use super::process::{clear_window, map_runs};
use super::{TrapFrame, UCODE, UDATA, USER_WINDOW};

/// The first argument that makes this program a task's process.
pub const TASK_ARG: &str = "--um-task";

pub const EV_START: u64 = 0;
pub const EV_SYSCALL: u64 = 1;
pub const EV_FAULT: u64 = 2;
pub const EV_PORT_IO: u64 = 3;

/// A trap, from the task's process to the kernel.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Event {
    pub kind: u64,
    /// For EV_FAULT: the x86 exception vector, error code and fault
    /// address. For EV_PORT_IO, `addr` is port | size << 16 | write << 24 |
    /// instruction length << 32.
    pub trapno: u64,
    pub err: u64,
    pub addr: u64,
    pub regs: TrapFrame,
}

/// A run of pages to map: `len` bytes of physical memory at `pa`, at `va`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Run {
    pub va: u64,
    pub pa: u64,
    pub len: u64,
    pub prot: u64,
}

pub const MAX_RUNS: usize = 2048;

/// The kernel's answer: the registers to go on with, and the address
/// space's mappings (`runs` of `run`) if they changed (else `runs` is
/// u64::MAX). Only the used part of `run` is sent.
#[repr(C)]
pub struct Resume {
    pub regs: TrapFrame,
    pub runs: u64,
    pub run: [Run; MAX_RUNS],
}
pub const RESUME_SIZE: usize = size_of::<Resume>();

impl Resume {
    pub const EMPTY: Resume = Resume {
        regs: TrapFrame {
            r15: 0, r14: 0, r13: 0, r12: 0, r11: 0, r10: 0, r9: 0, r8: 0, rbp: 0, rdi: 0, rsi: 0,
            rdx: 0, rcx: 0, rbx: 0, rax: 0, vector: 0, error: 0, rip: 0, cs: 0, rflags: 0, rsp: 0, ss: 0,
        },
        runs: 0,
        run: [Run { va: 0, pa: 0, len: 0, prot: 0 }; MAX_RUNS],
    };
}

// Linux's syscall user dispatch (prctl PR_SET_SYSCALL_USER_DISPATCH).
const PR_SET_SYSCALL_USER_DISPATCH: i32 = 59;
const PR_SYS_DISPATCH_ON: u64 = 1;
const DISPATCH_ALLOW: u8 = 0;
const DISPATCH_BLOCK: u8 = 1;
const SA_RESTORER: u64 = 0x0400_0000;

/// The selector byte Linux reads on every system call: BLOCK while the
/// task runs, ALLOW while the handlers do.
static mut SELECTOR: u8 = DISPATCH_ALLOW;
static mut SOCK: i32 = -1;
static mut MEM: i32 = -1;
static mut STARTED: bool = false;
static mut RESUME: Resume = Resume::EMPTY;

// The one place a `syscall` instruction always reaches Linux: the signal
// return, which runs after the handler has set the selector back to BLOCK.
core::arch::global_asm!(
    ".section .text",
    ".global um_sigreturn",
    "um_sigreturn:",
    "    mov eax, 15", // rt_sigreturn
    "    syscall",
    // Linux checks the address after the instruction against the region.
    "    ud2",
    ".global um_sigreturn_end",
    "um_sigreturn_end:",
);
unsafe extern "C" {
    fn um_sigreturn();
    fn um_sigreturn_end();
}

/// The kernel's `struct sigaction` (with the restorer the C library would
/// otherwise put there, outside the allowed region).
#[repr(C)]
struct KernelSigaction {
    handler: usize,
    flags: u64,
    restorer: usize,
    mask: u64,
}

fn die(what: &str) -> ! {
    eprintln!("kiln: task process: {what}: {}", std::io::Error::last_os_error());
    unsafe { libc::_exit(127) }
}

pub fn task_main(args: &[String]) -> ! {
    let (Some(sock), Some(mem)) = (args.first().and_then(|a| a.parse().ok()), args.get(1).and_then(|a| a.parse().ok()))
    else {
        eprintln!("usage: kiln {TASK_ARG} <socket fd> <memfd> (the kernel starts these)");
        std::process::exit(2);
    };
    unsafe {
        SOCK = sock;
        MEM = mem;
        // Go when the kernel goes.
        libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL);
        if libc::getppid() == 1 {
            libc::_exit(0);
        }
    }
    // The user window: nothing else of this process may be there.
    let (lo, hi) = USER_WINDOW;
    let p = unsafe {
        libc::mmap(
            lo as *mut libc::c_void,
            (hi - lo) as usize,
            libc::PROT_NONE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | libc::MAP_FIXED_NOREPLACE,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED || p as u64 != lo {
        die("the user window is taken");
    }
    unsafe {
        // The handlers' stack.
        const ALT: usize = 256 * 1024;
        let st = libc::mmap(
            core::ptr::null_mut(),
            ALT,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        );
        if st == libc::MAP_FAILED {
            die("mmap");
        }
        let ss = libc::stack_t { ss_sp: st, ss_flags: 0, ss_size: ALT };
        if libc::sigaltstack(&ss, core::ptr::null_mut()) != 0 {
            die("sigaltstack");
        }
        for sig in [libc::SIGSYS, libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGTRAP] {
            let sa = KernelSigaction {
                handler: trap as *const () as usize,
                flags: (libc::SA_SIGINFO | libc::SA_ONSTACK) as u64 | SA_RESTORER,
                restorer: um_sigreturn as *const () as usize,
                mask: 0,
            };
            if libc::syscall(libc::SYS_rt_sigaction, sig, &sa as *const KernelSigaction, core::ptr::null_mut::<u8>(), 8) != 0 {
                die("rt_sigaction");
            }
        }
        let start = um_sigreturn as *const () as u64;
        let len = um_sigreturn_end as *const () as u64 - start;
        if libc::prctl(PR_SET_SYSCALL_USER_DISPATCH, PR_SYS_DISPATCH_ON, start, len, &raw mut SELECTOR) != 0 {
            die("syscall user dispatch (Linux 5.11 or later is needed)");
        }
        // Trap once, to be given the task's first registers.
        (&raw mut SELECTOR).write_volatile(DISPATCH_BLOCK);
        core::arch::asm!("syscall", in("rax") u64::MAX, lateout("rcx") _, lateout("r11") _);
    }
    die("the first trap returned")
}

/// Decode `in`/`out` at `rip`: (port, size, write, instruction length).
unsafe fn port_io(rip: u64, rdx: u64) -> Option<(u16, u8, bool, u64)> {
    let b = |i: u64| unsafe { ((rip + i) as *const u8).read_volatile() };
    let (wide16, at) = if b(0) == 0x66 { (true, 1) } else { (false, 0) };
    let op = b(at);
    let (port, len) = match op {
        0xE4..=0xE7 => (b(at + 1) as u16, at + 2),
        0xEC..=0xEF => (rdx as u16, at + 1),
        _ => return None,
    };
    let size = if op & 1 == 0 { 1 } else if wide16 { 2 } else { 4 };
    Some((port, size, op & 2 != 0, len))
}

extern "C" fn trap(sig: i32, info: *mut libc::siginfo_t, ctx: *mut libc::c_void) {
    unsafe {
        (&raw mut SELECTOR).write_volatile(DISPATCH_ALLOW);
        let g = &mut (*(ctx as *mut libc::ucontext_t)).uc_mcontext.gregs;
        let r = |i: i32| g[i as usize] as u64;
        let mut regs = TrapFrame {
            r15: r(libc::REG_R15),
            r14: r(libc::REG_R14),
            r13: r(libc::REG_R13),
            r12: r(libc::REG_R12),
            r11: r(libc::REG_R11),
            r10: r(libc::REG_R10),
            r9: r(libc::REG_R9),
            r8: r(libc::REG_R8),
            rbp: r(libc::REG_RBP),
            rdi: r(libc::REG_RDI),
            rsi: r(libc::REG_RSI),
            rdx: r(libc::REG_RDX),
            rcx: r(libc::REG_RCX),
            rbx: r(libc::REG_RBX),
            rax: r(libc::REG_RAX),
            vector: 0,
            error: 0,
            rip: r(libc::REG_RIP),
            cs: UCODE,
            rflags: r(libc::REG_EFL),
            rsp: r(libc::REG_RSP),
            ss: UDATA,
        };
        let trapno = r(libc::REG_TRAPNO);
        let mut ev = Event { kind: EV_FAULT, trapno, err: r(libc::REG_ERR), addr: r(libc::REG_CR2), regs };
        if sig == libc::SIGSYS && ((regs.rip - 2) as *const [u8; 2]).read_unaligned() == [0xCD, 0x80] {
            // `int 0x80`: Linux's 32-bit system call gate, but kiln's IDT has
            // no gate user mode may call there: #GP, error code "IDT entry
            // 0x80". Report it at the instruction, as the CPU would.
            ev.trapno = 13;
            ev.err = 0x80 << 3 | 2;
            ev.addr = 0;
            ev.regs.rip -= 2;
        } else if sig == libc::SIGSYS {
            if STARTED {
                // As the `syscall` instruction leaves them.
                ev.kind = EV_SYSCALL;
                ev.regs.rcx = regs.rip;
                ev.regs.r11 = regs.rflags;
            } else {
                STARTED = true;
                ev.kind = EV_START;
            }
        } else if sig == libc::SIGSEGV && trapno == 13 {
            if let Some((port, size, write, len)) = port_io(regs.rip, regs.rdx) {
                ev.kind = EV_PORT_IO;
                ev.addr = port as u64 | (size as u64) << 16 | (write as u64) << 24 | len << 32;
            }
        } else if sig != libc::SIGSEGV {
            // Not a fault the CPU took (a signal someone sent): a #GP.
            if (*info).si_code <= 0 {
                ev.trapno = 13;
                ev.err = 0;
            }
            ev.addr = (*info).si_addr() as u64;
        }
        let n = libc::send(SOCK, &ev as *const Event as *const libc::c_void, size_of::<Event>(), libc::MSG_NOSIGNAL);
        if n != size_of::<Event>() as isize {
            libc::_exit(0); // the kernel is gone
        }
        let msg = &mut *(&raw mut RESUME);
        let n = libc::recv(SOCK, msg as *mut Resume as *mut libc::c_void, RESUME_SIZE, 0);
        if n < (size_of::<TrapFrame>() + 8) as isize {
            libc::_exit(0);
        }
        if msg.runs != u64::MAX {
            clear_window(0);
            if !map_runs(MEM, &msg.run[..msg.runs as usize], 0) {
                die("mapping the task's memory");
            }
        }
        regs = msg.regs;
        let mut w = |i: i32, v: u64| g[i as usize] = v as i64;
        w(libc::REG_R15, regs.r15);
        w(libc::REG_R14, regs.r14);
        w(libc::REG_R13, regs.r13);
        w(libc::REG_R12, regs.r12);
        w(libc::REG_R11, regs.r11);
        w(libc::REG_R10, regs.r10);
        w(libc::REG_R9, regs.r9);
        w(libc::REG_R8, regs.r8);
        w(libc::REG_RBP, regs.rbp);
        w(libc::REG_RDI, regs.rdi);
        w(libc::REG_RSI, regs.rsi);
        w(libc::REG_RDX, regs.rdx);
        w(libc::REG_RCX, regs.rcx);
        w(libc::REG_RBX, regs.rbx);
        w(libc::REG_RAX, regs.rax);
        w(libc::REG_RIP, regs.rip);
        w(libc::REG_RSP, regs.rsp);
        w(libc::REG_EFL, regs.rflags);
        (&raw mut SELECTOR).write_volatile(DISPATCH_BLOCK);
    }
}
