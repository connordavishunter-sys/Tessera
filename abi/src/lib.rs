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
// 11-13 (ep_create, handle_mint, handle_dup) come with handle passing.
pub const SYS_HANDLE_CLOSE: u64 = 14;
pub const SYS_HANDLE_INFO: u64 = 15;

/// Timeout argument (milliseconds) of send / recv / call: block for as long
/// as it takes. A timeout of 0 means "don't block" (not allowed for call).
pub const TIMEOUT_NEVER: u64 = u64::MAX;

/// Badge of an interrupt message: `IRQ_BADGE | irq`. Client badges never
/// have the top bit set.
pub const IRQ_BADGE: u64 = 1 << 63;

// Error returns (negative numbers as u64).
pub const E_INVAL: u64 = -1i64 as u64;
pub const E_DEAD: u64 = -2i64 as u64;
pub const E_FAULT: u64 = -3i64 as u64;
pub const E_PERM: u64 = -4i64 as u64;
pub const E_NOT_WAITING: u64 = -5i64 as u64;
/// The timeout passed to send / recv / call expired first.
pub const E_TIMEOUT: u64 = -6i64 as u64;
/// Not a valid handle of the right kind in this task.
pub const E_BADHANDLE: u64 = -7i64 as u64;
/// A handle table is full.
pub const E_NOSPACE: u64 = -9i64 as u64;

pub fn is_err(v: u64) -> bool {
    (v as i64) < 0
}

pub const MSG_DATA: usize = 192;

/// An IPC message. The kernel copies the whole 256 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Message {
    /// Set by the kernel: the badge of the client handle it was sent
    /// through, `IRQ_BADGE | irq` for an interrupt, 0 for a reply.
    pub badge: u64,
    pub label: u64,
    pub args: [u64; 4],
    /// Handles to pass (indices in the sender's table; 0 = none). Not
    /// supported yet: the kernel rejects a message with any set.
    pub handles: [u32; 2],
    pub len: u64,
    pub data: [u8; MSG_DATA],
}

impl Message {
    pub const fn new(label: u64) -> Self {
        Message { badge: 0, label, args: [0; 4], handles: [0; 2], len: 0, data: [0; MSG_DATA] }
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
// Handles
// ---------------------------------------------------------------------------

/// Slots per task. Slot 0 is never used, so 0 means "no handle".
pub const MAX_HANDLES: usize = 32;

pub const HANDLE_FREE: u64 = 0;
/// May `recv` on an endpoint (and later mint client handles for it).
pub const HANDLE_OWNER: u64 = 1;
/// May `send` / `call` an endpoint.
pub const HANDLE_CLIENT: u64 = 2;
/// Answers one call; made by `recv`, used up by `reply` or `handle_close`.
pub const HANDLE_REPLY: u64 = 3;

pub fn handle_kind_name(k: u64) -> &'static str {
    match k {
        HANDLE_FREE => "free",
        HANDLE_OWNER => "owner",
        HANDLE_CLIENT => "client",
        HANDLE_REPLY => "reply",
        _ => "?",
    }
}

// Rights. The low 8 bits are generic, the high 8 are named by the protocol.
pub const R_SEND: u64 = 1 << 0;
pub const R_CALL: u64 = 1 << 1;
pub const R_RECV: u64 = 1 << 2;
pub const R_MINT: u64 = 1 << 3;
pub const R_GRANT: u64 = 1 << 4;
/// Console protocol right: reboot and power off.
pub const R_CON_POWER: u64 = 1 << 8;

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct HandleInfo {
    pub kind: u64,
    pub rights: u64,
    pub badge: u64,
    /// Endpoint index (owner, client), or the caller's task id (reply).
    pub object: u64,
    /// The endpoint's protocol name (owner, client).
    pub protocol: [u8; 16],
}

/// Handles the boot manifest gives each server.
pub const H_SERVICE: u64 = 1;
/// Handles the boot manifest gives glaze.
pub const H_CONSOLE: u64 = 1;
pub const H_PING: u64 = 2;
/// glaze's own endpoint (nobody holds a client handle to it yet).
pub const H_SELF: u64 = 3;

/// glaze's badge on the handles the manifest gives it ("glaze").
pub const BADGE_GLAZE: u64 = u64::from_le_bytes(*b"glaze\0\0\0");

// ---------------------------------------------------------------------------
// Well-known task ids (the kernel starts tasks in this order; used for
// introspection only, not for IPC)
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
