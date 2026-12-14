//! virtio 1.x over PCI ("modern" devices only): the layouts a driver and a
//! device share, and the parts of setting one up that are only arithmetic,
//! so the host tests can check them (tools/kx/tests/virtio.rs). The
//! runtime side, which touches the device, is `ulib::virtio`.
//!
//! A virtio PCI device describes its registers with vendor-specific PCI
//! capabilities (`VirtioCap`): the common configuration (`COMMON_*`
//! offsets), where to write queue notifications, the ISR byte and the
//! device's own configuration, each a window into one of its memory BARs.
//! Its queues are split virtqueues: a descriptor table, a ring of
//! descriptor chains the driver makes available, and a ring of those the
//! device has used, all in memory both can reach (`RingLayout`).

/// Red Hat's PCI vendor ID, which every virtio device has.
pub const VENDOR: u16 = 0x1AF4;
/// A modern device's PCI device ID is this plus its virtio device type.
pub const MODERN_BASE: u16 = 0x1040;

// Device types (virtio 1.2 section 5).
pub const TYPE_NET: u16 = 1;
pub const TYPE_BLOCK: u16 = 2;
pub const TYPE_CONSOLE: u16 = 3;
pub const TYPE_RNG: u16 = 4;
pub const TYPE_9P: u16 = 9;
pub const TYPE_GPU: u16 = 16;
pub const TYPE_INPUT: u16 = 18;

/// The device type behind a PCI device ID: a modern ID (0x1040 + type), or
/// a transitional one (0x1000-0x103F), which QEMU gives a device unless
/// told `disable-legacy=on`; those still have the modern capabilities.
pub fn device_type(device: u16) -> Option<u16> {
    match device {
        0x1041..=0x107F => Some(device - MODERN_BASE),
        0x1000 => Some(TYPE_NET),
        0x1001 => Some(TYPE_BLOCK),
        0x1003 => Some(TYPE_CONSOLE),
        0x1005 => Some(TYPE_RNG),
        0x1009 => Some(TYPE_9P),
        _ => None,
    }
}

/// The PCI capability ID virtio's structures use (vendor-specific).
pub const CAP_VENDOR: u8 = 0x09;

// `cfg_type` of a virtio PCI capability.
pub const CFG_COMMON: u8 = 1;
pub const CFG_NOTIFY: u8 = 2;
pub const CFG_ISR: u8 = 3;
pub const CFG_DEVICE: u8 = 4;
pub const CFG_PCI: u8 = 5;

/// One virtio PCI capability, decoded: a window of `length` bytes at
/// `offset` into memory BAR `bar`. The notify capability also has the
/// multiplier for each queue's notify offset.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct VirtioCap {
    pub cfg_type: u8,
    pub bar: u8,
    pub offset: u32,
    pub length: u32,
    pub notify_multiplier: u32,
}

/// Decode the virtio capability at `at` in configuration space (`read8`
/// reads a byte there). None if it is too short for what its type needs.
pub fn decode_cap(read8: impl Fn(u16) -> u8, at: u16) -> Option<VirtioCap> {
    let r32 = |o: u16| u32::from_le_bytes([read8(at + o), read8(at + o + 1), read8(at + o + 2), read8(at + o + 3)]);
    let len = read8(at + 2);
    let cfg_type = read8(at + 3);
    if len < 16 || (cfg_type == CFG_NOTIFY && len < 20) {
        return None;
    }
    Some(VirtioCap {
        cfg_type,
        bar: read8(at + 4),
        offset: r32(8),
        length: r32(12),
        notify_multiplier: if cfg_type == CFG_NOTIFY { r32(16) } else { 0 },
    })
}

/// The structures a driver needs, from a device's capability list (the
/// first capability of each type, as the spec asks; those naming a BAR
/// above 5 are skipped). `first` is the list's first offset (`CAP_PTR`).
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Caps {
    pub common: Option<VirtioCap>,
    pub notify: Option<VirtioCap>,
    pub isr: Option<VirtioCap>,
    pub device: Option<VirtioCap>,
}

pub fn find_caps(read8: impl Fn(u16) -> u8, first: u8) -> Caps {
    let mut caps = Caps::default();
    let mut at = (first & 0xFC) as u16;
    for _ in 0..48 {
        if at < 0x40 {
            break;
        }
        if read8(at) == CAP_VENDOR {
            if let Some(c) = decode_cap(&read8, at).filter(|c| c.bar <= 5) {
                let slot = match c.cfg_type {
                    CFG_COMMON => &mut caps.common,
                    CFG_NOTIFY => &mut caps.notify,
                    CFG_ISR => &mut caps.isr,
                    CFG_DEVICE => &mut caps.device,
                    _ => &mut None,
                };
                if slot.is_none() {
                    *slot = Some(c);
                }
            }
        }
        at = (read8(at + 1) & 0xFC) as u16;
    }
    caps
}

// The common configuration structure (offsets into its window).
pub const COMMON_DFSELECT: u64 = 0x00;
pub const COMMON_DF: u64 = 0x04;
pub const COMMON_GFSELECT: u64 = 0x08;
pub const COMMON_GF: u64 = 0x0C;
pub const COMMON_MSIX: u64 = 0x10;
pub const COMMON_NUMQ: u64 = 0x12;
pub const COMMON_STATUS: u64 = 0x14;
pub const COMMON_CFGGEN: u64 = 0x15;
pub const COMMON_Q_SELECT: u64 = 0x16;
pub const COMMON_Q_SIZE: u64 = 0x18;
pub const COMMON_Q_MSIX: u64 = 0x1A;
pub const COMMON_Q_ENABLE: u64 = 0x1C;
pub const COMMON_Q_NOFF: u64 = 0x1E;
pub const COMMON_Q_DESC: u64 = 0x20;
pub const COMMON_Q_AVAIL: u64 = 0x28;
pub const COMMON_Q_USED: u64 = 0x30;
/// Bytes of the common configuration a driver uses (up to `queue_device`).
pub const COMMON_LEN: u32 = 0x38;

// Device status bits.
pub const STATUS_ACKNOWLEDGE: u8 = 1;
pub const STATUS_DRIVER: u8 = 2;
pub const STATUS_DRIVER_OK: u8 = 4;
pub const STATUS_FEATURES_OK: u8 = 8;
pub const STATUS_NEEDS_RESET: u8 = 64;
pub const STATUS_FAILED: u8 = 128;

// Feature bits every device type may offer.
pub const F_INDIRECT_DESC: u64 = 1 << 28;
pub const F_EVENT_IDX: u64 = 1 << 29;
/// The device is virtio 1.x: a driver of this kind needs it.
pub const F_VERSION_1: u64 = 1 << 32;
pub const F_ACCESS_PLATFORM: u64 = 1 << 33;
pub const F_RING_PACKED: u64 = 1 << 34;

/// What the driver accepts from what the device offers: the bits it
/// `wants` that are offered, and always VERSION_1, but never the ring
/// features `ulib::virtio` doesn't implement (packed rings, event indexes,
/// indirect descriptors), whatever `wants` says. None if the device
/// isn't a modern one (no VERSION_1), or needs a feature this driver can't
/// do without breaking (ACCESS_PLATFORM: the device would go through an
/// IOMMU kiln doesn't program).
pub fn negotiate(offered: u64, wants: u64) -> Option<u64> {
    if offered & F_VERSION_1 == 0 {
        return None;
    }
    if offered & F_ACCESS_PLATFORM != 0 {
        return None;
    }
    Some(offered & (wants | F_VERSION_1) & !(F_RING_PACKED | F_EVENT_IDX | F_INDIRECT_DESC))
}

/// "No MSI-X vector" in `COMMON_MSIX` / `COMMON_Q_MSIX`: what a device
/// reads back when it couldn't take the vector asked for.
pub const NO_VECTOR: u16 = 0xFFFF;

// Descriptor flags.
pub const DESC_NEXT: u16 = 1;
/// The device writes this buffer (else it reads it).
pub const DESC_WRITE: u16 = 2;
pub const DESC_INDIRECT: u16 = 4;

/// A descriptor: one buffer, by physical address.
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Desc {
    pub addr: u64,
    pub len: u32,
    pub flags: u16,
    pub next: u16,
}

/// The available ring's flag that asks the device not to interrupt.
pub const AVAIL_NO_INTERRUPT: u16 = 1;

/// A used ring entry: the head of a chain the device is done with, and how
/// many bytes it wrote into it.
#[repr(C)]
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct UsedElem {
    pub id: u32,
    pub len: u32,
}

/// Largest queue a split virtqueue can have.
pub const QUEUE_MAX: u16 = 32768;

/// Where a split virtqueue of `size` entries puts its three parts in one
/// block of memory: the descriptor table at 0 (16 bytes an entry, 16
/// aligned), the available ring after it (flags, idx, a u16 per entry,
/// used_event; 2 aligned), and the used ring at the next 4-byte boundary
/// (flags, idx, 8 bytes per entry, avail_event). `len` is the whole.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct RingLayout {
    pub size: u16,
    pub desc: u64,
    pub avail: u64,
    pub used: u64,
    pub len: u64,
}

impl RingLayout {
    /// None unless `size` is a power of two from 1 to `QUEUE_MAX`.
    pub fn new(size: u16) -> Option<RingLayout> {
        if size == 0 || size > QUEUE_MAX || !size.is_power_of_two() {
            return None;
        }
        let n = size as u64;
        let desc = 0;
        let avail = desc + 16 * n;
        let used = (avail + 6 + 2 * n).next_multiple_of(4);
        let len = used + 6 + 8 * n;
        Some(RingLayout { size, desc, avail, used, len })
    }

    /// Offset of the available ring's `idx`, and of its entry `i`.
    pub fn avail_idx(&self) -> u64 {
        self.avail + 2
    }
    pub fn avail_ring(&self, i: u16) -> u64 {
        self.avail + 4 + 2 * (i % self.size) as u64
    }
    /// Offset of the used ring's `idx`, and of its entry `i`.
    pub fn used_idx(&self) -> u64 {
        self.used + 2
    }
    pub fn used_ring(&self, i: u16) -> u64 {
        self.used + 4 + 8 * (i % self.size) as u64
    }
    /// Offset of descriptor `d`.
    pub fn desc_at(&self, d: u16) -> u64 {
        self.desc + 16 * d as u64
    }
}

/// How many entries the device has used that the driver hasn't seen: the
/// ring indexes run free and wrap at 2^16.
pub fn pending(used_idx: u16, last_seen: u16) -> u16 {
    used_idx.wrapping_sub(last_seen)
}

/// Where queue `q`'s notifications go: the notify window's offset plus its
/// `queue_notify_off` times the multiplier. None if that falls outside the
/// window (2 bytes are written there).
pub fn notify_offset(cap: &VirtioCap, queue_notify_off: u16) -> Option<u64> {
    let off = queue_notify_off as u64 * cap.notify_multiplier as u64;
    (off + 2 <= cap.length as u64).then_some(cap.offset as u64 + off)
}

/// Most entries a `Ring` keeps track of (a device may offer more).
pub const RING_MAX: u16 = 256;

/// One buffer of a chain: physical address, length, and whether the device
/// writes it (else it reads it).
#[derive(Clone, Copy, Debug)]
pub struct Buf {
    pub addr: u64,
    pub len: u32,
    pub write: bool,
}

/// The driver's side of a split virtqueue's memory: the free descriptors
/// (a list through `next`), which chains the device holds, and the next
/// ring indexes. It reads and writes the rings with volatile accesses at
/// `va`; notifying the device is the caller's business.
pub struct Ring {
    pub layout: RingLayout,
    va: u64,
    free: u16,
    num_free: u16,
    avail_idx: u16,
    last_used: u16,
    /// Which descriptors head a chain the device has.
    heads: [u64; RING_MAX as usize / 64],
    /// Used entries the device gave back that named no chain it had (they
    /// are skipped).
    pub bad: u64,
}

fn rd16(a: u64) -> u16 {
    unsafe { core::ptr::read_volatile(a as *const u16) }
}
fn rd32(a: u64) -> u32 {
    unsafe { core::ptr::read_volatile(a as *const u32) }
}
fn wr16(a: u64, v: u16) {
    unsafe { core::ptr::write_volatile(a as *mut u16, v) }
}

impl Ring {
    /// The rings for `layout` in the zeroed memory at `va`, with every
    /// descriptor free. None if the queue has more than `RING_MAX` entries.
    ///
    /// # Safety
    /// `va` must point to `layout.len` bytes, 16-byte aligned, that only
    /// this ring and the device use while it lives.
    pub unsafe fn new(layout: RingLayout, va: u64) -> Option<Ring> {
        if layout.size > RING_MAX {
            return None;
        }
        let mut r = Ring { layout, va, free: 0, num_free: layout.size, avail_idx: 0, last_used: 0, heads: [0; RING_MAX as usize / 64], bad: 0 };
        for d in 0..layout.size {
            r.desc_mut(d).next = if d + 1 < layout.size { d + 1 } else { 0 };
        }
        Some(r)
    }

    fn desc_mut(&mut self, d: u16) -> &mut Desc {
        unsafe { &mut *((self.va + self.layout.desc_at(d)) as *mut Desc) }
    }

    /// Descriptors not in a chain the device has.
    pub fn free(&self) -> u16 {
        self.num_free
    }

    /// Chains the device has that it hasn't given back.
    pub fn in_flight(&self) -> u16 {
        self.heads.iter().map(|w| w.count_ones() as u16).sum()
    }

    /// Make the chain of `bufs` available to the device. Returns its head
    /// (the id `take` gives back), or None if there aren't enough free
    /// descriptors (or `bufs` is empty).
    pub fn submit(&mut self, bufs: &[Buf]) -> Option<u16> {
        if bufs.is_empty() || bufs.len() > self.num_free as usize {
            return None;
        }
        let head = self.free;
        let mut d = head;
        for (i, b) in bufs.iter().enumerate() {
            let last = i + 1 == bufs.len();
            let next = self.desc_mut(d).next;
            let desc = self.desc_mut(d);
            desc.addr = b.addr;
            desc.len = b.len;
            desc.flags = if b.write { DESC_WRITE } else { 0 } | if last { 0 } else { DESC_NEXT };
            if last {
                self.free = next;
            } else {
                d = next;
            }
        }
        self.num_free -= bufs.len() as u16;
        self.heads[head as usize / 64] |= 1 << (head % 64);
        let at = self.va + self.layout.avail_ring(self.avail_idx);
        wr16(at, head);
        core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Release); // the entry before the index
        self.avail_idx = self.avail_idx.wrapping_add(1);
        wr16(self.va + self.layout.avail_idx(), self.avail_idx);
        Some(head)
    }

    /// The next chain the device has finished: its head and how many bytes
    /// the device wrote into it. Its descriptors are free again.
    pub fn take(&mut self) -> Option<UsedElem> {
        loop {
            let idx = rd16(self.va + self.layout.used_idx());
            if pending(idx, self.last_used) == 0 {
                return None;
            }
            core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire); // the index before the entry
            let at = self.va + self.layout.used_ring(self.last_used);
            let e = UsedElem { id: rd32(at), len: rd32(at + 4) };
            self.last_used = self.last_used.wrapping_add(1);
            let (w, bit) = (e.id as usize / 64, 1u64 << (e.id % 64));
            if e.id >= self.layout.size as u32 || self.heads[w] & bit == 0 {
                self.bad += 1;
                continue;
            }
            self.heads[w] &= !bit;
            // Give the chain's descriptors back, following NEXT (at most
            // `size` of them, whatever the device left in the table).
            let mut d = e.id as u16;
            let mut n = 1;
            while self.desc_mut(d).flags & DESC_NEXT != 0 && n < self.layout.size {
                d = self.desc_mut(d).next;
                n += 1;
            }
            let free = self.free;
            self.desc_mut(d).next = free;
            self.free = e.id as u16;
            self.num_free = (self.num_free + n).min(self.layout.size);
            return Some(e);
        }
    }
}

// ---------------------------------------------------------------------------
// The block device (type 2)
//
// One request is a chain of three buffers: a header the device reads
// (`BlkHeader`), the data (the device writes it for a read, reads it for a
// write; none for a flush), and a status byte the device writes. Sectors
// are always 512 bytes, whatever block size the device suggests.

/// Features: the device is read-only; it has a write cache that FLUSH
/// empties.
pub const BLK_F_RO: u64 = 1 << 5;
pub const BLK_F_FLUSH: u64 = 1 << 9;
/// The device configuration's capacity, in sectors (a u64 at offset 0).
pub const BLK_CFG_CAPACITY: u32 = 0;
pub const SECTOR: u64 = 512;

/// Request types: read, write, flush, and the device's serial number.
pub const BLK_T_IN: u32 = 0;
pub const BLK_T_OUT: u32 = 1;
pub const BLK_T_FLUSH: u32 = 4;
pub const BLK_T_GET_ID: u32 = 8;
/// Bytes of a GET_ID reply: the serial, NUL padded if shorter.
pub const BLK_ID_BYTES: u32 = 20;

/// The status byte: done, failed, or a request the device doesn't know.
pub const BLK_S_OK: u8 = 0;
pub const BLK_S_IOERR: u8 = 1;
pub const BLK_S_UNSUPP: u8 = 2;

/// A request's header, as the device reads it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct BlkHeader {
    pub kind: u32,
    pub reserved: u32,
    pub sector: u64,
}

/// May a driver send request `h` with `len` bytes of data? Reads of whole
/// sectors, the serial number, a flush; and writes of whole sectors lying
/// wholly inside `writable` (its first and last sector), only if there is
/// one. Nothing else: a request type the driver doesn't use (discard,
/// write zeroes...) would change the disk too.
pub fn blk_allowed(h: &BlkHeader, len: u32, writable: Option<(u64, u64)>) -> bool {
    let whole = len != 0 && len as u64 % SECTOR == 0;
    match h.kind {
        BLK_T_IN => whole,
        BLK_T_GET_ID => len == BLK_ID_BYTES && h.sector == 0,
        BLK_T_FLUSH => len == 0 && h.sector == 0,
        BLK_T_OUT => {
            let Some((first, last)) = writable else { return false };
            whole
                && first <= last
                && h.sector >= first
                && h.sector.checked_add(len as u64 / SECTOR - 1).is_some_and(|end| end <= last)
        }
        _ => false,
    }
}
