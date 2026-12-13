//! `BOOTX64.EFI`: kiln's UEFI loader.
//!
//! 1. finds the GOP framebuffer,
//! 2. reads the kernel (`\kiln\kernel.elf`), the boot programs
//!    (`\kiln\*.kx`) and the initial ramdisk (`\kiln\initrd.img`, if it is
//!    there), handed to the kernel as modules, from the ESP,
//! 3. loads the kernel's segments into fresh pages and builds page tables:
//!    identity map + direct map of the first 4 GiB, and the kernel image at
//!    its link address,
//! 4. records the memory map in a `BootInfo`, exits boot services and jumps
//!    to the kernel with `rdi = &BootInfo`.
//!
//! The UEFI bindings (`uefi.rs`) are hand-written and cover only what we use.
#![no_std]
#![no_main]

macro_rules! println {
    ($($t:tt)*) => {{
        use core::fmt::Write as _;
        let _ = writeln!($crate::uefi::Con, $($t)*);
    }};
}

mod elf;
mod fs;
mod paging;
mod uefi;

use abi::*;
use core::ffi::c_void;
use core::ptr::{null, null_mut};
use fs::{Path, Volume};
use paging::{PAGE, alloc_pages};
use uefi::*;

const KILN_DIR: &str = "\\kiln";
const KERNEL_PATH: &str = "\\kiln\\kernel.elf";
const EFER: u32 = 0xC000_0080;
const EFER_NXE: u64 = 1 << 11;
const STACK_PAGES: usize = 16;

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("kiln-boot: panic: {}", info);
    halt()
}

const RED: u32 = 0xE04040;
const YELLOW: u32 = 0xE0D040;
const BLUE: u32 = 0x4080F0;

/// Boot progress after the console is gone (from ExitBootServices on): a
/// 24x24 square in slot `n` of the screen's top row. 0-3: red, an attempt
/// at ExitBootServices failed; 4: yellow, boot services exited; 5: blue,
/// about to jump to the kernel; 6: green, the kernel is running (drawn by
/// the kernel, which then clears the screen for its log).
fn progress(fb: &Framebuffer, n: u32, rgb: u32) {
    let px = match fb.format {
        PixelFormat::Bgr => rgb,
        PixelFormat::Rgb => (rgb & 0xFF) << 16 | (rgb & 0xFF00) | (rgb >> 16 & 0xFF),
    };
    let x0 = (8 + n * 32) as u64;
    if x0 + 24 > fb.width as u64 || fb.height < 32 {
        return;
    }
    for y in 8..32u64 {
        for x in x0..x0 + 24 {
            unsafe { ((fb.phys + (y * fb.stride as u64 + x) * 4) as *mut u32).write_volatile(px) };
        }
    }
}

/// Stop with a message: the user sees it on screen and on serial.
fn fail(what: core::fmt::Arguments) -> ! {
    println!("kiln-boot: error: {}", what);
    println!("kiln-boot: cannot boot; halting");
    halt()
}

fn framebuffer() -> Framebuffer {
    let mut gop: *mut c_void = null_mut();
    let s = (bs().locate_protocol)(&GOP_GUID, null_mut(), &mut gop);
    if s != SUCCESS {
        fail(format_args!("no Graphics Output Protocol ({})", status_name(s)));
    }
    let fb = unsafe {
        let mode = &*(*(gop as *const GraphicsOutput)).mode;
        let info = &*mode.info;
        let format = match info.pixel_format {
            0 => PixelFormat::Rgb,
            1 => PixelFormat::Bgr,
            3 => fail(format_args!("the GOP has no linear framebuffer (blit only)")),
            f => fail(format_args!("unsupported GOP pixel format {f}")),
        };
        // The visible part only: some GOP drivers report the whole PCI BAR
        // (gigabytes on a discrete GPU) as the framebuffer's size.
        let used = info.pixels_per_scan_line as u64 * info.vertical_resolution as u64 * 4;
        if used == 0 || used > FB_MAX_SIZE || info.horizontal_resolution > info.pixels_per_scan_line {
            fail(format_args!("GOP mode {}x{} with stride {} is not usable",
                info.horizontal_resolution, info.vertical_resolution, info.pixels_per_scan_line));
        }
        Framebuffer {
            phys: mode.frame_buffer_base,
            size: used,
            width: info.horizontal_resolution,
            height: info.vertical_resolution,
            stride: info.pixels_per_scan_line,
            format,
        }
    };
    // It may be anywhere, even far above 4 GiB (a discrete GPU's BAR): the
    // kernel maps it by physical address, not through its direct map.
    fb
}

/// Read every `*.kx` in `\kiln` into `bi.modules`, named after the file
/// stem, and `initrd.img` as the module `initrd`.
fn load_modules(vol: &Volume, bi: &mut BootInfo) {
    let mut names = [[0u8; MODULE_NAME_LEN]; MAX_MODULES];
    let mut n = 0;
    let r = vol.list(&Path::new(KILN_DIR), |file| {
        let Some(dot) = file.rfind('.') else { return };
        let (stem, ext) = (&file[..dot], &file[dot + 1..]);
        let initrd = file.eq_ignore_ascii_case("initrd.img");
        // A program can't be called initrd: the name is the ramdisk's.
        if !(initrd || ext.eq_ignore_ascii_case("kx") && !stem.eq_ignore_ascii_case("initrd")) {
            return;
        }
        let stem = if initrd { "initrd" } else { stem };
        if stem.is_empty() || stem.len() >= MODULE_NAME_LEN {
            println!("kiln-boot: skipping {file}: name too long");
        } else if n == MAX_MODULES {
            println!("kiln-boot: skipping {file}: more than {MAX_MODULES} modules");
        } else {
            names[n][..stem.len()].copy_from_slice(stem.as_bytes());
            n += 1;
        }
    });
    if let Err(s) = r {
        fail(format_args!("cannot list {KILN_DIR}: {}", status_name(s)));
    }
    for (i, name) in names[..n].iter().enumerate() {
        let m = Module { name: *name, phys: 0, size: 0 };
        let stem = core::str::from_utf8(m.name()).unwrap();
        let mut path = Path::new(KILN_DIR);
        path.push("\\");
        path.push(stem);
        path.push(if stem == "initrd" { ".img" } else { ".kx" });
        let f = vol
            .read(&path)
            .unwrap_or_else(|s| fail(format_args!("cannot read {}: {}", path.as_str(), status_name(s))));
        println!("kiln-boot: module {stem} ({} bytes)", f.size);
        bi.modules[i] = Module { phys: f.phys, size: f.size as u64, ..m };
    }
    bi.module_count = n as u64;
}

#[unsafe(export_name = "efi_main")]
extern "efiapi" fn efi_main(image: Handle, st: *mut SystemTable) -> Status {
    unsafe { ST = st };
    println!("\nkiln-boot: UEFI loader starting");
    (bs().set_watchdog_timer)(0, 0, 0, null());

    let fb = framebuffer();
    println!(
        "kiln-boot: framebuffer {}x{} at {:#x} (stride {}, {} KiB)",
        fb.width, fb.height, fb.phys, fb.stride, fb.size / 1024
    );
    let (image_base, image_size) = unsafe {
        let mut li: *mut core::ffi::c_void = null_mut();
        if (bs().handle_protocol)(image, &LOADED_IMAGE_GUID, &mut li) != SUCCESS {
            fail(format_args!("no LoadedImage protocol on this program"));
        }
        let li = &*(li as *const LoadedImage);
        (li.image_base as u64, li.image_size)
    };
    println!("kiln-boot: loader at {:#x} ({} KiB)", image_base, image_size / 1024);

    let bi_pages = core::mem::size_of::<BootInfo>().div_ceil(PAGE as usize);
    let bi_phys = alloc_pages(bi_pages);
    let bi = unsafe { &mut *(bi_phys as *mut BootInfo) };
    bi.magic = BOOTINFO_MAGIC;
    bi.version = BOOTINFO_VERSION;
    bi.fb = fb;
    bi.rsdp = find_rsdp();
    if bi.rsdp == 0 {
        println!("kiln-boot: warning: the firmware lists no ACPI tables");
    } else {
        println!("kiln-boot: ACPI RSDP at {:#x}", bi.rsdp);
    }

    // --- Files from the ESP ---------------------------------------------------
    let vol = Volume::of_image(image)
        .unwrap_or_else(|s| fail(format_args!("cannot open the boot volume: {}", status_name(s))));
    let kfile = vol
        .read(&Path::new(KERNEL_PATH))
        .unwrap_or_else(|s| fail(format_args!("cannot read {KERNEL_PATH}: {}", status_name(s))));
    let k = elf::load(kfile.bytes())
        .unwrap_or_else(|e| fail(format_args!("{KERNEL_PATH}: {e}")));
    println!(
        "kiln-boot: kernel {:#x}..{:#x} loaded at phys {:#x}, entry {:#x}",
        k.lo, k.hi, k.phys, k.entry
    );
    kfile.free();
    load_modules(&vol, bi);
    bi.kernel_phys = k.phys;
    bi.kernel_virt = k.lo;
    bi.kernel_pages = k.pages as u64;

    // --- Page tables and stack ------------------------------------------------
    let nx = if paging::cpu_has_nx() { paging::NX } else { 0 };
    let pml4 = paging::build(&k, &bi.fb, nx);
    paging::identity_map(pml4, image_base, image_size);
    let stack = alloc_pages(STACK_PAGES);

    // --- Memory map + ExitBootServices ---------------------------------------
    let mut map_size = 0usize;
    let (mut key, mut desc_size, mut desc_ver) = (0usize, 0usize, 0u32);
    (bs().get_memory_map)(&mut map_size, null_mut(), &mut key, &mut desc_size, &mut desc_ver);
    let buf_size = map_size + 16 * desc_size.max(48);
    let buf = alloc_pages(buf_size.div_ceil(PAGE as usize)) as *mut u8;

    println!("kiln-boot: exiting boot services, jumping to kernel");
    let mut tries = 0;
    loop {
        let mut size = buf_size;
        let s = (bs().get_memory_map)(&mut size, buf, &mut key, &mut desc_size, &mut desc_ver);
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
                1 | 2 => MemKind::Loader,     // loader code/data (us, kernel, modules, tables)
                _ => MemKind::Reserved,
            };
            bi.mem[n] = MemRegion { start: d.physical_start, pages: d.number_of_pages, kind };
            n += 1;
            off += desc_size;
        }
        bi.mem_count = n as u64;
        if (bs().exit_boot_services)(image, key) == SUCCESS {
            break;
        }
        // Can't print any more (the console may be gone): a red square per
        // failed attempt says what happened.
        progress(&fb, tries, RED);
        tries += 1;
        if tries > 3 {
            halt();
        }
    }
    progress(&fb, 4, YELLOW);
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
    progress(&fb, 5, BLUE);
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
            entry = in(reg) k.entry,
            in("rdi") bi_virt,
            options(noreturn)
        );
    }
}
