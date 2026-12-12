//! ACPI: runs the firmware's AML with uACPI (third_party/uacpi), for power
//! off, the power button, the lid, AC and batteries.
//!
//! This file is uACPI's "kernel API": memory (a heap from `mem_alloc`),
//! firmware memory (`phys_map`), I/O ports (`port_io`), PCI configuration
//! space by address, the SCI (a level-triggered IRQ, arriving on its
//! endpoint, acknowledged with `irq_done`), time, and deferred work, run
//! from the main loop. uACPI is single-threaded here: its locks never
//! wait. The ACPI logic that uses uACPI's API is in C (user/acpi/glue.c);
//! this side turns what it reports into text, and acts on events: the
//! power button powers off, as on most systems.
#![no_std]
#![no_main]

use core::ffi::{c_char, c_void};
use core::fmt::Write;
use ulib::*;

ulib::entry!(main);

// uACPI's status codes we use.
const OK: u32 = 0;
const NOT_FOUND: u32 = 6;
const INVALID_ARGUMENT: u32 = 7;
const INTERNAL_ERROR: u32 = 10;
const TIMEOUT: u32 = 18;

// Events from glue.c.
const EV_POWER_BUTTON: u32 = 1;
const EV_LID: u32 = 2;
const EV_AC: u32 = 3;
const EV_BATTERY: u32 = 4;
const EV_EC_QUERY: u32 = 5;

/// Warnings and errors from uACPI printed on the console; the rest are
/// only counted (real firmware can have many).
const MAX_PRINTED_WARNINGS: u32 = 8;

unsafe extern "C" {
    fn kiln_acpi_start() -> u32;
    fn kiln_acpi_stage() -> *const c_char;
    fn kiln_acpi_info(out: *mut Info);
    fn kiln_acpi_battery(i: u32, out: *mut Battery) -> u32;
    fn kiln_acpi_poweroff() -> u32;
    fn uacpi_status_to_string(st: u32) -> *const c_char;
}

#[repr(C)]
#[derive(Default)]
struct Info {
    s5: u32,
    s5_a: u32,
    s5_b: u32,
    ssdts: u32,
    fixed_power_button: u32,
    power_button_device: u32,
    ec: u32,
    ec_data: u32,
    ec_cmd: u32,
    ec_gpe: u32,
    ec_queries: u32,
    ec_errors: u32,
    lid: u32,
    lid_open: u32,
    ac: u32,
    ac_online: u32,
    batteries: u32,
    notifications: u32,
    ecam_reads: u32,
    ecam_writes: u32,
    ecam_refused: u32,
}

#[repr(C)]
#[derive(Default)]
struct Battery {
    present: u32,
    unit_ma: u32,
    design: u32,
    full: u32,
    remaining: u32,
    rate: u32,
    voltage: u32,
    state: u32,
    model: [u8; 32],
}

/// A C string as &str (up to 128 bytes).
fn cstr<'a>(p: *const c_char) -> &'a str {
    if p.is_null() {
        return "";
    }
    let mut n = 0;
    while n < 128 && unsafe { *p.add(n) } != 0 {
        n += 1;
    }
    core::str::from_utf8(unsafe { core::slice::from_raw_parts(p as *const u8, n) }).unwrap_or("?")
}

fn status(st: u32) -> &'static str {
    cstr(unsafe { uacpi_status_to_string(st) })
}

/// The server's state. Single-threaded: uACPI calls back into it only from
/// inside calls this task makes.
struct State {
    heap: Heap,
    /// Firmware memory mapped so far: (physical start, end, address).
    maps: [(u64, u64, u64); 128],
    nmaps: usize,
    /// The SCI handler uACPI installed.
    sci: Option<(u32, extern "C" fn(*mut c_void) -> u32, *mut c_void)>,
    /// Deferred work (GPE methods, notifications).
    work: [(Option<extern "C" fn(*mut c_void)>, *mut c_void); 64],
    work_head: usize,
    work_len: usize,
    /// Events for the main loop.
    events: [(u32, u64); 16],
    nevents: usize,
    warnings: u32,
    sci_count: u64,
}

static mut STATE: State = State {
    heap: Heap::new(),
    maps: [(0, 0, 0); 128],
    nmaps: 0,
    sci: None,
    work: [(None, core::ptr::null_mut()); 64],
    work_head: 0,
    work_len: 0,
    events: [(0, 0); 16],
    nevents: 0,
    warnings: 0,
    sci_count: 0,
};

#[allow(static_mut_refs)]
fn st() -> &'static mut State {
    unsafe { &mut STATE }
}

// ---------------------------------------------------------------------------
// The heap: power-of-two size classes up to 2 KiB carved from 64 KiB
// chunks, and whole pages above that, each with a free list. Memory comes
// from mem_alloc, which only grows: nothing goes back to the kernel.
// ---------------------------------------------------------------------------

const CLASSES: usize = 8; // 16 .. 2048 bytes
const CHUNK: u64 = 64 * 1024;
const MAX_RUN_PAGES: usize = 64;

struct Heap {
    free: [u64; CLASSES],
    /// Free page runs by page count (1 .. MAX_RUN_PAGES).
    runs: [u64; MAX_RUN_PAGES + 1],
    /// The rest of the current chunk.
    bump: u64,
    bump_end: u64,
    /// Bytes handed out and not freed, and pages got from the kernel.
    in_use: u64,
    pages: u64,
}

impl Heap {
    const fn new() -> Heap {
        Heap { free: [0; CLASSES], runs: [0; MAX_RUN_PAGES + 1], bump: 0, bump_end: 0, in_use: 0, pages: 0 }
    }

    fn more(&mut self, pages: u64) -> Option<u64> {
        let va = mem_alloc(pages);
        if is_err(va) {
            return None;
        }
        self.pages += pages;
        Some(va)
    }

    fn class(size: usize) -> usize {
        (size.max(16).next_power_of_two().trailing_zeros() - 4) as usize
    }

    fn alloc(&mut self, size: usize) -> *mut u8 {
        let p = if size <= 2048 {
            let c = Self::class(size);
            let block = 16u64 << c;
            if self.free[c] != 0 {
                let p = self.free[c];
                self.free[c] = unsafe { *(p as *const u64) };
                p
            } else {
                if self.bump + block > self.bump_end {
                    let Some(va) = self.more(CHUNK / 4096) else { return core::ptr::null_mut() };
                    (self.bump, self.bump_end) = (va, va + CHUNK);
                }
                let p = self.bump;
                self.bump += block;
                p
            }
        } else {
            let pages = size.div_ceil(4096);
            if pages <= MAX_RUN_PAGES && self.runs[pages] != 0 {
                let p = self.runs[pages];
                self.runs[pages] = unsafe { *(p as *const u64) };
                p
            } else {
                match self.more(pages as u64) {
                    Some(p) => p,
                    None => return core::ptr::null_mut(),
                }
            }
        };
        self.in_use += Self::rounded(size) as u64;
        p as *mut u8
    }

    fn rounded(size: usize) -> usize {
        if size <= 2048 { 16 << Self::class(size) } else { size.div_ceil(4096) * 4096 }
    }

    fn free(&mut self, p: *mut u8, size: usize) {
        if p.is_null() {
            return;
        }
        let p = p as u64;
        self.in_use -= Self::rounded(size) as u64;
        if size <= 2048 {
            let c = Self::class(size);
            unsafe { *(p as *mut u64) = self.free[c] };
            self.free[c] = p;
        } else {
            let pages = size.div_ceil(4096);
            if pages <= MAX_RUN_PAGES {
                unsafe { *(p as *mut u64) = self.runs[pages] };
                self.runs[pages] = p;
            } // bigger runs are rare (whole tables): kept, not reused
        }
    }
}

// ---------------------------------------------------------------------------
// uACPI's kernel API
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_get_rsdp(out: *mut u64) -> u32 {
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    if si.rsdp == 0 {
        return NOT_FOUND;
    }
    unsafe { *out = si.rsdp };
    OK
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_map(addr: u64, len: usize) -> *mut c_void {
    let s = st();
    let end = addr + len.max(1) as u64;
    if let Some(&(start, _, va)) = s.maps[..s.nmaps].iter().find(|m| m.0 <= addr && end <= m.1) {
        return (va + (addr - start)) as *mut c_void;
    }
    // Whole pages, so the next mapping nearby is likely to fit in this one.
    let (first, last) = (addr & !0xFFF, end.next_multiple_of(4096));
    let va = phys_map(first, last - first);
    if is_err(va) {
        warn(format_args!("can't map firmware memory at {:#x} ({} bytes): {}", addr, len, err_name(va)));
        return usize::MAX as *mut c_void; // UACPI_MAP_FAILED
    }
    if s.nmaps < s.maps.len() {
        s.maps[s.nmaps] = (first, last, va);
        s.nmaps += 1;
    }
    (va + (addr - first)) as *mut c_void
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_unmap(_addr: *mut c_void, _len: usize) {
    // Mappings are kept: the same tables and regions come back again.
}

fn warn(args: core::fmt::Arguments) {
    let s = st();
    s.warnings += 1;
    if s.warnings <= MAX_PRINTED_WARNINGS {
        println!("acpi: {}", args);
    }
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_log(level: u32, msg: *const c_char) {
    // Errors and warnings (1, 2); info, trace and debug are dropped.
    if level <= 2 {
        let m = cstr(msg).trim_end();
        warn(format_args!("firmware: {}", m));
    }
}

/// A PCI function, as uACPI hands it over (segment, bus, device, function).
#[repr(C)]
struct PciAddress {
    segment: u16,
    bus: u8,
    device: u8,
    function: u8,
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_pci_device_open(a: PciAddress, out: *mut *mut c_void) -> u32 {
    if a.segment != 0 || a.device > 31 || a.function > 7 {
        return NOT_FOUND;
    }
    let bdf = (a.bus as u64) << 8 | (a.device as u64) << 3 | a.function as u64;
    unsafe { *out = (bdf | 1 << 32) as *mut c_void }; // never null
    OK
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_pci_device_close(_h: *mut c_void) {}

fn pci(h: *mut c_void, off: usize, size: u8, write: bool, value: u64) -> Result<u64, u32> {
    let r = pci_addr_config(h as u64 as u16, off as u16, size, write, value);
    if is_err(r) { Err(INVALID_ARGUMENT) } else { Ok(r) }
}

macro_rules! pci_rw {
    ($read:ident, $write:ident, $t:ty, $n:expr) => {
        #[unsafe(no_mangle)]
        extern "C" fn $read(h: *mut c_void, off: usize, out: *mut $t) -> u32 {
            match pci(h, off, $n, false, 0) {
                Ok(v) => {
                    unsafe { *out = v as $t };
                    OK
                }
                Err(e) => e,
            }
        }
        #[unsafe(no_mangle)]
        extern "C" fn $write(h: *mut c_void, off: usize, v: $t) -> u32 {
            pci(h, off, $n, true, v as u64).map_or_else(|e| e, |_| OK)
        }
    };
}
pci_rw!(uacpi_kernel_pci_read8, uacpi_kernel_pci_write8, u8, 1);
pci_rw!(uacpi_kernel_pci_read16, uacpi_kernel_pci_write16, u16, 2);
pci_rw!(uacpi_kernel_pci_read32, uacpi_kernel_pci_write32, u32, 4);

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_io_map(base: u64, _len: usize, out: *mut *mut c_void) -> u32 {
    if base > 0xFFFF {
        return INVALID_ARGUMENT;
    }
    unsafe { *out = (base | 1 << 32) as *mut c_void };
    OK
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_io_unmap(_h: *mut c_void) {}

fn io(h: *mut c_void, off: usize, size: u8, write: bool, value: u64) -> Result<u64, u32> {
    let port = (h as u64 as u16).wrapping_add(off as u16);
    let r = port_io(port, size, write, value);
    if is_err(r) {
        warn(format_args!("port {:#x} refused: {}", port, err_name(r)));
        return Err(INVALID_ARGUMENT);
    }
    Ok(r)
}

macro_rules! io_rw {
    ($read:ident, $write:ident, $t:ty, $n:expr) => {
        #[unsafe(no_mangle)]
        extern "C" fn $read(h: *mut c_void, off: usize, out: *mut $t) -> u32 {
            match io(h, off, $n, false, 0) {
                Ok(v) => {
                    unsafe { *out = v as $t };
                    OK
                }
                Err(e) => e,
            }
        }
        #[unsafe(no_mangle)]
        extern "C" fn $write(h: *mut c_void, off: usize, v: $t) -> u32 {
            io(h, off, $n, true, v as u64).map_or_else(|e| e, |_| OK)
        }
    };
}
io_rw!(uacpi_kernel_io_read8, uacpi_kernel_io_write8, u8, 1);
io_rw!(uacpi_kernel_io_read16, uacpi_kernel_io_write16, u16, 2);
io_rw!(uacpi_kernel_io_read32, uacpi_kernel_io_write32, u32, 4);

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_alloc(size: usize) -> *mut c_void {
    st().heap.alloc(size) as *mut c_void
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_free(p: *mut c_void, size: usize) {
    st().heap.free(p as *mut u8, size)
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_get_nanoseconds_since_boot() -> u64 {
    now_ns()
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_stall(usec: u8) {
    let end = now_ns() + usec as u64 * 1000;
    while now_ns() < end {}
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_sleep(msec: u64) {
    sleep(msec);
}

// Semaphores, which uACPI's mutexes and AML Events are built on. With one
// thread nobody else can signal one while we wait, so a wait for units that
// aren't there just lets its timeout pass (at most a second).
#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_create_semaphore(units: u32) -> *mut c_void {
    let p = st().heap.alloc(8) as *mut u64;
    if !p.is_null() {
        unsafe { *p = units as u64 };
    }
    p as *mut c_void
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_free_semaphore(h: *mut c_void) {
    st().heap.free(h as *mut u8, 8)
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_wait_for_semaphore(h: *mut c_void, timeout_ms: u16) -> u32 {
    let p = h as *mut u64;
    unsafe {
        if *p > 0 {
            *p -= 1;
            return OK;
        }
    }
    if timeout_ms != 0 {
        sleep((timeout_ms as u64).min(1000));
    }
    TIMEOUT
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_signal_semaphore(h: *mut c_void) {
    unsafe { *(h as *mut u64) += 1 };
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_get_thread_id() -> *mut c_void {
    1 as *mut c_void
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_disable_interrupts() -> u64 {
    0
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_restore_interrupts(_state: u64) {}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_create_spinlock() -> *mut c_void {
    1 as *mut c_void
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_free_spinlock(_h: *mut c_void) {}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_lock_spinlock(_h: *mut c_void) -> u64 {
    0
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_unlock_spinlock(_h: *mut c_void, _flags: u64) {}

/// Breakpoint and Fatal from AML: logged.
#[repr(C)]
struct FirmwareRequest {
    kind: u8,
    _union_align: [u8; 7],
    fatal_type: u8,
    fatal_code: u32,
    fatal_arg: u64,
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_handle_firmware_request(r: *mut FirmwareRequest) -> u32 {
    let r = unsafe { &*r };
    if r.kind == 1 {
        warn(format_args!("firmware: Fatal type {:#x} code {:#x} arg {:#x}", r.fatal_type, r.fatal_code, r.fatal_arg));
    }
    OK
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_install_interrupt_handler(
    irq: u32,
    handler: extern "C" fn(*mut c_void) -> u32,
    ctx: *mut c_void,
    out: *mut *mut c_void,
) -> u32 {
    let r = irq_register(irq as u64, H_SERVICE);
    if is_err(r) {
        warn(format_args!("can't take the SCI (IRQ {}): {}", irq, err_name(r)));
        return INTERNAL_ERROR;
    }
    st().sci = Some((irq, handler, ctx));
    unsafe { *out = (irq as u64 + 1) as *mut c_void };
    OK
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_uninstall_interrupt_handler(_handler: *mut c_void, _h: *mut c_void) -> u32 {
    st().sci = None;
    OK
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_create_work_item() -> *mut c_void {
    1 as *mut c_void // the queue holds the handler and context itself
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_free_work_item(_h: *mut c_void) {}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_schedule_work(
    _kind: u32,
    _item: *mut c_void,
    handler: extern "C" fn(*mut c_void),
    ctx: *mut c_void,
) {
    kiln_defer(handler, ctx);
}

#[unsafe(no_mangle)]
extern "C" fn uacpi_kernel_wait_for_work_completion() -> u32 {
    run_work();
    OK
}

// ---------------------------------------------------------------------------
// For glue.c
// ---------------------------------------------------------------------------

#[unsafe(no_mangle)]
extern "C" fn kiln_defer(handler: extern "C" fn(*mut c_void), ctx: *mut c_void) {
    let s = st();
    if s.work_len == s.work.len() {
        handler(ctx); // full: run it now rather than lose it
        return;
    }
    let i = (s.work_head + s.work_len) % s.work.len();
    s.work[i] = (Some(handler), ctx);
    s.work_len += 1;
}

fn run_work() {
    loop {
        let s = st();
        if s.work_len == 0 {
            return;
        }
        let (h, ctx) = s.work[s.work_head];
        s.work_head = (s.work_head + 1) % s.work.len();
        s.work_len -= 1;
        if let Some(h) = h {
            h(ctx); // may queue more
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn kiln_event(kind: u32, value: u64) {
    let s = st();
    if s.nevents < s.events.len() {
        s.events[s.nevents] = (kind, value);
        s.nevents += 1;
    }
}

#[unsafe(no_mangle)]
extern "C" fn kiln_port_read(port: u16, size: u8) -> u64 {
    let r = port_io(port, size, false, 0);
    if is_err(r) { !0 } else { r }
}

#[unsafe(no_mangle)]
extern "C" fn kiln_port_write(port: u16, size: u8, value: u64) {
    port_io(port, size, true, value);
}

#[unsafe(no_mangle)]
extern "C" fn kiln_now_ns() -> u64 {
    now_ns()
}

// ---------------------------------------------------------------------------
// The server
// ---------------------------------------------------------------------------

/// One line of text, sized for a message.
struct Line {
    buf: [u8; MSG_DATA],
    len: usize,
}

impl Line {
    fn new() -> Line {
        Line { buf: [0; MSG_DATA], len: 0 }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(MSG_DATA - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// Where start-up failed, if it did.
static mut FAILED: Option<(u32, &'static str)> = None;

#[allow(static_mut_refs)]
fn failed() -> Option<(u32, &'static str)> {
    unsafe { FAILED }
}

/// Tenths: 41230 -> "41.2".
struct Tenths(u32);

impl core::fmt::Display for Tenths {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let t = (self.0 as u64 + 50) / 100;
        write!(f, "{}.{}", t / 10, t % 10)
    }
}

/// Line `n` of the report; false past the end.
fn report_line(n: usize, out: &mut Line) -> bool {
    if let Some((code, stage)) = failed() {
        if n > 0 {
            return false;
        }
        let _ = write!(out, "acpi: FAILED while {}: {}", stage, status(code));
        return true;
    }
    let mut info = Info::default();
    unsafe { kiln_acpi_info(&mut info) };
    let s = st();
    let mut lines = 7 + info.batteries as usize;
    if s.warnings > 0 {
        lines += 1;
    }
    if n >= lines {
        return false;
    }
    let _ = match n {
        0 => write!(
            out,
            "acpi: uACPI 7.0.0, DSDT and {} SSDTs, {} KiB of memory, SCI {} times ({} interrupts), {} notifications",
            info.ssdts,
            s.heap.in_use / 1024,
            s.sci_count,
            sci_irqs(),
            info.notifications
        ),
        1 if info.s5 != 0 => write!(out, "acpi: power off: S5 (sleep type {}/{})", info.s5_a, info.s5_b),
        1 => write!(out, "acpi: power off: no \\_S5"),
        2 => write!(
            out,
            "acpi: power button: {}",
            match (info.fixed_power_button, info.power_button_device) {
                (1, 1) => "fixed and control method (powers off)",
                (1, _) => "fixed (powers off)",
                (_, 1) => "control method (powers off)",
                _ => "none",
            }
        ),
        3 if info.ec != 0 => {
            let _ = write!(out, "acpi: embedded controller: ports {:#x}/{:#x}, ", info.ec_data, info.ec_cmd);
            let _ = if info.ec_gpe == u32::MAX { write!(out, "no GPE") } else { write!(out, "GPE {:#x}", info.ec_gpe) };
            write!(out, ", {} events, {} timeouts", info.ec_queries, info.ec_errors)
        }
        3 => write!(out, "acpi: embedded controller: none"),
        4 if info.lid != 0 => write!(out, "acpi: lid: {}", if info.lid_open != 0 { "open" } else { "closed" }),
        4 => write!(out, "acpi: lid: none"),
        5 if info.ac != 0 => write!(out, "acpi: AC adapter: {}", if info.ac_online != 0 { "online" } else { "offline" }),
        5 => write!(out, "acpi: AC adapter: none"),
        // SystemMemory regions over PCI configuration space, which go
        // through pci_addr_config (the kernel won't map ECAM).
        6 => write!(
            out,
            "acpi: PCI configuration as memory: {} reads, {} writes, {} refused",
            info.ecam_reads, info.ecam_writes, info.ecam_refused
        ),
        n if n < 7 + info.batteries as usize => battery_line((n - 7) as u32, out),
        _ => write!(out, "acpi: {} warnings from the firmware's AML (the first {} are in the log)", s.warnings, MAX_PRINTED_WARNINGS),
    };
    true
}

/// Interrupts the kernel took on the SCI's line: about one per SCI the
/// server handles, unless the line isn't held while it is serviced.
fn sci_irqs() -> u64 {
    let mut si = SysInfo::default();
    sysinfo(&mut si);
    si.sci_irqs
}

fn battery_line(i: u32, out: &mut Line) -> core::fmt::Result {
    let mut b = Battery::default();
    let r = unsafe { kiln_acpi_battery(i, &mut b) };
    write!(out, "acpi: battery {}: ", i + 1)?;
    if r == 0 {
        return write!(out, "not present");
    }
    if r != 1 {
        return write!(out, "FAILED: {}", status(r));
    }
    let (cap, rate) = if b.unit_ma != 0 { ("Ah", "A") } else { ("Wh", "W") };
    let unknown = 0xFFFF_FFFF;
    if b.full != 0 && b.full != unknown && b.remaining != unknown {
        write!(out, "{}%, ", (b.remaining as u64 * 100 / b.full as u64).min(100))?;
    }
    if b.remaining != unknown {
        write!(out, "{} of {} {}", Tenths(b.remaining), Tenths(b.full), cap)?;
    }
    if b.design != 0 && b.design != unknown {
        write!(out, " (design {} {})", Tenths(b.design), cap)?;
    }
    let state = match b.state & 3 {
        1 => "discharging",
        2 => "charging",
        _ => "idle",
    };
    write!(out, ", {}", state)?;
    if b.state & 3 != 0 && b.rate != 0 && b.rate != unknown {
        write!(out, " at {} {}", Tenths(b.rate), rate)?;
    }
    if b.state & 4 != 0 {
        write!(out, ", CRITICAL")?;
    }
    let model = cstr(b.model.as_ptr() as *const c_char);
    if !model.is_empty() {
        write!(out, ", model {}", model)?;
    }
    Ok(())
}

/// What the kernel must refuse this server, tried: each should be E_PERM
/// (E_NOSPACE for the heap). The report names only what wasn't refused as
/// it should be; returns whether everything was.
fn check(out: &mut Line) -> bool {
    let (mut tried, mut bad) = (0, 0);
    let mut fails = Line::new();
    let mut want = |_: &mut Line, what: core::fmt::Arguments, r: u64, expect: u64| {
        tried += 1;
        if r != expect {
            bad += 1;
            let _ = write!(fails, ", {} {}", what, if is_err(r) { err_name(r) } else { "ALLOWED" });
        }
    };
    // Ordinary RAM (16 MiB is conventional memory on practically any PC).
    want(out, format_args!("RAM at 16 MiB"), phys_map(0x100_0000, 4096), E_PERM);
    want(out, format_args!("LAPIC"), phys_map(0xFEE0_0000, 4096), E_PERM);
    want(out, format_args!("I/O APIC"), phys_map(0xFEC0_0000, 4096), E_PERM);
    let ecam = ecam_base();
    if ecam != 0 {
        want(out, format_args!("ECAM"), phys_map(ecam, 4096), E_PERM);
    }
    for port in [0x20u16, 0x40, 0x64, 0x3F8, 0xCF8] {
        want(out, format_args!("port {:#x}", port), port_io(port, 1, false, 0), E_PERM);
    }
    // A device a driver claimed: its registers (BAR) and its configuration.
    let mut info = abi::pci::PciInfo::default();
    let mut i = 0;
    while pci_info(i, &mut info) == 0 {
        if info.owner != 0 {
            let r = pci_addr_config(info.bdf, 4, 2, true, 0); // command: would stop the device
            want(out, format_args!("{:04x}:{:04x}'s config", info.vendor, info.device), r, E_PERM);
            if let Some(b) = info.bars.iter().find(|b| b.kind == abi::pci::BAR_MEM && b.size != 0) {
                want(out, format_args!("its BAR"), phys_map(b.base, 4096), E_PERM);
            }
            break;
        }
        i += 1;
    }
    want(out, format_args!("IRQ 1"), irq_register(1, H_SERVICE), E_PERM);
    want(out, format_args!("heap past HEAP_MAX"), mem_alloc(HEAP_MAX / 4096 + 1), E_NOSPACE);
    let _ = write!(out, "acpi check: {} of {} refused{}", tried - bad, tried, fails.as_str());
    bad == 0
}

unsafe extern "C" {
    fn kiln_acpi_ecam(out: *mut u64) -> u32;
}

/// The MCFG's first ECAM window, 0 if none.
fn ecam_base() -> u64 {
    let mut base = 0;
    unsafe { kiln_acpi_ecam(&mut base) };
    base
}

fn poweroff() -> u64 {
    if failed().is_some() {
        return E_UNSUPPORTED;
    }
    let r = unsafe { kiln_acpi_poweroff() };
    println!("acpi: power off failed: {}", status(r));
    E_UNSUPPORTED
}

/// Act on what the firmware reported since last time.
fn handle_events() {
    loop {
        let s = st();
        if s.nevents == 0 {
            return;
        }
        let (kind, value) = s.events[0];
        s.events.copy_within(1.., 0);
        s.nevents -= 1;
        match kind {
            EV_POWER_BUTTON => {
                println!("acpi: power button pressed: powering off");
                poweroff();
            }
            EV_LID => println!("acpi: lid {}", if value != 0 { "opened" } else { "closed" }),
            EV_AC => println!("acpi: AC adapter {}", if value != 0 { "plugged in" } else { "unplugged" }),
            EV_BATTERY | EV_EC_QUERY => {} // see `acpi` for the battery's state
            _ => {}
        }
    }
}

fn main() {
    console::set_output(H_ACPI_CONSOLE);
    let t0 = now_ns();
    let r = unsafe { kiln_acpi_start() };
    run_work();
    if r != OK {
        let stage = cstr(unsafe { kiln_acpi_stage() });
        unsafe { FAILED = Some((r, stage)) };
        println!("acpi: FAILED while {}: {}", stage, status(r));
    } else {
        // One line: the screen is small, and `acpi` has the rest.
        let mut info = Info::default();
        unsafe { kiln_acpi_info(&mut info) };
        let ms = (now_ns() - t0) / 1_000_000;
        let s = st();
        let mut line = Line::new();
        let _ = write!(line, "acpi: ready: DSDT and {} SSDTs in {} ms, {} KiB, ", info.ssdts, ms, s.heap.in_use / 1024);
        let _ = match s.sci {
            Some((irq, _, _)) => write!(line, "SCI on IRQ {}", irq),
            None => write!(line, "no SCI"),
        };
        let _ = write!(line, ", {} warnings", s.warnings);
        println!("{}", line.as_str());
    }

    let mut m = Message::new(0);
    loop {
        let r = recv(H_SERVICE, &mut m);
        if is_err(r) {
            continue;
        }
        if m.badge & IRQ_BADGE != 0 {
            let irq = (m.badge & !IRQ_BADGE) as u32;
            if let Some((sci, handler, ctx)) = st().sci {
                if sci == irq {
                    st().sci_count += 1;
                    handler(ctx);
                    run_work();
                }
            }
            irq_done(irq as u64);
            handle_events();
            continue;
        }
        m.handles = [0, 0];
        m.label = match m.label {
            ACPI_LIST => {
                let mut line = Line::new();
                let ok = report_line(m.args[0] as usize, &mut line);
                run_work();
                if ok {
                    m.data = line.buf;
                    m.len = line.len as u64;
                    0
                } else {
                    m.len = 0;
                    E_INVAL
                }
            }
            ACPI_CHECK => {
                let mut line = Line::new();
                let ok = check(&mut line);
                m.data = line.buf;
                m.len = line.len as u64;
                if ok { 0 } else { E_PERM }
            }
            ACPI_POWEROFF => {
                println!("acpi: powering off");
                m.len = 0;
                poweroff()
            }
            _ => E_INVAL,
        };
        reply(r, &m);
        handle_events();
    }
}
