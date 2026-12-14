//! The x86_64 side of ulib: the system call instruction, the time stamp
//! counter, and port I/O. The rest of ulib is the same on every
//! architecture. (Under kiln's user mode, `arch/um` in the kernel, these same
//! instructions run in a Linux process: `syscall` and port I/O trap to it.)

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

/// The C library's memory functions, which the compiler calls for copies,
/// fills and compares. (The soft-float `x86_64-unknown-none` target had
/// them built in; the Linux target that user programs are built for, with
/// no `std`, expects them from a C library.) The string instructions keep
/// the compiler from turning the loops back into calls to themselves.
mod mem {
    use core::arch::asm;
    use core::ffi::{c_char, c_int, c_void};

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn memcpy(dst: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
        unsafe {
            asm!("rep movsb", inout("rcx") n => _, inout("rdi") dst => _, inout("rsi") src => _,
                 options(nostack, preserves_flags))
        };
        dst
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn memmove(dst: *mut c_void, src: *const c_void, n: usize) -> *mut c_void {
        if (dst as usize).wrapping_sub(src as usize) >= n {
            // No overlap, or the destination starts first: copy forwards.
            return unsafe { memcpy(dst, src, n) };
        }
        // The destination starts inside the source: copy backwards.
        unsafe {
            asm!("std", "rep movsb", "cld",
                 inout("rcx") n => _, inout("rdi") (dst as *mut u8).wrapping_add(n).wrapping_sub(1) => _,
                 inout("rsi") (src as *const u8).wrapping_add(n).wrapping_sub(1) => _, options(nostack))
        };
        dst
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn memset(dst: *mut c_void, c: c_int, n: usize) -> *mut c_void {
        unsafe {
            asm!("rep stosb", inout("rcx") n => _, inout("rdi") dst => _, in("al") c as u8,
                 options(nostack, preserves_flags))
        };
        dst
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn memcmp(a: *const c_void, b: *const c_void, n: usize) -> c_int {
        let (a, b) = (a as *const u8, b as *const u8);
        for i in 0..n {
            let (x, y) = unsafe { (*a.add(i), *b.add(i)) };
            if x != y {
                return x as c_int - y as c_int;
            }
        }
        0
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn bcmp(a: *const c_void, b: *const c_void, n: usize) -> c_int {
        unsafe { memcmp(a, b, n) }
    }

    #[unsafe(no_mangle)]
    pub unsafe extern "C" fn strlen(s: *const c_char) -> usize {
        let mut n = 0;
        while unsafe { *s.add(n) } != 0 {
            n += 1;
        }
        n
    }
}
