//! ulib: the user-space runtime. System call wrappers, a console client,
//! port I/O for drivers, the heap (`alloc`), and the program entry/panic
//! glue.
#![no_std]

/// `Vec`, `Box`, `String` and the rest, on ulib's heap (`heap`).
pub extern crate alloc;

pub use abi::*;

pub mod console;
pub mod heap;
pub mod proto;
pub mod thread;

/// What depends on the CPU: the system call instruction, the time stamp
/// counter, port I/O.
#[cfg_attr(target_arch = "x86_64", path = "arch/x86_64.rs")]
mod arch;
pub use arch::{io, rdtsc, syscall3};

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

/// Block for at least `ms` milliseconds (`TIMEOUT_NEVER`: for good).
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

/// The slot of my handle called `name` (see `handle_name`), or 0 if I have
/// none by that name (0 is never a handle: using it fails with
/// `E_BADHANDLE`).
pub fn handle(name: &str) -> u64 {
    let r = syscall(SYS_HANDLE_FIND, handle_name(name), 0);
    if is_err(r) { 0 } else { r }
}

/// A handle my spawner gave me for what the app is: `name` (`display`,
/// `root`, `data`, `files`: how the shell names them, `docs/apps.md`), or,
/// for a program started from glaze with `+h`, the `n`th of those (`argN`).
/// 0 if I have none.
pub fn app_handle(name: &str, n: usize) -> u64 {
    match handle(name) {
        0 => handle(["arg0", "arg1", "arg2", "arg3", "arg4", "arg5", "arg6", "arg7", "arg8"].get(n).copied().unwrap_or("")),
        h => h,
    }
}

/// The handle that is the permission `name` (`kx::PERMISSIONS`), if I was
/// given it: `network` is `net`, `documents` is `documents`, `disk`,
/// `power` is `acpi`, `clock` is `time`, `random` is `rng`. `None` if the
/// shell didn't grant it (or it isn't a handle: `start-programs`).
pub fn permission(name: &str) -> Option<u64> {
    let handle_name = match name {
        "network" => "net",
        "documents" | "disk" => name,
        "power" => "acpi",
        "clock" => "time",
        "random" => "rng",
        _ => return None,
    };
    Some(handle(handle_name)).filter(|&h| h != 0)
}

static SERVICE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The owner handle of my own endpoint (`self`), which a server receives
/// on.
pub fn service() -> u64 {
    SERVICE.load(core::sync::atomic::Ordering::Relaxed)
}

/// Before `main`: find `self` and `console` (where `print!` goes).
#[doc(hidden)]
pub fn start() {
    SERVICE.store(handle("self"), core::sync::atomic::Ordering::Relaxed);
    console::start(handle("console"));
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
    exit_with(0)
}

/// End this task with exit status `code` (0-255), which `task_wait` returns.
pub fn exit_with(code: u8) -> ! {
    syscall(SYS_EXIT, code as u64, 0);
    unreachable!()
}

/// Post notification `bits` on the endpoint behind client handle `h`
/// (`R_SEND`); never blocks. Its owner gets them all in one message
/// (`IRQ_BADGE | NOTIFY_IRQ`, the bits in `args[0]`).
pub fn notify(h: u64, bits: u64) -> u64 {
    syscall(SYS_NOTIFY, h, bits)
}

/// Arm the timer of the endpoint behind owner handle `h`: a message
/// (`IRQ_BADGE | TIMER_IRQ`, the ticks in `args[0]`) after `first_us`
/// microseconds, then every `period_us` (0: once).
pub fn timer(h: u64, first_us: u64, period_us: u64) -> u64 {
    syscall3(SYS_TIMER, h, first_us, period_us)
}

/// Disarm the timer of the endpoint behind owner handle `h`.
pub fn timer_off(h: u64) -> u64 {
    syscall3(SYS_TIMER, h, TIMEOUT_NEVER, 0)
}

/// A new endpoint speaking `PROTOCOLS[protocol]`; returns an owner handle.
pub fn ep_create(protocol: u64) -> u64 {
    syscall(SYS_EP_CREATE, protocol, 0)
}

// Rights by name (glaze's `dup`/`mint` and `handles`, and `/etc/init`).

/// Generic rights, then protocol rights by protocol (bit 8 is the console's
/// POWER and the pipe's WIRE). A memory handle's rights are WRITE (bit 8,
/// found as fs's) and REVOKE (listed here as "memory"'s); a task handle's
/// are WAIT and KILL (listed as "task"'s).
pub const RIGHT_NAMES: [(u64, &str); 6] =
    [(R_SEND, "send"), (R_CALL, "call"), (R_RECV, "recv"), (R_MINT, "mint"), (R_GRANT, "grant"), (R_TRACE, "trace")];
pub const PROTOCOL_RIGHTS: [(&str, u64, &str); 15] = [
    ("console", proto::console::R_POWER, "POWER"),
    ("console", proto::console::R_INPUT, "INPUT"),
    ("console", proto::console::R_SCREEN, "SCREEN"),
    ("pipe", proto::pipe::R_WIRE, "WIRE"),
    ("acpi", proto::acpi::R_POWER, "POWER"),
    ("fs", proto::fs::R_WRITE, "WRITE"),
    ("block", proto::block::R_WRITE, "WRITE"),
    ("disk", proto::disk::R_WRITE, "WRITE"),
    ("names", proto::names::R_REGISTER, "REGISTER"),
    ("time", proto::time::R_SET, "SET"),
    ("input", proto::input::R_FEED, "FEED"),
    ("display", proto::display::R_SHOW, "SHOW"),
    ("memory", R_MEM_REVOKE, "REVOKE"),
    ("task", R_TASK_WAIT, "WAIT"),
    ("task", R_TASK_KILL, "KILL"),
];

/// Rights by name ("call grant POWER"); "none" for no rights.
pub fn parse_rights<'a>(names: impl Iterator<Item = &'a str>) -> Option<u64> {
    let mut rights = 0;
    for n in names {
        if n == "none" {
            continue;
        }
        rights |= RIGHT_NAMES
            .iter()
            .find(|(_, s)| s.eq_ignore_ascii_case(n))
            .map(|r| r.0)
            .or_else(|| PROTOCOL_RIGHTS.iter().find(|(_, _, s)| s.eq_ignore_ascii_case(n)).map(|r| r.1))?;
    }
    Some(rights)
}

/// Start a task (see `SpawnArgs`); returns a task handle.
pub fn spawn(a: &SpawnArgs) -> u64 {
    syscall(SYS_SPAWN, a as *const _ as u64, 0)
}

/// Fill in `SpawnArgs` for `image`, named `name`, with argument string `args`.
pub fn spawn_args(image: &[u8], name: &str, args: &[u8]) -> SpawnArgs {
    let mut a = SpawnArgs::new();
    a.image = image.as_ptr() as u64;
    a.image_len = image.len() as u64;
    let n = name.len().min(15);
    a.name[..n].copy_from_slice(&name.as_bytes()[..n]);
    let n = args.len().min(ARGS_MAX);
    a.args[..n].copy_from_slice(&args[..n]);
    a.args_len = n as u64;
    a
}

/// Wait up to `ms` milliseconds for the task behind `h` to end; returns its
/// exit status (`E_TIMEOUT` if it is still running).
pub fn task_wait(h: u64, ms: u64) -> u64 {
    syscall(SYS_TASK_WAIT, h, ms)
}

pub fn task_kill(h: u64) -> u64 {
    syscall(SYS_TASK_KILL, h, 0)
}

/// The argument string this task was spawned with (copied into `buf`).
pub fn task_args(buf: &mut [u8]) -> &[u8] {
    let n = syscall(SYS_TASK_ARGS, buf.as_mut_ptr() as u64, buf.len() as u64);
    &buf[..(n as usize).min(buf.len())]
}

/// Bytes of the initial ramdisk from `offset` on; returns how many.
pub fn initrd_read(offset: u64, buf: &mut [u8]) -> u64 {
    syscall3(SYS_INITRD_READ, offset, buf.as_mut_ptr() as u64, buf.len() as u64)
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

/// Take the serial port over from the kernel's log (see `SYS_KLOG_SERIAL`):
/// returns the log cursor to relay from.
pub fn klog_serial(h: u64) -> u64 {
    syscall(SYS_KLOG_SERIAL, h, 0)
}

/// Nanoseconds since boot.
pub fn now_ns() -> u64 {
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    si.uptime_ns
}

/// The `index`th PCI device, or E_INVAL past the last one. Anyone may ask.
pub fn pci_info(index: u64, info: &mut hw::pci::PciInfo) -> u64 {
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
pub fn dma_alloc(pages: u64, buf: &mut hw::pci::DmaBuf) -> u64 {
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

/// Declare the program's `main`: `ulib::entry!(main);`
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        #[unsafe(link_section = ".text._start")]
        pub extern "C" fn _start() -> ! {
            $crate::start();
            $main();
            $crate::exit()
        }
    };
}

/// Why setting a device up failed, and a value that says more (a status,
/// an error code, a size).
#[derive(Clone, Copy, Debug)]
pub struct Fail(pub &'static str, pub u64);

/// The exit status of a task that panicked (Rust's own for a panic).
pub const EXIT_PANIC: u8 = 101;

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("panic: {}", info);
    exit_with(EXIT_PANIC)
}

/// Named by the unwind tables of the prebuilt `core` and `alloc`, which are
/// built for unwinding; kiln's programs abort on panic instead (the panic
/// handler ends the task), so neither is ever called.
#[unsafe(no_mangle)]
extern "C" fn rust_eh_personality() {}

/// Called by the clean-up code of the prebuilt `alloc` to carry on
/// unwinding: never, as above.
#[unsafe(no_mangle)]
extern "C" fn _Unwind_Resume() -> ! {
    exit_with(EXIT_PANIC)
}

/// Reading whole files from the fs server, for loading programs.
pub mod files {
    use crate::proto::fs;
    use crate::*;

    /// Read the file at `path` (relative to directory handle `dir`) into
    /// `buf`; returns its length. `E_NOSPACE` if it doesn't fit, `E_INVAL`
    /// for a directory.
    pub fn read(dir: u64, path: &str, buf: &mut [u8]) -> Result<usize, u64> {
        let (h, st) = fs::open(dir, path).map_err(|e| e.code)?;
        let r = read_open(h, &st, buf);
        handle_close(h);
        r
    }

    fn read_open(h: u64, st: &fs::Stat, buf: &mut [u8]) -> Result<usize, u64> {
        if st.kind != abi::fs::KIND_FILE {
            return Err(E_INVAL);
        }
        let size = st.size as usize;
        if size > buf.len() {
            return Err(E_NOSPACE);
        }
        let mut off = 0;
        while off < size {
            let end = (off + MSG_DATA).min(size);
            let n = fs::read(h, off as u64, &mut buf[off..end]).map_err(|e| e.code)?;
            if n == 0 {
                break;
            }
            off += n;
        }
        Ok(off)
    }
}

/// A memory object of `pages` zeroed pages; returns a handle to it (with
/// `R_GRANT`, `R_MEM_WRITE` and `R_MEM_REVOKE`) or an error.
pub fn mem_create(pages: u64) -> u64 {
    syscall(SYS_MEM_CREATE, pages, 0)
}

/// Map the whole memory object behind handle `h`; returns its address or an
/// error.
pub fn mem_map(h: u64) -> u64 {
    syscall3(SYS_MEM_MAP, h, 0, 0)
}

/// Map pages `first..first + pages` of the memory object behind `h`
/// (`pages` 0: to its end); returns their address or an error.
pub fn mem_map_part(h: u64, first: u64, pages: u64) -> u64 {
    syscall3(SYS_MEM_MAP, h, first, pages)
}

/// Take the object behind `h` back from everyone else: their mappings go,
/// and their handles (and my other ones) are revoked. Returns how many
/// mappings were taken back, or an error.
pub fn mem_revoke(h: u64) -> u64 {
    syscall(SYS_MEM_REVOKE, h, 0)
}

pub fn mem_unmap(va: u64) -> u64 {
    syscall(SYS_MEM_UNMAP, va, 0)
}

/// The test pattern glaze's `mem` command and `hello shm` agree on: word
/// `i` of an object of `pages` pages.
pub fn mem_pattern(pages: u64, i: u64) -> u64 {
    (i + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) ^ pages
}
