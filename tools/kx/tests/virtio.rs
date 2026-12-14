//! abi::virtio: the device types behind PCI IDs, the capability walk (on a
//! configuration space laid out as QEMU's virtio-rng-pci has it), feature
//! negotiation, split ring layouts and index arithmetic.

use abi::virtio::*;

/// A configuration space with the capability list QEMU gives a modern
/// virtio PCI device: MSI-X at 0x98, then vendor-specific capabilities at
/// 0x84 (PCI cfg access), 0x70 (notify), 0x60 (device), 0x50 (ISR), 0x40
/// (common), each into BAR 4.
fn qemu_like() -> Vec<u8> {
    let mut c = vec![0u8; 256];
    c[0x34] = 0x98;
    // MSI-X: id, next.
    c[0x98] = 0x11;
    c[0x99] = 0x84;
    let mut cap = |at: usize, next: u8, len: u8, ty: u8, bar: u8, off: u32, length: u32| {
        c[at] = CAP_VENDOR;
        c[at + 1] = next;
        c[at + 2] = len;
        c[at + 3] = ty;
        c[at + 4] = bar;
        c[at + 8..at + 12].copy_from_slice(&off.to_le_bytes());
        c[at + 12..at + 16].copy_from_slice(&length.to_le_bytes());
    };
    cap(0x84, 0x70, 20, CFG_PCI, 0, 0, 0);
    cap(0x70, 0x60, 20, CFG_NOTIFY, 4, 0x3000, 0x1000);
    cap(0x60, 0x50, 16, CFG_DEVICE, 4, 0x2000, 0x1000);
    cap(0x50, 0x40, 16, CFG_ISR, 4, 0x1000, 0x1000);
    cap(0x40, 0x00, 16, CFG_COMMON, 4, 0x0000, 0x1000);
    c[0x70 + 16..0x70 + 20].copy_from_slice(&4u32.to_le_bytes()); // notify_off_multiplier
    c
}

#[test]
fn device_types() {
    assert_eq!(device_type(0x1044), Some(TYPE_RNG));
    assert_eq!(device_type(0x1041), Some(TYPE_NET));
    assert_eq!(device_type(0x1050), Some(TYPE_GPU));
    assert_eq!(device_type(0x1052), Some(TYPE_INPUT));
    // Transitional IDs (no disable-legacy=on).
    assert_eq!(device_type(0x1005), Some(TYPE_RNG));
    assert_eq!(device_type(0x1001), Some(TYPE_BLOCK));
    // 0x1040 would be type 0, which is no device; 0x1080 is past the range.
    assert_eq!(device_type(0x1040), None);
    assert_eq!(device_type(0x1080), None);
    assert_eq!(device_type(0x1002), None); // transitional balloon: not here
}

#[test]
fn capabilities() {
    let c = qemu_like();
    let caps = find_caps(|o| c[o as usize], c[0x34]);
    let common = caps.common.unwrap();
    assert_eq!((common.bar, common.offset, common.length), (4, 0, 0x1000));
    assert_eq!(caps.isr.unwrap().offset, 0x1000);
    assert_eq!(caps.device.unwrap().offset, 0x2000);
    let notify = caps.notify.unwrap();
    assert_eq!((notify.offset, notify.length, notify.notify_multiplier), (0x3000, 0x1000, 4));
    // Queue 3's notify address: the window plus 3 * 4.
    assert_eq!(notify_offset(&notify, 3), Some(0x3000 + 12));
    // The last 2 bytes of the window are still in it; past that isn't.
    assert_eq!(notify_offset(&notify, 0x3FF), Some(0x3000 + 0xFFC));
    assert_eq!(notify_offset(&notify, 0x400), None);
}

#[test]
fn capabilities_first_wins_and_bad_ones_skipped() {
    let mut c = qemu_like();
    // A second common capability later in the list: the first one counts.
    // Make the PCI cfg cap (0x84, first after MSI-X) a common one at 0x8000.
    c[0x84 + 3] = CFG_COMMON;
    c[0x84 + 4] = 4;
    c[0x84 + 8..0x84 + 12].copy_from_slice(&0x8000u32.to_le_bytes());
    let caps = find_caps(|o| c[o as usize], c[0x34]);
    assert_eq!(caps.common.unwrap().offset, 0x8000);
    // A capability naming BAR 6 is skipped: the next one of its type wins.
    c[0x84 + 4] = 6;
    let caps = find_caps(|o| c[o as usize], c[0x34]);
    assert_eq!(caps.common.unwrap().offset, 0);
    // A notify capability too short for its multiplier is ignored.
    c[0x70 + 2] = 16;
    assert_eq!(find_caps(|o| c[o as usize], c[0x34]).notify, None);
    // A list that loops ends.
    c[0x40 + 1] = 0x98;
    let _ = find_caps(|o| c[o as usize], c[0x34]);
}

#[test]
fn negotiation() {
    let offered = F_VERSION_1 | F_EVENT_IDX | F_INDIRECT_DESC | F_RING_PACKED | 1 << 5 | 1 << 6;
    // Only VERSION_1 and the device bits asked for (and offered).
    assert_eq!(negotiate(offered, 0), Some(F_VERSION_1));
    assert_eq!(negotiate(offered, 1 << 5 | 1 << 7), Some(F_VERSION_1 | 1 << 5));
    // The ring features this library doesn't do are never taken.
    assert_eq!(negotiate(offered, F_EVENT_IDX | F_INDIRECT_DESC | F_RING_PACKED), Some(F_VERSION_1));
    // A legacy-only device, and one that needs an IOMMU, are refused.
    assert_eq!(negotiate(1 << 5, 1 << 5), None);
    assert_eq!(negotiate(F_VERSION_1 | F_ACCESS_PLATFORM, 0), None);
}

#[test]
fn ring_layouts() {
    // 8 entries (QEMU's virtio-rng): descriptors 128 bytes, the available
    // ring 6 + 16 = 22 at 128, the used ring at 152 (4-aligned), 6 + 64.
    let l = RingLayout::new(8).unwrap();
    assert_eq!((l.desc, l.avail, l.used, l.len), (0, 128, 152, 222));
    // 256: 4096 of descriptors, avail 518, used at 4616 (4614 rounded up).
    let l = RingLayout::new(256).unwrap();
    assert_eq!((l.avail, l.used, l.len), (4096, 4616, 4616 + 6 + 2048));
    assert_eq!(l.avail_idx(), 4098);
    assert_eq!(l.avail_ring(0), 4100);
    assert_eq!(l.avail_ring(256), 4100); // indexes are taken mod size
    assert_eq!(l.avail_ring(257), 4102);
    assert_eq!(l.used_idx(), 4618);
    assert_eq!(l.used_ring(3), 4620 + 24);
    assert_eq!(l.desc_at(5), 80);
    // Every part aligned as the spec asks, for every size.
    for b in 0..16 {
        let l = RingLayout::new(1 << b).unwrap();
        assert_eq!(l.desc % 16, 0);
        assert_eq!(l.avail % 2, 0);
        assert_eq!(l.used % 4, 0);
        assert!(l.used >= l.avail + 6 + 2 * (1u64 << b));
    }
    for bad in [0, 3, 6, 100, 65535] {
        assert_eq!(RingLayout::new(bad), None, "size {bad}");
    }
    assert!(RingLayout::new(32768).is_some());
}

#[test]
fn ring_indexes_wrap() {
    assert_eq!(pending(5, 5), 0);
    assert_eq!(pending(7, 5), 2);
    assert_eq!(pending(2, 65534), 4);
    assert_eq!(pending(0, 65535), 1);
}

#[test]
fn struct_layouts() {
    assert_eq!(core::mem::size_of::<Desc>(), 16);
    assert_eq!(core::mem::size_of::<UsedElem>(), 8);
}

/// A ring in host memory, and a pretend device that reads the available
/// ring and writes the used ring as a real one would (or wouldn't).
struct Dev {
    mem: Vec<u64>,
    layout: RingLayout,
    seen_avail: u16,
    used_idx: u16,
}

impl Dev {
    fn new(size: u16) -> (Dev, Ring) {
        let layout = RingLayout::new(size).unwrap();
        let mut mem = vec![0u64; (layout.len as usize).div_ceil(8)];
        let ring = unsafe { Ring::new(layout, mem.as_mut_ptr() as u64) }.unwrap();
        (Dev { mem, layout, seen_avail: 0, used_idx: 0 }, ring)
    }
    fn base(&self) -> *mut u8 {
        self.mem.as_ptr() as *mut u8
    }
    fn r16(&self, off: u64) -> u16 {
        unsafe { (self.base().add(off as usize) as *const u16).read_unaligned() }
    }
    fn desc(&self, d: u16) -> Desc {
        unsafe { (self.base().add(self.layout.desc_at(d) as usize) as *const Desc).read_unaligned() }
    }
    /// The chains made available since last time: each head and its
    /// descriptors.
    fn poll(&mut self) -> Vec<(u16, Vec<Desc>)> {
        let idx = self.r16(self.layout.avail_idx());
        let mut out = vec![];
        while self.seen_avail != idx {
            let head = self.r16(self.layout.avail_ring(self.seen_avail));
            self.seen_avail = self.seen_avail.wrapping_add(1);
            let mut chain = vec![self.desc(head)];
            while chain.last().unwrap().flags & DESC_NEXT != 0 {
                chain.push(self.desc(chain.last().unwrap().next));
                assert!(chain.len() <= self.layout.size as usize, "a chain that loops");
            }
            out.push((head, chain));
        }
        out
    }
    /// Put (id, len) in the used ring and bump its index.
    fn used(&mut self, id: u32, len: u32) {
        let at = self.layout.used_ring(self.used_idx) as usize;
        unsafe {
            (self.base().add(at) as *mut u32).write_unaligned(id);
            (self.base().add(at + 4) as *mut u32).write_unaligned(len);
        }
        self.used_idx = self.used_idx.wrapping_add(1);
        unsafe { (self.base().add(self.layout.used_idx() as usize) as *mut u16).write_unaligned(self.used_idx) };
    }
}

fn buf(addr: u64, len: u32, write: bool) -> Buf {
    Buf { addr, len, write }
}

#[test]
fn ring_round_trips() {
    let (mut dev, mut ring) = Dev::new(8);
    assert_eq!((ring.free(), ring.in_flight()), (8, 0));
    // Far more chains than the ring has entries, in and out, one at a time
    // and in batches: the indexes wrap past 2^16 too.
    for round in 0..9000u32 {
        let batch = 1 + round % 8;
        let mut heads = vec![];
        for i in 0..batch {
            let h = ring.submit(&[buf(0x1000 + i as u64, 64 + i, true)]).unwrap();
            heads.push(h);
        }
        assert_eq!(ring.free(), 8 - batch as u16);
        assert_eq!(ring.in_flight(), batch as u16);
        let got = dev.poll();
        assert_eq!(got.iter().map(|c| c.0).collect::<Vec<_>>(), heads);
        for (i, (_, chain)) in got.iter().enumerate() {
            assert_eq!(chain.len(), 1);
            assert_eq!((chain[0].addr, chain[0].len, chain[0].flags), (0x1000 + i as u64, 64 + i as u32, DESC_WRITE));
        }
        // Completed in reverse, as a device may.
        for (h, chain) in got.iter().rev() {
            dev.used(*h as u32, chain[0].len - 1);
        }
        for (h, chain) in got.iter().rev() {
            assert_eq!(ring.take(), Some(UsedElem { id: *h as u32, len: chain[0].len - 1 }));
        }
        assert_eq!(ring.take(), None);
        assert_eq!((ring.free(), ring.in_flight(), ring.bad), (8, 0, 0));
    }
}

#[test]
fn ring_chains() {
    let (mut dev, mut ring) = Dev::new(8);
    // A request with a header the device reads, data it writes, and a
    // status byte: one chain of three descriptors.
    let h = ring.submit(&[buf(0x100, 16, false), buf(0x200, 512, true), buf(0x300, 1, true)]).unwrap();
    let h2 = ring.submit(&[buf(0x400, 8, false), buf(0x500, 8, true)]).unwrap();
    assert_eq!(ring.free(), 3);
    // Not enough descriptors left for four.
    assert_eq!(ring.submit(&[buf(0, 1, true); 4]), None);
    assert_eq!(ring.submit(&[]), None);
    let got = dev.poll();
    assert_eq!(got.len(), 2);
    let flags: Vec<u16> = got[0].1.iter().map(|d| d.flags).collect();
    assert_eq!(flags, [DESC_NEXT, DESC_NEXT | DESC_WRITE, DESC_WRITE]);
    assert_eq!(got[0].1.iter().map(|d| d.addr).collect::<Vec<_>>(), [0x100, 0x200, 0x300]);
    dev.used(h2 as u32, 8);
    assert_eq!(ring.take().map(|e| e.id), Some(h2 as u32));
    assert_eq!(ring.free(), 5);
    dev.used(h as u32, 513);
    assert_eq!(ring.take(), Some(UsedElem { id: h as u32, len: 513 }));
    assert_eq!(ring.free(), 8);
    // Every descriptor is reachable again: a chain of all eight fits.
    let all = ring.submit(&[buf(0, 1, true); 8]).unwrap();
    assert_eq!(dev.poll()[0].1.len(), 8);
    dev.used(all as u32, 0);
    assert!(ring.take().is_some());
    assert_eq!(ring.free(), 8);
}

#[test]
fn ring_device_misbehaving() {
    let (mut dev, mut ring) = Dev::new(8);
    let a = ring.submit(&[buf(0x10, 4, true)]).unwrap();
    let b = ring.submit(&[buf(0x20, 4, true)]).unwrap();
    dev.poll();
    // An id past the ring, one never submitted, a chain given back twice:
    // skipped and counted, and the free list isn't corrupted.
    dev.used(99, 4);
    dev.used(5, 4);
    dev.used(a as u32, 4);
    dev.used(a as u32, 4);
    assert_eq!(ring.take(), Some(UsedElem { id: a as u32, len: 4 }));
    assert_eq!(ring.bad, 2);
    assert_eq!(ring.take(), None);
    assert_eq!(ring.bad, 3);
    assert_eq!((ring.free(), ring.in_flight()), (7, 1));
    dev.used(b as u32, 4);
    assert_eq!(ring.take().map(|e| e.id), Some(b as u32));
    assert_eq!((ring.free(), ring.in_flight()), (8, 0));
    // The descriptors handed out next are all different.
    let mut heads: Vec<u16> = (0..8).map(|_| ring.submit(&[buf(0, 1, true)]).unwrap()).collect();
    heads.sort();
    assert_eq!(heads, (0..8).collect::<Vec<_>>());
}

#[test]
fn ring_too_big() {
    let layout = RingLayout::new(512).unwrap();
    let mut mem = vec![0u64; layout.len as usize / 8 + 1];
    assert!(unsafe { Ring::new(layout, mem.as_mut_ptr() as u64) }.is_none());
}

#[test]
fn blk_header_layout() {
    assert_eq!(std::mem::size_of::<BlkHeader>(), 16);
    let h = BlkHeader { kind: BLK_T_OUT, reserved: 0, sector: 0x0102_0304_0506_0708 };
    let b: [u8; 16] = unsafe { std::mem::transmute(h) };
    assert_eq!(b[..4], [1, 0, 0, 0]);
    assert_eq!(b[8..], [8, 7, 6, 5, 4, 3, 2, 1]);
}

#[test]
fn blk_reads_and_housekeeping() {
    let hd = |kind, sector| BlkHeader { kind, reserved: 0, sector };
    // Reads of whole sectors, anywhere, with or without a writable range.
    assert!(blk_allowed(&hd(BLK_T_IN, 0), 512, None));
    assert!(blk_allowed(&hd(BLK_T_IN, u64::MAX), 4096, None));
    assert!(!blk_allowed(&hd(BLK_T_IN, 0), 0, None));
    assert!(!blk_allowed(&hd(BLK_T_IN, 0), 100, None));
    // The serial number and a flush: exact sizes, sector 0.
    assert!(blk_allowed(&hd(BLK_T_GET_ID, 0), 20, None));
    assert!(!blk_allowed(&hd(BLK_T_GET_ID, 0), 512, None));
    assert!(!blk_allowed(&hd(BLK_T_GET_ID, 1), 20, None));
    assert!(blk_allowed(&hd(BLK_T_FLUSH, 0), 0, None));
    assert!(!blk_allowed(&hd(BLK_T_FLUSH, 0), 512, Some((0, 100))));
    // Anything else, even with a writable range: discard (11), write
    // zeroes (13), secure erase (14), get lifetime (10), unknown.
    for kind in [2, 3, 10, 11, 13, 14, 0x8000_0001] {
        assert!(!blk_allowed(&hd(kind, 10), 512, Some((0, 100))), "type {kind}");
    }
}

#[test]
fn blk_writes_only_inside_the_range() {
    let out = |sector| BlkHeader { kind: BLK_T_OUT, reserved: 0, sector };
    let w = Some((1000, 1007)); // 8 sectors: one 4 KiB block
    assert!(!blk_allowed(&out(1000), 512, None));
    assert!(blk_allowed(&out(1000), 512, w));
    assert!(blk_allowed(&out(1007), 512, w));
    assert!(blk_allowed(&out(1000), 4096, w));
    assert!(!blk_allowed(&out(1001), 4096, w)); // one sector past the end
    assert!(!blk_allowed(&out(999), 512, w)); // one before the start
    assert!(!blk_allowed(&out(1008), 512, w));
    assert!(!blk_allowed(&out(1000), 0, w));
    assert!(!blk_allowed(&out(1000), 513, w));
    assert!(!blk_allowed(&out(1000), 512, Some((1007, 1000)))); // an empty range
    // No wrap-around past u64::MAX.
    assert!(!blk_allowed(&out(u64::MAX), 1024, Some((0, u64::MAX))));
    assert!(blk_allowed(&out(u64::MAX), 512, Some((0, u64::MAX))));
}
