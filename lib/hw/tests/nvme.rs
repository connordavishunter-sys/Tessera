//! hw::nvme (command encoding, the whitelist and its one writable range, completions,
//! Identify parsing) and storage::gpt (against a table made by sfdisk).

use storage::gpt::{self, Error, Header, Partition};
use hw::nvme::*;

#[test]
fn cap_and_doorbells() {
    // QEMU's: MQES 2047, CQR, TO 15 (7.5 s), DSTRD 0, NVM, MPSMIN 0, MPSMAX 4.
    let c = Cap::decode(0x0040_0020_0F01_07FF);
    assert_eq!(c.max_entries, 2048);
    assert_eq!(c.timeout_ms, 7500);
    assert_eq!(c.stride, 4);
    assert!(c.nvm);
    assert_eq!((c.page_min, c.page_max), (4096, 65536));
    assert_eq!(Cap::decode(2 << 32).stride, 16);
    assert_eq!((sq_doorbell(0, 4), cq_doorbell(0, 4)), (0x1000, 0x1004));
    assert_eq!((sq_doorbell(1, 16), cq_doorbell(1, 16)), (0x1020, 0x1030));
    assert_eq!(version(0x0001_0400), (1, 4));
}

#[test]
fn encoding() {
    let mut r = Command::read(1, 0x1_2345_6789, 8, 0x1000, 0x2000);
    r.cid = 7;
    let d = r.dwords();
    assert_eq!(d[0], 0x0007_0002);
    assert_eq!((d[1], d[6], d[8]), (1, 0x1000, 0x2000));
    assert_eq!((d[10], d[11], d[12]), (0x2345_6789, 1, 7));
    assert_eq!(Command::read(1, 0, 0, 0, 0).cdw12, 0);
    assert_eq!(Command::read(1, 0, 70000, 0, 0).cdw12, 65535);
    let q = Command::create_cq(1, 64, 0x5000, 1).dwords();
    assert_eq!((q[0] & 0xFF, q[10], q[11]), (5, 63 << 16 | 1, 1 << 16 | 3));
    let s = Command::create_sq(1, 64, 0x6000, 1).dwords();
    assert_eq!((s[0] & 0xFF, s[10], s[11]), (1, 63 << 16 | 1, 1 << 16 | 1));
    assert_eq!(Command::set_queues(1).cdw11, 0);
    assert_eq!(Command::identify(CNS_CONTROLLER, 0, 0x9000).dwords()[10], 1);
}

#[test]
fn only_reads_are_allowed() {
    use Queue::*;
    for c in [
        Command::identify(CNS_CONTROLLER, 0, 0),
        Command::identify(CNS_NAMESPACE, 1, 0),
        Command::identify(CNS_ACTIVE_NS, 0, 0),
        Command::set_queues(1),
        Command::create_cq(1, 64, 0, 1),
        Command::create_sq(1, 64, 0, 1),
        Command::delete_sq(1),
        Command::delete_cq(1),
    ] {
        assert!(allowed(Admin, &c, None), "{c:?}");
        assert!(!allowed(Io, &c, None) || c.opcode == IO_READ, "{c:?}");
    }
    assert!(allowed(Io, &Command::read(1, 0, 1, 0, 0), None));
    assert!(!allowed(Admin, &Command::read(1, 0, 1, 0, 0), None), "0x02 on admin is Get Log Page");
    // Every I/O opcode but Read: write (1), flush (0), write zeroes (8),
    // dataset management (9), and the rest.
    for op in 0..=255u8 {
        let c = Command { opcode: op, ..Default::default() };
        assert_eq!(allowed(Io, &c, None), op == IO_READ, "I/O opcode {op:#x}");
    }
    // Admin: format (0x80), sanitize (0x84), firmware (0x10, 0x11), namespace
    // management (0x0D, 0x15), security send (0x81), and anything unknown.
    for op in 0..=255u8 {
        let c = Command { opcode: op, cdw10: 1, ..Default::default() };
        let ok = matches!(op, 0x00 | 0x01 | 0x04 | 0x05 | 0x06);
        assert_eq!(allowed(Admin, &c, None), ok, "admin opcode {op:#x}");
    }
    // Set Features: only the number of queues, never saved.
    let mut f = Command::set_queues(1);
    f.cdw10 |= 1 << 31;
    assert!(!allowed(Admin, &f, None), "saved");
    f.cdw10 = 0x06; // volatile write cache
    assert!(!allowed(Admin, &f, None));
    // Not the admin queue itself, nor other Identify data.
    assert!(!allowed(Admin, &Command::delete_sq(0), None));
    assert!(!allowed(Admin, &Command::create_cq(0, 2, 0, 0), None));
    assert!(!allowed(Admin, &Command::identify(0x10, 0, 0), None));
}

/// The test disk's kiln partition (blocks 94208-110591 of namespace 1).
const KILN: Writable = Writable { nsid: 1, first: 94208, last: 110591 };

#[test]
fn writes_only_inside_the_kiln_partition() {
    use Queue::*;
    let w = Some(KILN);
    // The builder: opcode, LBA split across CDW10/11, count - 1 with FUA.
    let c = Command::write(1, 0x1_0000_0002, 3, 0x9000, 0);
    assert_eq!((c.opcode, c.cdw10, c.cdw11, c.cdw12), (IO_WRITE, 2, 1, 2 | IO_FUA));
    // Inside: the first block, the last, a run ending on the last.
    for (lba, n) in [(94208, 1), (110591, 1), (110589, 3), (100000, 8)] {
        assert!(allowed(Io, &Command::write(1, lba, n, 0, 0), w), "{lba}+{n}");
    }
    // Outside: just before, just after, straddling either edge, the GPT,
    // TESSERA (p3, right before), the free space after, the backup header.
    for (lba, n) in [(94207, 1), (110592, 1), (94207, 2), (110591, 2), (0, 1), (1, 1), (86016, 1), (120000, 1), (131071, 1)] {
        assert!(!allowed(Io, &Command::write(1, lba, n, 0, 0), w), "{lba}+{n}");
    }
    // No writable range: no write at all, inside or not.
    assert!(!allowed(Io, &Command::write(1, 94208, 1, 0, 0), None));
    // Another namespace.
    assert!(!allowed(Io, &Command::write(2, 94208, 1, 0, 0), w));
    // A count that wraps the LBA past the end of the address space.
    let mut c = Command::write(1, u64::MAX, 2, 0, 0);
    assert!(!allowed(Io, &c, Some(Writable { nsid: 1, first: 0, last: u64::MAX })));
    // Without FUA, or with any other option bit (limited retry, PRINFO,
    // directives): refused.
    c = Command::write(1, 94208, 1, 0, 0);
    c.cdw12 &= !IO_FUA;
    assert!(!allowed(Io, &c, w));
    for bit in 16..32 {
        if 1 << bit == IO_FUA {
            continue;
        }
        let mut c = Command::write(1, 94208, 1, 0, 0);
        c.cdw12 |= 1 << bit;
        assert!(!allowed(Io, &c, w), "CDW12 bit {bit}");
    }
    // An empty or inverted range allows nothing.
    assert!(!allowed(Io, &Command::write(1, 5, 1, 0, 0), Some(Writable { nsid: 1, first: 6, last: 5 })));
    // The range opens no other opcode: every I/O opcode but Read and Write
    // (flush, write zeroes, dataset management...) is still refused.
    for op in 0..=255u8 {
        let c = Command { opcode: op, nsid: 1, cdw10: 94208, cdw12: IO_FUA, ..Default::default() };
        assert_eq!(allowed(Io, &c, w), op == IO_READ || op == IO_WRITE, "I/O opcode {op:#x}");
    }
    // Nor anything on the admin queue (0x01 there is Create I/O SQ, which
    // stays allowed for its own reasons, not because of the range).
    for op in 0..=255u8 {
        let c = Command { opcode: op, cdw10: 1, ..Default::default() };
        assert_eq!(allowed(Admin, &c, w), allowed(Admin, &c, None), "admin opcode {op:#x}");
    }
}

#[test]
fn completions() {
    let c = Completion::decode([5, 0, 3 | 1 << 16, 9 | 1 << 16]);
    assert_eq!((c.result, c.sq_head, c.sqid, c.cid, c.phase), (5, 3, 1, 9, true));
    assert!(c.ok());
    // LBA out of range: SCT 0, SC 0x80; phase 0.
    let e = Completion::decode([0, 0, 0, 0x80 << 17]);
    assert_eq!((e.sct, e.sc, e.phase), (0, 0x80, false));
    assert!(!e.ok());
    let e = Completion::decode([0, 0, 0, 2 << 25 | 0x81 << 17]);
    assert_eq!((e.sct, e.sc), (2, 0x81));
}

#[test]
fn identify() {
    let mut id = [0u8; 4096];
    id[0..2].copy_from_slice(&0x144Du16.to_le_bytes());
    id[4..24].copy_from_slice(b"SERIAL-NOT-KEPT     ");
    id[24..64].copy_from_slice(b"SAMSUNG MZVL21T0HCLR-00BH1              ");
    id[64..72].copy_from_slice(b"GXA7801Q");
    id[77] = 9;
    id[516..520].copy_from_slice(&1u32.to_le_bytes());
    let c = Controller::parse(&id);
    assert_eq!((c.vendor, c.model(), c.firmware(), c.mdts, c.namespaces), (0x144D, "SAMSUNG MZVL21T0HCLR-00BH1", "GXA7801Q", 9, 1));
    assert!(!format!("{c:?}").contains("SERIAL"));
    id[24] = 0xFF;
    assert_eq!(Controller::parse(&id).model(), "?");

    let mut ns = [0u8; 4096];
    ns[0..8].copy_from_slice(&2000409264u64.to_le_bytes());
    ns[25] = 1; // two formats
    ns[26] = 1; // using the second
    ns[128..132].copy_from_slice(&(9u32 << 16).to_le_bytes());
    ns[132..136].copy_from_slice(&(12u32 << 16).to_le_bytes());
    let n = Namespace::parse(&ns).unwrap();
    assert_eq!((n.blocks, n.block_size, n.metadata), (2000409264, 4096, 0));
    assert_eq!(n.bytes(), 2000409264 * 4096);
    ns[26] = 0;
    assert_eq!(Namespace::parse(&ns).unwrap().block_size, 512);
    ns[26] = 2; // beyond the formats it has
    assert_eq!(Namespace::parse(&ns), None);
    ns[26] = 0;
    ns[0..8].fill(0);
    assert_eq!(Namespace::parse(&ns), None, "inactive");

    let mut list = [0u8; 4096];
    assert_eq!(first_namespace(&list), None);
    list[0] = 3;
    assert_eq!(first_namespace(&list), Some(3));
}

const DISK: &[u8] = include_bytes!("gpt/sfdisk-disk.bin");
const BLOCKS: u64 = 64 * 2048;

fn table() -> (Header, Vec<Partition>) {
    let h = Header::parse(&DISK[512..1024], BLOCKS).unwrap();
    let at = h.entries_lba as usize * 512;
    let e = &DISK[at..at + h.entries_bytes()];
    h.check_entries(e).unwrap();
    let parts = (0..h.entries).filter_map(|i| Partition::parse(&h, e, i)).collect();
    (h, parts)
}

#[test]
fn gpt_from_sfdisk() {
    let (h, parts) = table();
    assert_eq!((h.my_lba, h.first_usable, h.last_usable, h.entries_lba, h.entries, h.entry_size), (1, 2048, 131038, 2, 128, 128));
    let mut g = [0u8; 36];
    gpt::guid_text(&h.disk_guid, &mut g);
    assert_eq!(std::str::from_utf8(&g).unwrap(), "01234567-89ab-cdef-0123-456789abcdef");
    let got: Vec<_> = parts.iter().map(|p| (p.number, gpt::kind_name(&p.kind), p.name(), p.first, p.last)).collect();
    assert_eq!(
        got,
        [
            (1, "EFI system", "EFI system", 2048, 18431),
            (2, "Linux filesystem", "root", 18432, 83967),
            (3, "EFI system", "TESSERA", 86016, 94207),
        ]
    );
    gpt::guid_text(&parts[2].guid, &mut g);
    assert_eq!(std::str::from_utf8(&g).unwrap(), "bbbbbbbb-cccc-dddd-eeee-ffffffffffff");
    assert_eq!(parts[2].blocks(), 8192);
    // What `sfdisk -F` says: 83968-86015 and 94208-131038.
    let mut free = vec![];
    gpt::free_space(&h, &parts, 1, |a, b| free.push((a, b)));
    assert_eq!(free, [(83968, 86015), (94208, 131038)]);
    let mut big = vec![];
    gpt::free_space(&h, &parts, 4096, |a, b| big.push((a, b)));
    assert_eq!(big, [(94208, 131038)]);
    // Order doesn't matter; a full disk has no gaps; an empty one is all gap.
    let mut rev = parts.clone();
    rev.reverse();
    let mut again = vec![];
    gpt::free_space(&h, &rev, 1, |a, b| again.push((a, b)));
    assert_eq!(again, free);
    let mut none = vec![];
    gpt::free_space(&h, &[], 1, |a, b| none.push((a, b)));
    assert_eq!(none, [(2048, 131038)]);
}

#[test]
fn gpt_rejects_damage() {
    let mut s = DISK[512..1024].to_vec();
    assert_eq!(Header::parse(&DISK[0..512], BLOCKS), Err(Error::NoSignature));
    s[60] ^= 1;
    assert_eq!(Header::parse(&s, BLOCKS), Err(Error::HeaderCrc));
    // A table claiming more disk than there is.
    assert_eq!(Header::parse(&DISK[512..1024], 100_000), Err(Error::Header));
    let (h, _) = table();
    let at = h.entries_lba as usize * 512;
    let mut e = DISK[at..at + h.entries_bytes()].to_vec();
    e[200] ^= 1;
    assert_eq!(h.check_entries(&e), Err(Error::EntriesCrc));
}

#[test]
fn kiln_data_type() {
    // The GUID as sfdisk and the test disk write it: the mixed-endian
    // encoding must round-trip, or the driver would never find (or worse,
    // mistake) the partition.
    let mut g = [0u8; 36];
    gpt::guid_text(&gpt::KILN_DATA, &mut g);
    assert_eq!(std::str::from_utf8(&g).unwrap(), "c4105330-e0f2-495c-b98b-c2eb6660a105");
    assert_eq!(gpt::kind_name(&gpt::KILN_DATA), "kiln data");
    assert_ne!(gpt::KILN_DATA, gpt::EFI_SYSTEM);
    assert_ne!(gpt::KILN_DATA, gpt::LINUX_FS);
}
