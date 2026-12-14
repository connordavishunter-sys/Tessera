//! Booting in user mode: what the firmware and the UEFI loader do on a PC.
//!
//!   kiln [--boot DIR] [-m SIZE] [--any-cpu]
//!
//! Physical memory is a memfd of SIZE bytes (256M by default, as `make run`
//! gives QEMU). The boot programs (DIR/*.kx) and the initial ramdisk
//! (DIR/initrd.img) are read into it the way the loader reads them from
//! the ESP, and the kernel starts with a boot info that lists them. DIR is
//! `build/um` by default (`make um` fills it).
//!
//! kiln is a one-CPU kernel, and only one of its tasks runs at a time, so
//! it and its tasks' processes stay on one CPU of the host: a trap is then
//! a switch between processes on that CPU, several times faster than a
//! wake-up on another (an IPC round trip takes about 20 us instead of
//! 100). `--any-cpu` leaves the placement to Linux.

use super::{task, uart, IMAGE_VIRT, PHYS_OFFSET};
use crate::KCell;
use abi::{BOOTINFO_MAGIC, BOOTINFO_VERSION, BootInfo, MAX_MODULES, MODULE_NAME_LEN, MemKind, MemRegion, Module};

const PAGE: u64 = 4096;

struct Machine {
    memfd: i32,
    bytes: u64,
}
static MACHINE: KCell<Machine> = KCell::new(Machine { memfd: -1, bytes: 0 });

pub fn memfd() -> i32 {
    MACHINE.get().memfd
}
pub fn memory_bytes() -> u64 {
    MACHINE.get().bytes
}

/// Leave, putting the terminal back first.
pub fn exit(code: i32) -> ! {
    uart::restore_terminal();
    std::process::exit(code)
}

/// Boot again: run this program afresh, with the same arguments.
pub fn reexec() -> ! {
    use std::os::unix::process::CommandExt;
    let mut args = std::env::args_os();
    let exe = std::env::current_exe().unwrap_or_else(|_| args.next().unwrap().into());
    let err = std::process::Command::new(exe).args(std::env::args_os().skip(1)).exec();
    eprintln!("kiln: reset failed: {err}");
    std::process::exit(1)
}

fn usage() -> ! {
    eprintln!("usage: kiln [--boot DIR] [-m SIZE] [--any-cpu]");
    eprintln!("  --boot DIR  the boot programs (*.kx) and initrd.img (default: build/um)");
    eprintln!("  -m SIZE     memory, e.g. 256M or 1G (default: 256M)");
    eprintln!("  --any-cpu   don't keep kiln and its tasks on one CPU");
    eprintln!("On a terminal, Ctrl-A then X quits.");
    std::process::exit(2)
}

fn parse_size(s: &str) -> Option<u64> {
    let (n, mul) = match s.as_bytes().last()? {
        b'K' | b'k' => (&s[..s.len() - 1], 1 << 10),
        b'M' | b'm' => (&s[..s.len() - 1], 1 << 20),
        b'G' | b'g' => (&s[..s.len() - 1], 1 << 30),
        _ => (s, 1),
    };
    n.parse::<u64>().ok()?.checked_mul(mul)
}

/// Reserve `[lo, hi)` of this process's addresses (nothing mapped yet).
fn reserve(lo: u64, hi: u64, what: &str) {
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
        eprintln!("kiln: can't reserve {what} at {lo:#x}: {}", std::io::Error::last_os_error());
        std::process::exit(1);
    }
}

pub fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(task::TASK_ARG) {
        task::task_main(&args[2..]);
    }
    let mut dir = String::from("build/um");
    let mut bytes = 256u64 << 20;
    let mut one_cpu = true;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--any-cpu" {
            one_cpu = false;
            i += 1;
            continue;
        }
        match (args[i].as_str(), args.get(i + 1)) {
            ("--boot", Some(d)) => dir = d.clone(),
            ("-m", Some(m)) => bytes = parse_size(m).unwrap_or_else(|| usage()),
            _ => usage(),
        }
        i += 2;
    }
    let bytes = bytes.next_multiple_of(2 << 20);
    if !(32 << 20..=abi::PHYS_MAP_SIZE).contains(&bytes) {
        eprintln!("kiln: memory must be from 32 MiB to {} GiB", abi::PHYS_MAP_SIZE >> 30);
        std::process::exit(2);
    }

    // The memory, seen through the kernel's direct map.
    let memfd = unsafe { libc::memfd_create(c"kiln-memory".as_ptr(), libc::MFD_CLOEXEC) };
    if memfd < 0 || unsafe { libc::ftruncate(memfd, bytes as libc::off_t) } != 0 {
        eprintln!("kiln: can't make {} MiB of memory: {}", bytes >> 20, std::io::Error::last_os_error());
        std::process::exit(1);
    }
    let p = unsafe {
        libc::mmap(
            PHYS_OFFSET as *mut libc::c_void,
            bytes as usize,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_SHARED | libc::MAP_FIXED_NOREPLACE,
            memfd,
            0,
        )
    };
    if p as u64 != PHYS_OFFSET {
        eprintln!("kiln: can't map memory at {PHYS_OFFSET:#x}: {}", std::io::Error::last_os_error());
        std::process::exit(1);
    }
    *MACHINE.get() = Machine { memfd, bytes };
    let (vb, vs, vn) = (super::process::VIEW_BASE, super::process::VIEW_STRIDE, super::process::VIEW_SLOTS as u64);
    reserve(vb, vb + vs * vn, "the views of address spaces");
    let images = crate::task::MAX_TASKS as u64 * (2 << 20);
    reserve(IMAGE_VIRT, IMAGE_VIRT + images, "the image windows");

    // Like the loader: the first MiB is left alone, then a zeroed page for
    // the "boot page table" the kernel copies the upper half of, then the
    // modules, then free memory.
    let bi: &'static mut BootInfo = Box::leak(Box::new(unsafe { core::mem::zeroed::<BootInfo>() }));
    bi.magic = BOOTINFO_MAGIC;
    bi.version = BOOTINFO_VERSION;
    bi.kernel_virt = crate::kernel_main as *const () as u64;
    let boot_pml4 = 0x10_0000u64;
    super::write_cr3(boot_pml4);
    let mut next = 0x20_0000u64;
    let mut load = |name: &str, path: &std::path::Path, bi: &mut BootInfo| {
        let data = match std::fs::read(path) {
            Ok(d) => d,
            Err(e) => {
                eprintln!("kiln: can't read {}: {e}", path.display());
                std::process::exit(1);
            }
        };
        let n = bi.module_count as usize;
        if n == MAX_MODULES || next + data.len() as u64 > bytes / 2 || name.len() >= MODULE_NAME_LEN {
            eprintln!("kiln: no room for {}", path.display());
            std::process::exit(1);
        }
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), (PHYS_OFFSET + next) as *mut u8, data.len()) };
        let mut m = Module::EMPTY;
        m.name[..name.len()].copy_from_slice(name.as_bytes());
        m.phys = next;
        m.size = data.len() as u64;
        bi.modules[n] = m;
        bi.module_count += 1;
        next = (next + data.len() as u64).next_multiple_of(PAGE);
    };
    let mut kx: Vec<_> = match std::fs::read_dir(&dir) {
        Ok(d) => d.filter_map(|e| e.ok().map(|e| e.path())).filter(|p| p.extension().is_some_and(|e| e == "kx")).collect(),
        Err(e) => {
            eprintln!("kiln: can't read the boot directory {dir}: {e} (make um builds it)");
            std::process::exit(1);
        }
    };
    kx.sort();
    for p in &kx {
        let name = p.file_stem().unwrap().to_string_lossy().into_owned();
        load(&name, p, bi);
    }
    let initrd = std::path::Path::new(&dir).join("initrd.img");
    if initrd.exists() {
        load("initrd", &initrd, bi);
    }
    let region = |start: u64, end: u64, kind| MemRegion { start, pages: (end - start) / PAGE, kind };
    bi.mem[0] = region(0, 0x10_0000, MemKind::Reserved);
    bi.mem[1] = region(0x10_0000, next, MemKind::Loader);
    bi.mem[2] = region(next, bytes, MemKind::Usable);
    bi.mem_count = 3;

    if one_cpu {
        // The CPU this started on (the tasks' processes inherit it).
        unsafe {
            let cpu = libc::sched_getcpu();
            let mut set: libc::cpu_set_t = core::mem::zeroed();
            libc::CPU_SET(cpu.max(0) as usize, &mut set);
            libc::sched_setaffinity(0, size_of::<libc::cpu_set_t>(), &set);
        }
    }
    // Children end themselves (no zombies); a write to a gone task's socket
    // is an error, not a signal.
    unsafe {
        libc::signal(libc::SIGCHLD, libc::SIG_IGN);
        libc::signal(libc::SIGPIPE, libc::SIG_IGN);
    }
    std::panic::set_hook(Box::new(|info| {
        kprintln!("\n*** KERNEL PANIC: {}", info);
        super::qemu_exit(0x10);
    }));
    uart::init_terminal();
    crate::kernel_main(bi)
}
