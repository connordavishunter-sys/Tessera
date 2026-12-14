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
