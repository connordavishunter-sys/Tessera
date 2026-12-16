//! Trap dispatch: CPU exceptions, hardware IRQs and the system call gate.

use crate::arch::{self, IRQ_BASE, TIMER_VECTOR};
use crate::{syscall, task};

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

/// The system call ABI (see `abi`): rax = number, rdi/rsi/rdx = arguments,
/// result in rax.
impl TrapFrame {
    pub fn syscall_nr(&self) -> u64 {
        self.rax
    }
    pub fn syscall_args(&self) -> (u64, u64, u64) {
        (self.rdi, self.rsi, self.rdx)
    }
    pub fn set_syscall_result(&mut self, v: u64) {
        self.rax = v;
    }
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
pub extern "C" fn trap_handler(f: &mut TrapFrame) {
    arch::clac_on_entry();
    match f.vector {
        0..=31 => exception(f),
        v if (IRQ_BASE..IRQ_BASE + 16).contains(&v) => irq((v - IRQ_BASE) as u8),
        v if (crate::platform::pci::MSI_VECTOR_BASE..crate::platform::pci::MSI_VECTOR_BASE + crate::platform::pci::MSI_SLOTS as u64).contains(&v) => {
            // MSI is edge triggered and always through the local APIC.
            arch::lapic_eoi();
            task::deliver_irq((crate::platform::pci::MSI_IRQ_BASE as u64 + v - crate::platform::pci::MSI_VECTOR_BASE) as u8);
        }
        TIMER_VECTOR => {
            arch::lapic_eoi();
            task::timer_interrupt();
        }
        0x80 => syscall::dispatch(f), // pushed by syscall_entry
        _ => {} // APIC spurious
    }
    // The log grew (a message above, say) and the console relays it: tell
    // it, now that waking a task is safe.
    task::notify_klog(true);
    // Whatever this trap changed (a task blocked with a timeout, one woke
    // up), set the one-shot timer for what is due next.
    task::program_timer();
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
        // A kernel stack overflow shows up here: the #PF on the guard page
        // can't push its frame onto the same stack. CR2 then points into the
        // guard. (The saved rip is undefined for a double fault.)
        8 => {
            let cr2 = arch::read_cr2();
            if let Some(tid) = task::stack_guard_owner(cr2) {
                panic!("kernel stack overflow in task {tid} '{}' (hit the guard page at {cr2:#x})", task::name(tid));
            }
            panic!("{name} (cr2={cr2:#x} err={:#x})", f.error);
        }
        18 => panic!("{name} at rip={:#x} cs={:#x} err={:#x}", f.rip, f.cs, f.error),
        _ => {}
    }
    let detail = if f.vector == 14 {
        let cr2 = arch::read_cr2();
        let (present, write) = (f.error & 1 != 0, f.error & 2 != 0);
        let kernel_on_user_page = f.cs & 3 == 0 && cr2 < crate::mm::USER_TOP && present;
        let why = if f.error & 8 != 0 {
            "reserved bit set in page table"
        } else if f.error & 0x10 != 0 {
            if !present {
                "instruction fetch from unmapped page"
            } else if kernel_on_user_page {
                "kernel instruction fetch from a user page (SMEP)"
            } else {
                "instruction fetch from non-executable page"
            }
        } else if kernel_on_user_page && arch::smap_enabled() && f.rflags & arch::RFLAGS_AC == 0 {
            // Outside user_access(), so SMAP faults whatever the page allows.
            if write { "kernel write to a user page (SMAP)" } else { "kernel read of a user page (SMAP)" }
        } else {
            match (present, write) {
                (true, false) => "protection violation on read",
                (true, true) => "protection violation on write",
                (false, false) => "read of unmapped page",
                (false, true) => "write to unmapped page",
            }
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
    task::exit_current(abi::EXIT_FAULT);
}

fn irq(n: u8) {
    if arch::irq_spurious(n) {
        return;
    }
    if crate::platform::acpi::fadt().is_some_and(|f| f.sci_irq == n as u16) {
        task::k().sci_irqs += 1;
    }
    if arch::irq_is_level(n) {
        // Still raised until the driver deals with the device: hold it.
        arch::irq_mask(n);
    }
    arch::irq_eoi(n);
    task::deliver_irq(n);
}
