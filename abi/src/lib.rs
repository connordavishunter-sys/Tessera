//! Definitions shared by the UEFI loader, the kernel and user space.
//!
//! Everything here is `#[repr(C)]` plain data so that the three separately
//! compiled programs agree on layout.
#![no_std]

// ---------------------------------------------------------------------------
// Loader -> kernel hand-off
// ---------------------------------------------------------------------------

/// Virtual base of the kernel's direct map of physical memory (first 4 GiB).
pub const PHYS_OFFSET: u64 = 0xFFFF_8000_0000_0000;
/// Amount of physical address space covered by the direct map.
pub const PHYS_MAP_SIZE: u64 = 4 << 30;

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelFormat {
    /// Byte order R, G, B, reserved.
    Rgb = 0,
    /// Byte order B, G, R, reserved.
    Bgr = 1,
}

#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Framebuffer {
    /// Physical address of the linear framebuffer.
    pub phys: u64,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    /// Pixels (not bytes) per scan line.
    pub stride: u32,
    pub format: PixelFormat,
}

/// One UEFI memory map entry, normalized by the loader.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct MemRegion {
    pub start: u64,
    pub pages: u64,
    pub kind: MemKind,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemKind {
    /// Free for the kernel to use (conventional + boot services memory).
    Usable = 0,
    /// Kernel image, boot stack, page tables, this boot info.
    Loader = 1,
    /// Anything else (firmware, ACPI, MMIO...).
    Reserved = 2,
}

pub const MAX_MEM_REGIONS: usize = 256;

#[repr(C)]
pub struct BootInfo {
    pub magic: u64,
    pub fb: Framebuffer,
    pub mem_count: u64,
    pub mem: [MemRegion; MAX_MEM_REGIONS],
}

pub const BOOTINFO_MAGIC: u64 = 0x4B49_4C4E_424F_4F54; // "KILNBOOT"

// ---------------------------------------------------------------------------
// System calls (`syscall`; rax = number, rdi/rsi/rdx = args, result in rax;
// rcx and r11 are clobbered, everything else is preserved)
// ---------------------------------------------------------------------------

pub const SYS_SEND: u64 = 0;
pub const SYS_RECV: u64 = 1;
pub const SYS_CALL: u64 = 2;
pub const SYS_REPLY: u64 = 3;
pub const SYS_YIELD: u64 = 4;
pub const SYS_EXIT: u64 = 5;
pub const SYS_IRQ_REGISTER: u64 = 6;
pub const SYS_TASK_INFO: u64 = 7;
pub const SYS_SYSINFO: u64 = 8;
pub const SYS_MAP_FRAMEBUFFER: u64 = 9;
pub const SYS_SLEEP: u64 = 10;

/// Timeout argument (milliseconds) of send / recv / call: block for as long
/// as it takes. A timeout of 0 means "don't block" (not allowed for call).
pub const TIMEOUT_NEVER: u64 = u64::MAX;

/// `recv` from any sender.
pub const ANY: u64 = u64::MAX;
/// Hardware interrupts arrive as messages from pseudo-sender `IRQ_SENDER_BASE + irq`.
pub const IRQ_SENDER_BASE: u64 = 0x1000;

// Error returns (negative numbers as u64).
pub const E_INVAL: u64 = -1i64 as u64;
pub const E_DEAD: u64 = -2i64 as u64;
pub const E_FAULT: u64 = -3i64 as u64;
pub const E_PERM: u64 = -4i64 as u64;
pub const E_NOT_WAITING: u64 = -5i64 as u64;
/// The timeout passed to send / recv / call expired first.
pub const E_TIMEOUT: u64 = -6i64 as u64;

pub fn is_err(v: u64) -> bool {
    (v as i64) < 0
}

pub const MSG_DATA: usize = 200;

/// An IPC message. The kernel copies the whole 256 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Message {
    /// Filled in by the kernel with the sending task id.
    pub sender: u64,
    pub label: u64,
    pub args: [u64; 4],
    pub len: u64,
    pub data: [u8; MSG_DATA],
}

impl Message {
    pub const fn new(label: u64) -> Self {
        Message { sender: 0, label, args: [0; 4], len: 0, data: [0; MSG_DATA] }
    }
    pub fn bytes(&self) -> &[u8] {
        &self.data[..(self.len as usize).min(MSG_DATA)]
    }
    pub fn set_bytes(&mut self, b: &[u8]) {
        let n = b.len().min(MSG_DATA);
        self.data[..n].copy_from_slice(&b[..n]);
        self.len = n as u64;
    }
}

const _: () = assert!(core::mem::size_of::<Message>() == 256);

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TaskInfo {
    pub state: u64,
    pub name: [u8; 16],
    pub cpu_ticks: u64,
    pub restarts: u64,
    pub user_pages: u64,
}

pub const TASK_FREE: u64 = 0;
pub const TASK_READY: u64 = 1;
pub const TASK_RUNNING: u64 = 2;
pub const TASK_SENDING: u64 = 3;
pub const TASK_RECEIVING: u64 = 4;
pub const TASK_WAIT_REPLY: u64 = 5;
pub const TASK_ZOMBIE: u64 = 6;
pub const TASK_SLEEPING: u64 = 7;

pub fn task_state_name(s: u64) -> &'static str {
    match s {
        TASK_FREE => "free",
        TASK_READY => "ready",
        TASK_RUNNING => "running",
        TASK_SENDING => "send-blocked",
        TASK_RECEIVING => "recv-blocked",
        TASK_WAIT_REPLY => "reply-blocked",
        TASK_ZOMBIE => "zombie",
        TASK_SLEEPING => "sleeping",
        _ => "?",
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SysInfo {
    pub ticks: u64,
    pub hz: u64,
    pub free_frames: u64,
    pub total_frames: u64,
    pub ctx_switches: u64,
    pub ipc_messages: u64,
    pub syscalls: u64,
    pub max_tasks: u64,
}

/// Framebuffer mapping returned to the console driver.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct FbMapping {
    pub vaddr: u64,
    pub width: u64,
    pub height: u64,
    pub stride: u64,
    /// 0 = RGB, 1 = BGR
    pub format: u64,
}

// ---------------------------------------------------------------------------
// Well-known task ids (the kernel starts tasks in this order)
// ---------------------------------------------------------------------------

pub const TID_IDLE: u64 = 0;
pub const TID_CONSOLE: u64 = 1;
pub const TID_PING: u64 = 2;
pub const TID_GLAZE: u64 = 3;

/// Ping server: a message with this label gets no reply (for timeout tests).
pub const PING_NO_REPLY: u64 = u64::MAX;

// Console server protocol (message labels).
pub const CON_WRITE: u64 = 1;
pub const CON_READ: u64 = 2;
pub const CON_CLEAR: u64 = 3;
pub const CON_REBOOT: u64 = 4;
pub const CON_POWEROFF: u64 = 5;
