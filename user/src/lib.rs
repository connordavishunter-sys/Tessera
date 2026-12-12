//! ulib: the user-space runtime. System call wrappers, a console client,
//! port I/O for drivers, and the program entry/panic glue.
#![no_std]

pub use abi::*;

pub mod console;
pub mod font;

use core::arch::asm;

#[inline(always)]
pub fn syscall3(n: u64, a: u64, b: u64, c: u64) -> u64 {
    let ret;
    // `syscall` puts the return address in rcx and rflags in r11; the kernel
    // preserves every other register except rax.
    unsafe {
        asm!("syscall", inlateout("rax") n => ret, in("rdi") a, in("rsi") b, in("rdx") c,
             lateout("rcx") _, lateout("r11") _, options(nostack))
    };
    ret
}

#[inline(always)]
pub fn syscall(n: u64, a: u64, b: u64) -> u64 {
    syscall3(n, a, b, 0)
}

/// Send `m` through client handle `h`; blocks until the endpoint's owner
/// receives it.
pub fn send(h: u64, m: &Message) -> u64 {
    send_timeout(h, m, TIMEOUT_NEVER)
}

/// `send`, giving up with `E_TIMEOUT` after `ms` milliseconds (0: don't block).
pub fn send_timeout(h: u64, m: &Message, ms: u64) -> u64 {
    syscall3(SYS_SEND, h, m as *const _ as u64, ms)
}

/// Receive on the endpoint behind owner handle `h`. Returns a reply handle
/// if the message came from a `call` (answer it with `reply`), 0 for a
/// one-way send or an interrupt (`m.badge & IRQ_BADGE`), or an error.
pub fn recv(h: u64, m: &mut Message) -> u64 {
    recv_timeout(h, m, TIMEOUT_NEVER)
}

/// `recv`, giving up with `E_TIMEOUT` after `ms` milliseconds (0: don't block).
pub fn recv_timeout(h: u64, m: &mut Message, ms: u64) -> u64 {
    syscall3(SYS_RECV, h, m as *mut _ as u64, ms)
}

/// Send `m` through client handle `h` and wait for the reply, which
/// overwrites `m`.
pub fn call(h: u64, m: &mut Message) -> u64 {
    call_timeout(h, m, TIMEOUT_NEVER)
}

/// `call`, giving up with `E_TIMEOUT` if no reply came within `ms`
/// milliseconds (`ms` must be at least 1). A late reply is then dropped.
pub fn call_timeout(h: u64, m: &mut Message, ms: u64) -> u64 {
    syscall3(SYS_CALL, h, m as *mut _ as u64, ms)
}

/// Block for at least `ms` milliseconds.
pub fn sleep(ms: u64) {
    syscall(SYS_SLEEP, ms, 0);
}

/// Answer a call through the reply handle `recv` returned; uses it up.
/// Never blocks. `E_NOT_WAITING` if the caller gave up or died.
pub fn reply(r: u64, m: &Message) -> u64 {
    syscall(SYS_REPLY, r, m as *const _ as u64)
}

/// Free a handle slot. A server that won't answer a call closes its reply
/// handle.
pub fn handle_close(h: u64) -> u64 {
    syscall(SYS_HANDLE_CLOSE, h, 0)
}

/// Make a client handle for the endpoint behind owner handle `h`, with
/// `rights` (from `R_CLIENT`) and a badge the server will see. Returns its slot.
pub fn handle_mint(h: u64, rights: u64, badge: u64) -> u64 {
    syscall3(SYS_HANDLE_MINT, h, rights, badge)
}

/// Copy client handle `h` keeping at most `rights`. The copy has the same
/// badge and starts a fresh protocol session. Returns its slot.
pub fn handle_dup(h: u64, rights: u64) -> u64 {
    syscall(SYS_HANDLE_DUP, h, rights)
}

pub fn handle_info(h: u64, info: &mut HandleInfo) -> u64 {
    syscall(SYS_HANDLE_INFO, h, info as *mut _ as u64)
}

/// Turn tracing of the endpoint behind `h` on or off (needs `R_TRACE`).
/// Returns 1 if it was on, 0 if not, or an error.
pub fn trace(h: u64, on: bool) -> u64 {
    syscall(SYS_TRACE, h, on as u64)
}

/// Read the trace events of the endpoint behind `h` from sequence number
/// `cursor` on (`out.next` is the cursor for next time; `u64::MAX` skips to
/// the end).
pub fn trace_read(h: u64, cursor: u64, out: &mut TraceRead) -> u64 {
    syscall3(SYS_TRACE_READ, h, out as *mut _ as u64, cursor)
}

pub fn yield_now() {
    syscall(SYS_YIELD, 0, 0);
}

pub fn exit() -> ! {
    syscall(SYS_EXIT, 0, 0);
    unreachable!()
}

/// Bind IRQ `irq` to the endpoint behind owner handle `h`; it then arrives
/// there with badge `IRQ_BADGE | irq`. Drivers only.
pub fn irq_register(irq: u64, h: u64) -> u64 {
    syscall(SYS_IRQ_REGISTER, irq, h)
}

/// Where this program's image starts in memory. The kernel picks a new
/// random base each time it loads a task, and relocates the image's
/// pointers to match; this reads the address of the image's first byte.
pub fn image_base() -> u64 {
    unsafe extern "C" {
        static __image_base: u8; // defined by user/pie.ld
    }
    &raw const __image_base as u64
}

pub fn task_info(tid: u64, info: &mut TaskInfo) -> u64 {
    syscall(SYS_TASK_INFO, tid, info as *mut _ as u64)
}

pub fn sysinfo(info: &mut SysInfo) -> u64 {
    syscall(SYS_SYSINFO, info as *mut _ as u64, 0)
}

/// Reset (`POWER_RESET`, returns only on failure) or power off
/// (`POWER_OFF`): E_UNSUPPORTED if the kernel can't on this machine.
/// Drivers only.
pub fn power(op: u64) -> u64 {
    syscall(SYS_POWER, op, 0)
}

/// Copy the kernel's log, from byte `cursor` on, into `buf`. Returns the
/// number of bytes copied (0 at the end). Drivers only.
pub fn klog_read(cursor: u64, buf: &mut [u8]) -> u64 {
    syscall3(SYS_KLOG_READ, cursor, buf.as_mut_ptr() as u64, buf.len() as u64)
}

/// Nanoseconds since boot.
pub fn now_ns() -> u64 {
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    si.uptime_ns
}

/// The `index`th PCI device, or E_INVAL past the last one. Anyone may ask.
pub fn pci_info(index: u64, info: &mut abi::pci::PciInfo) -> u64 {
    syscall(SYS_PCI_INFO, index, info as *mut _ as u64)
}

/// Make device `index` this task's. PCI tasks only; E_PERM if another
/// task has it.
pub fn pci_claim(index: u64) -> u64 {
    syscall(SYS_PCI_CLAIM, index, 0)
}

/// Read `size` (1, 2 or 4) bytes of a claimed device's configuration space.
pub fn pci_config_read(index: u64, offset: u64, size: u64) -> u64 {
    syscall3(SYS_PCI_CONFIG_READ, index, offset, size)
}

/// Write `size` bytes; E_PERM for the BARs, ROM and MSI registers.
pub fn pci_config_write(index: u64, offset: u64, size: u64, value: u64) -> u64 {
    syscall3(SYS_PCI_CONFIG_WRITE, index, offset | size << 16, value)
}

/// Map memory BAR `bar` of a claimed device; returns its address.
pub fn pci_map_bar(index: u64, bar: u64) -> u64 {
    syscall(SYS_PCI_MAP_BAR, index, bar)
}

/// Deliver the claimed device's MSI to the endpoint owned through `h`;
/// returns the IRQ number in its messages' badge (`IRQ_BADGE | irq`).
pub fn pci_msi(index: u64, h: u64) -> u64 {
    syscall(SYS_PCI_MSI, index, h)
}

/// `pages` of zeroed, physically contiguous memory a device can reach.
pub fn dma_alloc(pages: u64, buf: &mut abi::pci::DmaBuf) -> u64 {
    syscall(SYS_DMA_ALLOC, pages, buf as *mut _ as u64)
}

/// More zeroed memory, after what `mem_alloc` gave before: returns its address.
pub fn mem_alloc(pages: u64) -> u64 {
    syscall(SYS_MEM_ALLOC, pages, 0)
}

/// Map physical memory the firmware describes (ACPI task only).
pub fn phys_map(addr: u64, len: u64) -> u64 {
    syscall(SYS_PHYS_MAP, addr, len)
}

/// One I/O port access of `size` bytes (ACPI task only); returns the value read.
pub fn port_io(port: u16, size: u8, write: bool, value: u64) -> u64 {
    syscall(SYS_PORT_IO, port as u64 | (size as u64) << 16 | (write as u64) << 24, value)
}

/// Configuration space of PCI function `bdf` by address (ACPI task only).
pub fn pci_addr_config(bdf: u16, offset: u16, size: u8, write: bool, value: u64) -> u64 {
    let arg = bdf as u64 | (offset as u64) << 16 | (size as u64) << 32 | (write as u64) << 40;
    syscall(SYS_PCI_ADDR_CONFIG, arg, value)
}

/// A level-triggered IRQ has been dealt with: let it through again.
pub fn irq_done(irq: u64) -> u64 {
    syscall(SYS_IRQ_DONE, irq, 0)
}

pub fn map_framebuffer(fb: &mut FbMapping) -> u64 {
    syscall(SYS_MAP_FRAMEBUFFER, fb as *mut _ as u64, 0)
}

pub fn rdtsc() -> u64 {
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// Port I/O. Only works in tasks the kernel granted I/O permission to.
pub mod io {
    use core::arch::asm;
    pub fn outb(port: u16, v: u8) {
        unsafe { asm!("out dx, al", in("dx") port, in("al") v, options(nomem, nostack)) };
    }
    pub fn outw(port: u16, v: u16) {
        unsafe { asm!("out dx, ax", in("dx") port, in("ax") v, options(nomem, nostack)) };
    }
    pub fn inb(port: u16) -> u8 {
        let v: u8;
        unsafe { asm!("in al, dx", in("dx") port, out("al") v, options(nomem, nostack)) };
        v
    }
}

/// Declare the program's `main`: `ulib::entry!(main);`
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        #[unsafe(link_section = ".text._start")]
        pub extern "C" fn _start() -> ! {
            $main();
            $crate::exit()
        }
    };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("panic: {}", info);
    exit()
}
