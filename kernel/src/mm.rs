//! Physical frame allocator and per-task address spaces.
//!
//! Virtual memory layout (same in every address space):
//!   0x0000_0000_0040_0000 ..          user program: a KX image at a random
//!                                     page-aligned base, W^X by segment:
//!                                     text RX, rodata R, data RW
//!   0x0000_0000_8000_0000             top of user stack
//!   0x0000_0001_0000_0000             framebuffer (console driver only)
//!   0x0000_0002_0000_0000 ..+4 GiB    PCI BARs a driver maps (uncached)
//!   0x0000_0003_0000_0000 ..+4 GiB    DMA buffers a driver allocates
//!   0x0000_0004_0000_0000 ..+64 MiB   heap (mem_alloc), growing up
//!   0x0000_0005_0000_0000 ..+4 GiB    firmware memory the ACPI server maps
//!   0x0000_0006_0000_0000 ..+8 GiB    shared memory objects (shm.rs)
//!   0xFFFF_8000_0000_0000 ..+4 GiB    direct map of physical memory (kernel)
//!   0xFFFF_D000_0000_0000 ..          PCI configuration space (ECAM, uncached)
//!   0xFFFF_D040_0000_0000 ..          PCI devices' MSI-X tables, 4 MiB each
//!   0xFFFF_FFFF_8000_0000 ..          kernel image
//!
//! The lower half (PML4 entries 0..256) belongs to the task; the upper half
//! entries are shared, supervisor-only pointers to the kernel's tables.

use crate::KCell;
use crate::arch;
use abi::{BootInfo, MAX_MEM_REGIONS, MemKind, MemRegion, PHYS_MAP_SIZE};

pub const PAGE: u64 = 4096;
pub const USER_BASE: u64 = 0x40_0000;
pub const USER_TOP: u64 = 0x0000_8000_0000_0000;
pub const USER_STACK_TOP: u64 = 0x8000_0000;
pub const FB_VADDR: u64 = 0x1_0000_0000;
/// Largest framebuffer a driver may map: 256 MiB (an 8K display needs 128).
pub const FB_MAX_PAGES: u64 = (256 << 20) / PAGE;
pub const MMIO_VADDR: u64 = 0x2_0000_0000;
pub const DMA_VADDR: u64 = 0x3_0000_0000;
pub const HEAP_VADDR: u64 = 0x4_0000_0000;
pub const PHYS_VADDR: u64 = 0x5_0000_0000;
/// Thread stacks (`thread_create`): thread `i`'s ends at
/// `THREAD_STACKS_VADDR + (i + 1) * THREAD_STRIDE`, with at least 1 MiB
/// left unmapped below it. In the heap window's upper half, which
/// `mem_alloc` never reaches.
pub const THREAD_STACKS_VADDR: u64 = HEAP_VADDR + WINDOW_SIZE / 2;
pub const THREAD_STRIDE: u64 = 2 << 20;
/// Each window above is 4 GiB.
pub const WINDOW_SIZE: u64 = 1 << 32;
const _: () = assert!(
    abi::HEAP_MAX <= WINDOW_SIZE / 2
        && THREAD_STRIDE >= abi::THREAD_STACK_MAX_PAGES * PAGE + (1 << 20)
        && abi::MAX_THREADS as u64 * THREAD_STRIDE <= WINDOW_SIZE / 2
);
pub const ECAM_VIRT: u64 = 0xFFFF_D000_0000_0000;
/// Device `i`'s MSI-X table is mapped in the 4 MiB at MSIX_VIRT + i * 4 MiB
/// (the 2 MiB pages around it).
pub const MSIX_VIRT: u64 = 0xFFFF_D040_0000_0000;
/// The kernel's copy of the image of restartable spawned task `tid` is
/// mapped at IMAGE_VIRT + tid * IMAGE_STRIDE (see `image_alloc`).
pub const IMAGE_VIRT: u64 = arch::IMAGE_VIRT;
const IMAGE_STRIDE: u64 = abi::SPAWN_MAX_IMAGE.next_multiple_of(2 << 20);

/// The DMA pool: physically contiguous pages set aside at boot, low enough
/// for devices that address only 28 bits (QEMU's edu) or 32.
pub const DMA_POOL_PAGES: usize = 1024;
const DMA_POOL_LIMIT: u64 = 256 << 20;

pub const PTE_P: u64 = 1;
pub const PTE_W: u64 = 2;
pub const PTE_U: u64 = 4;
const PTE_PWT: u64 = 8;
const PTE_PCD: u64 = 0x10;
/// Uncached memory (device registers): PAT entry 3, UC.
pub const PTE_UC: u64 = PTE_PCD | PTE_PWT;
/// Write-combining memory: PAT entry 1, which `arch::init_pat` sets to WC.
pub const PTE_WC: u64 = PTE_PWT;
const PTE_PS: u64 = 0x80;
pub const PTE_NX: u64 = 1 << 63;
/// Software bit: the frame is device memory, never free it.
pub const PTE_DEVICE: u64 = 1 << 9;
const ADDR: u64 = 0x000F_FFFF_FFFF_F000;

pub fn p2v<T>(pa: u64) -> *mut T {
    (pa + arch::PHYS_OFFSET) as *mut T
}

fn table(pa: u64) -> &'static mut [u64; 512] {
    unsafe { &mut *p2v::<[u64; 512]>(pa) }
}

// ---------------------------------------------------------------------------
// Frames: an intrusive free list threaded through the free pages themselves.
// ---------------------------------------------------------------------------

struct Frames {
    head: u64,
    free: u64,
    total: u64,
}
static FRAMES: KCell<Frames> = KCell::new(Frames { head: 0, free: 0, total: 0 });
/// Physical base of the DMA pool (0: none).
static DMA_POOL: KCell<u64> = KCell::new(0);

pub fn dma_pool() -> u64 {
    *DMA_POOL.get()
}
static KERNEL_PML4: KCell<u64> = KCell::new(0);
/// The no-execute bit (bit 63) when NX is enabled, else 0.
static NX: KCell<u64> = KCell::new(0);

/// Flag for mappings that must not be executable (0 without NX support).
pub fn nx() -> u64 {
    *NX.get()
}

pub fn free_frame(pa: u64) {
    let f = FRAMES.get();
    unsafe { *p2v::<u64>(pa) = f.head };
    f.head = pa;
    f.free += 1;
}

pub fn alloc_frame() -> Option<u64> {
    let f = FRAMES.get();
    if f.head == 0 {
        return None;
    }
    let pa = f.head;
    f.head = unsafe { *p2v::<u64>(pa) };
    f.free -= 1;
    unsafe { core::ptr::write_bytes(p2v::<u8>(pa), 0, PAGE as usize) };
    Some(pa)
}

pub fn frame_stats() -> (u64, u64) {
    let f = FRAMES.get();
    (f.free, f.total)
}

pub fn kernel_pml4() -> u64 {
    *KERNEL_PML4.get()
}

/// The firmware's memory map, as the loader passed it.
static REGIONS: KCell<([MemRegion; MAX_MEM_REGIONS], usize)> =
    KCell::new(([MemRegion { start: 0, pages: 0, kind: MemKind::Reserved }; MAX_MEM_REGIONS], 0));

/// What the memory map says about the page at `pa`; None if it doesn't
/// list it (a hole: device registers, usually).
pub fn mem_kind(pa: u64) -> Option<MemKind> {
    let (r, n) = REGIONS.get();
    r[..*n].iter().find(|r| (r.start..r.start + r.pages * PAGE).contains(&pa)).map(|r| r.kind)
}

pub fn init(bi: &BootInfo) {
    if arch::nx_enabled() {
        *NX.get() = PTE_NX;
    }
    let mem = &bi.mem[..(bi.mem_count as usize).min(MAX_MEM_REGIONS)];
    REGIONS.get().0[..mem.len()].copy_from_slice(mem);
    REGIONS.get().1 = mem.len();
    // The DMA pool: the lowest usable run of DMA_POOL_PAGES above 1 MiB and
    // below DMA_POOL_LIMIT, 2 MiB aligned (the regions aren't sorted).
    let want = DMA_POOL_PAGES as u64 * PAGE;
    let pool = mem
        .iter()
        .filter(|r| r.kind == MemKind::Usable)
        .filter_map(|r| {
            let start = r.start.max(0x10_0000).next_multiple_of(2 << 20);
            (start + want <= (r.start + r.pages * PAGE).min(DMA_POOL_LIMIT)).then_some(start)
        })
        .min();
    *DMA_POOL.get() = pool.unwrap_or(0);
    let in_pool = |pa: u64| pool.is_some_and(|p| (p..p + want).contains(&pa));
    let mut regions = 0;
    for r in mem {
        if r.kind != MemKind::Usable {
            continue;
        }
        regions += 1;
        // From the top down, so the free list hands frames out in
        // ascending order: consecutive allocations are then usually
        // physically contiguous (user mode maps memory in such runs).
        for i in (0..r.pages).rev() {
            let pa = r.start + i * PAGE;
            // Leave the first MiB alone and stay inside the direct map.
            if pa >= 0x10_0000 && pa + PAGE <= PHYS_MAP_SIZE && !in_pool(pa) {
                free_frame(pa);
            }
        }
    }
    FRAMES.get().total = FRAMES.get().free;

    // Kernel page table: just the shared upper half of the loader's tables
    // (drops the loader's identity map of low memory).
    let boot = arch::read_cr3() & ADDR;
    let k = alloc_frame().expect("out of memory");
    table(k)[256..].copy_from_slice(&table(boot)[256..]);
    *KERNEL_PML4.get() = k;
    arch::write_cr3(k);
    // The image windows' top-level entry, now: every address space copies
    // the kernel's top-level entries when it is made, and the tables below
    // it are shared. The tables below it too, so the frames a task's image
    // copy takes are all it takes (free memory says what spawning leaks).
    let e = &mut table(k)[((IMAGE_VIRT >> 39) & 511) as usize];
    assert!(*e & PTE_P == 0, "image windows overlap another kernel mapping");
    *e = alloc_frame().expect("out of memory") | PTE_P | PTE_W;
    for tid in 0..crate::task::MAX_TASKS as u64 {
        for part in (0..IMAGE_STRIDE).step_by(2 << 20) {
            assert!(map_kernel_tables(IMAGE_VIRT + tid * IMAGE_STRIDE + part), "out of memory");
        }
    }

    let (free, _) = frame_stats();
    kinfo!("kiln: {} MiB free in {} regions, kernel page table at {:#x}", free / 256, regions, k);
    match pool {
        Some(p) => kinfo!("kiln: DMA pool: {} KiB at {:#x}", want / 1024, p),
        None => kprintln!("kiln: no DMA pool: no {} KiB of free memory below {} MiB", want / 1024, DMA_POOL_LIMIT >> 20),
    }
}

// ---------------------------------------------------------------------------
// Address spaces
// ---------------------------------------------------------------------------

pub fn new_address_space() -> Option<u64> {
    let pml4 = alloc_frame()?;
    table(pml4)[256..].copy_from_slice(&table(kernel_pml4())[256..]);
    Some(pml4)
}

/// Map `va -> pa` in a user address space. Returns false if out of memory.
pub fn map(pml4: u64, va: u64, pa: u64, flags: u64) -> bool {
    let mut t = pml4;
    for shift in [39u64, 30, 21] {
        let e = &mut table(t)[((va >> shift) & 511) as usize];
        if *e & PTE_P == 0 {
            match alloc_frame() {
                Some(f) => *e = f | PTE_P | PTE_W | PTE_U,
                None => return false,
            }
        }
        t = *e & ADDR;
    }
    table(t)[((va >> 12) & 511) as usize] = (pa & ADDR) | flags | PTE_P;
    arch::page_table_changed(pml4);
    true
}

/// Map `size` bytes of device memory at `pa` into the kernel's upper half at
/// `va`, uncached, in 2 MiB pages (both 2 MiB aligned). Only before the
/// first task starts: tasks copy the kernel's top-level entries when they
/// are created. Returns false if out of memory.
pub fn map_kernel_mmio(va: u64, pa: u64, size: u64) -> bool {
    let big = 2u64 << 20;
    let mut off = 0;
    while off < size {
        let v = va + off;
        let mut t = kernel_pml4();
        for shift in [39u64, 30] {
            let e = &mut table(t)[((v >> shift) & 511) as usize];
            if *e & PTE_P == 0 {
                let Some(f) = alloc_frame() else { return false };
                *table(f) = [0; 512];
                *e = f | PTE_P | PTE_W;
            }
            t = *e & ADDR;
        }
        table(t)[((v >> 21) & 511) as usize] = ((pa + off) & ADDR) | PTE_P | PTE_W | PTE_PS | PTE_UC | nx();
        off += big;
    }
    true
}

/// Return the leaf page-table entry for `va`, if mapped.
pub fn lookup(pml4: u64, va: u64) -> Option<u64> {
    let mut t = pml4;
    for shift in [39u64, 30, 21] {
        let e = table(t)[((va >> shift) & 511) as usize];
        if e & PTE_P == 0 {
            return None;
        }
        t = e & ADDR;
    }
    let e = table(t)[((va >> 12) & 511) as usize];
    (e & PTE_P != 0).then_some(e)
}

pub fn pte_addr(pte: u64) -> u64 {
    pte & ADDR
}

/// Call `f(va, pte)` for every page mapped in `pml4`'s user half, in
/// ascending order of address.
#[cfg_attr(target_os = "none", allow(dead_code))] // user mode's
pub fn for_each_user_page(pml4: u64, mut f: impl FnMut(u64, u64)) {
    for (i4, &l4) in table(pml4)[..256].iter().enumerate() {
        if l4 & PTE_P == 0 {
            continue;
        }
        for (i3, &l3) in table(l4 & ADDR).iter().enumerate() {
            if l3 & PTE_P == 0 || l3 & PTE_PS != 0 {
                continue;
            }
            for (i2, &l2) in table(l3 & ADDR).iter().enumerate() {
                if l2 & PTE_P == 0 || l2 & PTE_PS != 0 {
                    continue;
                }
                for (i1, &l1) in table(l2 & ADDR).iter().enumerate() {
                    if l1 & PTE_P != 0 {
                        let va = (i4 as u64) << 39 | (i3 as u64) << 30 | (i2 as u64) << 21 | (i1 as u64) << 12;
                        f(va, l1);
                    }
                }
            }
        }
    }
}

/// Unmap one 4 KiB page of the kernel image. The upper-half tables are
/// shared by every address space, so this takes effect everywhere.
pub fn unmap_kernel_page(va: u64) {
    let mut t = kernel_pml4();
    for shift in [39u64, 30, 21] {
        let e = table(t)[((va >> shift) & 511) as usize];
        assert!(e & PTE_P != 0 && e & PTE_PS == 0, "kernel page {va:#x} is not 4K-mapped");
        t = e & ADDR;
    }
    table(t)[((va >> 12) & 511) as usize] = 0;
    arch::invlpg(va);
}

/// Kernel memory for a copy of the `len`-byte image of task `tid` (at most
/// `abi::SPAWN_MAX_IMAGE`), in its image window; None if out of memory
/// (nothing is left mapped). Released by `image_free(tid, len)`.
pub fn image_alloc(tid: usize, len: u64) -> Option<&'static mut [u8]> {
    debug_assert!(len <= abi::SPAWN_MAX_IMAGE && abi::SPAWN_MAX_IMAGE <= IMAGE_STRIDE);
    let va = IMAGE_VIRT + tid as u64 * IMAGE_STRIDE;
    for i in 0..len.div_ceil(PAGE) {
        let Some(f) = alloc_frame() else {
            image_free(tid, i * PAGE);
            return None;
        };
        if !map_kernel_page(va + i * PAGE, f) {
            free_frame(f);
            image_free(tid, i * PAGE);
            return None;
        }
    }
    Some(unsafe { core::slice::from_raw_parts_mut(va as *mut u8, len as usize) })
}

/// Give back the frames of task `tid`'s image copy (`len` bytes). The
/// window's page tables stay, for the next task in the slot.
pub fn image_free(tid: usize, len: u64) {
    let va = IMAGE_VIRT + tid as u64 * IMAGE_STRIDE;
    for i in 0..len.div_ceil(PAGE) {
        let v = va + i * PAGE;
        if let Some(pte) = lookup(kernel_pml4(), v) {
            unmap_kernel_page(v);
            free_frame(pte & ADDR);
        }
    }
}

/// Map one 4 KiB page of kernel data (not executable) in the image
/// windows (whose tables `init` made).
fn map_kernel_page(va: u64, pa: u64) -> bool {
    match kernel_table(va) {
        Some(t) => {
            table(t)[((va >> 12) & 511) as usize] = (pa & ADDR) | PTE_P | PTE_W | nx();
            arch::kernel_page_mapped(va, pa);
            true
        }
        None => false,
    }
}

/// Make the page tables for the kernel address `va` below its top-level
/// entry (which must be there). False if out of memory.
fn map_kernel_tables(va: u64) -> bool {
    let mut t = kernel_pml4();
    for shift in [39u64, 30, 21] {
        let e = &mut table(t)[((va >> shift) & 511) as usize];
        if *e & PTE_P == 0 {
            assert!(shift != 39, "no top-level entry for {va:#x}");
            let Some(f) = alloc_frame() else { return false };
            *e = f | PTE_P | PTE_W;
        }
        t = *e & ADDR;
    }
    true
}

/// The last-level table for kernel address `va`, if there is one.
fn kernel_table(va: u64) -> Option<u64> {
    let mut t = kernel_pml4();
    for shift in [39u64, 30, 21] {
        let e = table(t)[((va >> shift) & 511) as usize];
        if e & PTE_P == 0 {
            return None;
        }
        t = e & ADDR;
    }
    Some(t)
}

/// Unmap one 4 KiB page of a user address space (the current one: the TLB
/// entry is dropped here, and there is one CPU). The frame is not freed.
pub fn unmap_user_page(pml4: u64, va: u64) {
    let mut t = pml4;
    for shift in [39u64, 30, 21] {
        let e = table(t)[((va >> shift) & 511) as usize];
        if e & PTE_P == 0 || e & PTE_PS != 0 {
            return;
        }
        t = e & ADDR;
    }
    table(t)[((va >> 12) & 511) as usize] = 0;
    arch::invlpg(va);
    arch::page_table_changed(pml4);
}

/// Is `[ptr, ptr+len)` user-accessible (and writable, if asked) in `pml4`?
pub fn user_range_ok(pml4: u64, ptr: u64, len: u64, write: bool) -> bool {
    let Some(end) = ptr.checked_add(len) else { return false };
    if ptr < USER_BASE || end > USER_TOP {
        return false;
    }
    let mut page = ptr & !(PAGE - 1);
    while page < end {
        match lookup(pml4, page) {
            Some(e) if e & PTE_U != 0 && (!write || e & PTE_W != 0) => {}
            _ => return false,
        }
        page += PAGE;
    }
    true
}

/// Free every page of the lower half (except device memory) and the tables.
/// How many frames `pml4`'s user half uses for page tables, itself included.
pub fn table_frames(pml4: u64) -> u64 {
    let present = |e: &u64| e & PTE_P != 0;
    let mut n = 1;
    for &l4 in table(pml4)[..256].iter().filter(|e| present(e)) {
        n += 1;
        for &l3 in table(l4 & ADDR).iter().filter(|e| present(e)) {
            n += 1 + table(l3 & ADDR).iter().filter(|e| present(e)).count() as u64;
        }
    }
    n
}

pub fn free_address_space(pml4: u64) {
    arch::address_space_freed(pml4);
    for &l4 in &table(pml4)[..256] {
        if l4 & PTE_P == 0 {
            continue;
        }
        for &l3 in table(l4 & ADDR).iter() {
            if l3 & PTE_P == 0 {
                continue;
            }
            for &l2 in table(l3 & ADDR).iter() {
                if l2 & PTE_P == 0 {
                    continue;
                }
                for &l1 in table(l2 & ADDR).iter() {
                    if l1 & PTE_P != 0 && l1 & PTE_DEVICE == 0 {
                        free_frame(l1 & ADDR);
                    }
                }
                free_frame(l2 & ADDR);
            }
            free_frame(l3 & ADDR);
        }
        free_frame(l4 & ADDR);
    }
    free_frame(pml4);
}
