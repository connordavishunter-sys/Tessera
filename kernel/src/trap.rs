//! Trap dispatch: CPU exceptions, hardware IRQs and the system call gate.

use crate::arch::{self, IRQ_BASE};
use crate::{syscall, task};

core::arch::global_asm!(include_str!("trap.s"));

/// Register state pushed by `isr_common` (+ the CPU's interrupt frame).
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TrapFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error: u64,
    // Pushed by the CPU:
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

const EXCEPTIONS: [&str; 32] = [
    "divide error", "debug", "NMI", "breakpoint", "overflow", "bound range",
    "invalid opcode", "device not available", "double fault", "coprocessor overrun",
    "invalid TSS", "segment not present", "stack fault", "general protection fault",
    "page fault", "reserved", "x87 FP error", "alignment check", "machine check",
    "SIMD FP error", "virtualization", "control protection", "reserved", "reserved",
    "reserved", "reserved", "reserved", "reserved", "hypervisor injection",
    "VMM communication", "security", "reserved",
];

#[unsafe(no_mangle)]
extern "C" fn trap_handler(f: &mut TrapFrame) {
    match f.vector {
        0..=31 => exception(f),
        v if (IRQ_BASE..IRQ_BASE + 16).contains(&v) => irq((v - IRQ_BASE) as u8),
        0x80 => syscall::dispatch(f),
        _ => {} // APIC spurious
    }
}

fn exception(f: &mut TrapFrame) {
    let name = EXCEPTIONS[f.vector as usize];
    match f.vector {
        // NMI: a hardware/watchdog event, not caused by the interrupted code.
        // Log it and resume whoever was running.
        2 => {
            kprintln!("kiln: NMI at rip={:#x} (ignored)", f.rip);
            return;
        }
        // Double fault is an abort (running on the IST stack, state is not
        // resumable); machine check is a hardware error. Neither is the
        // interrupted task's fault, so don't blame it: stop the machine.
        8 | 18 => panic!("{name} at rip={:#x} cs={:#x} err={:#x}", f.rip, f.cs, f.error),
        _ => {}
    }
    let detail = if f.vector == 14 {
        let cr2 = arch::read_cr2();
        let why = match (f.error & 1 != 0, f.error & 2 != 0) {
            (true, false) => "protection violation on read",
            (true, true) => "protection violation on write",
            (false, false) => "read of unmapped page",
            (false, true) => "write to unmapped page",
        };
        Some((cr2, why))
    } else {
        None
    };

    if f.cs & 3 == 0 {
        if let Some((cr2, why)) = detail {
            panic!("{name} in kernel at rip={:#x}: {why} at {cr2:#x}", f.rip);
        }
        panic!("{name} in kernel at rip={:#x} err={:#x}", f.rip, f.error);
    }

    // A user task faulted: the kernel survives, the task dies.
    let tid = task::current();
    kprint!("kiln: task {} '{}' killed: {name} at rip={:#x}", tid, task::name(tid), f.rip);
    match detail {
        Some((cr2, why)) => kprintln!(" ({why} at {cr2:#x})"),
        None => kprintln!(" (error code {:#x})", f.error),
    }
    task::exit_current();
}

fn irq(n: u8) {
    if n == 7 || n == 15 {
        // Possibly spurious: check the PIC's in-service register.
        let (cmd, bit) = if n == 7 { (0x20, 7) } else { (0xA0, 7) };
        arch::outb(cmd, 0x0B);
        if arch::inb(cmd) & (1 << bit) == 0 {
            if n == 15 {
                arch::outb(0x20, 0x20); // master still saw the cascade
            }
            return;
        }
    }
    arch::pic_eoi(n);
    if n == 0 {
        task::timer_tick();
    } else {
        task::deliver_irq(n);
    }
}
