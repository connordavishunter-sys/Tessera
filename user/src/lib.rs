//! ulib: the user-space runtime. System call wrappers, a console client,
//! port I/O for drivers, and the program entry/panic glue.
#![no_std]

pub use abi::*;

pub mod console;
pub mod font;

use core::arch::asm;

#[inline(always)]
pub fn syscall(n: u64, a: u64, b: u64) -> u64 {
    let ret;
    // The kernel preserves every register except rax.
    unsafe { asm!("int 0x80", inlateout("rax") n => ret, in("rdi") a, in("rsi") b, options(nostack)) };
    ret
}

/// Send `m` to `dst`; blocks until `dst` receives it.
pub fn send(dst: u64, m: &Message) -> u64 {
    syscall(SYS_SEND, dst, m as *const _ as u64)
}

/// Receive a message from `from` (or `ANY`). Returns the sender id.
pub fn recv(from: u64, m: &mut Message) -> u64 {
    syscall(SYS_RECV, from, m as *mut _ as u64)
}

/// Send `m` to `dst` and wait for the reply, which overwrites `m`.
pub fn call(dst: u64, m: &mut Message) -> u64 {
    syscall(SYS_CALL, dst, m as *mut _ as u64)
}

/// Reply to a task blocked in `call` to us. Never blocks.
pub fn reply(dst: u64, m: &Message) -> u64 {
    syscall(SYS_REPLY, dst, m as *const _ as u64)
}

pub fn yield_now() {
    syscall(SYS_YIELD, 0, 0);
}

pub fn exit() -> ! {
    syscall(SYS_EXIT, 0, 0);
    unreachable!()
}

pub fn irq_register(irq: u64) -> u64 {
    syscall(SYS_IRQ_REGISTER, irq, 0)
}

pub fn task_info(tid: u64, info: &mut TaskInfo) -> u64 {
    syscall(SYS_TASK_INFO, tid, info as *mut _ as u64)
}

pub fn sysinfo(info: &mut SysInfo) -> u64 {
    syscall(SYS_SYSINFO, info as *mut _ as u64, 0)
}

pub fn map_framebuffer(fb: &mut FbMapping) -> u64 {
    syscall(SYS_MAP_FRAMEBUFFER, fb as *mut _ as u64, 0)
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

/// Declare the program's `main`: `ulib::entry!(main);`
#[macro_export]
macro_rules! entry {
    ($main:path) => {
        #[unsafe(no_mangle)]
        #[unsafe(link_section = ".text._start")]
        pub extern "C" fn _start() -> ! {
            $main();
            $crate::exit()
        }
    };
}

#[panic_handler]
fn panic(info: &core::panic::PanicInfo) -> ! {
    println!("panic: {}", info);
    exit()
}
