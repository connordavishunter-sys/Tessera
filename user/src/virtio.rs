//! virtio drivers' common part: finding a modern virtio PCI device, setting
//! it up (reset, feature negotiation, its interrupt) and its split
//! virtqueues. The layouts and the arithmetic are `abi::virtio`.
//!
//! A driver:
//! 1. `find(TYPE_...)` for the device, then `Device::open`: claims it, maps
//!    the BARs its capabilities point into, resets it, negotiates features
//!    and has its interrupt (MSI-X entry 0, the one the kernel gives a
//!    driver) delivered to the driver's endpoint;
//! 2. `Device::queue` for each queue it uses (all share that vector);
//! 3. `Device::ready` (DRIVER_OK), after which the device runs;
//! 4. `Queue::submit` chains of buffers (physical addresses in its own DMA
//!    memory), `Queue::notify`, and on its interrupt `Queue::take` what the
//!    device has finished.
//!
//! The rings are in memory from `dma_alloc`, kept by `abi::virtio::Ring`
//! with volatile accesses; x86 doesn't reorder stores with stores or loads
//! with loads, so compiler fences keep the order the spec asks for
//! (descriptors, then the ring entry, then the index), and a full fence
//! comes before a notify.

use crate::*;
use abi::pci::*;
use abi::virtio::*;
pub use abi::virtio::{Buf, Ring};
use core::sync::atomic::{Ordering, fence};

fn rd8(a: u64) -> u8 {
    unsafe { core::ptr::read_volatile(a as *const u8) }
}
fn rd16(a: u64) -> u16 {
    unsafe { core::ptr::read_volatile(a as *const u16) }
}
fn rd32(a: u64) -> u32 {
    unsafe { core::ptr::read_volatile(a as *const u32) }
}
fn wr8(a: u64, v: u8) {
    unsafe { core::ptr::write_volatile(a as *mut u8, v) }
}
fn wr16(a: u64, v: u16) {
    unsafe { core::ptr::write_volatile(a as *mut u16, v) }
}
fn wr32(a: u64, v: u32) {
    unsafe { core::ptr::write_volatile(a as *mut u32, v) }
}
fn wr64(a: u64, v: u64) {
    // Two halves, low first: the common configuration's 64-bit fields
    // needn't take a single 8-byte access.
    wr32(a, v as u32);
    wr32(a + 4, (v >> 32) as u32);
}

/// Most entries a queue gets here (a device may offer more).
pub const MAX_ENTRIES: u16 = RING_MAX;

/// Why setting a device up failed, and a value that says more (a status,
/// an error code, a size).
#[derive(Clone, Copy, Debug)]
pub struct Fail(pub &'static str, pub u64);

/// The `n`th PCI device of virtio type `kind` (0: the first): its index and
/// what the kernel says about it.
pub fn find(kind: u16, n: usize) -> Option<(u64, PciInfo)> {
    let mut info = PciInfo::default();
    let (mut i, mut seen) = (0, 0);
    while pci_info(i, &mut info) == 0 {
        if info.vendor == VENDOR && device_type(info.device) == Some(kind) {
            if seen == n {
                return Some((i, info));
            }
            seen += 1;
        }
        i += 1;
    }
    None
}

/// A virtio device, set up up to (not including) DRIVER_OK.
pub struct Device {
    pub index: u64,
    pub bdf: u16,
    pub kind: u16,
    /// Addresses (in this task) of the common configuration, the notify
    /// window, and the device-specific configuration (0: it has none).
    common: u64,
    notify: u64,
    notify_cap: VirtioCap,
    device: u64,
    pub device_len: u32,
    /// What the device offered, and what was agreed.
    pub offered: u64,
    pub features: u64,
    /// The IRQ number its interrupt messages carry (`IRQ_BADGE | irq`).
    pub irq: u64,
    pub queues: u16,
}

/// Wait (at most `ms`) for `f` to hold, sleeping a millisecond at a time.
fn until(ms: u64, f: impl Fn() -> bool) -> bool {
    for _ in 0..ms {
        if f() {
            return true;
        }
        sleep(1);
    }
    f()
}

impl Device {
    /// Claim device `index` (from `find`), and set it up as far as FEATURES_OK
    /// with the features it offers out of `wants` (`negotiate`), its
    /// interrupts going to the endpoint owned through `irq_ep`.
    pub fn open(index: u64, info: &PciInfo, irq_ep: u64, wants: u64) -> Result<Device, Fail> {
        let kind = device_type(info.device).ok_or(Fail("not a virtio device", info.device as u64))?;
        let ok = |r: u64, why| if is_err(r) { Err(Fail(why, r)) } else { Ok(r) };
        ok(pci_claim(index), "can't claim it")?;
        if info.msix == 0 {
            return Err(Fail("it has no MSI-X", 0));
        }
        let read8 = |o: u16| pci_config_read(index, o as u64, 1) as u8;
        let caps = find_caps(read8, read8(CAP_PTR));
        let common = caps.common.ok_or(Fail("no common configuration capability", 0))?;
        let notify = caps.notify.ok_or(Fail("no notify capability", 0))?;
        if common.length < COMMON_LEN {
            return Err(Fail("its common configuration is too short", common.length as u64));
        }
        // Map each BAR a capability points into, once.
        let mut bars = [0u64; 6];
        let mut window = |c: &VirtioCap| -> Result<u64, Fail> {
            let bar = info.bars[c.bar as usize];
            if bar.kind != BAR_MEM || c.offset as u64 + c.length as u64 > bar.size {
                return Err(Fail("a capability points outside its memory BAR", c.bar as u64));
            }
            if bars[c.bar as usize] == 0 {
                bars[c.bar as usize] = ok(pci_map_bar(index, c.bar as u64), "can't map its BAR")?;
            }
            Ok(bars[c.bar as usize] + c.offset as u64)
        };
        let common_va = window(&common)?;
        let notify_va = window(&notify)? - notify.offset as u64; // notify_offset adds it back
        let (device_va, device_len) = match caps.device {
            Some(c) => (window(&c)?, c.length),
            None => (0, 0),
        };
        let cmd = pci_config_read(index, COMMAND as u64, 2);
        ok(
            pci_config_write(index, COMMAND as u64, 2, cmd | (CMD_MEMORY | CMD_BUS_MASTER | CMD_INTX_DISABLE) as u64),
            "can't enable it",
        )?;

        let mut d = Device {
            index,
            bdf: info.bdf,
            kind,
            common: common_va,
            notify: notify_va,
            notify_cap: notify,
            device: device_va,
            device_len,
            offered: 0,
            features: 0,
            irq: 0,
            queues: 0,
        };
        // Reset (a restarted driver finds it as the last one left it), then
        // say a driver is here.
        d.set_status(0);
        if !until(1000, || d.status() == 0) {
            return Err(Fail("it didn't reset", d.status() as u64));
        }
        d.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER);
        let c = d.common;
        wr32(c + COMMON_DFSELECT, 0);
        let lo = rd32(c + COMMON_DF) as u64;
        wr32(c + COMMON_DFSELECT, 1);
        let hi = rd32(c + COMMON_DF) as u64;
        d.offered = hi << 32 | lo;
        d.features = negotiate(d.offered, wants).ok_or_else(|| d.fail("it isn't a virtio 1 device kiln can drive", d.offered))?;
        wr32(c + COMMON_GFSELECT, 0);
        wr32(c + COMMON_GF, d.features as u32);
        wr32(c + COMMON_GFSELECT, 1);
        wr32(c + COMMON_GF, (d.features >> 32) as u32);
        d.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK);
        if d.status() & STATUS_FEATURES_OK == 0 {
            return Err(d.fail("it refused the features", d.features));
        }
        // Its interrupt: the kernel enables MSI-X entry 0, and the device's
        // configuration changes (and every queue) use that vector.
        let irq = pci_msi(index, irq_ep);
        if is_err(irq) {
            return Err(d.fail("no interrupt for it", irq));
        }
        d.irq = irq;
        wr16(c + COMMON_MSIX, 0);
        if rd16(c + COMMON_MSIX) == NO_VECTOR {
            return Err(d.fail("it took no MSI-X vector for configuration changes", 0));
        }
        d.queues = rd16(c + COMMON_NUMQ);
        Ok(d)
    }

    pub fn status(&self) -> u8 {
        rd8(self.common + COMMON_STATUS)
    }

    fn set_status(&self, s: u8) {
        wr8(self.common + COMMON_STATUS, s);
    }

    /// Give up on the device (FAILED), returning `Fail(why, v)`.
    pub fn fail(&self, why: &'static str, v: u64) -> Fail {
        self.set_status(self.status() | STATUS_FAILED);
        Fail(why, v)
    }

    /// Set up queue `q` with at most `max` entries (the device's size,
    /// rounded down to a power of two, if smaller; `MAX_ENTRIES` at most),
    /// in fresh DMA memory,
    /// and enable it.
    pub fn queue(&self, q: u16, max: u16) -> Result<Queue, Fail> {
        let c = self.common;
        if q >= self.queues {
            return Err(Fail("no such queue", q as u64));
        }
        wr16(c + COMMON_Q_SELECT, q);
        if rd16(c + COMMON_Q_ENABLE) != 0 {
            return Err(self.fail("the queue is already enabled", q as u64));
        }
        let offered = rd16(c + COMMON_Q_SIZE);
        let want = offered.min(max).min(MAX_ENTRIES);
        if want == 0 {
            return Err(self.fail("the queue has no entries", q as u64));
        }
        let size = 1 << (15 - want.leading_zeros().min(15)); // largest power of two <= want
        let layout = RingLayout::new(size).ok_or(Fail("bad queue size", size as u64))?;
        let mut dma = DmaBuf::default();
        let r = dma_alloc(layout.len.div_ceil(4096), &mut dma);
        if is_err(r) {
            return Err(self.fail("no DMA memory for the queue", r));
        }
        let noff = rd16(c + COMMON_Q_NOFF);
        let notify = notify_offset(&self.notify_cap, noff).ok_or_else(|| self.fail("its notify offset is outside the window", noff as u64))?;
        wr16(c + COMMON_Q_SIZE, size);
        wr64(c + COMMON_Q_DESC, dma.paddr + layout.desc);
        wr64(c + COMMON_Q_AVAIL, dma.paddr + layout.avail);
        wr64(c + COMMON_Q_USED, dma.paddr + layout.used);
        wr16(c + COMMON_Q_MSIX, 0);
        if rd16(c + COMMON_Q_MSIX) == NO_VECTOR {
            return Err(self.fail("the queue took no MSI-X vector", q as u64));
        }
        // The memory is fresh from dma_alloc: zeroed, page aligned, ours.
        let ring = unsafe { Ring::new(layout, dma.vaddr) }.ok_or(Fail("queue too big", size as u64))?;
        wr16(c + COMMON_Q_ENABLE, 1);
        Ok(Queue { index: q, size, ring, pa: dma.paddr, notify: self.notify + notify })
    }

    /// DRIVER_OK: the device may now use its queues.
    pub fn ready(&self) {
        self.set_status(self.status() | STATUS_DRIVER_OK);
    }

    /// Does the device want resetting (it hit an error it can't go on from)?
    pub fn needs_reset(&self) -> bool {
        self.status() & STATUS_NEEDS_RESET != 0
    }

    /// Is `m` the device's interrupt?
    pub fn is_irq(&self, m: &Message) -> bool {
        m.badge == IRQ_BADGE | self.irq
    }

    /// Read `N` bytes of the device-specific configuration at `off`, again
    /// until the configuration generation is the same before and after
    /// (so a value that spans more than one access isn't torn). None past
    /// the end of it.
    pub fn config<const N: usize>(&self, off: u32) -> Option<[u8; N]> {
        if self.device == 0 || off as u64 + N as u64 > self.device_len as u64 {
            return None;
        }
        loop {
            let g = rd8(self.common + COMMON_CFGGEN);
            let mut b = [0u8; N];
            for (i, x) in b.iter_mut().enumerate() {
                *x = rd8(self.device + off as u64 + i as u64);
            }
            if rd8(self.common + COMMON_CFGGEN) == g {
                return Some(b);
            }
        }
    }
}

/// A split virtqueue: its rings (`abi::virtio::Ring`), and where to
/// notify the device.
pub struct Queue {
    pub index: u16,
    pub size: u16,
    pub ring: Ring,
    /// The ring memory's physical address.
    pub pa: u64,
    /// Where to write this queue's index to notify the device.
    notify: u64,
}

impl Queue {
    pub fn free(&self) -> u16 {
        self.ring.free()
    }
    pub fn in_flight(&self) -> u16 {
        self.ring.in_flight()
    }
    pub fn submit(&mut self, bufs: &[Buf]) -> Option<u16> {
        self.ring.submit(bufs)
    }
    pub fn take(&mut self) -> Option<UsedElem> {
        self.ring.take()
    }

    /// Tell the device there is something new in the available ring.
    pub fn notify(&self) {
        fence(Ordering::SeqCst);
        wr16(self.notify, self.index);
    }
}
