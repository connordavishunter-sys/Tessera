//! kiln's system call interface, as std needs it: the numbers, the message
//! layout and the few protocols std speaks itself (the console's, the
//! pipe's). A copy of what abi/src has, since std can't depend on that crate;
//! `kstd/tests/abi.rs` checks that the two agree.

#![allow(dead_code)]

use crate::arch::asm;

pub const SYS_SEND: u64 = 0;
pub const SYS_RECV: u64 = 1;
pub const SYS_CALL: u64 = 2;
pub const SYS_YIELD: u64 = 4;
pub const SYS_EXIT: u64 = 5;
pub const SYS_TASK_INFO: u64 = 7;
pub const SYS_SYSINFO: u64 = 8;
pub const SYS_SLEEP: u64 = 10;
pub const SYS_HANDLE_CLOSE: u64 = 14;
pub const SYS_HANDLE_INFO: u64 = 15;
pub const SYS_MEM_ALLOC: u64 = 27;
pub const SYS_TASK_WAIT: u64 = 33;
pub const SYS_TASK_ARGS: u64 = 35;
pub const SYS_HANDLE_FIND: u64 = 41;
pub const SYS_THREAD_CREATE: u64 = 45;
pub const SYS_THREAD_EXIT: u64 = 46;
pub const SYS_FUTEX_WAIT: u64 = 47;
pub const SYS_FUTEX_WAKE: u64 = 48;
pub const SYS_SET_TLS: u64 = 49;

pub const E_INVAL: u64 = -1i64 as u64;
pub const E_DEAD: u64 = -2i64 as u64;
pub const E_FAULT: u64 = -3i64 as u64;
pub const E_PERM: u64 = -4i64 as u64;
pub const E_NOT_WAITING: u64 = -5i64 as u64;
pub const E_TIMEOUT: u64 = -6i64 as u64;
pub const E_BADHANDLE: u64 = -7i64 as u64;
pub const E_PROTOCOL: u64 = -8i64 as u64;
pub const E_NOSPACE: u64 = -9i64 as u64;
pub const E_TRAP: u64 = -10i64 as u64;
pub const E_UNSUPPORTED: u64 = -11i64 as u64;
pub const E_NOENT: u64 = -12i64 as u64;
pub const E_EXIST: u64 = -13i64 as u64;
pub const E_NOTEMPTY: u64 = -14i64 as u64;
pub const E_FULL: u64 = -15i64 as u64;
pub const E_IO: u64 = -16i64 as u64;
pub const E_LIMIT: u64 = -17i64 as u64;
pub const E_AGAIN: u64 = -18i64 as u64;

pub const TIMEOUT_NEVER: u64 = u64::MAX;
pub const TASK_SELF: u64 = u64::MAX;
pub const ARGS_MAX: usize = 128;
pub const MSG_DATA: usize = 192;
pub const MAX_THREADS: usize = 16;
pub const THREAD_STACK_MAX_PAGES: u64 = 256;
pub const HEAP_MAX: u64 = 64 << 20;

pub fn is_err(v: u64) -> bool {
    (v as i64) < 0
}

/// `abi::handle_name`: the first 8 bytes of a name, as a number.
pub const fn handle_name(name: &str) -> u64 {
    let (b, mut a, mut i) = (name.as_bytes(), [0u8; 8], 0);
    while i < b.len() && i < 8 {
        a[i] = b[i];
        i += 1;
    }
    u64::from_le_bytes(a)
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Message {
    pub badge: u64,
    pub label: u64,
    pub args: [u64; 4],
    pub handles: [u32; 2],
    pub len: u64,
    pub data: [u8; MSG_DATA],
}

const _: () = assert!(size_of::<Message>() == 256);

impl Message {
    pub const fn new(label: u64) -> Self {
        Message { badge: 0, label, args: [0; 4], handles: [0; 2], len: 0, data: [0; MSG_DATA] }
    }
    pub fn set_bytes(&mut self, b: &[u8]) {
        let n = b.len().min(MSG_DATA);
        self.data[..n].copy_from_slice(&b[..n]);
        self.len = n as u64;
    }
    pub fn bytes(&self) -> &[u8] {
        &self.data[..(self.len as usize).min(MSG_DATA)]
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct HandleInfo {
    pub kind: u64,
    pub rights: u64,
    pub badge: u64,
    pub object: u64,
    pub protocol: [u8; 16],
    pub state: u64,
    pub name: u64,
    pub epoch: u64,
    pub replays: u64,
    pub dead: u64,
    pub exit: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TaskInfo {
    pub state: u64,
    pub name: [u8; 16],
    pub cpu_ns: u64,
    pub restarts: u64,
    pub user_pages: u64,
    pub base: u64,
    pub privileges: u64,
    pub mem_pages: u64,
    pub mem_limit: u64,
    pub leader: u64,
    pub thread: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SysInfo {
    pub uptime_ns: u64,
    pub timer_irqs: u64,
    pub tsc_hz: u64,
    pub free_frames: u64,
    pub total_frames: u64,
    pub ctx_switches: u64,
    pub ipc_messages: u64,
    pub syscalls: u64,
    pub max_tasks: u64,
    pub table_frames: u64,
    pub dma_used: u64,
    pub dma_pages: u64,
    pub rsdp: u64,
    pub sci_irqs: u64,
    pub spawned: u64,
    pub mem_objects: u64,
    pub mem_pages: u64,
    pub rtc_secs: i64,
    pub rtc_ns: u64,
}

pub mod console {
    pub const WRITE: u64 = 1;
    pub const READ: u64 = 2;
}

pub mod pipe {
    pub const DATA: u64 = 1;
    pub const OPEN: u64 = 2;
    pub const END: u64 = 3;
}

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

#[inline(always)]
pub fn syscall(n: u64, a: u64, b: u64) -> u64 {
    syscall3(n, a, b, 0)
}

/// Send `m` through client handle `h` and wait for the reply, which
/// overwrites `m`. Returns the kernel's error or, failing that, the
/// server's (the reply's label), as one value: 0 if all went well.
pub fn call(h: u64, m: &mut Message) -> u64 {
    let r = syscall3(SYS_CALL, h, m as *mut _ as u64, TIMEOUT_NEVER);
    if is_err(r) {
        r
    } else if is_err(m.label) {
        m.label
    } else {
        0
    }
}

/// The slot of my handle called `name`, or 0.
pub fn handle(name: &str) -> u64 {
    let r = syscall(SYS_HANDLE_FIND, handle_name(name), 0);
    if is_err(r) { 0 } else { r }
}

pub fn yield_now() {
    syscall(SYS_YIELD, 0, 0);
}

/// Block for at least `ms` milliseconds.
pub fn sleep_ms(ms: u64) {
    syscall(SYS_SLEEP, ms, 0);
}

/// Nanoseconds since boot.
pub fn now_ns() -> u64 {
    let mut si = SysInfo::default();
    syscall(SYS_SYSINFO, &mut si as *mut _ as u64, 0);
    si.uptime_ns
}

/// End this task with exit status `code` (0-255).
pub fn exit(code: u8) -> ! {
    syscall(SYS_EXIT, code as u64, 0);
    core::intrinsics::abort_immediate()
}

/// More zeroed memory for this task, or null.
pub fn mem_alloc(pages: u64) -> *mut u8 {
    let r = syscall(SYS_MEM_ALLOC, pages, 0);
    if is_err(r) { crate::ptr::null_mut() } else { r as *mut u8 }
}
