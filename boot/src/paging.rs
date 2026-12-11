//! Page allocation and the kernel's initial page tables.

use crate::elf::Kernel;
use crate::uefi::*;
use abi::{FB_KERNEL_VIRT, Framebuffer, PHYS_MAP_SIZE};

pub const PAGE: u64 = 4096;
const P: u64 = 1;
const W: u64 = 2;
const PS: u64 = 0x80;
/// PAT entry 1: write-through at power-on, write-combining once the kernel
/// has set up the PAT.
const PWT: u64 = 8;
pub const NX: u64 = 1 << 63;
const ADDR: u64 = 0x000F_FFFF_FFFF_F000;

/// Allocate zeroed pages below 4 GiB (so they are covered by the direct map).
pub fn alloc_pages(n: usize) -> u64 {
    let mut addr: u64 = PHYS_MAP_SIZE - 1;
    let st = (bs().allocate_pages)(ALLOCATE_MAX_ADDRESS, LOADER_DATA, n, &mut addr);
    if st != SUCCESS {
        panic!("AllocatePages({n}) failed: {st:#x}");
    }
    unsafe { core::ptr::write_bytes(addr as *mut u8, 0, n * PAGE as usize) };
    addr
}

/// Does the CPU support the no-execute page bit?
pub fn cpu_has_nx() -> bool {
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

/// Build the kernel's page tables: identity map + direct map of the first
/// 4 GiB (2 MiB pages), and the kernel image at its address. With NX the
/// kernel is mapped W^X: each page gets the permissions of the segments it
/// holds, and the direct map is never executable.
/// Identity-map `size` bytes at `base` in 4 KiB pages, if they lie above the
/// first 4 GiB (which `build` maps already, in 2 MiB pages). For the loader's
/// own code: it is still running from its identity address for the few
/// instructions after it switches to these tables, and with lots of RAM the
/// firmware may well have put it above 4 GiB.
pub fn identity_map(pml4: u64, base: u64, size: u64) {
    let start = base & !(PAGE - 1);
    let end = (base + size).div_ceil(PAGE) * PAGE;
    let mut pa = start.max(PHYS_MAP_SIZE);
    while pa < end {
        map4k(pml4, pa, pa, 0);
        pa += PAGE;
    }
}

pub fn build(k: &Kernel, fb: &Framebuffer, nx: u64) -> u64 {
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
    for i in 0..k.pages as u64 {
        let va = k.lo + i * PAGE;
        // Union of the segments that touch this page (a page can be shared,
        // e.g. the end of .rodata and the RELRO data after it).
        let (mut write, mut exec) = (false, false);
        for s in &k.segs[..k.nsegs] {
            if va < s.va + s.memsz && va + PAGE > s.va {
                write |= s.write;
                exec |= s.exec;
            }
        }
        let flags = if write { W } else { 0 } | if exec { 0 } else { nx };
        map4k(pml4, va, k.phys + i * PAGE, flags);
    }
    // The framebuffer, for the kernel's log console. It may be anywhere in
    // physical memory, so it gets its own mapping instead of the direct map.
    let base = fb.phys & !(PAGE - 1);
    let pages = (fb.phys - base + fb.size).div_ceil(PAGE);
    for i in 0..pages {
        map4k(pml4, FB_KERNEL_VIRT + i * PAGE, base + i * PAGE, W | PWT | nx);
    }
    pml4
}
