//! Definitions shared by the UEFI loader, the kernel and user space.
//!
//! Everything here is `#[repr(C)]` plain data so that the three separately
//! compiled programs agree on layout.
#![no_std]

pub mod acpi;
pub mod pci;
pub mod clock;
pub mod kx;
pub mod fs;
pub mod gpt;
pub mod nvme;

// ---------------------------------------------------------------------------
// Loader -> kernel hand-off
// ---------------------------------------------------------------------------

/// Virtual base of the kernel's direct map of physical memory (first 4 GiB).
pub const PHYS_OFFSET: u64 = 0xFFFF_8000_0000_0000;
/// Amount of physical address space covered by the direct map.
pub const PHYS_MAP_SIZE: u64 = 4 << 30;
/// Where the loader maps the framebuffer for the kernel (its log console),
/// wherever it is in physical memory. The mapping starts at the page that
/// holds `fb.phys`, so the first pixel is at this + `fb.phys % 4096`.
pub const FB_KERNEL_VIRT: u64 = 0xFFFF_C000_0000_0000;
/// Largest framebuffer the loader maps: 256 MiB (an 8K display needs 128).
pub const FB_MAX_SIZE: u64 = 256 << 20;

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

pub const MAX_MODULES: usize = 16;
pub const MODULE_NAME_LEN: usize = 32;

/// A file the loader read from the ESP for the kernel (a boot program's KX
/// image). Its pages are `MemKind::Loader`, below 4 GiB, so the kernel reads
/// them through the direct map and never reuses them.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Module {
    /// File stem (`glaze` for `glaze.kx`), NUL-padded.
    pub name: [u8; MODULE_NAME_LEN],
    pub phys: u64,
    pub size: u64,
}

impl Module {
    pub const EMPTY: Module = Module { name: [0; MODULE_NAME_LEN], phys: 0, size: 0 };

    pub fn name(&self) -> &[u8] {
        let n = self.name.iter().position(|&b| b == 0).unwrap_or(MODULE_NAME_LEN);
        &self.name[..n]
    }
}

#[repr(C)]
pub struct BootInfo {
    pub magic: u64,
    /// [`BOOTINFO_VERSION`]: the loader and kernel are separate files now,
    /// so the kernel checks that they agree on this layout.
    pub version: u32,
    pub _pad: u32,
    pub fb: Framebuffer,
    /// Where the loader put the kernel image: physical base, the virtual
    /// address it is mapped at, and its size in pages.
    pub kernel_phys: u64,
    pub kernel_virt: u64,
    pub kernel_pages: u64,
    /// Physical address of the ACPI RSDP, from UEFI's configuration table
    /// (0 if the firmware has none).
    pub rsdp: u64,
    pub module_count: u64,
    pub modules: [Module; MAX_MODULES],
    pub mem_count: u64,
    pub mem: [MemRegion; MAX_MEM_REGIONS],
}

pub const BOOTINFO_MAGIC: u64 = 0x4B49_4C4E_424F_4F54; // "KILNBOOT"
pub const BOOTINFO_VERSION: u32 = 4;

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
/// `ep_create(protocol)`: a new endpoint speaking `PROTOCOLS[protocol]`;
/// returns an owner handle to it (`R_RECV | R_MINT`). The endpoint dies
/// with its owner (a restarted owner doesn't get it back).
pub const SYS_EP_CREATE: u64 = 11;
pub const SYS_HANDLE_MINT: u64 = 12;
pub const SYS_HANDLE_DUP: u64 = 13;
pub const SYS_HANDLE_CLOSE: u64 = 14;
pub const SYS_HANDLE_INFO: u64 = 15;
pub const SYS_TRACE: u64 = 16;
pub const SYS_TRACE_READ: u64 = 17;
/// power(op): reset (never returns) or power off; drivers only.
pub const SYS_POWER: u64 = 18;
/// klog_read(cursor, buf, len) -> bytes: the kernel's log from byte
/// `cursor` on (or from its oldest kept byte); drivers only.
pub const SYS_KLOG_READ: u64 = 19;
/// `pci_info(index, out)`: the `index`th PCI device (`pci::PciInfo`).
pub const SYS_PCI_INFO: u64 = 20;
/// `pci_claim(index)`: make the device this task's (PCI tasks only).
pub const SYS_PCI_CLAIM: u64 = 21;
/// `pci_config_read(index, offset, size)`: read 1, 2 or 4 bytes of a
/// claimed device's configuration space.
pub const SYS_PCI_CONFIG_READ: u64 = 22;
/// `pci_config_write(index, offset | size << 16, value)`. The BARs, the
/// expansion ROM and the MSI and MSI-X capabilities are the kernel's.
pub const SYS_PCI_CONFIG_WRITE: u64 = 23;
/// `pci_map_bar(index, bar)`: map a claimed device's memory BAR, uncached.
/// Returns its address.
pub const SYS_PCI_MAP_BAR: u64 = 24;
/// `pci_msi(index, h)`: deliver the claimed device's message-signalled
/// interrupts to the endpoint owned through `h`: MSI if it has it, else
/// entry 0 of its MSI-X table. Returns the IRQ number they carry (16-31).
/// The pages of a BAR holding the MSI-X table or PBA map read-only.
pub const SYS_PCI_MSI: u64 = 25;
/// `dma_alloc(pages, out)`: physically contiguous, zeroed memory below
/// 4 GiB for a device to read and write (`pci::DmaBuf`). PCI tasks only;
/// freed when the task dies.
pub const SYS_DMA_ALLOC: u64 = 26;
/// `mem_alloc(pages)`: more zeroed memory for this task, after what it got
/// before (a heap that only grows). Returns its address. Freed when the
/// task dies; at most `HEAP_MAX` bytes.
pub const SYS_MEM_ALLOC: u64 = 27;
/// `phys_map(addr, len)`: map physical memory the firmware describes
/// (ACPI tables, operation regions, device registers) into this task:
/// write-back where the memory map lists it as reserved, uncached where
/// it lists nothing. Never memory the kernel hands out. Returns the
/// address of `addr`. ACPI task only.
pub const SYS_PHYS_MAP: u64 = 28;
/// `port_io(port | size << 16 | write << 24, value)`: one 1, 2 or 4 byte
/// I/O port access; returns the value read. Ports that belong to the
/// kernel or the console are refused. ACPI task only.
pub const SYS_PORT_IO: u64 = 29;
/// `pci_addr_config(bdf | offset << 16 | size << 32 | write << 40, value)`:
/// configuration space by address (segment 0), for the firmware's PCI
/// operation regions. Writes to a device another task claimed, and to
/// the registers the kernel keeps (BARs, ROM, MSI), are refused. ACPI task
/// only.
pub const SYS_PCI_ADDR_CONFIG: u64 = 30;
/// `irq_done(irq)`: a level-triggered IRQ (the ACPI SCI) has been dealt
/// with: let it through again. The kernel masks such a line when it fires.
pub const SYS_IRQ_DONE: u64 = 31;
/// `spawn(&SpawnArgs)`: start a task from a KX image in the caller's
/// memory. Returns a task handle (`HANDLE_TASK`) for `task_wait` and
/// `task_kill`. Only tasks given the right may spawn.
pub const SYS_SPAWN: u64 = 32;
/// `task_wait(h, ms)`: wait (at most `ms` milliseconds; 0: don't block)
/// for the task behind task handle `h` to end. Returns its exit status:
/// the code it passed to `exit` (0-255), `EXIT_FAULT` or `EXIT_KILLED`.
pub const SYS_TASK_WAIT: u64 = 33;
/// `task_kill(h)`: end the task behind task handle `h` (`EXIT_KILLED`).
pub const SYS_TASK_KILL: u64 = 34;
/// `task_args(buf, len)`: copy the argument string this task was spawned
/// with into `buf`; returns its length (0 for boot tasks).
pub const SYS_TASK_ARGS: u64 = 35;
/// `initrd_read(offset, buf, len)`: copy bytes of the initial ramdisk image
/// the loader read (`\kiln\initrd.img`); returns how many (0 at the end, or
/// without one). Anyone may read it: it holds only what the build put there.
pub const SYS_INITRD_READ: u64 = 36;
/// `mem_create(pages)`: a memory object of `pages` zeroed pages (at most
/// `MEM_MAX_PAGES`; a task may have `MEM_OBJECTS` alive), and a handle to it (`HANDLE_MEMORY`, with `R_GRANT`
/// and `R_MEM_WRITE`). Pass the handle in a message, or `handle_dup` it
/// without `R_MEM_WRITE` to share it read-only; the pages are freed when
/// the last handle and the last mapping are gone.
pub const SYS_MEM_CREATE: u64 = 37;
/// `mem_map(h)`: map the memory object behind `h` into the caller (in its
/// own 4 GiB shared-memory window), writable only with `R_MEM_WRITE`, and
/// never executable. Returns the address. A task may have up to
/// `MEM_MAPS` mappings.
pub const SYS_MEM_MAP: u64 = 38;
/// `mem_unmap(va)`: remove the mapping `mem_map` returned at `va`.
pub const SYS_MEM_UNMAP: u64 = 39;
/// Largest memory object: 1 MiB.
pub const MEM_MAX_PAGES: u64 = 256;
/// Mappings a task may hold at once.
pub const MEM_MAPS: usize = 8;
/// Objects a task may have made that are still alive (`mem_create` then
/// fails with `E_FULL`).
pub const MEM_OBJECTS: usize = 8;
/// Most a task can get from `mem_alloc`.
pub const HEAP_MAX: u64 = 64 << 20;
pub const POWER_RESET: u64 = 0;
pub const POWER_OFF: u64 = 1;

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
/// No protocol rule allows this label in the handle's state, or the label
/// must be sent with the other operation (`call` vs one-way `send`).
pub const E_PROTOCOL: u64 = -8i64 as u64;
/// A handle table is full.
pub const E_NOSPACE: u64 = -9i64 as u64;
/// A WebAssembly module trapped (the wasm server says why).
pub const E_TRAP: u64 = -10i64 as u64;
/// The kernel can't do that on this machine (yet).
pub const E_UNSUPPORTED: u64 = -11i64 as u64;
/// No such file or directory.
pub const E_NOENT: u64 = -12i64 as u64;
/// A file or directory of that name is already there.
pub const E_EXIST: u64 = -13i64 as u64;
/// A directory that still has entries can't be removed.
pub const E_NOTEMPTY: u64 = -14i64 as u64;
/// The volume is full: no inodes or data blocks left, or a log region too
/// small for what it holds.
pub const E_FULL: u64 = -15i64 as u64;
/// A device failed the request (an NVMe command came back with an error,
/// or never came back).
pub const E_IO: u64 = -16i64 as u64;

pub fn is_err(v: u64) -> bool {
    (v as i64) < 0
}

pub fn err_name(v: u64) -> &'static str {
    match v {
        E_INVAL => "E_INVAL",
        E_DEAD => "E_DEAD",
        E_FAULT => "E_FAULT",
        E_PERM => "E_PERM",
        E_NOT_WAITING => "E_NOT_WAITING",
        E_TIMEOUT => "E_TIMEOUT",
        E_BADHANDLE => "E_BADHANDLE",
        E_PROTOCOL => "E_PROTOCOL",
        E_NOSPACE => "E_NOSPACE",
        E_TRAP => "E_TRAP",
        E_UNSUPPORTED => "E_UNSUPPORTED",
        E_NOENT => "E_NOENT",
        E_EXIST => "E_EXIST",
        E_NOTEMPTY => "E_NOTEMPTY",
        E_FULL => "E_FULL",
        E_IO => "E_IO",
        _ if is_err(v) => "error",
        _ => "ok",
    }
}

// ---------------------------------------------------------------------------
// Spawning tasks
// ---------------------------------------------------------------------------

/// Handles a spawner can give a new task: `SpawnArgs::handles[i]` goes to
/// the child's slot `i + 1`.
pub const SPAWN_HANDLES: usize = 8;
/// Longest argument string.
pub const ARGS_MAX: usize = 128;
/// Largest KX image `spawn` takes.
pub const SPAWN_MAX_IMAGE: u64 = 1 << 20;
/// The child may spawn tasks too (only if the spawner may).
pub const SPAWN_MAY_SPAWN: u64 = 1;

/// What `spawn` reads.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SpawnArgs {
    /// The KX image: address and length in the caller's memory.
    pub image: u64,
    pub image_len: u64,
    /// The task's name (NUL-padded), as `ps` shows it.
    pub name: [u8; 16],
    pub args_len: u64,
    pub args: [u8; ARGS_MAX],
    /// Slots in the caller's table (0: none). A client or memory handle
    /// needs `R_GRANT` and is copied; an owner handle of an endpoint made with
    /// `ep_create` is moved, so the child receives on it.
    pub handles: [u32; SPAWN_HANDLES],
    pub flags: u64,
}

impl SpawnArgs {
    pub const fn new() -> Self {
        SpawnArgs { image: 0, image_len: 0, name: [0; 16], args_len: 0, args: [0; ARGS_MAX], handles: [0; SPAWN_HANDLES], flags: 0 }
    }
}

/// Exit status of a task killed by a fault.
pub const EXIT_FAULT: u64 = 256;
/// Exit status of a task ended by `task_kill`.
pub const EXIT_KILLED: u64 = 257;

pub fn exit_text(status: u64) -> &'static str {
    match status {
        EXIT_FAULT => "fault",
        EXIT_KILLED => "killed",
        _ => "exit",
    }
}

/// Where a spawned program finds what its spawner gave it (a convention
/// of glaze and init, not of the kernel): its own endpoint, a console, the
/// name server.
pub const H_ARG_SERVICE: u64 = 1;
pub const H_ARG_CONSOLE: u64 = 2;
pub const H_ARG_NAMES: u64 = 3;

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
    /// Client handles to pass (slots in the sender's table; 0 = none). The
    /// receiver sees them rewritten to slots in its own table.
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
    /// CPU time used, in nanoseconds.
    pub cpu_ns: u64,
    pub restarts: u64,
    pub user_pages: u64,
    /// Where the task's program image starts (each load picks a new one).
    pub base: u64,
}

/// `task_info` argument naming the calling task itself.
pub const TASK_SELF: u64 = u64::MAX;

pub const TASK_FREE: u64 = 0;
pub const TASK_READY: u64 = 1;
pub const TASK_RUNNING: u64 = 2;
pub const TASK_SENDING: u64 = 3;
pub const TASK_RECEIVING: u64 = 4;
pub const TASK_WAIT_REPLY: u64 = 5;
pub const TASK_ZOMBIE: u64 = 6;
pub const TASK_SLEEPING: u64 = 7;
pub const TASK_WAITING: u64 = 8;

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
        TASK_WAITING => "wait-blocked",
        _ => "?",
    }
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct SysInfo {
    /// Nanoseconds since boot.
    pub uptime_ns: u64,
    /// How many times the one-shot timer has gone off. The kernel is
    /// tickless, so this grows only when something was due.
    pub timer_irqs: u64,
    /// TSC cycles per second (`rdtsc` is the clock).
    pub tsc_hz: u64,
    pub free_frames: u64,
    pub total_frames: u64,
    pub ctx_switches: u64,
    pub ipc_messages: u64,
    pub syscalls: u64,
    pub max_tasks: u64,
    /// Frames holding user address spaces' page tables. How many a task
    /// needs depends on where its image landed, so free memory alone
    /// changes when a task is reloaded; free + table frames doesn't.
    pub table_frames: u64,
    /// DMA pool pages in use, and the pool's size (0: no pool).
    pub dma_used: u64,
    pub dma_pages: u64,
    /// Physical address of the ACPI RSDP (0: none).
    pub rsdp: u64,
    /// Interrupts the kernel has taken on the SCI's line.
    pub sci_irqs: u64,
    /// Tasks spawned since boot.
    pub spawned: u64,
    /// Memory objects (`mem_create`) alive, and the pages they hold.
    pub mem_objects: u64,
    pub mem_pages: u64,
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
pub const MAX_HANDLES: usize = 48;

pub const HANDLE_FREE: u64 = 0;
/// May `recv` on an endpoint (and later mint client handles for it).
pub const HANDLE_OWNER: u64 = 1;
/// May `send` / `call` an endpoint.
pub const HANDLE_CLIENT: u64 = 2;
/// Answers one call; made by `recv`, used up by `reply` or `handle_close`.
pub const HANDLE_REPLY: u64 = 3;
/// Names a spawned task: wait for it to end, or end it.
pub const HANDLE_TASK: u64 = 4;
/// Names a memory object (`mem_create`): map it. `HandleInfo::badge` is
/// its size in pages, `object` its number.
pub const HANDLE_MEMORY: u64 = 5;

pub fn handle_kind_name(k: u64) -> &'static str {
    match k {
        HANDLE_FREE => "free",
        HANDLE_OWNER => "owner",
        HANDLE_CLIENT => "client",
        HANDLE_REPLY => "reply",
        HANDLE_TASK => "task",
        HANDLE_MEMORY => "memory",
        _ => "?",
    }
}

// Rights. The low 8 bits are generic, the high 8 are named by the protocol.
pub const R_SEND: u64 = 1 << 0;
pub const R_CALL: u64 = 1 << 1;
pub const R_RECV: u64 = 1 << 2;
pub const R_MINT: u64 = 1 << 3;
pub const R_GRANT: u64 = 1 << 4;
/// May turn tracing of the endpoint on and off and read its trace
/// (`trace`, `trace_read`): every message to it, from every client.
pub const R_TRACE: u64 = 1 << 5;
/// A memory handle's: may map the object writable.
pub const R_MEM_WRITE: u64 = 1 << 8;
/// All protocol rights (the high 8 bits).
pub const R_PROTOCOL: u64 = 0xFF00;
/// Rights a client handle can have (what `handle_mint` accepts).
pub const R_CLIENT: u64 = R_SEND | R_CALL | R_GRANT | R_TRACE | R_PROTOCOL;
/// Console protocol right: reboot and power off.
pub const R_CON_POWER: u64 = 1 << 8;
/// May type into the console (`CON_INPUT`): the USB keyboard driver's right.
pub const R_CON_INPUT: u64 = 1 << 9;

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
    /// Protocol state of a client handle (or `ST_UNCERTAIN`).
    pub state: u64,
    /// The endpoint's epoch: how many times its owner has been restarted.
    pub epoch: u64,
    /// Reply handle: how many times the call it answers has been replayed
    /// (0 the first time it arrives). Lets a server skip repeating side
    /// effects a dead instance may already have had.
    pub replays: u64,
    /// Owner, client: the endpoint's owner is gone for good. Task: the
    /// task has ended.
    pub dead: u64,
    /// Task: its exit status, once it has ended.
    pub exit: u64,
}

// ---------------------------------------------------------------------------
// IPC tracing
//
// The kernel can record what happens to the messages sent to an endpoint, in
// a ring of the last `TRACE_RING` events (of all traced endpoints together).
// A handle with `R_TRACE` turns it on for its endpoint (`trace`) and reads
// that endpoint's events (`trace_read`). An endpoint that isn't traced costs
// one test per message.
// ---------------------------------------------------------------------------

pub const TRACE_RING: usize = 256;
/// Events returned by one `trace_read`.
pub const TRACE_BATCH: usize = 16;

/// A client sent a call (it was allowed by the protocol). `before` is its
/// handle's state, `after` the state it moves to if the call succeeds.
pub const TR_CALL: u8 = 1;
/// A one-way send (allowed by the protocol), as `TR_CALL`.
pub const TR_SEND: u8 = 2;
/// The protocol refused a message (`result`: E_PROTOCOL or E_PERM). It was
/// never delivered.
pub const TR_REJECT: u8 = 3;
/// The server received the message (`replays`: how many times this call had
/// been replayed).
pub const TR_DELIVER: u8 = 4;
/// The server answered a call: `label` and `arg0` are the reply's.
pub const TR_REPLY: u8 = 5;
/// A send or call failed with `result` (E_TIMEOUT, E_DEAD, E_NOSPACE): the
/// client gets that error. `after` is its handle's state now (uncertain if
/// the server had the call).
pub const TR_FAIL: u8 = 6;
/// The server died while it had the call; the kernel queues it again for the
/// restarted server.
pub const TR_REPLAY: u8 = 7;
/// The server answered a call whose client had stopped waiting (it timed
/// out or died): the reply is dropped, the server gets E_NOT_WAITING.
pub const TR_LATE: u8 = 8;
/// Interrupt `label` arrived at the endpoint.
pub const TR_IRQ: u8 = 9;

/// One traced event. Task numbers are for display (`task_info`), like `ps`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct TraceEvent {
    /// Numbers all events in the ring, from 1, in order.
    pub seq: u64,
    pub time_ns: u64,
    pub kind: u8,
    /// Client handle protocol states (`TR_CALL`, `TR_SEND`, `TR_FAIL`,
    /// `TR_REJECT`).
    pub before: u8,
    pub after: u8,
    pub replays: u8,
    /// The client task (0 for an interrupt) and the server task.
    pub client: u8,
    pub server: u8,
    /// Endpoint index.
    pub ep: u16,
    /// The client's call number: all events of one call have the same
    /// (client, call). 0 for a one-way send.
    pub call: u64,
    pub badge: u64,
    pub label: u64,
    pub arg0: u64,
    /// Error, for `TR_REJECT`, `TR_FAIL` and `TR_LATE`.
    pub result: u64,
}

impl TraceEvent {
    pub const EMPTY: TraceEvent = TraceEvent {
        seq: 0, time_ns: 0, kind: 0, before: 0, after: 0, replays: 0, client: 0, server: 0, ep: 0,
        call: 0, badge: 0, label: 0, arg0: 0, result: 0,
    };
}

const _: () = assert!(core::mem::size_of::<TraceEvent>() == 64);

/// What `trace_read` fills in.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TraceRead {
    /// The cursor to pass next time.
    pub next: u64,
    /// Events (of any endpoint) overwritten before they were read: the ring
    /// had moved past the cursor.
    pub lost: u64,
    pub count: u64,
    pub events: [TraceEvent; TRACE_BATCH],
}

impl TraceRead {
    pub const fn new() -> Self {
        TraceRead { next: 0, lost: 0, count: 0, events: [TraceEvent::EMPTY; TRACE_BATCH] }
    }
}

pub fn trace_kind_name(k: u8) -> &'static str {
    match k {
        TR_CALL => "call",
        TR_SEND => "send",
        TR_REJECT => "reject",
        TR_DELIVER => "deliver",
        TR_REPLY => "reply",
        TR_FAIL => "fail",
        TR_REPLAY => "replay",
        TR_LATE => "late",
        TR_IRQ => "irq",
        _ => "?",
    }
}

/// Handles the boot manifest gives each server.
pub const H_SERVICE: u64 = 1;
/// Handles the boot manifest gives glaze.
pub const H_CONSOLE: u64 = 1;
pub const H_PING: u64 = 2;
/// glaze's own endpoint (nobody holds a client handle to it yet).
pub const H_SELF: u64 = 3;
/// glaze's handles to the filter servers, which speak `PROTO_PIPE`.
pub const H_UPPER: u64 = 4;
pub const H_REV: u64 = 5;
pub const H_GREP: u64 = 6;
pub const H_WC: u64 = 7;
/// glaze's handle to the wasm runtime server (`PROTO_WASM`).
pub const H_WASM: u64 = 8;
/// glaze's handle to the edu device driver (`PROTO_EDU`).
pub const H_EDU: u64 = 9;
/// glaze's handle to the USB driver (`PROTO_USB`).
pub const H_USB: u64 = 10;
/// The USB driver's handle to the console (WRITE, and INPUT for key presses).
pub const H_USB_CONSOLE: u64 = 2;
/// glaze's handle to the ACPI server (`PROTO_ACPI`).
pub const H_ACPI: u64 = 11;
/// The ACPI server's handle to the console (WRITE).
pub const H_ACPI_CONSOLE: u64 = 2;
/// glaze's handle to the file system's root directory (`PROTO_FS`).
pub const H_FS: u64 = 12;
/// glaze's handle to the ramdisk (`PROTO_BLOCK`), without the write right.
pub const H_BLOCK: u64 = 13;
/// The fs server's handles: its block device, and the console (WRITE).
/// The disk fs (the same program, as task `diskfs`) has the same slots;
/// its device is the NVMe driver's kiln partition (`PROTO_DISK`).
pub const H_FS_BLOCK: u64 = 2;
pub const H_FS_CONSOLE: u64 = 3;
/// glaze's handle to the NVMe driver (`PROTO_DISK`).
pub const H_DISK: u64 = 14;
/// The NVMe driver's handle to the console (WRITE).
pub const H_NVME_CONSOLE: u64 = 2;
/// glaze's handle to the name server (`PROTO_NAMES`).
pub const H_NAMES: u64 = 15;
/// glaze's handle to the disk volume's root directory (`PROTO_FS`): `/disk`.
pub const H_DISKFS: u64 = 16;
/// The name server's handle to the console (WRITE).
pub const H_NAMES_CONSOLE: u64 = 2;
/// init's handles: the console and the name server (both to hand on to
/// what it starts), and the root directory, read-only.
pub const H_INIT_CONSOLE: u64 = 1;
pub const H_INIT_NAMES: u64 = 2;
pub const H_INIT_FS: u64 = 3;
/// The filters by name, with glaze's handle to each.
pub const FILTERS: [(&str, u64); 4] = [("upper", H_UPPER), ("rev", H_REV), ("grep", H_GREP), ("wc", H_WC)];

/// glaze's badge on the handles the manifest gives it ("glaze").
pub const BADGE_GLAZE: u64 = u64::from_le_bytes(*b"glaze\0\0\0");
/// The USB driver's badge on its console handle ("usb").
pub const BADGE_USB: u64 = u64::from_le_bytes(*b"usb\0\0\0\0\0");
/// The ACPI server's badge on its console handle ("acpi").
pub const BADGE_ACPI: u64 = u64::from_le_bytes(*b"acpi\0\0\0\0");
/// The fs server's badge on its console and block handles ("fs").
pub const BADGE_FS: u64 = u64::from_le_bytes(*b"fs\0\0\0\0\0\0");
pub const BADGE_DISKFS: u64 = u64::from_le_bytes(*b"diskfs\0\0");
/// The NVMe driver's badge on its console handle ("nvme").
pub const BADGE_NVME: u64 = u64::from_le_bytes(*b"nvme\0\0\0\0");
/// The name server's and init's badges on their handles.
pub const BADGE_NAMES: u64 = u64::from_le_bytes(*b"names\0\0\0");
pub const BADGE_INIT: u64 = u64::from_le_bytes(*b"init\0\0\0\0");

// ---------------------------------------------------------------------------
// Protocols
//
// A protocol lists which labels a client may send in which state, whether as a
// `call` or a one-way `send`, which protocol right each needs, and the state it
// leads to. The kernel checks every message against the protocol of the
// endpoint it is sent to; anything without a matching rule fails with
// `E_PROTOCOL` (or `E_PERM` for a missing right) and is never delivered.
// State is kept per client handle and starts at 0.
// ---------------------------------------------------------------------------

/// Rule state: matches in every state, including `ST_UNCERTAIN`.
pub const ST_ANY: u8 = 0xFF;
/// Rule next state: leave the state as it is.
pub const ST_SAME: u8 = 0xFF;
/// A handle's state after a call that was delivered but never answered (it
/// timed out, or the server died) in a protocol with more than one state.
/// Only `ST_ANY` rules match until one of them sets a known state again.
pub const ST_UNCERTAIN: u8 = 0xFE;

pub const OP_CALL: u8 = 1;
pub const OP_SEND: u8 = 2;
pub const OP_EITHER: u8 = OP_CALL | OP_SEND;
/// With `OP_CALL`: the call is safe to perform twice. If the server dies
/// before answering it and is restarted, the kernel delivers the call again
/// to the new instance (at most `MAX_REPLAYS` times) instead of failing it
/// with `E_DEAD`. The caller just sees the answer.
pub const OP_REPLAY: u8 = 4;
/// How many times one call is replayed. A request that kills its server
/// every time then fails with `E_DEAD` instead of crashing it forever.
pub const MAX_REPLAYS: u64 = 1;

#[derive(Clone, Copy)]
pub struct Rule {
    pub state: u8,
    pub label: u64,
    pub op: u8,
    /// Protocol rights the handle needs (0: none).
    pub right: u64,
    pub next: u8,
}

pub struct Protocol {
    pub name: &'static str,
    /// State names; state 0 is the initial state. At most 8.
    pub states: &'static [&'static str],
    /// Label names, for tools such as glaze's `call` command.
    pub labels: &'static [(&'static str, u64)],
    pub rules: &'static [Rule],
}

impl Protocol {
    pub fn state_name(&self, st: u64) -> &'static str {
        match st {
            s if s == ST_UNCERTAIN as u64 => "uncertain",
            s => self.states.get(s as usize).copied().unwrap_or("?"),
        }
    }
    pub fn label(&self, name: &str) -> Option<u64> {
        self.labels.iter().find(|(n, _)| n.eq_ignore_ascii_case(name)).map(|&(_, l)| l)
    }
    pub fn label_name(&self, label: u64) -> Option<&'static str> {
        self.labels.iter().find(|&&(_, l)| l == label).map(|&(n, _)| n)
    }
}

const fn rule(state: u8, label: u64, op: u8, right: u64, next: u8) -> Rule {
    Rule { state, label, op, right, next }
}

// Console server protocol (message labels).
pub const CON_WRITE: u64 = 1;
pub const CON_READ: u64 = 2;
pub const CON_CLEAR: u64 = 3;
pub const CON_REBOOT: u64 = 4;
pub const CON_POWEROFF: u64 = 5;
/// Key presses from a keyboard driver (the USB one): the bytes in `data`
/// are taken as typed. Needs `R_CON_INPUT`.
pub const CON_INPUT: u64 = 6;

/// One state: the protocol enforces the label set and the POWER right.
pub const PROTO_CONSOLE: Protocol = Protocol {
    name: "console",
    states: &["ready"],
    labels: &[
        ("WRITE", CON_WRITE),
        ("READ", CON_READ),
        ("CLEAR", CON_CLEAR),
        ("REBOOT", CON_REBOOT),
        ("POWEROFF", CON_POWEROFF),
        ("INPUT", CON_INPUT),
    ],
    rules: &[
        rule(0, CON_WRITE, OP_CALL, 0, 0),
        rule(0, CON_READ, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, CON_CLEAR, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, CON_REBOOT, OP_CALL, R_CON_POWER, 0),
        rule(0, CON_POWEROFF, OP_CALL, R_CON_POWER, 0),
        rule(0, CON_INPUT, OP_CALL, R_CON_INPUT, 0),
    ],
};

// Ping server test protocol (message labels).
/// Replies with `args[0] + 1`, in any state.
pub const PING_ECHO: u64 = 1;
/// Gets no reply, so the caller can test its timeout.
pub const PING_DROP: u64 = 2;
pub const PING_BEGIN: u64 = 3;
pub const PING_END: u64 = 4;
/// Back to idle from any state, including uncertain.
pub const PING_RESET: u64 = 5;
/// Passes a console handle in `handles[0]`; ping writes `"ping: " + data`
/// through it, then closes it.
pub const PING_PRINT: u64 = 6;
/// Ping keeps the handles passed with it; the reply's `args[0]` is how many
/// it now holds. For filling a handle table in tests.
pub const PING_KEEP: u64 = 7;
/// Ping closes every handle it kept; `args[0]` is how many.
pub const PING_FREE: u64 = 8;
/// Ping faults on purpose (and the kernel restarts it). Not replayed.
pub const PING_CRASH: u64 = 9;
/// Replayable. Ping faults while the call has been replayed fewer than
/// `args[0]` times, then answers with `args[0]` = the replay count. So
/// `args[0] = 1` succeeds through one replay, and 2 runs out of replays.
pub const PING_FLAKY: u64 = 10;

pub const PING_IDLE: u8 = 0;
pub const PING_SESSION: u8 = 1;

/// Two states, to exercise transitions and recovery: idle -BEGIN-> session
/// -END-> idle, with ECHO, DROP and RESET allowed anywhere. ECHO, RESET and
/// FLAKY are replayed after a crash; BEGIN and END are not, because the new
/// instance has no record of the session they act on.
pub const PROTO_PING: Protocol = Protocol {
    name: "ping",
    states: &["idle", "session"],
    labels: &[
        ("ECHO", PING_ECHO),
        ("DROP", PING_DROP),
        ("BEGIN", PING_BEGIN),
        ("END", PING_END),
        ("RESET", PING_RESET),
        ("PRINT", PING_PRINT),
        ("KEEP", PING_KEEP),
        ("FREE", PING_FREE),
        ("CRASH", PING_CRASH),
        ("FLAKY", PING_FLAKY),
    ],
    rules: &[
        rule(ST_ANY, PING_ECHO, OP_CALL | OP_REPLAY, 0, ST_SAME),
        rule(ST_ANY, PING_DROP, OP_CALL, 0, ST_SAME),
        rule(PING_IDLE, PING_BEGIN, OP_CALL, 0, PING_SESSION),
        rule(PING_SESSION, PING_END, OP_CALL, 0, PING_IDLE),
        rule(ST_ANY, PING_RESET, OP_CALL | OP_REPLAY, 0, PING_IDLE),
        rule(ST_ANY, PING_PRINT, OP_CALL, 0, ST_SAME),
        rule(ST_ANY, PING_KEEP, OP_CALL, 0, ST_SAME),
        rule(ST_ANY, PING_FREE, OP_CALL, 0, ST_SAME),
        rule(ST_ANY, PING_CRASH, OP_CALL, 0, ST_SAME),
        rule(ST_ANY, PING_FLAKY, OP_CALL | OP_REPLAY, 0, ST_SAME),
    ],
};

/// glaze's own endpoint. Nothing may be sent to it yet.
pub const PROTO_GLAZE: Protocol = Protocol { name: "glaze", states: &["ready"], labels: &[], rules: &[] };

// Pipe protocol, spoken by the filter servers (upper, rev, grep, wc), which
// glaze chains into pipelines. Text flows downstream as calls, so each stage
// answers only once everything after it has taken the text, and an error
// anywhere comes back up the chain.
/// Text in `data`. The same label as the console's WRITE, so a filter's
/// last stage can write straight to a console handle.
pub const PIPE_DATA: u64 = 1;
/// Start a stream. The filter opens its own downstream (if that is a pipe)
/// before answering, so opening the first stage opens the whole chain. On a
/// stream that is already open, OPEN just joins it: protocol state is per
/// handle, so anyone else given a handle to write into the stream (such as
/// the wasm server) opens a session of its own first.
pub const PIPE_OPEN: u64 = 2;
/// End the stream: the filter flushes what it holds (`wc` sends its counts),
/// ends its downstream and lets go of it. Allowed in any state, so it also
/// recovers a handle left uncertain by a filter that died.
pub const PIPE_END: u64 = 3;
/// Set the filter's downstream: a client handle in `handles[0]` (a pipe or
/// a console), and the stage's arguments in `data` (`grep`'s pattern).
/// Needs `R_PIPE_WIRE`, so only whoever builds pipelines can rewire one.
pub const PIPE_CONNECT: u64 = 4;
/// Pipe protocol right: may connect a filter (`PIPE_CONNECT`).
pub const R_PIPE_WIRE: u64 = 1 << 8;

pub const PIPE_IDLE: u8 = 0;
pub const PIPE_STREAMING: u8 = 1;

const _: () = assert!(PIPE_DATA == CON_WRITE);

/// idle -OPEN-> streaming -END-> idle; DATA only while streaming, CONNECT
/// only while idle. None of them is replayed: a restarted filter has lost
/// its downstream, so the stream has to be built again.
pub const PROTO_PIPE: Protocol = Protocol {
    name: "pipe",
    states: &["idle", "streaming"],
    labels: &[("DATA", PIPE_DATA), ("OPEN", PIPE_OPEN), ("END", PIPE_END), ("CONNECT", PIPE_CONNECT)],
    rules: &[
        rule(PIPE_IDLE, PIPE_CONNECT, OP_CALL, R_PIPE_WIRE, ST_SAME),
        rule(PIPE_IDLE, PIPE_OPEN, OP_CALL, 0, PIPE_STREAMING),
        rule(PIPE_STREAMING, PIPE_DATA, OP_CALL, 0, ST_SAME),
        rule(ST_ANY, PIPE_END, OP_CALL, 0, PIPE_IDLE),
    ],
};

// Wasm protocol, spoken by the wasm runtime server, which runs WebAssembly
// modules sent to it at run time, sandboxed in its own address space.
/// Start a new module (the old one is dropped).
pub const WASM_BEGIN: u64 = 1;
/// The next bytes of the module, in `data`. `E_NOSPACE` past
/// `WASM_MAX_MODULE` bytes.
pub const WASM_CHUNK: u64 = 2;
/// Run an exported function: its name in `data` (empty: "main"), up to
/// three integer arguments in `args[1..4]`, the fuel (instructions it may
/// execute; 0: `WASM_FUEL`) in `args[0]`, and in `handles[0]` a handle that
/// takes WRITE (a console, a pipe) for what the module prints. The module
/// is checked the first time it runs. The reply: label 0 with the
/// function's result in `args[0]`, the fuel used in `args[1]`, whether
/// there was a result in `args[2]` and its type (0x7F i32, 0x7E i64) in
/// `args[3]`; or `E_TRAP` with the trap in `args[0]`
/// (`TRAP_*`); or `E_INVAL` for a module the runtime can't run. Errors
/// carry a message in `data`.
pub const WASM_RUN: u64 = 3;

// Edu protocol, spoken by the driver for QEMU's `edu` teaching device (a
// PCI device with MSI and a DMA engine), which shows a user-space driver
// claiming a device, mapping its registers and doing DMA.
/// Run the self-test. The reply: label 0, or the error, with a report in
/// `data`; `E_UNSUPPORTED` without the device.
pub const EDU_TEST: u64 = 1;
/// Fault, to show that a dead driver's device is shut off and released,
/// and claimed again by the restarted driver.
pub const EDU_CRASH: u64 = 2;

pub const PROTO_EDU: Protocol = Protocol {
    name: "edu",
    states: &["ready"],
    labels: &[("TEST", EDU_TEST), ("CRASH", EDU_CRASH)],
    rules: &[rule(0, EDU_TEST, OP_CALL, 0, 0), rule(0, EDU_CRASH, OP_CALL, 0, 0)],
};

// USB protocol, spoken by the xHCI driver.
/// Line `args[0]` of its report on the controllers and devices, in `data`;
/// E_INVAL past the last line.
pub const USB_LIST: u64 = 1;
/// Write to a controller's MSI-X table, which the kernel maps read-only:
/// the driver dies of a page fault, and the kernel releases its devices and
/// restarts it. `E_UNSUPPORTED` if no controller uses MSI-X.
pub const USB_POKE: u64 = 2;

pub const PROTO_USB: Protocol = Protocol {
    name: "usb",
    states: &["ready"],
    labels: &[("LIST", USB_LIST), ("POKE", USB_POKE)],
    rules: &[rule(0, USB_LIST, OP_CALL | OP_REPLAY, 0, 0), rule(0, USB_POKE, OP_CALL, 0, 0)],
};

// ACPI protocol, spoken by the ACPI server (uACPI).
/// Line `args[0]` of its report (power states, devices, battery, AC, lid)
/// in `data`; E_INVAL past the last line.
pub const ACPI_LIST: u64 = 1;
/// Power off (S5) through the firmware: \_PTS, then the sleep type from
/// \_S5 into PM1 control. Needs the POWER right. Replies only if it fails.
pub const ACPI_POWEROFF: u64 = 2;
/// Check what the kernel refuses the ACPI server (interrupt controllers,
/// PCI configuration as memory, the kernel's and console's ports, a claimed
/// device's registers, other IRQs, an oversized heap); the report in `data`.
pub const ACPI_CHECK: u64 = 3;
pub const R_ACPI_POWER: u64 = 1 << 8;

pub const PROTO_ACPI: Protocol = Protocol {
    name: "acpi",
    states: &["ready"],
    labels: &[("LIST", ACPI_LIST), ("POWEROFF", ACPI_POWEROFF), ("CHECK", ACPI_CHECK)],
    rules: &[
        rule(0, ACPI_LIST, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, ACPI_POWEROFF, OP_CALL, R_ACPI_POWER, 0),
        rule(0, ACPI_CHECK, OP_CALL, 0, 0),
    ],
};

// Block protocol, spoken by the ramdisk: a device of `fs::PIECE`-byte
// pieces, one piece per message (for glaze), whose storage the fs server
// maps and uses directly (STORAGE), so it outlives the ramdisk.
/// The reply's `args[0]` is the device's size in pieces, `args[1]` the
/// piece size, `args[2]` flags (`BLK_PERSISTENT`).
pub const BLK_INFO: u64 = 1;
/// The device keeps its contents when its server restarts (a disk; the
/// ramdisk doesn't).
pub const BLK_PERSISTENT: u64 = 1;
/// Piece `args[0]`, in `data`.
pub const BLK_READ: u64 = 2;
/// Write `data` (one whole piece) to piece `args[0]`. Needs `R_BLK_WRITE`.
pub const BLK_WRITE: u64 = 3;
/// The ramdisk faults on purpose. Its storage lives on if the fs server
/// holds it (STORAGE), and the fs server gives it to the new ramdisk
/// (ADOPT); else it is gone.
pub const BLK_CRASH: u64 = 4;
/// Handles to the storage: memory objects of `BLK_OBJECT_PAGES` pages,
/// the device's bytes in order, writable. The reply carries objects
/// `2 * args[0]` and `2 * args[0] + 1` (a handle 0 past the last), and
/// `args[0]` how many there are. Needs `R_BLK_WRITE`.
pub const BLK_STORAGE: u64 = 5;
/// Take the storage objects in `handles` as objects `2 * args[0]` and
/// `2 * args[0] + 1` in place of mine: a restarted ramdisk gets back what
/// its last instance held. Needs `R_BLK_WRITE`.
pub const BLK_ADOPT: u64 = 6;
pub const BLK_OBJECT_PAGES: u64 = 256;
pub const R_BLK_WRITE: u64 = 1 << 8;

/// Reads, writes and STORAGE are replayed after a restart (writing a piece
/// twice is writing it once); CRASH and ADOPT are not.
pub const PROTO_BLOCK: Protocol = Protocol {
    name: "block",
    states: &["ready"],
    labels: &[
        ("INFO", BLK_INFO),
        ("READ", BLK_READ),
        ("WRITE", BLK_WRITE),
        ("CRASH", BLK_CRASH),
        ("STORAGE", BLK_STORAGE),
        ("ADOPT", BLK_ADOPT),
    ],
    rules: &[
        rule(0, BLK_INFO, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, BLK_READ, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, BLK_WRITE, OP_CALL | OP_REPLAY, R_BLK_WRITE, 0),
        rule(0, BLK_CRASH, OP_CALL, 0, 0),
        rule(0, BLK_STORAGE, OP_CALL | OP_REPLAY, R_BLK_WRITE, 0),
        rule(0, BLK_ADOPT, OP_CALL, R_BLK_WRITE, 0),
    ],
};

// Disk protocol, spoken by the NVMe driver. The whole disk can be read;
// only the kiln data partition (`gpt::KILN_DATA`) can be written, through
// the PART labels, which address it in `fs::PIECE`-byte pieces like the
// block protocol, or in whole blocks through a lent buffer, and can't
// reach past its end; and the driver itself can
// only send writes inside it (`nvme::allowed`).
/// Line `args[0]` of its report (controller, namespace, partition table,
/// free space) in `data`; E_INVAL past the last line.
pub const DISK_LIST: u64 = 1;
/// Up to `args[1]` bytes (at most `MSG_DATA`) at byte `args[0]` of the
/// disk, in `data`. A read stops at the end of a logical block, so a
/// client reads whole blocks in pieces. The reply's `args[0]` is the
/// block size. E_INVAL past the end, E_IO if the controller failed it.
pub const DISK_READ: u64 = 2;
/// The driver faults on purpose: the kernel shuts the controller off and
/// releases it, and the restarted driver resets it and starts again.
pub const DISK_CRASH: u64 = 3;
/// The kiln partition as a block device: as `BLK_INFO` (`args[2]` has
/// `BLK_PERSISTENT`), and `args[3]` its partition number. `E_NOENT` if the
/// disk has none, `E_UNSUPPORTED` if there is no disk.
pub const DISK_PART_INFO: u64 = 4;
/// Piece `args[0]` of the kiln partition, in `data`.
pub const DISK_PART_READ: u64 = 5;
/// Write `data` (one whole piece) to piece `args[0]` of the kiln
/// partition; on the medium when the reply comes. Needs `R_DISK_WRITE`.
pub const DISK_PART_WRITE: u64 = 6;
/// Lend the driver a buffer for whole blocks: the memory object in
/// `handles[0]` (writable, at most `DISK_BUF_PAGES` pages), kept for this
/// client's badge until it lends another or the driver restarts. Replies
/// `args[0]` = its size in blocks.
pub const DISK_PART_BUF: u64 = 7;
/// Read `args[1]` blocks (`DISK_BLOCK` bytes each) of the kiln partition,
/// from block `args[0]`, into the buffer at block `args[2]`. E_INVAL if
/// either range runs past its end, E_BADHANDLE if this client has lent no
/// buffer (since the driver last started: lend it again and retry).
pub const DISK_PART_READ_BLOCKS: u64 = 8;
/// Write `args[1]` blocks from the buffer at block `args[2]` to the kiln
/// partition from block `args[0]`: on the medium when the reply comes.
/// Each block is written whole or not at all. Needs `R_DISK_WRITE`.
pub const DISK_PART_WRITE_BLOCKS: u64 = 9;
/// The unit of `DISK_PART_READ_BLOCKS` and `DISK_PART_WRITE_BLOCKS`.
pub const DISK_BLOCK: usize = 4096;
/// The largest buffer: 256 KiB.
pub const DISK_BUF_PAGES: u64 = 64;
pub const R_DISK_WRITE: u64 = 1 << 8;

/// Reads and writes are replayed after a restart (writing a piece twice is
/// writing it once; a block call the new driver has no buffer for fails
/// with E_BADHANDLE, and the client lends it again); CRASH and BUF are not.
pub const PROTO_DISK: Protocol = Protocol {
    name: "disk",
    states: &["ready"],
    labels: &[
        ("LIST", DISK_LIST),
        ("READ", DISK_READ),
        ("CRASH", DISK_CRASH),
        ("PART_INFO", DISK_PART_INFO),
        ("PART_READ", DISK_PART_READ),
        ("PART_WRITE", DISK_PART_WRITE),
        ("PART_BUF", DISK_PART_BUF),
        ("PART_READ_BLOCKS", DISK_PART_READ_BLOCKS),
        ("PART_WRITE_BLOCKS", DISK_PART_WRITE_BLOCKS),
    ],
    rules: &[
        rule(0, DISK_LIST, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, DISK_READ, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, DISK_CRASH, OP_CALL, 0, 0),
        rule(0, DISK_PART_INFO, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, DISK_PART_READ, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, DISK_PART_WRITE, OP_CALL | OP_REPLAY, R_DISK_WRITE, 0),
        rule(0, DISK_PART_BUF, OP_CALL, 0, 0),
        rule(0, DISK_PART_READ_BLOCKS, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, DISK_PART_WRITE_BLOCKS, OP_CALL | OP_REPLAY, R_DISK_WRITE, 0),
    ],
};

// Names protocol, spoken by the name server: a directory of services. A
// service registers a client handle to itself under a name; anyone who
// asks gets a copy of it. A name whose endpoint has died is dropped.
/// Register the client handle in `handles[0]` (it needs `R_GRANT`, so it
/// can be handed on) under the name in `data` (1-15 characters: letters,
/// digits, `-`, `_`). `E_EXIST` if the name is taken. Needs
/// `R_NAMES_REGISTER`.
pub const NAMES_REGISTER: u64 = 1;
/// A copy of the handle registered under the name in `data`, in the
/// reply's `handles[0]`; `args[0]` is the protocol's index in `PROTOCOLS`.
/// `E_NOENT` if there is none.
pub const NAMES_LOOKUP: u64 = 2;
/// Entry `args[0]`: its name in `data`, its protocol's index in `args[1]`.
/// `E_NOENT` past the last one.
pub const NAMES_LIST: u64 = 3;
/// Fault, to show what a restart loses (the registrations).
pub const NAMES_CRASH: u64 = 4;
/// Names protocol right: may register.
pub const R_NAMES_REGISTER: u64 = 1 << 8;
pub const NAME_LEN: usize = 15;

pub const PROTO_NAMES: Protocol = Protocol {
    name: "names",
    states: &["ready"],
    labels: &[("REGISTER", NAMES_REGISTER), ("LOOKUP", NAMES_LOOKUP), ("LIST", NAMES_LIST), ("CRASH", NAMES_CRASH)],
    rules: &[
        rule(0, NAMES_REGISTER, OP_CALL, R_NAMES_REGISTER, 0),
        rule(0, NAMES_LOOKUP, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, NAMES_LIST, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, NAMES_CRASH, OP_CALL, 0, 0),
    ],
};

/// A valid service name.
pub fn valid_service_name(n: &[u8]) -> bool {
    !n.is_empty() && n.len() <= NAME_LEN && n.iter().all(|&c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_')
}

// File system protocol, spoken by the fs server. A handle is a file or a
// directory: its badge is the node's inode number, which is never reused,
// so handles keep working across fs restarts. Writing needs `R_FS_WRITE`,
// which the kernel checks, so a copy made without it (`handle_dup`) and
// everything opened through that copy is read-only. Paths are relative to
// the directory handle they are sent through, and can't contain `.` or
// `..`: a directory handle reaches only what is below it.
/// Append `data` to the file. The same label as the console's WRITE and the
/// pipe's DATA, so a file can take any task's output.
pub const FS_APPEND: u64 = 1;
/// Up to `args[1]` bytes (at most `MSG_DATA`) from offset `args[0]`, in
/// `data`; none at the end.
pub const FS_READ: u64 = 2;
/// Write `data` at offset `args[0]`.
pub const FS_WRITE: u64 = 3;
/// Set the file's size to `args[0]`.
pub const FS_TRUNCATE: u64 = 4;
/// The reply's `args[0]` is the kind (`fs::KIND_FILE`, `fs::KIND_DIR`),
/// `args[1]` the size (bytes, or entries), `args[2]` the inode number.
pub const FS_STAT: u64 = 5;
/// Directory entry `args[0]`: its name in `data`, and `args` as for STAT.
/// E_NOENT past the last one.
pub const FS_LIST: u64 = 6;
/// Open the path in `data` (empty: this node): a read-only handle comes
/// back in `handles[0]`, and `args` as for STAT.
pub const FS_OPEN: u64 = 7;
/// Open the path in `data` for writing, as OPEN but the handle has
/// `R_FS_WRITE`. Flags in `args[0]`: `FS_CREATE` makes it if it isn't
/// there (`FS_DIR`: as a directory), `FS_TRUNC` empties a file.
pub const FS_OPEN_RW: u64 = 8;
/// Remove the file or empty directory at the path in `data`.
pub const FS_UNLINK: u64 = 9;
/// Line `args[0]` of the volume's report, in `data`; E_NOENT past the last.
pub const FS_INFO: u64 = 10;
/// Clean the log now: a checkpoint, the segments at most half live moved
/// to its head, and a checkpoint (it cleans by itself when space runs
/// low). The reply's `args[0]` is how many segments were cleaned, `args[1]`
/// and `args[2]` the free segments and all of them.
pub const FS_COMPACT: u64 = 11;
/// The fs server faults on purpose; the restarted one mounts the volume
/// again.
pub const FS_CRASH: u64 = 12;
/// Read up to `args[1]` bytes from offset `args[0]` into the memory object
/// in `handles[0]` (it needs `R_MEM_WRITE`), at byte `args[2]` of it: for
/// big reads, a message's worth of data each is slow. The reply's `args[0]`
/// is the bytes read (0 at the end). The server maps the object for the
/// call only.
pub const FS_READ_MEM: u64 = 13;
/// Write `args[1]` bytes at offset `args[0]` from the memory object in
/// `handles[0]`, from byte `args[2]` of it.
pub const FS_WRITE_MEM: u64 = 14;
pub const R_FS_WRITE: u64 = 1 << 8;
pub const FS_CREATE: u64 = 1;
pub const FS_DIR: u64 = 2;
pub const FS_TRUNC: u64 = 4;

/// Everything but UNLINK and CRASH is safe to replay: writes put the same
/// bytes in the same place, and creating what is already there just opens
/// it. (APPEND is the exception that proves the rule: appending twice adds
/// twice, so it isn't replayed.) READ_MEM and WRITE_MEM carry a handle,
/// which a replay doesn't: a client whose call failed with E_DEAD sends it
/// again.
pub const PROTO_FS: Protocol = Protocol {
    name: "fs",
    states: &["ready"],
    labels: &[
        ("APPEND", FS_APPEND),
        ("READ", FS_READ),
        ("WRITE", FS_WRITE),
        ("TRUNCATE", FS_TRUNCATE),
        ("STAT", FS_STAT),
        ("LIST", FS_LIST),
        ("OPEN", FS_OPEN),
        ("OPEN_RW", FS_OPEN_RW),
        ("UNLINK", FS_UNLINK),
        ("INFO", FS_INFO),
        ("COMPACT", FS_COMPACT),
        ("CRASH", FS_CRASH),
        ("READ_MEM", FS_READ_MEM),
        ("WRITE_MEM", FS_WRITE_MEM),
    ],
    rules: &[
        rule(0, FS_APPEND, OP_CALL, R_FS_WRITE, 0),
        rule(0, FS_READ, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, FS_WRITE, OP_CALL | OP_REPLAY, R_FS_WRITE, 0),
        rule(0, FS_TRUNCATE, OP_CALL | OP_REPLAY, R_FS_WRITE, 0),
        rule(0, FS_STAT, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, FS_LIST, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, FS_OPEN, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, FS_OPEN_RW, OP_CALL | OP_REPLAY, R_FS_WRITE, 0),
        rule(0, FS_UNLINK, OP_CALL, R_FS_WRITE, 0),
        rule(0, FS_INFO, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, FS_COMPACT, OP_CALL | OP_REPLAY, R_FS_WRITE, 0),
        rule(0, FS_CRASH, OP_CALL, 0, 0),
        rule(0, FS_READ_MEM, OP_CALL, 0, 0),
        rule(0, FS_WRITE_MEM, OP_CALL, R_FS_WRITE, 0),
    ],
};

const _: () = assert!(FS_APPEND == CON_WRITE);

pub const WASM_MAX_MODULE: usize = 32 * 1024;
pub const WASM_FUEL: u64 = 50_000_000;

pub const TRAP_UNREACHABLE: u64 = 1;
/// A load or store outside linear memory.
pub const TRAP_MEMORY: u64 = 2;
pub const TRAP_DIV_ZERO: u64 = 3;
/// Signed division overflow (`i32::MIN / -1`).
pub const TRAP_OVERFLOW: u64 = 4;
/// The fuel ran out: the module ran too long.
pub const TRAP_FUEL: u64 = 5;
/// Too many nested calls, or the value stack is full.
pub const TRAP_STACK: u64 = 6;

pub const WASM_EMPTY: u8 = 0;
pub const WASM_LOADING: u8 = 1;
pub const WASM_LOADED: u8 = 2;

/// empty/any -BEGIN-> loading -CHUNK*-> loading -RUN-> loaded -RUN*->
/// loaded. A RUN that fails leaves the state alone, so a broken module is
/// still "loading": send another BEGIN. Nothing is replayed: running a
/// module twice could print twice, and a restarted server has lost the
/// module.
pub const PROTO_WASM: Protocol = Protocol {
    name: "wasm",
    states: &["empty", "loading", "loaded"],
    labels: &[("BEGIN", WASM_BEGIN), ("CHUNK", WASM_CHUNK), ("RUN", WASM_RUN)],
    rules: &[
        rule(ST_ANY, WASM_BEGIN, OP_CALL, 0, WASM_LOADING),
        rule(WASM_LOADING, WASM_CHUNK, OP_CALL, 0, ST_SAME),
        rule(WASM_LOADING, WASM_RUN, OP_CALL, 0, WASM_LOADED),
        rule(WASM_LOADED, WASM_RUN, OP_CALL, 0, ST_SAME),
    ],
};

pub const PROTOCOLS: [&Protocol; 12] = [
    &PROTO_CONSOLE,
    &PROTO_PING,
    &PROTO_GLAZE,
    &PROTO_PIPE,
    &PROTO_WASM,
    &PROTO_EDU,
    &PROTO_USB,
    &PROTO_ACPI,
    &PROTO_BLOCK,
    &PROTO_FS,
    &PROTO_DISK,
    &PROTO_NAMES,
];

/// A protocol's index in `PROTOCOLS` (what `ep_create` takes).
pub fn protocol_index(name: &str) -> Option<u64> {
    PROTOCOLS.iter().position(|p| p.name == name).map(|i| i as u64)
}

pub fn protocol(name: &str) -> Option<&'static Protocol> {
    PROTOCOLS.iter().copied().find(|p| p.name == name)
}
