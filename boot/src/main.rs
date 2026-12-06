//! `BOOTX64.EFI`: a tiny UEFI loader for the microkernel.
//!
//! 1. finds the GOP framebuffer,
//! 2. loads the (embedded) higher-half kernel ELF into freshly allocated pages,
//! 3. builds page tables: identity map + direct map of the first 4 GiB, and
//!    the kernel image at its link address,
//! 4. records the memory map in a `BootInfo`, exits boot services and jumps
//!    to the kernel with `rdi = &BootInfo`.
//!
//! The UEFI bindings below are hand-written and cover only what we use.
#![no_std]
#![no_main]

use abi::*;
use core::ffi::c_void;
use core::fmt::Write;
use core::ptr::{null, null_mut};

static KERNEL: &[u8] = include_bytes!(env!("KERNEL_ELF"));

// ---------------------------------------------------------------------------
// Minimal UEFI definitions
// ---------------------------------------------------------------------------

type Handle = *mut c_void;
type Status = usize;
const SUCCESS: Status = 0;

#[repr(C)]
struct TableHeader {
    signature: u64,
    revision: u32,
    header_size: u32,
    crc32: u32,
    reserved: u32,
}

#[repr(C)]
struct SimpleTextOutput {
    reset: usize,
    output_string: extern "efiapi" fn(*mut SimpleTextOutput, *const u16) -> Status,
}

#[repr(C)]
struct SystemTable {
    hdr: TableHeader,
    firmware_vendor: *const u16,
    firmware_revision: u32,
    console_in_handle: Handle,
    con_in: *mut c_void,
    console_out_handle: Handle,
    con_out: *mut SimpleTextOutput,
    stderr_handle: Handle,
    std_err: *mut c_void,
    runtime_services: *mut c_void,
    boot_services: *mut BootServices,
    number_of_table_entries: usize,
    configuration_table: *mut c_void,
}

#[repr(C)]
struct BootServices {
    hdr: TableHeader,
    raise_tpl: usize,
    restore_tpl: usize,
    allocate_pages: extern "efiapi" fn(u32, u32, usize, *mut u64) -> Status,
    free_pages: usize,
    get_memory_map:
        extern "efiapi" fn(*mut usize, *mut u8, *mut usize, *mut usize, *mut u32) -> Status,
    allocate_pool: usize,
    free_pool: usize,
    create_event: usize,
    set_timer: usize,
    wait_for_event: usize,
    signal_event: usize,
    close_event: usize,
    check_event: usize,
    install_protocol_interface: usize,
    reinstall_protocol_interface: usize,
    uninstall_protocol_interface: usize,
    handle_protocol: usize,
    reserved: usize,
    register_protocol_notify: usize,
    locate_handle: usize,
    locate_device_path: usize,
    install_configuration_table: usize,
    load_image: usize,
    start_image: usize,
    exit: usize,
    unload_image: usize,
    exit_boot_services: extern "efiapi" fn(Handle, usize) -> Status,
    get_next_monotonic_count: usize,
    stall: usize,
    set_watchdog_timer: extern "efiapi" fn(usize, u64, usize, *const u16) -> Status,
    connect_controller: usize,
    disconnect_controller: usize,
    open_protocol: usize,
    close_protocol: usize,
    open_protocol_information: usize,
    protocols_per_handle: usize,
    locate_handle_buffer: usize,
    locate_protocol: extern "efiapi" fn(*const Guid, *mut c_void, *mut *mut c_void) -> Status,
}

#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

const GOP_GUID: Guid =
    Guid(0x9042a9de, 0x23dc, 0x4a38, [0x96, 0xfb, 0x7a, 0xde, 0xd0, 0x80, 0x51, 0x6a]);

#[repr(C)]
struct GraphicsOutput {
    query_mode: usize,
    set_mode: usize,
    blt: usize,
    mode: *const GopMode,
}

#[repr(C)]
struct GopMode {
    max_mode: u32,
    mode: u32,
    info: *const GopModeInfo,
    size_of_info: usize,
    frame_buffer_base: u64,
    frame_buffer_size: usize,
}

#[repr(C)]
struct GopModeInfo {
    version: u32,
    horizontal_resolution: u32,
    vertical_resolution: u32,
    pixel_format: u32,
    pixel_information: [u32; 4],
    pixels_per_scan_line: u32,
}

#[repr(C)]
struct MemoryDescriptor {
    kind: u32,
    _pad: u32,
    physical_start: u64,
    virtual_start: u64,
    number_of_pages: u64,
    attribute: u64,
}

const ALLOCATE_MAX_ADDRESS: u32 = 1;
const LOADER_DATA: u32 = 2;

// ---------------------------------------------------------------------------
// Console output (only valid before ExitBootServices)
// ---------------------------------------------------------------------------

static mut ST: *mut SystemTable = null_mut();

struct Con;

impl Write for Con {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        unsafe {
            let st = ST;
            if st.is_null() {
                return Ok(());
            }
            let out = (*st).con_out;
            let mut buf = [0u16; 128];
            let mut i = 0;
            for c in s.chars() {
                if c == '\n' {
                    buf[i] = '\r' as u16;
                    i += 1;
                }
                buf[i] = if (c as u32) < 0x10000 { c as u16 } else { '?' as u16 };
                i += 1;
                if i >= buf.len() - 3 {
                    buf[i] = 0;
                    ((*out).output_string)(out, buf.as_ptr());
                    i = 0;
                }
            }
            buf[i] = 0;
            ((*out).output_string)(out, buf.as_ptr());
        }
        Ok(())
    }
}

macro_rules! println {
    ($($t:tt)*) => {{ let _ = writeln!(Con, $($t)*); }};
}

fn halt() -> ! {
    loop {
        unsafe { core::arch::asm!("cli; hlt") };
    }
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("boot: panic: {}", info);
    halt()
}

// ---------------------------------------------------------------------------
// Loader
// ---------------------------------------------------------------------------

const PAGE: u64 = 4096;
const P: u64 = 1;
const W: u64 = 2;
const PS: u64 = 0x80;
const NX: u64 = 1 << 63;
const EFER: u32 = 0xC000_0080;
const EFER_NXE: u64 = 1 << 11;
const ADDR: u64 = 0x000F_FFFF_FFFF_F000;

unsafe fn bs() -> &'static BootServices {
    unsafe { &*(*ST).boot_services }
}

/// Allocate zeroed pages below 4 GiB (so they are covered by the direct map).
fn alloc_pages(n: usize) -> u64 {
    let mut addr: u64 = PHYS_MAP_SIZE - 1;
    let st = unsafe { (bs().allocate_pages)(ALLOCATE_MAX_ADDRESS, LOADER_DATA, n, &mut addr) };
    if st != SUCCESS {
        panic!("AllocatePages({n}) failed: {st:#x}");
    }
    unsafe { core::ptr::write_bytes(addr as *mut u8, 0, n * PAGE as usize) };
    addr
}

fn rd<T: Copy>(b: &[u8], off: usize) -> T {
    assert!(off + core::mem::size_of::<T>() <= b.len(), "ELF truncated");
    unsafe { core::ptr::read_unaligned(b.as_ptr().add(off) as *const T) }
}

/// Does the CPU support the no-execute page bit?
fn cpu_has_nx() -> bool {
    use core::arch::x86_64::__cpuid;
    #[allow(unused_unsafe)]
    let (max_ext, edx) = unsafe { (__cpuid(0x8000_0000).eax, __cpuid(0x8000_0001).edx) };
    max_ext >= 0x8000_0001 && edx & (1 << 20) != 0
}

/// Map one 4 KiB page with `flags` (P is implied), allocating intermediate
/// tables as needed. Runs while UEFI's identity mapping is active, so
/// physical == virtual.
fn map4k(pml4: u64, va: u64, pa: u64, flags: u64) {
    let mut table = pml4;
    for shift in [39u64, 30, 21] {
        let e = (table + ((va >> shift) & 511) * 8) as *mut u64;
        unsafe {
            if *e & P == 0 {
                *e = alloc_pages(1) | P | W;
            }
            table = *e & ADDR;
        }
    }
    unsafe { *((table + ((va >> 12) & 511) * 8) as *mut u64) = pa | P | flags };
}

#[unsafe(export_name = "efi_main")]
extern "efiapi" fn efi_main(image: Handle, st: *mut SystemTable) -> Status {
    unsafe { ST = st };
    println!("\nkiln-boot: UEFI loader starting");
    unsafe { (bs().set_watchdog_timer)(0, 0, 0, null()) };

    // --- Framebuffer --------------------------------------------------------
    let mut gop: *mut c_void = null_mut();
    let s = unsafe { (bs().locate_protocol)(&GOP_GUID, null_mut(), &mut gop) };
    if s != SUCCESS {
        panic!("no Graphics Output Protocol ({s:#x})");
    }
    let fb = unsafe {
        let mode = &*(*(gop as *const GraphicsOutput)).mode;
        let info = &*mode.info;
        let format = match info.pixel_format {
            0 => PixelFormat::Rgb,
            1 => PixelFormat::Bgr,
            f => panic!("unsupported GOP pixel format {f}"),
        };
        Framebuffer {
            phys: mode.frame_buffer_base,
            size: mode.frame_buffer_size as u64,
            width: info.horizontal_resolution,
            height: info.vertical_resolution,
            stride: info.pixels_per_scan_line,
            format,
        }
    };
    println!("kiln-boot: framebuffer {}x{} at {:#x}", fb.width, fb.height, fb.phys);
    if fb.phys + fb.size > PHYS_MAP_SIZE {
        panic!("framebuffer above 4 GiB is not supported");
    }

    // --- Kernel ELF ---------------------------------------------------------
    let k = KERNEL;
    if k.len() < 64 || &k[0..4] != b"\x7fELF" || k[4] != 2 || rd::<u16>(k, 18) != 0x3E {
        panic!("embedded kernel is not an x86-64 ELF");
    }
    let entry: u64 = rd(k, 24);
    let phoff: u64 = rd(k, 32);
    let phentsize: u16 = rd(k, 54);
    let phnum: u16 = rd(k, 56);
    let ph = |i: u16| phoff as usize + i as usize * phentsize as usize;

    let (mut lo, mut hi) = (u64::MAX, 0u64);
    for i in 0..phnum {
        if rd::<u32>(k, ph(i)) == 1 {
            let va: u64 = rd(k, ph(i) + 16);
            let memsz: u64 = rd(k, ph(i) + 40);
            lo = lo.min(va & !(PAGE - 1));
            hi = hi.max((va + memsz + PAGE - 1) & !(PAGE - 1));
        }
    }
    let pages = ((hi - lo) / PAGE) as usize;
    let kphys = alloc_pages(pages);
    for i in 0..phnum {
        if rd::<u32>(k, ph(i)) == 1 {
            let off: u64 = rd(k, ph(i) + 8);
            let va: u64 = rd(k, ph(i) + 16);
            let filesz: u64 = rd(k, ph(i) + 32);
            let src = &k[off as usize..(off + filesz) as usize];
            let dst = (kphys + (va - lo)) as *mut u8;
            unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), dst, src.len()) };
        }
    }
    println!(
        "kiln-boot: kernel {:#x}..{:#x} loaded at phys {:#x}, entry {:#x}",
        lo, hi, kphys, entry
    );

    // --- Page tables --------------------------------------------------------
    // With NX the kernel is mapped W^X: each page gets the permissions of the
    // ELF segments it holds, and the direct map is never executable.
    let nx = if cpu_has_nx() { NX } else { 0 };
    let pml4 = alloc_pages(1);
    let pdpt_low = alloc_pages(1);
    for gib in 0..(PHYS_MAP_SIZE >> 30) {
        let pd = alloc_pages(1);
        for j in 0..512u64 {
            let pa = (gib << 30) | (j << 21);
            unsafe { *((pd + j * 8) as *mut u64) = pa | P | W | PS };
        }
        unsafe { *((pdpt_low + gib * 8) as *mut u64) = pd | P | W };
    }
    unsafe {
        // Identity map (needed for the instant we switch CR3, while this
        // loader's code is still running from it) and direct map. Both share
        // the same tables, so NX goes on the direct map's PML4 entry only.
        *(pml4 as *mut u64) = pdpt_low | P | W;
        *((pml4 + 256 * 8) as *mut u64) = pdpt_low | P | W | nx;
    }
    for i in 0..pages as u64 {
        let va = lo + i * PAGE;
        // Union of the segments that touch this page (a page can be shared,
        // e.g. the end of .rodata and the RELRO data after it).
        let (mut write, mut exec) = (false, false);
        for s in 0..phnum {
            if rd::<u32>(k, ph(s)) != 1 {
                continue;
            }
            let flags: u32 = rd(k, ph(s) + 4);
            let sva: u64 = rd(k, ph(s) + 16);
            let memsz: u64 = rd(k, ph(s) + 40);
            if va < sva + memsz && va + PAGE > sva {
                write |= flags & 2 != 0;
                exec |= flags & 1 != 0;
            }
        }
        let flags = if write { W } else { 0 } | if exec { 0 } else { nx };
        map4k(pml4, va, kphys + i * PAGE, flags);
    }

    // --- Stack and boot info ------------------------------------------------
    const STACK_PAGES: usize = 16;
    let stack = alloc_pages(STACK_PAGES);
    let bi_pages = core::mem::size_of::<BootInfo>().div_ceil(PAGE as usize);
    let bi_phys = alloc_pages(bi_pages);
    let bi = unsafe { &mut *(bi_phys as *mut BootInfo) };
    bi.magic = BOOTINFO_MAGIC;
    bi.fb = fb;

    // --- Memory map + ExitBootServices ---------------------------------------
    let mut map_size = 0usize;
    let (mut key, mut desc_size, mut desc_ver) = (0usize, 0usize, 0u32);
    unsafe {
        (bs().get_memory_map)(&mut map_size, null_mut(), &mut key, &mut desc_size, &mut desc_ver)
    };
    let buf_size = map_size + 16 * desc_size.max(48);
    let buf = alloc_pages(buf_size.div_ceil(PAGE as usize)) as *mut u8;

    println!("kiln-boot: exiting boot services, jumping to kernel");
    let mut tries = 0;
    loop {
        let mut size = buf_size;
        let s = unsafe {
            (bs().get_memory_map)(&mut size, buf, &mut key, &mut desc_size, &mut desc_ver)
        };
        if s != SUCCESS {
            panic!("GetMemoryMap failed: {s:#x}");
        }
        // Record the map. No allocations or printing from here on.
        let mut n = 0;
        let mut off = 0;
        while off + desc_size <= size && n < MAX_MEM_REGIONS {
            let d = unsafe { &*(buf.add(off) as *const MemoryDescriptor) };
            let kind = match d.kind {
                3 | 4 | 7 => MemKind::Usable, // boot services code/data, conventional
                1 | 2 => MemKind::Loader,     // loader code/data (us, kernel, tables)
                _ => MemKind::Reserved,
            };
            bi.mem[n] = MemRegion { start: d.physical_start, pages: d.number_of_pages, kind };
            n += 1;
            off += desc_size;
        }
        bi.mem_count = n as u64;
        if unsafe { (bs().exit_boot_services)(image, key) } == SUCCESS {
            break;
        }
        tries += 1;
        if tries > 3 {
            halt();
        }
    }
    unsafe { ST = null_mut() };

    // NX bits in the new tables are reserved (and fault) until EFER.NXE is
    // set, so turn it on before switching to them. The kernel reads it back.
    if nx != 0 {
        unsafe {
            let (lo, hi): (u32, u32);
            core::arch::asm!("rdmsr", in("ecx") EFER, out("eax") lo, out("edx") hi);
            let v = (hi as u64) << 32 | lo as u64 | EFER_NXE;
            core::arch::asm!("wrmsr", in("ecx") EFER, in("eax") v as u32, in("edx") (v >> 32) as u32);
        }
    }

    // --- Jump ----------------------------------------------------------------
    let stack_top = PHYS_OFFSET + stack + (STACK_PAGES as u64) * PAGE - 8;
    let bi_virt = PHYS_OFFSET + bi_phys;
    unsafe {
        core::arch::asm!(
            "cli",
            "mov cr3, {pml4}",
            "mov rsp, {stack}",
            "xor ebp, ebp",
            "jmp {entry}",
            pml4 = in(reg) pml4,
            stack = in(reg) stack_top,
            entry = in(reg) entry,
            in("rdi") bi_virt,
            options(noreturn)
        );
    }
}
