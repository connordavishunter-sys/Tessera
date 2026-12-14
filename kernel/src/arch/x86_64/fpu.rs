//! The FPU, SSE and AVX registers of user tasks.
//!
//! The kernel is built soft-float and never touches these registers, so
//! whatever they hold belongs to the last user task that ran. Each task has
//! a save area here; `switch` saves the registers of the task they belong
//! to and loads the next one's, but only when a different user task runs:
//! switching to the idle task and back (a task waiting for an interrupt)
//! saves nothing.
//!
//! XSAVE/XRSTOR save x87, SSE and, where the CPU has it, AVX (XCR0 enables
//! those three and nothing larger). A CPU without XSAVE gets
//! FXSAVE/FXRSTOR: x87 and SSE.

use core::arch::asm;

use crate::KCell;
use crate::task::MAX_TASKS;

/// A save area. XSAVE's standard layout for x87, SSE and AVX is 832 bytes
/// (`init` checks what the CPU says); FXSAVE's is 512. Both want 64-byte
/// (XSAVE) or 16-byte (FXSAVE) alignment.
const AREA_BYTES: usize = 1024;

#[repr(C, align(64))]
#[derive(Clone, Copy)]
struct Area([u8; AREA_BYTES]);

static AREAS: KCell<[Area; MAX_TASKS]> = KCell::new([Area([0; AREA_BYTES]); MAX_TASKS]);
/// The state a task starts with: what FNINIT and the power-on MXCSR give
/// (all exceptions masked, round to nearest).
static CLEAN: KCell<Area> = KCell::new(Area([0; AREA_BYTES]));
/// The XCR0 components saved, or 0 for FXSAVE.
static XCR0: KCell<u64> = KCell::new(0);
/// The task whose state is in the registers (NONE: nobody's).
static LOADED: KCell<usize> = KCell::new(NONE);
const NONE: usize = usize::MAX;

const CR0_MP: u64 = 1 << 1;
const CR0_EM: u64 = 1 << 2;
const CR0_TS: u64 = 1 << 3;
const CR0_NE: u64 = 1 << 5;
const CR4_OSFXSR: u64 = 1 << 9;
const CR4_OSXMMEXCPT: u64 = 1 << 10;
const CR4_OSXSAVE: u64 = 1 << 18;
const XCR0_X87: u64 = 1 << 0;
const XCR0_SSE: u64 = 1 << 1;
const XCR0_AVX: u64 = 1 << 2;
const MXCSR_DEFAULT: u32 = 0x1F80;

fn save(a: &mut Area) {
    let p = a.0.as_mut_ptr();
    let xcr0 = *XCR0.get();
    unsafe {
        if xcr0 != 0 {
            asm!("xsave64 [{}]", in(reg) p, in("eax") xcr0 as u32, in("edx") (xcr0 >> 32) as u32,
                 options(nostack, preserves_flags));
        } else {
            asm!("fxsave64 [{}]", in(reg) p, options(nostack, preserves_flags));
        }
    }
}

fn restore(a: &Area) {
    let p = a.0.as_ptr();
    let xcr0 = *XCR0.get();
    unsafe {
        if xcr0 != 0 {
            asm!("xrstor64 [{}]", in(reg) p, in("eax") xcr0 as u32, in("edx") (xcr0 >> 32) as u32,
                 options(nostack, preserves_flags));
        } else {
            asm!("fxrstor64 [{}]", in(reg) p, options(nostack, preserves_flags));
        }
    }
}

fn xsetbv(v: u64) {
    unsafe {
        asm!("xsetbv", in("ecx") 0u32, in("eax") v as u32, in("edx") (v >> 32) as u32,
             options(nomem, nostack, preserves_flags))
    };
}

/// Turn the FPU and SSE on for user mode, and make the clean state.
pub fn init() {
    use core::arch::x86_64::{__cpuid, __cpuid_count};
    // FPU exceptions report as #MF (NE), WAIT honours TS (MP), no emulation
    // (EM), and no lazy switching (TS clear).
    super::write_cr0(super::read_cr0() & !(CR0_EM | CR0_TS) | CR0_MP | CR0_NE);
    #[allow(unused_unsafe)]
    let ecx = unsafe { __cpuid(1).ecx };
    let (has_xsave, has_avx) = (ecx & (1 << 26) != 0, ecx & (1 << 28) != 0);
    let mut cr4 = super::read_cr4() | CR4_OSFXSR | CR4_OSXMMEXCPT;
    if has_xsave {
        cr4 |= CR4_OSXSAVE;
    }
    super::write_cr4(cr4);
    let how = if has_xsave {
        let xcr0 = XCR0_X87 | XCR0_SSE | if has_avx { XCR0_AVX } else { 0 };
        xsetbv(xcr0);
        // The size of the area for the components now enabled.
        #[allow(unused_unsafe)]
        let size = unsafe { __cpuid_count(0xD, 0).ebx } as usize;
        assert!(size <= AREA_BYTES, "XSAVE area of {size} bytes");
        *XCR0.get() = xcr0;
        if has_avx { "x87, SSE and AVX, saved with XSAVE" } else { "x87 and SSE, saved with XSAVE" }
    } else {
        "x87 and SSE, saved with FXSAVE"
    };
    unsafe {
        asm!("fninit", options(nomem, nostack, preserves_flags));
        asm!("ldmxcsr [{}]", in(reg) &MXCSR_DEFAULT, options(nostack, preserves_flags, readonly));
    }
    save(CLEAN.get());
    for a in AREAS.get().iter_mut() {
        *a = *CLEAN.get();
    }
    kinfo!("kiln: user tasks have the FPU: {how}");
}

/// Task `tid` is starting afresh: it gets the clean state.
pub fn reset(tid: usize) {
    AREAS.get()[tid] = *CLEAN.get();
    if *LOADED.get() == tid {
        restore(&AREAS.get()[tid]);
    }
}

/// The scheduler is switching to task `to` (0, the idle task, runs only
/// kernel code and leaves the registers as they are).
pub fn switch(to: usize) {
    let loaded = LOADED.get();
    if to == 0 || *loaded == to {
        return;
    }
    let areas = AREAS.get();
    if *loaded != NONE {
        save(&mut areas[*loaded]);
    }
    restore(&areas[to]);
    *loaded = to;
}
