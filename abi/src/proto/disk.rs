//! Disk protocol, spoken by the disk drivers (NVMe, virtio block). The whole disk can be read;
//! only the kiln data partition (`gpt::KILN_DATA`) can be written, through
//! the PART labels, which address it in `fs::PIECE`-byte pieces like the
//! block protocol, or in whole blocks through a lent buffer, and can't
//! reach past its end; and the driver itself can
//! only send writes inside it (`nvme::allowed`, `virtio::blk_allowed`).

use super::*;

/// Line `args[0]` of its report (controller, namespace, partition table,
/// free space) in `data`; E_INVAL past the last line.
pub const LIST: u64 = 1;
/// Up to `args[1]` bytes (at most `MSG_DATA`) at byte `args[0]` of the
/// disk, in `data`. A read stops at the end of a logical block, so a
/// client reads whole blocks in pieces. The reply's `args[0]` is the
/// block size. E_INVAL past the end, E_IO if the controller failed it.
pub const READ: u64 = 2;
/// The driver faults on purpose: the kernel shuts the controller off and
/// releases it, and the restarted driver resets it and starts again.
pub const CRASH: u64 = 3;
/// The kiln partition as a block device: as `super::block::INFO` (`args[2]` has
/// `super::block::PERSISTENT`), and `args[3]` its partition number. `E_NOENT` if the
/// disk has none, `E_UNSUPPORTED` if there is no disk.
pub const PART_INFO: u64 = 4;
/// Piece `args[0]` of the kiln partition, in `data`.
pub const PART_READ: u64 = 5;
/// Write `data` (one whole piece) to piece `args[0]` of the kiln
/// partition; on the medium when the reply comes. Needs `R_WRITE`.
pub const PART_WRITE: u64 = 6;
/// Lend the driver a buffer for whole blocks: the memory object in
/// `handles[0]` (writable, at most `BUF_PAGES` pages), kept for this
/// client's badge until it lends another or the driver restarts. Replies
/// `args[0]` = its size in blocks.
pub const PART_BUF: u64 = 7;
/// Read `args[1]` blocks (`BLOCK` bytes each) of the kiln partition,
/// from block `args[0]`, into the buffer at block `args[2]`. E_INVAL if
/// either range runs past its end, E_BADHANDLE if this client has lent no
/// buffer (since the driver last started: lend it again and retry).
pub const PART_READ_BLOCKS: u64 = 8;
/// Write `args[1]` blocks from the buffer at block `args[2]` to the kiln
/// partition from block `args[0]`: on the medium when the reply comes.
/// Each block is written whole or not at all. Needs `R_WRITE`.
pub const PART_WRITE_BLOCKS: u64 = 9;
/// The unit of `PART_READ_BLOCKS` and `PART_WRITE_BLOCKS`.
pub const BLOCK: usize = 4096;
/// The largest buffer: 256 KiB.
pub const BUF_PAGES: u64 = 64;
pub const R_WRITE: u64 = 1 << 8;

/// Reads and writes are replayed after a restart (writing a piece twice is
/// writing it once; a block call the new driver has no buffer for fails
/// with E_BADHANDLE, and the client lends it again); CRASH and BUF are not.
pub const PROTOCOL: Protocol = Protocol {
    name: "disk",
    states: &["ready"],
    labels: &[
        ("LIST", LIST),
        ("READ", READ),
        ("CRASH", CRASH),
        ("PART_INFO", PART_INFO),
        ("PART_READ", PART_READ),
        ("PART_WRITE", PART_WRITE),
        ("PART_BUF", PART_BUF),
        ("PART_READ_BLOCKS", PART_READ_BLOCKS),
        ("PART_WRITE_BLOCKS", PART_WRITE_BLOCKS),
    ],
    rules: &[
        rule(0, LIST, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, READ, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, CRASH, OP_CALL, 0, 0),
        rule(0, PART_INFO, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, PART_READ, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, PART_WRITE, OP_CALL | OP_REPLAY, R_WRITE, 0),
        rule(0, PART_BUF, OP_CALL, 0, 0),
        rule(0, PART_READ_BLOCKS, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, PART_WRITE_BLOCKS, OP_CALL | OP_REPLAY, R_WRITE, 0),
    ],
};

/// PART_INFO's reply: the kiln partition as a block device, and its number.
#[derive(Clone, Copy, Debug)]
pub struct PartInfo {
    pub info: super::block::Info,
    pub partition: u64,
}

impl PartInfo {
    pub fn put(&self, m: &mut crate::Message) {
        self.info.put(m);
        m.args[3] = self.partition;
    }
    pub fn get(m: &crate::Message) -> PartInfo {
        PartInfo { info: super::block::Info::get(m), partition: m.args[3] }
    }
}
