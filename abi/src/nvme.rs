//! NVMe, as kiln's driver uses it: register layout, command encoding,
//! completions, and the Identify data it reads. Plain arithmetic, so the
//! host tests check it.
//!
//! The driver writes only inside a kiln data partition, by construction:
//! these builders are the only way it makes commands, and `allowed` (which
//! the driver checks before every submission) lets through only Identify,
//! Set Features (number of queues), creating and deleting I/O queues, Read,
//! and Write with Force Unit Access to blocks wholly inside the one range
//! the driver gives it, the kiln partition it found (with none, no Write at
//! all). Nothing that flushes, trims, formats, sanitizes, updates firmware
//! or changes namespaces can leave the driver, and no write can land
//! outside that partition, whatever else goes wrong in it.

// Controller registers (BAR 0).
pub const REG_CAP: usize = 0x00;
pub const REG_VS: usize = 0x08;
pub const REG_CC: usize = 0x14;
pub const REG_CSTS: usize = 0x1C;
pub const REG_AQA: usize = 0x24;
pub const REG_ASQ: usize = 0x28;
pub const REG_ACQ: usize = 0x30;
pub const DOORBELLS: usize = 0x1000;

pub const CC_EN: u32 = 1;
/// 4 KiB pages (MPS 0), the NVM command set, round robin, no shutdown,
/// 64-byte submission and 16-byte completion entries.
pub const CC_CONFIG: u32 = 6 << 16 | 4 << 20;
pub const CSTS_RDY: u32 = 1;
/// Controller fatal status.
pub const CSTS_CFS: u32 = 2;

pub const SQ_ENTRY: usize = 64;
pub const CQ_ENTRY: usize = 16;

/// What CAP says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cap {
    /// Largest queue, in entries.
    pub max_entries: u32,
    /// Worst-case time to become ready or not ready, in milliseconds.
    pub timeout_ms: u64,
    /// Doorbell stride, in bytes.
    pub stride: usize,
    pub nvm: bool,
    /// Smallest and largest page size, in bytes.
    pub page_min: u64,
    pub page_max: u64,
}

impl Cap {
    pub fn decode(cap: u64) -> Cap {
        Cap {
            max_entries: (cap & 0xFFFF) as u32 + 1,
            timeout_ms: ((cap >> 24) & 0xFF) * 500,
            stride: 4 << ((cap >> 32) & 0xF),
            nvm: cap >> 37 & 1 != 0,
            page_min: 4096 << ((cap >> 48) & 0xF),
            page_max: 4096 << ((cap >> 52) & 0xF),
        }
    }
}

/// Offset of queue `qid`'s submission tail doorbell.
pub fn sq_doorbell(qid: u16, stride: usize) -> usize {
    DOORBELLS + 2 * qid as usize * stride
}

/// Offset of queue `qid`'s completion head doorbell.
pub fn cq_doorbell(qid: u16, stride: usize) -> usize {
    DOORBELLS + (2 * qid as usize + 1) * stride
}

/// The version register as (major, minor).
pub fn version(vs: u32) -> (u16, u8) {
    ((vs >> 16) as u16, (vs >> 8) as u8)
}

// Admin opcodes.
pub const ADMIN_DELETE_SQ: u8 = 0x00;
pub const ADMIN_CREATE_SQ: u8 = 0x01;
pub const ADMIN_DELETE_CQ: u8 = 0x04;
pub const ADMIN_CREATE_CQ: u8 = 0x05;
pub const ADMIN_IDENTIFY: u8 = 0x06;
pub const ADMIN_SET_FEATURES: u8 = 0x09;
// NVM opcodes.
pub const IO_WRITE: u8 = 0x01;
pub const IO_READ: u8 = 0x02;
/// Force Unit Access (a Write's CDW12 bit 30): the data is on the medium
/// when the command completes, not just in the drive's cache.
pub const IO_FUA: u32 = 1 << 30;

/// Set Features' feature: number of queues.
pub const FEAT_QUEUES: u32 = 0x07;
/// Identify's CNS values.
pub const CNS_NAMESPACE: u32 = 0x00;
pub const CNS_CONTROLLER: u32 = 0x01;
pub const CNS_ACTIVE_NS: u32 = 0x02;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Queue {
    Admin,
    Io,
}

/// A submission queue entry.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Command {
    pub opcode: u8,
    pub cid: u16,
    pub nsid: u32,
    pub prp1: u64,
    pub prp2: u64,
    pub cdw10: u32,
    pub cdw11: u32,
    pub cdw12: u32,
}

impl Command {
    /// Identify (`cns`) into the 4 KiB page at `buf`.
    pub fn identify(cns: u32, nsid: u32, buf: u64) -> Command {
        Command { opcode: ADMIN_IDENTIFY, nsid, prp1: buf, cdw10: cns, ..Default::default() }
    }

    /// Ask for `n` I/O submission and completion queues.
    pub fn set_queues(n: u16) -> Command {
        let n = n.max(1) as u32 - 1;
        Command { opcode: ADMIN_SET_FEATURES, cdw10: FEAT_QUEUES, cdw11: n << 16 | n, ..Default::default() }
    }

    /// I/O completion queue `qid` of `entries` at `buf` (contiguous),
    /// interrupting on vector `vector`.
    pub fn create_cq(qid: u16, entries: u16, buf: u64, vector: u16) -> Command {
        Command {
            opcode: ADMIN_CREATE_CQ,
            prp1: buf,
            cdw10: (entries as u32 - 1) << 16 | qid as u32,
            // Physically contiguous, interrupts enabled.
            cdw11: (vector as u32) << 16 | 0b11,
            ..Default::default()
        }
    }

    /// I/O submission queue `qid` of `entries` at `buf`, completing on `cqid`.
    pub fn create_sq(qid: u16, entries: u16, buf: u64, cqid: u16) -> Command {
        Command {
            opcode: ADMIN_CREATE_SQ,
            prp1: buf,
            cdw10: (entries as u32 - 1) << 16 | qid as u32,
            cdw11: (cqid as u32) << 16 | 1, // contiguous, medium priority
            ..Default::default()
        }
    }

    pub fn delete_sq(qid: u16) -> Command {
        Command { opcode: ADMIN_DELETE_SQ, cdw10: qid as u32, ..Default::default() }
    }

    pub fn delete_cq(qid: u16) -> Command {
        Command { opcode: ADMIN_DELETE_CQ, cdw10: qid as u32, ..Default::default() }
    }

    /// Read `blocks` (1 to 65536) logical blocks from `lba` of namespace
    /// `nsid` into `prp1` (and `prp2`, for a transfer that crosses a page).
    pub fn read(nsid: u32, lba: u64, blocks: u32, prp1: u64, prp2: u64) -> Command {
        Command {
            opcode: IO_READ,
            nsid,
            prp1,
            prp2,
            cdw10: lba as u32,
            cdw11: (lba >> 32) as u32,
            cdw12: blocks.clamp(1, 65536) - 1,
            ..Default::default()
        }
    }

    /// Write `blocks` logical blocks to `lba` of namespace `nsid` from
    /// `prp1` (and `prp2`), with Force Unit Access: when it completes, the
    /// data is on the medium.
    pub fn write(nsid: u32, lba: u64, blocks: u32, prp1: u64, prp2: u64) -> Command {
        Command { opcode: IO_WRITE, cdw12: (blocks.clamp(1, 65536) - 1) | IO_FUA, ..Command::read(nsid, lba, blocks, prp1, prp2) }
    }

    /// The 16 dwords the controller reads.
    pub fn dwords(&self) -> [u32; 16] {
        let mut d = [0u32; 16];
        d[0] = self.opcode as u32 | (self.cid as u32) << 16;
        d[1] = self.nsid;
        d[6] = self.prp1 as u32;
        d[7] = (self.prp1 >> 32) as u32;
        d[8] = self.prp2 as u32;
        d[9] = (self.prp2 >> 32) as u32;
        d[10] = self.cdw10;
        d[11] = self.cdw11;
        d[12] = self.cdw12;
        d
    }
}

/// The one place the driver may write: blocks `first` to `last` (a kiln
/// data partition) of namespace `nsid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Writable {
    pub nsid: u32,
    pub first: u64,
    pub last: u64,
}

/// May the driver send `c` on `queue`? Commands that change no data, and
/// Writes (with Force Unit Access, and no other option) that lie wholly
/// inside `writable`; with no `writable`, no Write at all. (The same opcode
/// means different things on the two queues: 0x01 is Create I/O SQ on the
/// admin queue and Write on an I/O queue.)
pub fn allowed(queue: Queue, c: &Command, writable: Option<Writable>) -> bool {
    match queue {
        Queue::Admin => match c.opcode {
            ADMIN_IDENTIFY => matches!(c.cdw10 & 0xFF, CNS_NAMESPACE | CNS_CONTROLLER | CNS_ACTIVE_NS),
            ADMIN_SET_FEATURES => c.cdw10 & 0xFF == FEAT_QUEUES && c.cdw10 >> 31 == 0, // not saved
            ADMIN_CREATE_SQ | ADMIN_CREATE_CQ | ADMIN_DELETE_SQ | ADMIN_DELETE_CQ => c.cdw10 & 0xFFFF != 0,
            _ => false,
        },
        Queue::Io => match c.opcode {
            IO_READ => true,
            IO_WRITE => {
                let Some(w) = writable else { return false };
                let lba = c.cdw10 as u64 | (c.cdw11 as u64) << 32;
                let blocks = (c.cdw12 & 0xFFFF) as u64 + 1;
                c.nsid == w.nsid
                    && c.cdw12 & !0xFFFF == IO_FUA // no other option bits
                    && w.first <= w.last
                    && lba >= w.first
                    && lba.checked_add(blocks - 1).is_some_and(|end| end <= w.last)
            }
            _ => false,
        },
    }
}

/// A completion queue entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Completion {
    pub result: u32,
    pub sq_head: u16,
    pub sqid: u16,
    pub cid: u16,
    pub phase: bool,
    /// Status code type and status code (0, 0: success).
    pub sct: u8,
    pub sc: u8,
}

impl Completion {
    pub fn decode(d: [u32; 4]) -> Completion {
        Completion {
            result: d[0],
            sq_head: d[2] as u16,
            sqid: (d[2] >> 16) as u16,
            cid: d[3] as u16,
            phase: d[3] >> 16 & 1 != 0,
            sc: (d[3] >> 17) as u8,
            sct: (d[3] >> 25 & 7) as u8,
        }
    }

    pub fn ok(&self) -> bool {
        self.sct == 0 && self.sc == 0
    }
}

/// An ASCII field of Identify data, without its padding.
pub fn text(b: &[u8]) -> &str {
    let end = b.iter().rposition(|&c| c != b' ' && c != 0).map_or(0, |i| i + 1);
    match core::str::from_utf8(&b[..end]) {
        Ok(s) if s.bytes().all(|c| (0x20..0x7F).contains(&c)) => s,
        _ => "?",
    }
}

fn u16_at(b: &[u8], o: usize) -> u16 {
    u16::from_le_bytes([b[o], b[o + 1]])
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u32_at(b, o) as u64 | (u32_at(b, o + 4) as u64) << 32
}

/// From Identify Controller. The serial number is left out on purpose: it
/// identifies the machine, and nothing here needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Controller {
    pub vendor: u16,
    pub model: [u8; 40],
    pub firmware: [u8; 8],
    /// Largest transfer, in units of the smallest page (0: no limit).
    pub mdts: u8,
    /// Namespaces.
    pub namespaces: u32,
}

impl Controller {
    pub fn parse(id: &[u8; 4096]) -> Controller {
        let mut model = [0; 40];
        model.copy_from_slice(&id[24..64]);
        let mut firmware = [0; 8];
        firmware.copy_from_slice(&id[64..72]);
        Controller { vendor: u16_at(id, 0), model, firmware, mdts: id[77], namespaces: u32_at(id, 516) }
    }
    pub fn model(&self) -> &str {
        text(&self.model)
    }
    pub fn firmware(&self) -> &str {
        text(&self.firmware)
    }
}

/// From Identify Namespace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Namespace {
    /// Size in logical blocks.
    pub blocks: u64,
    /// Bytes per logical block.
    pub block_size: u32,
    /// Metadata bytes per block (the driver supports only 0).
    pub metadata: u16,
}

impl Namespace {
    /// None for an inactive namespace (size 0) or a block size that isn't a
    /// power of two from 512 to 64 KiB.
    pub fn parse(id: &[u8; 4096]) -> Option<Namespace> {
        let blocks = u64_at(id, 0);
        let nlbaf = id[25] as usize; // formats, counted from 0
        let flbas = id[26];
        let fmt = (flbas & 0xF) as usize | ((flbas >> 5) & 3) as usize * 16;
        if blocks == 0 || fmt > nlbaf || fmt >= 64 {
            return None;
        }
        let lbaf = u32_at(id, 128 + 4 * fmt);
        let lbads = (lbaf >> 16) & 0xFF;
        if !(9..=16).contains(&lbads) {
            return None;
        }
        Some(Namespace { blocks, block_size: 1 << lbads, metadata: lbaf as u16 })
    }

    pub fn bytes(&self) -> u64 {
        self.blocks * self.block_size as u64
    }
}

/// The first active namespace in an Active Namespace ID list.
pub fn first_namespace(list: &[u8; 4096]) -> Option<u32> {
    let n = u32_at(list, 0);
    (n != 0).then_some(n)
}
