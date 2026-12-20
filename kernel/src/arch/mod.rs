//! The architecture layer: everything that depends on the machine kiln runs
//! on, behind one module the rest of the kernel names as `crate::arch`.
//!
//! As in Linux, each architecture has its own directory:
//!
//!   * `x86_64/`: a PC booted through UEFI (the loader in `boot/`): GDT,
//!     TSS, IDT, `syscall`/`sysret`, the PIC, I/O APICs and local APIC, the
//!     TSC and APIC timer, the CMOS clock, port I/O, the COM1 UART, and
//!     reset and power-off.
//!   * `um/`: "user mode", kiln as an ordinary Linux process (like Linux's
//!     own `arch/um`). The same x86_64 user programs run, each in a Linux
//!     process of its own; the kernel's view of the machine (memory, the
//!     timer, a UART on the terminal) is emulated with Linux system calls.
//!
//! The one chosen is the build target's: `x86_64-unknown-none` is the bare
//! machine, `x86_64-unknown-linux-gnu` (`make um`) is user mode.
//!
//! What an architecture provides (by name, from its `mod.rs`):
//!
//!   * `init()`, after the boot info is checked and before memory is set up.
//!   * Time: `now_ns`, `timer_arm` (a one-shot alarm, delivered as
//!     `TIMER_VECTOR`), `rdtsc`, `tsc_hz`, and `wall` (the wall clock at boot).
//!   * Interrupts: `IRQ_BASE`, the `irq_*` controls, `lapic_eoi`, `lapic_id`,
//!     `sci_enable`, `ioapic_mode`.
//!   * Tasks: `TrapFrame` (a task's saved user registers, with syscall
//!     accessors), `user_frame` (a new task's first frame),
//!     `init_user_kstack` and `init_kernel_kstack`,
//!     `switch_context` (one kernel stack to another), `set_kernel_stack`,
//!     `set_io_allowed`, `KSTACK_SIZE`, `guard_page`, `disable_interrupts`,
//!     `idle` (wait for an interrupt, in the idle task), and the user FPU
//!     state: `fpu_reset` (a task starts with clean registers) and
//!     `fpu_switch` (the next task's registers, on a task switch).
//!     and the thread pointer: `tls_reset`, `tls_switch` and `tls_set` (the
//!     FS base of x86_64; `um` has none and refuses `set_tls`).
//!   * Memory: `PHYS_OFFSET` (where the kernel sees physical memory),
//!     `IMAGE_VIRT` (the window for copies of task images),
//!     `read_cr3`/`write_cr3` (the current address space's top table),
//!     `invlpg`, `nx_enabled`, `user_addr` and `user_access` (the kernel's
//!     way into the current task's memory) and the hooks `page_table_changed`,
//!     `kernel_page_mapped`, `address_space_freed` and `thread_gone` (a
//!     thread's slot is freed while its address space lives on).
//!   * The PC platform devices the kernel uses: port I/O (`inb`...`outl`),
//!     the early console (`console_init`, `console_putc`), and `power`.
//!   * `random`, `halt` (stop for good), `qemu_exit`, `BARE_METAL`.
//!
//! Still x86-shaped outside this directory: the page-table format in
//! `mm.rs` (user mode keeps x86_64's, in software), the MSI message format
//! in `platform/pci.rs`, and the boot loader in `boot/`.

#[cfg(target_os = "none")]
mod x86_64;
#[cfg(target_os = "none")]
pub use x86_64::*;

#[cfg(target_os = "linux")]
pub mod um;
#[cfg(target_os = "linux")]
pub use um::*;
