//! kiln: a small microkernel, for x86_64 PCs and as a Linux process (see
//! `arch/`).
//!
//! The kernel only provides
//!   * address spaces (per-task page tables, user/kernel isolation),
//!   * preemptive round-robin scheduling,
//!   * synchronous IPC (send / recv / call / reply),
//!   * interrupt delivery to user-space drivers as IPC messages,
//!   * I/O-port access for driver tasks (TSS I/O permission bitmap).
//!
//! Everything else (console, keyboard, framebuffer, the glaze shell) is a user task.
//!
//! Concurrency model: single CPU, and the kernel always runs with interrupts
//! disabled (all IDT entries are interrupt gates), except in the idle task.
//! That is why the global state below can live in plain `KCell`s.
// The bare-metal kernel has no standard library; user mode (`arch/um`) is
// a Linux program and uses it for its system calls.
#![cfg_attr(target_os = "none", no_std)]
#![cfg_attr(target_os = "none", no_main)]

#[macro_use]
mod platform;
mod shm;
mod arch;
mod boot;
mod cap;
mod mm;
mod syscall;
mod task;
mod trace;

use platform::{acpi, fbcon, pci, serial};
use abi::{BOOTINFO_MAGIC, BOOTINFO_VERSION, BootInfo};
use core::cell::UnsafeCell;

/// Global kernel state cell. Sound only under the model described above
/// (one CPU, no preemption inside the kernel); callers must not hold two
/// overlapping `&mut` from the same cell across a context switch.
pub struct KCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for KCell<T> {}
impl<T> KCell<T> {
    pub const fn new(v: T) -> Self {
        KCell(UnsafeCell::new(v))
    }
    #[allow(clippy::mut_from_ref)]
    pub fn get(&self) -> &mut T {
        unsafe { &mut *self.0.get() }
    }
}

/// The x86_64 loader's entry point: it jumps here with the boot info.
#[cfg(target_os = "none")]
#[unsafe(no_mangle)]
pub extern "sysv64" fn _start(bi: &'static BootInfo) -> ! {
    kernel_main(bi)
}

/// User mode: a Linux program (see `arch/um`).
#[cfg(target_os = "linux")]
fn main() {
    arch::um::main()
}

/// The kernel proper, once the architecture's boot code has the boot info.
pub fn kernel_main(bi: &'static BootInfo) -> ! {
    // Before anything else, tell a machine without serial that the kernel
    // is running: a green square after the loader's (see kiln-boot's
    // `progress`). fbcon::init clears the screen a moment later.
    if bi.magic == BOOTINFO_MAGIC && bi.version == BOOTINFO_VERSION {
        fbcon::progress_square(&bi.fb, 6, 0x40C060);
    }
    serial::init();
    kprintln!();
    kprintln!("kiln: microkernel booting");
    if bi.magic != BOOTINFO_MAGIC {
        panic!("bad boot info magic {:#x}", bi.magic);
    }
    if bi.version != BOOTINFO_VERSION {
        panic!(
            "boot info version {} from the loader, but this kernel needs {}: BOOTX64.EFI and kernel.elf are from different builds",
            bi.version, BOOTINFO_VERSION
        );
    }
    // From here on the log is on the screen too (the loader of this version
    // has mapped the framebuffer for us).
    fbcon::init(&bi.fb);
    kinfo!(
        "kiln: framebuffer {}x{}, kernel log on screen until the console starts",
        bi.fb.width, bi.fb.height
    );
    kinfo!(
        "kiln: kernel image at {:#x} (phys {:#x}, {} KiB), {} boot modules",
        bi.kernel_virt, bi.kernel_phys, bi.kernel_pages * 4, bi.module_count
    );
    acpi::init(bi.rsdp);
    arch::init();
    mm::init(bi);
    pci::init(); // before any task: it maps configuration space into the kernel half
    task::init(bi);
    task::start()
}

#[cfg(target_os = "none")]
#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    static PANICKING: KCell<bool> = KCell::new(false);
    serial::reclaim(); // to the UART directly: the console may never relay it
    if !core::mem::replace(PANICKING.get(), true) {
        // A machine without a serial port shows the panic only on screen.
        fbcon::take_over();
        kprintln!("\n*** KERNEL PANIC: {}", info);
    } else {
        // A panic while panicking (in the framebuffer code, say): serial only.
        fbcon::release();
        kprintln!("\n*** KERNEL PANIC (nested): {}", info);
    }
    // Under `make test`, end the run now (QEMU exit status 33) instead of
    // leaving the harness to wait for its timeout.
    arch::qemu_exit(0x10);
    arch::halt()
}
