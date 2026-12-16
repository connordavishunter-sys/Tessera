//! The kiln file system: a log-structured volume on a block device, with
//! file data on the device and only metadata in memory.
//!
//! The device is an array of 4 KiB blocks (`BLOCK`), read one at a time
//! and written in runs through the `Disk` trait (the fs server implements
//! it with the block or disk protocol's block calls, the host tests with a
//! vector). A crash can stop a run of writes anywhere.
//!
//! Layout:
//!
//! ```text
//! block 0, 1   checkpoints: the valid one with the highest number wins;
//!              they take turns, so writing one never touches the other
//! block 2...   segments of SEG_BLOCKS blocks, which the log runs through
//! ```
//!
//! The log is a chain of *chunks*. A chunk is a header block and up to
//! `MAX_PAYLOAD` payload blocks after it, in one segment: file data and
//! the indirect blocks that point to it. The header holds the chunk's
//! sequence number, where the next chunk's header goes, up to 16 inodes
//! (the nodes' new versions: name, parent, size, block pointers), the
//! truncations and deletions it makes, and a CRC-32 of each payload block
//! and of itself. Every change to the volume is one chunk (a large write
//! is several), written before the change is made in memory, so whatever a
//! client was told has happened survives a crash.
//!
//! Blocks are never overwritten in place: a new version of a file block
//! goes at the head of the log, with new versions of the indirect blocks
//! on its path and of the inode, and the old ones are dead. Each segment
//! has a count of its live blocks.
//!
//! A *checkpoint* writes the whole node table and the segment counts as
//! payload blocks in the log, then the checkpoint block naming them and
//! the head of the log after them. Mounting reads the newer checkpoint and
//! rolls the log forward from its head: it applies each chunk with the
//! next sequence number whose checksums hold, and stops at the first that
//! isn't there (the end), whose payload's checksum fails (a write a crash
//! cut short: the "torn tail", which the next chunk simply overwrites), or
//! that doesn't apply (corruption). After either, the log goes on in a
//! fresh segment, so what is left of that chunk is never read again.
//!
//! A segment is reused only if it held no live block at the last
//! checkpoint, so whatever a roll-forward from that checkpoint reads is
//! still there. When few segments are free, a checkpoint frees those whose
//! blocks have all died since the last one, and the *cleaner* copies the
//! live blocks out of the emptiest segment to the head of the log; the
//! checkpoint after it frees the segment.
//!
//! Every node has an inode number that is never reused (the checkpoint
//! carries the next one), so a stale number names nothing rather than
//! someone else's file. The fs server hands these out as handle badges.
//! The node table is kept in number order. A directory holds no data: its
//! entries are the nodes that name it as their parent, so a rename is a
//! new version of the node's inode, with its new parent and name, in one
//! chunk with the deletion of a file it replaces and the new versions of
//! the directories it leaves and enters (their times). There are no hard
//! links.
//!
//! Each node has the time it last changed (`mtime`, ns since 1970, from
//! `set_time`; 0 on volumes from before there were times): a file's
//! when it was written or truncated, a directory's when an entry was
//! made, removed or renamed in or out of it.
//!
//! The volume's memory (`Volume`, about 1 MiB, all zeroes when empty, so a
//! server can use fresh pages from `mem_alloc` as one) holds the node
//! table, the segment counts and a cache of `CACHE_BLOCKS` blocks (32 by
//! default; `FS_CACHE_BLOCKS` in kiln.kconfig).

use abi::{E_EXIST, E_FULL, E_INVAL, E_IO, E_NOENT, E_NOTEMPTY};
/// What the fs protocol carries, from `abi::fs`.
pub use abi::fs::{KIND_DIR, KIND_FILE, PIECE, ROOT, Stat};

/// The unit of device I/O.
pub const BLOCK: usize = 4096;
pub type Block = [u8; BLOCK];
pub const SEG_BLOCKS: u64 = 32;
/// The checkpoint slots come first.
pub const SEG_START: u64 = 2;
/// The most of a device a volume uses: 4 GiB.
pub const MAX_SEGS: usize = 32768;
/// The smallest device: 8 segments (1 MiB).
pub const MIN_SEGS: u64 = 8;
/// Nodes, the root included.
pub const MAX_NODES: usize = 4096;
/// Longest name, in bytes.
pub const NAME_MAX: usize = 48;
/// Block pointers in an inode, before the indirect ones.
pub const DIRECT: u64 = 16;
/// Pointers in an indirect block.
pub const PER_IND: u64 = (BLOCK / 4) as u64;
/// Blocks per file: direct, single indirect, double indirect (about 4 GiB).
pub const FILE_BLOCKS: u64 = DIRECT + PER_IND + PER_IND * PER_IND;
pub const FILE_MAX: u64 = FILE_BLOCKS * BLOCK as u64;
/// Payload blocks in a chunk.
pub const MAX_PAYLOAD: usize = 15;
/// The largest chunk, header included: one block call.
pub const CHUNK_MAX: u64 = 1 + MAX_PAYLOAD as u64;
/// Inodes, and truncations and deletions, in a chunk header.
pub const CHUNK_INODES: usize = 16;
pub const CHUNK_OPS: usize = 16;
/// An inode's size on the device.
pub const INODE: usize = 160;
/// Blocks the volume caches (`FS_CACHE_BLOCKS` in kiln.kconfig).
pub const CACHE_BLOCKS: usize = abi::config::FS_CACHE_BLOCKS as usize;
/// Inodes per checkpoint block.
const CP_NODES: usize = BLOCK / INODE;
/// Payload blocks a checkpoint may have.
pub const CP_MAX: usize = (BLOCK - 64) / 8;

pub const LOG_MAGIC: [u8; 8] = *b"KILNLOG2";
pub const CP_MAGIC: [u8; 8] = *b"KILNCP02";

/// Payload kinds: file data (`index` the file block), the single indirect
/// block, the double indirect block, one of its children (`index` which),
/// and a checkpoint's (`index` its place in the checkpoint).
pub const P_DATA: u8 = 1;
pub const P_IND: u8 = 2;
pub const P_DIND: u8 = 3;
pub const P_DCHILD: u8 = 4;
pub const P_CP: u8 = 5;
/// Header ops: cut file `ino` to `arg` bytes; remove node `ino`.
pub const OP_TRUNC: u8 = 1;
pub const OP_DELETE: u8 = 2;
/// A chunk of nothing that only says where the next one is: the writer
/// went on in another segment.
pub const C_JUMP: u8 = 1;

/// A block device as the volume sees it.
pub trait Disk {
    /// Size in blocks.
    fn blocks(&mut self) -> u64;
    fn read(&mut self, block: u64, out: &mut Block) -> Result<(), u64>;
    /// Write `data.len()` blocks from `first` on.
    fn write(&mut self, first: u64, data: &[Block]) -> Result<(), u64>;
}

const fn crc_table() -> [u32; 256] {
    let mut t = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
            k += 1;
        }
        t[i] = c;
        i += 1;
    }
    t
}

static CRC_TABLE: [u32; 256] = crc_table();

/// CRC-32 (IEEE, as zlib).
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c = CRC_TABLE[((c ^ b as u32) & 0xFF) as usize] ^ (c >> 8);
    }
    !c
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u32_at(b, o) as u64 | (u32_at(b, o + 4) as u64) << 32
}

fn put32(b: &mut [u8], o: usize, v: u32) {
    b[o..o + 4].copy_from_slice(&v.to_le_bytes());
}

fn put64(b: &mut [u8], o: usize, v: u64) {
    b[o..o + 8].copy_from_slice(&v.to_le_bytes());
}

/// Is `name` a name a node may have? 1 to `NAME_MAX` printable ASCII bytes,
/// no `/`, and not `.` or `..`: a directory handle reaches only what is
/// below it.
pub fn valid_name(name: &[u8]) -> bool {
    !name.is_empty()
        && name.len() <= NAME_MAX
        && name != b"."
        && name != b".."
        && name.iter().all(|&c| (0x20..0x7F).contains(&c) && c != b'/')
}

/// A node: in memory, and (without `at`) as an inode on the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Node {
    /// 0: an unused slot.
    pub ino: u32,
    pub parent: u32,
    pub kind: u8,
    pub name_len: u8,
    pub name: [u8; NAME_MAX],
    pub size: u64,
    /// Block addresses (0: a hole, which reads as zeroes).
    pub direct: [u32; DIRECT as usize],
    pub ind: u32,
    pub dind: u32,
    /// When it last changed: ns since 1970 (0: not known).
    pub mtime: u64,
    /// Where its latest version is, if it was written since the last
    /// checkpoint: header block << 4 | slot. 0: in the checkpoint.
    pub at: u64,
}

impl Node {
    pub const EMPTY: Node = Node {
        ino: 0,
        parent: 0,
        kind: 0,
        name_len: 0,
        name: [0; NAME_MAX],
        size: 0,
        direct: [0; DIRECT as usize],
        ind: 0,
        dind: 0,
        mtime: 0,
        at: 0,
    };

    pub fn name(&self) -> &[u8] {
        &self.name[..self.name_len as usize]
    }

    /// ino, parent, kind, name length, size, direct pointers, indirect,
    /// double indirect, name, mtime.
    pub fn encode(&self, b: &mut [u8]) {
        b[..INODE].fill(0);
        put32(b, 0, self.ino);
        put32(b, 4, self.parent);
        b[8] = self.kind;
        b[9] = self.name_len;
        put64(b, 16, self.size);
        for (i, &p) in self.direct.iter().enumerate() {
            put32(b, 24 + 4 * i, p);
        }
        put32(b, 88, self.ind);
        put32(b, 92, self.dind);
        b[96..96 + NAME_MAX].copy_from_slice(&self.name);
        put64(b, 144, self.mtime);
    }

    pub fn decode(b: &[u8]) -> Node {
        let mut n = Node {
            ino: u32_at(b, 0),
            parent: u32_at(b, 4),
            kind: b[8],
            name_len: b[9].min(NAME_MAX as u8),
            size: u64_at(b, 16),
            ind: u32_at(b, 88),
            dind: u32_at(b, 92),
            mtime: u64_at(b, 144),
            ..Node::EMPTY
        };
        for i in 0..DIRECT as usize {
            n.direct[i] = u32_at(b, 24 + 4 * i);
        }
        n.name.copy_from_slice(&b[96..96 + NAME_MAX]);
        n
    }

    /// Every block pointer it holds directly.
    fn pointers(&self) -> impl Iterator<Item = u32> + '_ {
        self.direct.iter().copied().chain([self.ind, self.dind])
    }
}

/// Why the last mount's roll-forward stopped.
pub const STOP_END: u8 = 0;
/// A chunk whose payload's checksum failed: a write cut short.
pub const STOP_TORN: u8 = 1;
/// A chunk with good checksums that didn't apply.
pub const STOP_BAD: u8 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Info {
    /// The device as the volume uses it.
    pub blocks: u64,
    pub segs: u64,
    pub free_segs: u64,
    /// Live blocks (inode versions since the checkpoint count one each).
    pub live: u64,
    /// The head of the log (block) and the sequence number due there.
    pub head: u64,
    pub seq: u64,
    pub checkpoint: u64,
    /// Chunks written since the checkpoint: what a mount rolls forward.
    pub since_checkpoint: u64,
    pub nodes: u64,
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    pub next_ino: u32,
    /// Since mount: chunks written, checkpoints, segments cleaned and the
    /// live blocks the cleaner moved.
    pub chunks: u64,
    pub checkpoints: u64,
    pub cleaned: u64,
    pub moved: u64,
    /// The mount: whether it made a new volume, how many chunks it rolled
    /// forward and why it stopped.
    pub formatted: bool,
    pub replayed: u64,
    pub stop: u8,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Pay {
    kind: u8,
    ino: u32,
    index: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Op {
    kind: u8,
    ino: u32,
    arg: u64,
}

// The header: magic, CRC-32 of the rest, kind, payload count, inode count,
// op count, sequence number, next header; then the payloads (kind, ino,
// index, CRC-32), the ops (kind, ino, arg) and the inodes.
const H_PAY: usize = 32;
const PAY_SIZE: usize = 24;
const H_OPS: usize = H_PAY + PAY_SIZE * MAX_PAYLOAD;
const OP_SIZE: usize = 16;
const H_INODES: usize = 656;
const _: () = assert!(H_OPS + OP_SIZE * CHUNK_OPS <= H_INODES && H_INODES + INODE * CHUNK_INODES <= BLOCK);

/// A chunk being written or rolled forward: `blocks[0]` is its header,
/// `blocks[1..]` the payload.
struct Chunk {
    kind: u8,
    seq: u64,
    next: u64,
    npay: usize,
    pay: [Pay; MAX_PAYLOAD],
    crc: [u32; MAX_PAYLOAD],
    nops: usize,
    ops: [Op; CHUNK_OPS],
    ninodes: usize,
    inodes: [Node; CHUNK_INODES],
    blocks: [Block; 1 + MAX_PAYLOAD],
}

impl Chunk {
    fn clear(&mut self) {
        self.kind = 0;
        self.npay = 0;
        self.nops = 0;
        self.ninodes = 0;
    }

    fn add_pay(&mut self, kind: u8, ino: u32, index: u64) -> usize {
        self.pay[self.npay] = Pay { kind, ino, index };
        self.npay += 1;
        self.npay - 1
    }

    /// The payload block `k`.
    fn data(&mut self, k: usize) -> &mut Block {
        &mut self.blocks[1 + k]
    }

    /// Fill in the header block.
    fn encode(&mut self) {
        for k in 0..self.npay {
            self.crc[k] = crc32(&self.blocks[1 + k]);
        }
        let h = &mut self.blocks[0];
        h.fill(0);
        h[0..8].copy_from_slice(&LOG_MAGIC);
        h[12] = self.kind;
        h[13] = self.npay as u8;
        h[14] = self.ninodes as u8;
        h[15] = self.nops as u8;
        put64(h, 16, self.seq);
        put64(h, 24, self.next);
        for k in 0..self.npay {
            let o = H_PAY + PAY_SIZE * k;
            h[o] = self.pay[k].kind;
            put32(h, o + 4, self.pay[k].ino);
            put64(h, o + 8, self.pay[k].index);
            put32(h, o + 16, self.crc[k]);
        }
        for k in 0..self.nops {
            let o = H_OPS + OP_SIZE * k;
            h[o] = self.ops[k].kind;
            put32(h, o + 4, self.ops[k].ino);
            put64(h, o + 8, self.ops[k].arg);
        }
        for k in 0..self.ninodes {
            self.inodes[k].encode(&mut h[H_INODES + INODE * k..]);
        }
        let crc = crc32(&h[12..]);
        put32(h, 8, crc);
    }

    /// Read the header in `blocks[0]`: whether it is one.
    fn decode(&mut self) -> bool {
        let h = &self.blocks[0];
        if h[0..8] != LOG_MAGIC || u32_at(h, 8) != crc32(&h[12..]) {
            return false;
        }
        let (npay, ninodes, nops) = (h[13] as usize, h[14] as usize, h[15] as usize);
        if npay > MAX_PAYLOAD || ninodes > CHUNK_INODES || nops > CHUNK_OPS || h[12] > C_JUMP {
            return false;
        }
        self.kind = h[12];
        self.npay = npay;
        self.ninodes = ninodes;
        self.nops = nops;
        self.seq = u64_at(h, 16);
        self.next = u64_at(h, 24);
        for k in 0..npay {
            let o = H_PAY + PAY_SIZE * k;
            self.pay[k] = Pay { kind: h[o], ino: u32_at(h, o + 4), index: u64_at(h, o + 8) };
            self.crc[k] = u32_at(h, o + 16);
        }
        for k in 0..nops {
            let o = H_OPS + OP_SIZE * k;
            self.ops[k] = Op { kind: h[o], ino: u32_at(h, o + 4), arg: u64_at(h, o + 8) };
        }
        for k in 0..ninodes {
            self.inodes[k] = Node::decode(&h[H_INODES + INODE * k..]);
        }
        true
    }
}

/// A checkpoint block: its number, the head of the log and the sequence
/// number due there, the device size, the next inode number, how many
/// nodes and segments, and its payload blocks (address, CRC-32).
#[derive(Clone, Copy)]
struct Checkpoint {
    seq: u64,
    head: u64,
    head_seq: u64,
    blocks: u64,
    next_ino: u32,
    nodes: u32,
    segs: u32,
    ncp: usize,
}

impl Checkpoint {
    fn encode(&self, list: &[(u32, u32)], b: &mut Block) {
        b.fill(0);
        b[0..8].copy_from_slice(&CP_MAGIC);
        put64(b, 16, self.seq);
        put64(b, 24, self.head);
        put64(b, 32, self.head_seq);
        put64(b, 40, self.blocks);
        put32(b, 48, self.next_ino);
        put32(b, 52, self.nodes);
        put32(b, 56, self.segs);
        put32(b, 60, self.ncp as u32);
        for (i, &(a, c)) in list[..self.ncp].iter().enumerate() {
            put32(b, 64 + 8 * i, a);
            put32(b, 68 + 8 * i, c);
        }
        let crc = crc32(&b[12..]);
        put32(b, 8, crc);
    }

    fn decode(b: &Block, list: &mut [(u32, u32); CP_MAX]) -> Option<Checkpoint> {
        if b[0..8] != CP_MAGIC || u32_at(b, 8) != crc32(&b[12..]) {
            return None;
        }
        let cp = Checkpoint {
            seq: u64_at(b, 16),
            head: u64_at(b, 24),
            head_seq: u64_at(b, 32),
            blocks: u64_at(b, 40),
            next_ino: u32_at(b, 48),
            nodes: u32_at(b, 52),
            segs: u32_at(b, 56),
            ncp: u32_at(b, 60) as usize,
        };
        if cp.ncp > CP_MAX || cp.nodes == 0 || cp.nodes as usize > MAX_NODES || cp.seq == 0 || cp.next_ino <= ROOT {
            return None;
        }
        for (i, e) in list[..cp.ncp].iter_mut().enumerate() {
            *e = (u32_at(b, 64 + 8 * i), u32_at(b, 68 + 8 * i));
        }
        Some(cp)
    }
}

/// Where a file block's pointer lives.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Region {
    Direct,
    Ind,
    /// Child `j` of the double indirect block.
    Child(u64),
}

fn region(fbi: u64) -> Region {
    if fbi < DIRECT {
        Region::Direct
    } else if fbi < DIRECT + PER_IND {
        Region::Ind
    } else {
        Region::Child((fbi - DIRECT - PER_IND) / PER_IND)
    }
}

/// Payload blocks besides the data that a write in `r` takes.
fn path_len(r: Region) -> usize {
    match r {
        Region::Direct => 0,
        Region::Ind => 1,
        Region::Child(_) => 2,
    }
}

const DBASE: u64 = DIRECT + PER_IND;

pub struct Volume {
    nodes: [Node; MAX_NODES],
    /// Slots in use, in inode number order; slot 0 is the root.
    count: usize,
    /// Live blocks in each segment.
    usage: [u16; MAX_SEGS],
    scratch: [u16; MAX_SEGS],
    /// Segments the writer may take: empty at the last checkpoint.
    free: [u64; MAX_SEGS / 64],
    nfree: u64,
    cache_addr: [u64; CACHE_BLOCKS],
    cache: [Block; CACHE_BLOCKS],
    cache_next: usize,
    chunk: Chunk,
    /// A spare block: checkpoint and jump headers, reads.
    spare: Block,
    blocks: u64,
    segs: u64,
    head: u64,
    head_seq: u64,
    cp_seq: u64,
    /// The sequence number the checkpoint's head was due.
    cp_head_seq: u64,
    cp: [(u32, u32); CP_MAX],
    ncp: usize,
    next_ino: u32,
    /// Whether anything was written since the last checkpoint (which may
    /// free segments: blocks that died, inode versions it takes in).
    dirty: bool,
    /// The cleaner or a checkpoint is writing: it may take the last free
    /// segments.
    reserved: bool,
    chunks: u64,
    checkpoints: u64,
    cleaned: u64,
    moved: u64,
    formatted: bool,
    replayed: u64,
    stop: u8,
    /// The time now, for the nodes' `mtime` (`set_time`).
    now: u64,
}

impl Volume {
    // --- Segments and the cache --------------------------------------------

    fn seg(&self, addr: u64) -> usize {
        ((addr - SEG_START) / SEG_BLOCKS) as usize
    }

    fn seg_start(s: usize) -> u64 {
        SEG_START + s as u64 * SEG_BLOCKS
    }

    fn seg_end(&self, addr: u64) -> u64 {
        Self::seg_start(self.seg(addr)) + SEG_BLOCKS
    }

    fn is_block(&self, addr: u64) -> bool {
        (SEG_START..self.blocks).contains(&addr)
    }

    fn live(&mut self, addr: u64) {
        if self.is_block(addr) {
            let s = self.seg(addr);
            self.usage[s] = self.usage[s].saturating_add(1);
        }
    }

    fn dead(&mut self, addr: u64) {
        if addr != 0 && self.is_block(addr) {
            let s = self.seg(addr);
            debug_assert!(self.usage[s] > 0, "segment {s} has no live block left at {addr}");
            self.usage[s] = self.usage[s].saturating_sub(1);
        }
    }

    fn is_free(&self, s: usize) -> bool {
        self.free[s / 64] & 1 << (s % 64) != 0
    }

    fn take(&mut self, s: usize) {
        if self.is_free(s) {
            self.free[s / 64] &= !(1 << (s % 64));
            self.nfree -= 1;
        }
        // Whatever the cache holds from its last use is stale now.
        for i in 0..CACHE_BLOCKS {
            if self.cache_addr[i] != 0 && self.seg(self.cache_addr[i]) == s {
                self.cache_addr[i] = 0;
            }
        }
    }

    /// A free segment for the writer.
    fn take_free(&mut self) -> Result<usize, u64> {
        let from = self.seg(self.head);
        for k in 1..=self.segs as usize {
            let s = (from + k) % self.segs as usize;
            if self.is_free(s) {
                self.take(s);
                return Ok(s);
            }
        }
        Err(E_FULL)
    }

    /// The free set as of now: segments without a live block, but the
    /// head's.
    fn refree(&mut self) {
        self.free = [0; MAX_SEGS / 64];
        self.nfree = 0;
        let head = self.seg(self.head);
        for s in 0..self.segs as usize {
            if self.usage[s] == 0 && s != head {
                self.free[s / 64] |= 1 << (s % 64);
                self.nfree += 1;
            }
        }
    }

    /// The cache slot holding block `addr`, reading it if need be.
    fn cached(&mut self, d: &mut impl Disk, addr: u64) -> Result<usize, u64> {
        if !self.is_block(addr) {
            return Err(E_INVAL);
        }
        if let Some(i) = self.cache_addr.iter().position(|&a| a == addr) {
            return Ok(i);
        }
        let i = self.cache_next;
        self.cache_next = (i + 1) % CACHE_BLOCKS;
        self.cache_addr[i] = 0;
        d.read(addr, &mut self.cache[i])?;
        self.cache_addr[i] = addr;
        Ok(i)
    }

    fn cache_put(&mut self, addr: u64, k: usize) {
        let i = match self.cache_addr.iter().position(|&a| a == addr) {
            Some(i) => i,
            None => {
                let i = self.cache_next;
                self.cache_next = (i + 1) % CACHE_BLOCKS;
                i
            }
        };
        self.cache[i] = self.chunk.blocks[1 + k];
        self.cache_addr[i] = addr;
    }

    /// Pointer `i` of the indirect block at `addr` (0: none, so a hole).
    fn ptr(&mut self, d: &mut impl Disk, addr: u32, i: u64) -> Result<u32, u64> {
        if addr == 0 {
            return Ok(0);
        }
        let c = self.cached(d, addr as u64)?;
        Ok(u32_at(&self.cache[c], i as usize * 4))
    }

    /// Copy the block at `addr` (zeroes for 0) into payload `k`.
    fn load(&mut self, d: &mut impl Disk, addr: u32, k: usize) -> Result<(), u64> {
        if addr == 0 {
            self.chunk.data(k).fill(0);
        } else {
            let c = self.cached(d, addr as u64)?;
            self.chunk.blocks[1 + k] = self.cache[c];
        }
        Ok(())
    }

    /// The address of block `fbi` of the node in slot `s` (0: a hole).
    fn map(&mut self, d: &mut impl Disk, s: usize, fbi: u64) -> Result<u32, u64> {
        let n = self.nodes[s];
        match region(fbi) {
            Region::Direct => Ok(n.direct[fbi as usize]),
            Region::Ind => self.ptr(d, n.ind, fbi - DIRECT),
            Region::Child(j) => {
                let c = self.ptr(d, n.dind, j)?;
                self.ptr(d, c, (fbi - DBASE) % PER_IND)
            }
        }
    }

    // --- Nodes ---------------------------------------------------------------

    fn slot(&self, ino: u32) -> Option<usize> {
        self.nodes[..self.count].binary_search_by_key(&ino, |n| n.ino).ok()
    }

    fn node(&self, ino: u32) -> Result<&Node, u64> {
        self.slot(ino).map(|s| &self.nodes[s]).ok_or(E_NOENT)
    }

    fn child(&self, dir: u32, name: &[u8]) -> Option<u32> {
        self.nodes[1..self.count].iter().find(|n| n.parent == dir && n.name() == name).map(|n| n.ino)
    }

    /// The time to stamp what changes from now on: ns since 1970. The
    /// caller keeps it current (the fs server sets it before each request).
    pub fn set_time(&mut self, ns: u64) {
        self.now = ns;
    }

    /// Directory `dir`'s node, stamped now (for a chunk that changes its
    /// entries).
    fn touched(&self, dir: u32) -> Result<Node, u64> {
        Ok(Node { mtime: self.now, ..*self.node(dir)? })
    }

    /// Is `dir`, or a directory above it, node `ino`? Walks at most the
    /// whole table, so a corrupt cycle ends too.
    fn within(&self, mut dir: u32, ino: u32) -> bool {
        for _ in 0..=self.count {
            if dir == ino {
                return true;
            }
            match self.node(dir) {
                Ok(n) if dir != ROOT => dir = n.parent,
                _ => return false,
            }
        }
        true
    }

    fn insert(&mut self, n: Node) -> Result<(), u64> {
        if self.count == MAX_NODES {
            return Err(E_FULL);
        }
        let at = self.nodes[..self.count].partition_point(|m| m.ino < n.ino);
        self.nodes.copy_within(at..self.count, at + 1);
        self.nodes[at] = n;
        self.count += 1;
        Ok(())
    }

    // --- Mounting ------------------------------------------------------------

    fn reset(&mut self) {
        self.nodes[0] = Node { ino: ROOT, kind: KIND_DIR, ..Node::EMPTY };
        for n in &mut self.nodes[1..self.count.max(1)] {
            *n = Node::EMPTY;
        }
        self.count = 1;
        self.usage = [0; MAX_SEGS];
        self.free = [0; MAX_SEGS / 64];
        self.nfree = 0;
        self.cache_addr = [0; CACHE_BLOCKS];
        self.chunk.clear();
        self.ncp = 0;
        self.cp_seq = 0;
        self.next_ino = ROOT + 1;
        self.dirty = false;
        self.reserved = false;
        self.chunks = 0;
        self.checkpoints = 0;
        self.cleaned = 0;
        self.moved = 0;
        self.formatted = false;
        self.replayed = 0;
        self.stop = STOP_END;
    }

    /// Mount the volume on `d`, or make a new one if it has no valid
    /// checkpoint for a device of its size.
    pub fn mount(&mut self, d: &mut impl Disk) -> Result<(), u64> {
        self.reset();
        let have = d.blocks().min(SEG_START + MAX_SEGS as u64 * SEG_BLOCKS);
        let segs = have.saturating_sub(SEG_START) / SEG_BLOCKS;
        if segs < MIN_SEGS {
            return Err(E_INVAL);
        }
        self.segs = segs;
        self.blocks = SEG_START + segs * SEG_BLOCKS;
        let mut best: Option<Checkpoint> = None;
        for slot in 0..2 {
            let mut list = [(0, 0); CP_MAX];
            d.read(slot, &mut self.spare)?;
            if let Some(cp) = Checkpoint::decode(&self.spare, &mut list)
                && cp.blocks == self.blocks
                && cp.segs as u64 == segs
                && cp.seq % 2 == slot
                && self.is_block(cp.head)
                && best.is_none_or(|b| cp.seq > b.seq)
            {
                best = Some(cp);
                self.cp = list;
            }
        }
        let Some(cp) = best else {
            // A new volume: the log starts in segment 0, and the first
            // checkpoint holds the root.
            self.head = SEG_START;
            self.head_seq = 1;
            self.refree();
            self.formatted = true;
            return self.checkpoint(d);
        };
        self.load_checkpoint(d, &cp)?;
        self.roll_forward(d)?;
        if self.stop != STOP_END {
            // What follows the head may be the rest of a chunk cut short:
            // payload blocks, whose contents a client chose. A shorter
            // chunk written over it would leave them where the next
            // header goes, so go on in a fresh segment instead.
            if let Ok(s) = self.take_free() {
                self.write_jump(d, Self::seg_start(s))?;
            }
        }
        Ok(())
    }

    fn load_checkpoint(&mut self, d: &mut impl Disk, cp: &Checkpoint) -> Result<(), u64> {
        let node_blocks = (cp.nodes as usize).div_ceil(CP_NODES);
        let usage_blocks = (self.segs as usize * 2).div_ceil(BLOCK);
        if cp.ncp != node_blocks + usage_blocks {
            return Err(E_INVAL);
        }
        self.count = 0;
        for i in 0..cp.ncp {
            let (addr, crc) = self.cp[i];
            if !self.is_block(addr as u64) {
                return Err(E_INVAL);
            }
            d.read(addr as u64, &mut self.spare)?;
            if crc32(&self.spare) != crc {
                return Err(E_IO);
            }
            if i < node_blocks {
                for k in 0..CP_NODES.min(cp.nodes as usize - i * CP_NODES) {
                    let n = Node::decode(&self.spare[k * INODE..]);
                    let ok = n.kind == KIND_FILE || n.kind == KIND_DIR;
                    if !ok || (self.count == 0) != (n.ino == ROOT) || (self.count > 0 && n.ino <= self.nodes[self.count - 1].ino) {
                        return Err(E_INVAL);
                    }
                    self.nodes[self.count] = n;
                    self.count += 1;
                }
            } else {
                let first = (i - node_blocks) * BLOCK / 2;
                for s in first..(first + BLOCK / 2).min(self.segs as usize) {
                    self.usage[s] = u16::from_le_bytes([self.spare[(s - first) * 2], self.spare[(s - first) * 2 + 1]]);
                }
            }
        }
        for i in 0..cp.ncp {
            self.live(self.cp[i].0 as u64);
        }
        self.ncp = cp.ncp;
        self.cp_seq = cp.seq;
        self.head = cp.head;
        self.head_seq = cp.head_seq;
        self.cp_head_seq = cp.head_seq;
        self.next_ino = cp.next_ino;
        self.refree();
        Ok(())
    }

    /// Apply the chunks written after the checkpoint.
    fn roll_forward(&mut self, d: &mut impl Disk) -> Result<(), u64> {
        loop {
            let h = self.head;
            d.read(h, &mut self.chunk.blocks[0])?;
            if !self.chunk.decode() || self.chunk.seq != self.head_seq {
                break; // the end of the log
            }
            let end = h + 1 + self.chunk.npay as u64;
            let next = self.chunk.next;
            let in_seg = end <= self.seg_end(h);
            let next_ok = self.is_block(next)
                && (next == end || (end == self.seg_end(h) || self.chunk.kind == C_JUMP) && (next - SEG_START) % SEG_BLOCKS == 0)
                && (self.chunk.kind != C_JUMP || self.chunk.npay + self.chunk.ninodes + self.chunk.nops == 0);
            if !in_seg || !next_ok {
                self.stop = STOP_BAD;
                break;
            }
            let mut torn = false;
            for k in 0..self.chunk.npay {
                d.read(h + 1 + k as u64, &mut self.chunk.blocks[1 + k])?;
                torn |= crc32(&self.chunk.blocks[1 + k]) != self.chunk.crc[k];
            }
            if torn {
                self.stop = STOP_TORN;
                break;
            }
            if self.check().is_err() {
                self.stop = STOP_BAD;
                break;
            }
            if self.seg(next) != self.seg(h) {
                let s = self.seg(next);
                self.take(s);
            }
            self.apply(d, h)?;
            self.head = next;
            self.head_seq += 1;
            self.replayed += 1;
        }
        Ok(())
    }

    /// Would the chunk read in `self.chunk` apply? Everything `apply`
    /// relies on, for a chunk read from the device.
    fn check(&self) -> Result<(), u64> {
        let c = &self.chunk;
        for op in &c.ops[..c.nops] {
            let n = self.node(op.ino)?;
            match op.kind {
                OP_TRUNC if n.kind == KIND_FILE && op.arg <= FILE_MAX => {}
                OP_DELETE if op.ino != ROOT => {}
                _ => return Err(E_INVAL),
            }
        }
        for p in &c.pay[..c.npay] {
            if p.kind == P_CP {
                continue;
            }
            if self.node(p.ino)?.kind != KIND_FILE {
                return Err(E_INVAL);
            }
            let ok = match p.kind {
                P_DATA => p.index < FILE_BLOCKS,
                P_DCHILD => p.index < PER_IND,
                P_IND | P_DIND => true,
                _ => false,
            };
            if !ok {
                return Err(E_INVAL);
            }
        }
        let mut next_ino = self.next_ino;
        let deleted = |ino: u32| c.ops[..c.nops].iter().any(|o| o.kind == OP_DELETE && o.ino == ino);
        for (k, n) in c.inodes[..c.ninodes].iter().enumerate() {
            if n.ino == ROOT {
                // The root, stamped: nothing else about it changes.
                if *n != (Node { mtime: n.mtime, at: n.at, ..self.nodes[0] }) {
                    return Err(E_INVAL);
                }
                continue;
            }
            let sane = (n.kind == KIND_FILE || n.kind == KIND_DIR)
                && n.ino > ROOT
                && valid_name(n.name())
                && n.size <= FILE_MAX
                && (n.kind == KIND_FILE || n.size == 0)
                && n.pointers().all(|p| p == 0 || self.is_block(p as u64));
            if !sane {
                return Err(E_INVAL);
            }
            let earlier = &c.inodes[..k];
            let parent_is_dir = self.node(n.parent).is_ok_and(|p| p.kind == KIND_DIR)
                || earlier.iter().any(|e| e.ino == n.parent && e.kind == KIND_DIR);
            match self.node(n.ino) {
                Ok(old) => {
                    if old.kind != n.kind {
                        return Err(E_INVAL);
                    }
                    // Renamed or moved: to a directory, not below itself,
                    // under a name nothing else has (or that a file this
                    // chunk deletes had).
                    if old.parent != n.parent || old.name() != n.name() {
                        let taken = self.child(n.parent, n.name()).is_some_and(|t| t != n.ino && !deleted(t));
                        if !parent_is_dir || taken || self.within(n.parent, n.ino) {
                            return Err(E_INVAL);
                        }
                    }
                }
                Err(_) => {
                    if n.ino < next_ino || !parent_is_dir || self.child(n.parent, n.name()).is_some() {
                        return Err(E_INVAL);
                    }
                    next_ino = n.ino + 1;
                }
            }
        }
        Ok(())
    }

    // --- Applying a chunk ----------------------------------------------------

    /// Count the blocks of the node in slot `s` past its first `keep` as
    /// dead: the data, and the indirect blocks that point only there.
    fn free_beyond(&mut self, d: &mut impl Disk, s: usize, keep: u64) -> Result<(), u64> {
        let n = self.nodes[s];
        for fbi in keep.min(DIRECT)..DIRECT {
            self.dead(n.direct[fbi as usize] as u64);
        }
        if n.ind != 0 {
            for i in keep.max(DIRECT).min(DBASE) - DIRECT..PER_IND {
                let e = self.ptr(d, n.ind, i)?;
                self.dead(e as u64);
            }
            if keep <= DIRECT {
                self.dead(n.ind as u64);
            }
        }
        if n.dind != 0 {
            for j in 0..PER_IND {
                let c = self.ptr(d, n.dind, j)?;
                let first = DBASE + j * PER_IND;
                if c == 0 || first + PER_IND <= keep {
                    continue;
                }
                let lo = keep.saturating_sub(first);
                for i in lo..PER_IND {
                    let e = self.ptr(d, c, i)?;
                    self.dead(e as u64);
                }
                if lo == 0 {
                    self.dead(c as u64);
                }
            }
            if keep <= DBASE {
                self.dead(n.dind as u64);
            }
        }
        Ok(())
    }

    /// Make the change the chunk in `self.chunk`, whose header is at `h`,
    /// describes: its ops, then its payload, then its inodes.
    fn apply(&mut self, d: &mut impl Disk, h: u64) -> Result<(), u64> {
        for k in 0..self.chunk.nops {
            let op = self.chunk.ops[k];
            let Some(s) = self.slot(op.ino) else { continue };
            match op.kind {
                OP_TRUNC => self.free_beyond(d, s, op.arg.div_ceil(BLOCK as u64))?,
                OP_DELETE => {
                    self.free_beyond(d, s, 0)?;
                    if self.nodes[s].at != 0 {
                        self.dead(self.nodes[s].at >> 4);
                    }
                    self.nodes.copy_within(s + 1..self.count, s);
                    self.count -= 1;
                    self.nodes[self.count] = Node::EMPTY;
                }
                _ => {}
            }
        }
        for k in 0..self.chunk.npay {
            let p = self.chunk.pay[k];
            if p.kind == P_CP {
                continue;
            }
            let Some(s) = self.slot(p.ino) else { continue };
            let old = match p.kind {
                P_DATA => self.map(d, s, p.index)?,
                P_IND => self.nodes[s].ind,
                P_DIND => self.nodes[s].dind,
                _ => {
                    let dind = self.nodes[s].dind;
                    self.ptr(d, dind, p.index)?
                }
            };
            self.dead(old as u64);
            self.live(h + 1 + k as u64);
        }
        for k in 0..self.chunk.npay {
            if self.chunk.pay[k].kind != P_CP {
                self.cache_put(h + 1 + k as u64, k);
            }
        }
        for k in 0..self.chunk.ninodes {
            let n = Node { at: h << 4 | k as u64, ..self.chunk.inodes[k] };
            match self.slot(n.ino) {
                Some(s) => {
                    if self.nodes[s].at != 0 {
                        self.dead(self.nodes[s].at >> 4);
                    }
                    self.nodes[s] = n;
                }
                None => {
                    self.insert(n)?;
                    self.next_ino = self.next_ino.max(n.ino + 1);
                }
            }
            self.live(h);
        }
        Ok(())
    }

    // --- Writing chunks ------------------------------------------------------

    /// Where a chunk of `n` payload blocks goes, and where the next one
    /// will: in the rest of the head's segment, or (after a jump chunk)
    /// in a fresh one.
    fn place(&mut self, d: &mut impl Disk, n: usize) -> Result<(u64, u64), u64> {
        let c = 1 + n as u64;
        if self.head + c > self.seg_end(self.head) {
            let s = self.take_free()?;
            self.write_jump(d, Self::seg_start(s))?;
        }
        let h = self.head;
        let next = if h + c == self.seg_end(h) { Self::seg_start(self.take_free()?) } else { h + c };
        Ok((h, next))
    }

    /// A jump chunk at the head, to `to`.
    fn write_jump(&mut self, d: &mut impl Disk, to: u64) -> Result<(), u64> {
        let b = &mut self.spare;
        b.fill(0);
        b[0..8].copy_from_slice(&LOG_MAGIC);
        b[12] = C_JUMP;
        put64(b, 16, self.head_seq);
        put64(b, 24, to);
        let crc = crc32(&b[12..]);
        put32(b, 8, crc);
        d.write(self.head, core::slice::from_ref(&self.spare))?;
        self.head = to;
        self.head_seq += 1;
        self.chunks += 1;
        Ok(())
    }

    /// Write the chunk in `self.chunk` at `h` (from `place`), and apply it.
    fn commit(&mut self, d: &mut impl Disk, h: u64, next: u64) -> Result<(), u64> {
        self.chunk.kind = 0;
        self.chunk.seq = self.head_seq;
        self.chunk.next = next;
        self.chunk.encode();
        let n = 1 + self.chunk.npay;
        d.write(h, &self.chunk.blocks[..n])?;
        self.head = next;
        self.head_seq += 1;
        self.chunks += 1;
        self.dirty = true;
        self.apply(d, h)
    }

    /// Before a chunk: make sure there is room for it. When the free
    /// segments are down to what a checkpoint and the cleaner need, make
    /// some; if none can be made, only a chunk that fits in the head's
    /// segment without needing another may go, or one that frees space
    /// (a deletion or a cut), which may take one segment of the reserve:
    /// a full volume can always be emptied.
    fn prepare(&mut self, d: &mut impl Disk, frees: bool) -> Result<(), u64> {
        if self.reserved || self.nfree > self.reserve() {
            return Ok(());
        }
        self.make_room(d)?;
        let need = if frees { self.reserve() - 1 } else { self.reserve() };
        if self.nfree > need || self.head + CHUNK_MAX < self.seg_end(self.head) {
            Ok(())
        } else {
            Err(E_FULL)
        }
    }

    fn cp_blocks(&self) -> usize {
        self.count.div_ceil(CP_NODES) + (self.segs as usize * 2).div_ceil(BLOCK)
    }

    /// Free segments a checkpoint needs: its chunks may leave up to a
    /// chunk's worth of each segment unused, and it may start one.
    fn cp_segs(&self) -> u64 {
        let cp = self.cp_blocks() as u64;
        let blocks = cp + cp.div_ceil(MAX_PAYLOAD as u64);
        blocks.div_ceil(SEG_BLOCKS - CHUNK_MAX) + 1
    }

    /// Free segments kept back from writers: for a checkpoint, and for the
    /// cleaner to clean a segment before it (which writes at most a
    /// segment's worth, across at most two).
    fn reserve(&self) -> u64 {
        self.cp_segs() + 2
    }

    fn make_room(&mut self, d: &mut impl Disk) -> Result<(), u64> {
        self.reserved = true;
        let r = (|| {
            if self.dirty {
                self.checkpoint(d)?;
            }
            // Clean a few segments, then checkpoint to free them; stop
            // when that has gained nothing for a few rounds (a round can
            // lose a little, to the end of a segment).
            let mut best = self.room();
            let mut idle = 0;
            for _ in 0..256 {
                if self.nfree > self.reserve() + 1 || idle == 4 {
                    break;
                }
                let mut done = [usize::MAX; 4];
                for i in 0..done.len() {
                    // Clean only while a checkpoint still fits after it.
                    if self.nfree < self.cp_segs() + 2 {
                        break;
                    }
                    let Some(v) = self.victim(&done) else { break };
                    self.clean(d, v)?;
                    done[i] = v;
                }
                if done[0] == usize::MAX {
                    break;
                }
                self.checkpoint(d)?;
                if self.room() > best {
                    best = self.room();
                    idle = 0;
                } else {
                    idle += 1;
                }
            }
            Ok(())
        })();
        self.reserved = false;
        r
    }

    /// Blocks the writer can still write.
    fn room(&self) -> u64 {
        self.nfree * SEG_BLOCKS + (self.seg_end(self.head) - self.head)
    }

    /// The segment worth cleaning: the one with the fewest live blocks, if
    /// moving them frees more than it takes.
    fn victim(&self, not: &[usize]) -> Option<usize> {
        let head = self.seg(self.head);
        let s = (0..self.segs as usize)
            .filter(|&s| s != head && !self.is_free(s) && !not.contains(&s))
            .min_by_key(|&s| self.usage[s])?;
        let u = self.usage[s] as u64;
        // Moving them takes a header and up to two indirect blocks a chunk,
        // and the checkpoint after it a block or so.
        let cost = u + u.div_ceil(MAX_PAYLOAD as u64 - 2) * 3 + 1;
        (cost < SEG_BLOCKS - 1).then_some(s)
    }

    // --- Changing files ------------------------------------------------------

    /// Write file blocks `fbis` (one region) of the node in slot `s`, whose
    /// new contents are in the payload blocks `0..fbis.len()`, with the
    /// indirect blocks on their path, and the node with size `size`.
    /// `stamp`: a write, so the node's time is now (not the cleaner moving
    /// the blocks).
    fn write_blocks(&mut self, d: &mut impl Disk, s: usize, fbis: &[u64], r: Region, size: u64, stamp: bool) -> Result<(), u64> {
        let mut n = self.nodes[s];
        let nd = fbis.len();
        // The payload blocks are filled in already: keep them.
        self.chunk.npay = 0;
        self.chunk.nops = 0;
        for &fbi in fbis {
            self.chunk.add_pay(P_DATA, n.ino, fbi);
        }
        let (mut ip, mut cp, mut rp) = (None, None, None);
        match r {
            Region::Direct => {}
            Region::Ind => {
                ip = Some(self.chunk.add_pay(P_IND, n.ino, 0));
                self.load(d, n.ind, nd)?;
            }
            Region::Child(j) => {
                let c = self.ptr(d, n.dind, j)?;
                cp = Some(self.chunk.add_pay(P_DCHILD, n.ino, j));
                self.load(d, c, nd)?;
                rp = Some(self.chunk.add_pay(P_DIND, n.ino, 0));
                self.load(d, n.dind, nd + 1)?;
            }
        }
        let (h, next) = self.place(d, self.chunk.npay)?;
        let addr = |k: usize| (h + 1 + k as u64) as u32;
        for (k, &fbi) in fbis.iter().enumerate() {
            match r {
                Region::Direct => n.direct[fbi as usize] = addr(k),
                Region::Ind => put32(self.chunk.data(ip.unwrap()), (fbi - DIRECT) as usize * 4, addr(k)),
                Region::Child(_) => put32(self.chunk.data(cp.unwrap()), ((fbi - DBASE) % PER_IND) as usize * 4, addr(k)),
            }
        }
        if let Some(i) = ip {
            n.ind = addr(i);
        }
        if let (Some(c), Some(rt), Region::Child(j)) = (cp, rp, r) {
            put32(self.chunk.data(rt), j as usize * 4, addr(c));
            n.dind = addr(rt);
        }
        n.size = size;
        if stamp {
            n.mtime = self.now;
        }
        self.chunk.inodes[0] = n;
        self.chunk.ninodes = 1;
        self.commit(d, h, next)
    }

    fn file_slot(&self, ino: u32) -> Result<usize, u64> {
        let s = self.slot(ino).ok_or(E_NOENT)?;
        if self.nodes[s].kind != KIND_FILE { Err(E_INVAL) } else { Ok(s) }
    }

    /// Write `data` to file `ino` at `off`, a chunk at a time (each one
    /// atomic, the whole not).
    pub fn write(&mut self, d: &mut impl Disk, ino: u32, off: u64, data: &[u8]) -> Result<(), u64> {
        let s = self.file_slot(ino)?;
        let end = off.checked_add(data.len() as u64).ok_or(E_INVAL)?;
        if end > FILE_MAX {
            return Err(E_INVAL);
        }
        let _ = s; // checked: a file
        let mut pos = off;
        while pos < end {
            self.prepare(d, false)?;
            let s = self.file_slot(ino)?;
            let first = pos / BLOCK as u64;
            let r = region(first);
            let room = MAX_PAYLOAD - path_len(r);
            let mut fbis = [0u64; MAX_PAYLOAD];
            let mut nd = 0;
            let mut at = pos;
            while at < end && nd < room && region(at / BLOCK as u64) == r {
                let fbi = at / BLOCK as u64;
                let lo = (at % BLOCK as u64) as usize;
                let hi = ((end - fbi * BLOCK as u64).min(BLOCK as u64)) as usize;
                if lo != 0 || hi != BLOCK {
                    let old = self.map(d, s, fbi)?;
                    self.load(d, old, nd)?;
                }
                let src = &data[(at - off) as usize..(at - off) as usize + (hi - lo)];
                self.chunk.data(nd)[lo..hi].copy_from_slice(src);
                fbis[nd] = fbi;
                nd += 1;
                at = (fbi + 1) * BLOCK as u64;
            }
            let at = at.min(end);
            let size = self.nodes[s].size.max(at);
            self.write_blocks(d, s, &fbis[..nd], r, size, true)?;
            pos = at;
        }
        Ok(())
    }

    /// Append `data` to file `ino`.
    pub fn append(&mut self, d: &mut impl Disk, ino: u32, data: &[u8]) -> Result<(), u64> {
        let size = self.node(ino)?.size;
        self.write(d, ino, size, data)
    }

    /// Set file `ino`'s size. Cutting it frees the blocks past the end and
    /// zeroes the tail of the last one, so growing it again reads zeroes.
    pub fn truncate(&mut self, d: &mut impl Disk, ino: u32, size: u64) -> Result<(), u64> {
        let s = self.file_slot(ino)?;
        if size > FILE_MAX {
            return Err(E_INVAL);
        }
        self.prepare(d, size < self.nodes[s].size)?;
        let s2 = self.file_slot(ino)?;
        debug_assert_eq!(s, s2);
        let mut n = self.nodes[s2];
        self.chunk.clear();
        if size < n.size {
            let keep = size.div_ceil(BLOCK as u64);
            self.chunk.ops[0] = Op { kind: OP_TRUNC, ino, arg: size };
            self.chunk.nops = 1;
            // The partial last block, zeroed past the end.
            let tail = (size % BLOCK as u64 != 0).then(|| size / BLOCK as u64);
            let mut tail_pay = None;
            if let Some(fbi) = tail {
                let a = self.map(d, s2, fbi)?;
                if a != 0 {
                    let k = self.chunk.add_pay(P_DATA, ino, fbi);
                    self.load(d, a, k)?;
                    self.chunk.data(k)[(size % BLOCK as u64) as usize..].fill(0);
                    tail_pay = Some((k, fbi));
                }
            }
            for fbi in keep.min(DIRECT)..DIRECT {
                n.direct[fbi as usize] = 0;
            }
            // The indirect blocks that keep some pointers are rewritten
            // without the rest; those that keep none go.
            let mut ip = None;
            if n.ind != 0 {
                if keep <= DIRECT {
                    n.ind = 0;
                } else if keep <= DBASE {
                    let k = self.chunk.add_pay(P_IND, ino, 0);
                    self.load(d, n.ind, k)?;
                    self.chunk.data(k)[(keep - DIRECT) as usize * 4..].fill(0);
                    ip = Some(k);
                }
            }
            let (mut cp, mut rp) = (None, None);
            if n.dind != 0 {
                if keep <= DBASE {
                    n.dind = 0;
                } else {
                    // The child holding the last block kept, and how many
                    // of its pointers stay (1 to all).
                    let j = (keep - 1 - DBASE) / PER_IND;
                    let lo = keep - DBASE - j * PER_IND;
                    let r = self.chunk.add_pay(P_DIND, ino, 0);
                    self.load(d, n.dind, r)?;
                    self.chunk.data(r)[(j + 1) as usize * 4..].fill(0);
                    rp = Some(r);
                    let c = self.ptr(d, n.dind, j)?;
                    if c != 0 {
                        let k = self.chunk.add_pay(P_DCHILD, ino, j);
                        self.load(d, c, k)?;
                        self.chunk.data(k)[lo as usize * 4..].fill(0);
                        cp = Some((k, j));
                    }
                }
            }
            let (h, next) = self.place(d, self.chunk.npay)?;
            let addr = |k: usize| (h + 1 + k as u64) as u32;
            if let Some((k, fbi)) = tail_pay {
                match region(fbi) {
                    Region::Direct => n.direct[fbi as usize] = addr(k),
                    Region::Ind => put32(self.chunk.data(ip.unwrap()), (fbi - DIRECT) as usize * 4, addr(k)),
                    Region::Child(_) => put32(self.chunk.data(cp.unwrap().0), ((fbi - DBASE) % PER_IND) as usize * 4, addr(k)),
                }
            }
            if let Some(k) = ip {
                n.ind = addr(k);
            }
            if let Some((k, j)) = cp {
                put32(self.chunk.data(rp.unwrap()), j as usize * 4, addr(k));
            }
            if let Some(r) = rp {
                n.dind = addr(r);
            }
            n.size = size;
            n.mtime = self.now;
            self.chunk.inodes[0] = n;
            self.chunk.ninodes = 1;
            return self.commit(d, h, next);
        }
        n.size = size;
        n.mtime = self.now;
        self.chunk.inodes[0] = n;
        self.chunk.ninodes = 1;
        let (h, next) = self.place(d, 0)?;
        self.commit(d, h, next)
    }

    /// Make a file or directory called `name` in directory `dir`; returns
    /// its inode number.
    pub fn create(&mut self, d: &mut impl Disk, dir: u32, name: &[u8], kind: u8) -> Result<u32, u64> {
        if !valid_name(name) || (kind != KIND_FILE && kind != KIND_DIR) {
            return Err(E_INVAL);
        }
        if self.node(dir)?.kind != KIND_DIR {
            return Err(E_INVAL);
        }
        if self.child(dir, name).is_some() {
            return Err(E_EXIST);
        }
        if self.count == MAX_NODES || self.next_ino == u32::MAX {
            return Err(E_FULL);
        }
        self.prepare(d, false)?;
        let ino = self.next_ino;
        let mut n = Node { ino, parent: dir, kind, name_len: name.len() as u8, mtime: self.now, ..Node::EMPTY };
        n.name[..name.len()].copy_from_slice(name);
        self.chunk.clear();
        self.chunk.inodes[0] = self.touched(dir)?;
        self.chunk.inodes[1] = n;
        self.chunk.ninodes = 2;
        let (h, next) = self.place(d, 0)?;
        self.commit(d, h, next)?;
        Ok(ino)
    }

    /// Remove a file or an empty directory.
    pub fn unlink(&mut self, d: &mut impl Disk, ino: u32) -> Result<(), u64> {
        let n = *self.node(ino)?;
        if ino == ROOT {
            return Err(E_INVAL);
        }
        if n.kind == KIND_DIR && self.nodes[..self.count].iter().any(|c| c.parent == ino) {
            return Err(E_NOTEMPTY);
        }
        self.prepare(d, true)?;
        self.chunk.clear();
        self.chunk.ops[0] = Op { kind: OP_DELETE, ino, arg: 0 };
        self.chunk.nops = 1;
        self.chunk.inodes[0] = self.touched(n.parent)?;
        self.chunk.ninodes = 1;
        let (h, next) = self.place(d, 0)?;
        self.commit(d, h, next)
    }

    /// Give node `ino` the name `name` in directory `dir`: moved, renamed
    /// or both, in one chunk. A file of that name there is replaced by a
    /// file; anything else there fails with E_EXIST. A directory can't move
    /// below itself (E_INVAL). Renaming a node to what it is changes
    /// nothing.
    pub fn rename(&mut self, d: &mut impl Disk, ino: u32, dir: u32, name: &[u8]) -> Result<(), u64> {
        let n = *self.node(ino)?;
        if ino == ROOT || !valid_name(name) || self.node(dir)?.kind != KIND_DIR || self.within(dir, ino) {
            return Err(E_INVAL);
        }
        let old = match self.child(dir, name) {
            Some(t) if t == ino => return Ok(()),
            Some(t) if n.kind == KIND_FILE && self.node(t)?.kind == KIND_FILE => Some(t),
            Some(_) => return Err(E_EXIST),
            None => None,
        };
        self.prepare(d, old.is_some())?;
        self.chunk.clear();
        if let Some(t) = old {
            self.chunk.ops[0] = Op { kind: OP_DELETE, ino: t, arg: 0 };
            self.chunk.nops = 1;
        }
        let mut m = Node { parent: dir, name_len: name.len() as u8, name: [0; NAME_MAX], ..*self.node(ino)? };
        m.name[..name.len()].copy_from_slice(name);
        self.chunk.inodes[0] = self.touched(n.parent)?;
        self.chunk.ninodes = 1;
        if dir != n.parent {
            self.chunk.inodes[1] = self.touched(dir)?;
            self.chunk.ninodes = 2;
        }
        self.chunk.inodes[self.chunk.ninodes] = m;
        self.chunk.ninodes += 1;
        let (h, next) = self.place(d, 0)?;
        self.commit(d, h, next)
    }

    // --- Checkpoints and cleaning ------------------------------------------

    /// Write a checkpoint: the node table and the segment counts into the
    /// log, then the checkpoint block naming them. Until that one-block
    /// write, the old checkpoint stands.
    pub fn checkpoint(&mut self, d: &mut impl Disk) -> Result<(), u64> {
        let was = self.reserved;
        self.reserved = true;
        let r = self.write_checkpoint(d);
        self.reserved = was;
        r
    }

    fn write_checkpoint(&mut self, d: &mut impl Disk) -> Result<(), u64> {
        let ncp = self.cp_blocks();
        if ncp > CP_MAX {
            return Err(E_FULL);
        }
        let node_blocks = self.count.div_ceil(CP_NODES);
        // The counts as a mount will start from: without the inode
        // versions (the checkpoint holds the nodes) and without the
        // checkpoint's own blocks (the mount counts those itself).
        self.scratch = self.usage;
        for i in 0..self.count {
            let at = self.nodes[i].at;
            if at != 0 {
                let s = self.seg(at >> 4);
                self.scratch[s] = self.scratch[s].saturating_sub(1);
            }
        }
        for i in 0..self.ncp {
            let s = self.seg(self.cp[i].0 as u64);
            self.scratch[s] = self.scratch[s].saturating_sub(1);
        }
        let mut list = [(0u32, 0u32); CP_MAX];
        let mut k = 0;
        while k < ncp {
            let n = (ncp - k).min(MAX_PAYLOAD);
            self.chunk.clear();
            for i in 0..n {
                let b = k + i;
                self.chunk.add_pay(P_CP, 0, b as u64);
                let blk = &mut self.chunk.blocks[1 + i];
                blk.fill(0);
                if b < node_blocks {
                    for (j, node) in self.nodes[b * CP_NODES..self.count.min((b + 1) * CP_NODES)].iter().enumerate() {
                        node.encode(&mut blk[j * INODE..]);
                    }
                } else {
                    let first = (b - node_blocks) * BLOCK / 2;
                    for s in first..(first + BLOCK / 2).min(self.segs as usize) {
                        blk[(s - first) * 2..(s - first) * 2 + 2].copy_from_slice(&self.scratch[s].to_le_bytes());
                    }
                }
            }
            let (h, next) = self.place(d, n)?;
            self.commit(d, h, next)?;
            for i in 0..n {
                list[k + i] = (h as u32 + 1 + i as u32, self.chunk.crc[i]);
            }
            k += n;
        }
        let cp = Checkpoint {
            seq: self.cp_seq + 1,
            head: self.head,
            head_seq: self.head_seq,
            blocks: self.blocks,
            next_ino: self.next_ino,
            nodes: self.count as u32,
            segs: self.segs as u32,
            ncp,
        };
        cp.encode(&list, &mut self.spare);
        d.write(cp.seq % 2, core::slice::from_ref(&self.spare))?;
        // The new checkpoint stands: the inode versions in headers and the
        // old checkpoint's blocks are dead, the new one's live.
        for i in 0..self.count {
            let at = core::mem::take(&mut self.nodes[i].at);
            if at != 0 {
                self.dead(at >> 4);
            }
        }
        for i in 0..self.ncp {
            self.dead(self.cp[i].0 as u64);
        }
        self.cp = list;
        self.ncp = ncp;
        for i in 0..ncp {
            self.live(list[i].0 as u64);
        }
        self.cp_seq = cp.seq;
        self.cp_head_seq = cp.head_seq;
        self.dirty = false;
        self.checkpoints += 1;
        self.refree();
        Ok(())
    }

    /// The block a payload of kind `kind` and index `index` of the node in
    /// slot `s` would be now (0: none).
    fn current(&mut self, d: &mut impl Disk, s: usize, kind: u8, index: u64) -> Result<u32, u64> {
        match kind {
            P_DATA if index < FILE_BLOCKS => self.map(d, s, index),
            P_IND => Ok(self.nodes[s].ind),
            P_DIND => Ok(self.nodes[s].dind),
            P_DCHILD if index < PER_IND => {
                let dind = self.nodes[s].dind;
                self.ptr(d, dind, index)
            }
            _ => Ok(0),
        }
    }

    /// Move the live blocks out of segment `v` to the head of the log, a
    /// file region at a time. (Its inode versions and checkpoint blocks
    /// die at the next checkpoint, which frees it.)
    fn clean(&mut self, d: &mut impl Disk, v: usize) -> Result<(), u64> {
        // What is live in it: (ino, region key, kind, index, address).
        let mut live = [(0u32, 0u64, 0u8, 0u64, 0u64); SEG_BLOCKS as usize];
        let mut nlive = 0;
        let start = Self::seg_start(v);
        let end = start + SEG_BLOCKS;
        let mut h = start;
        let mut seq = None;
        while h < end {
            d.read(h, &mut self.chunk.blocks[0])?;
            if !self.chunk.decode() || seq.is_some_and(|s| s != self.chunk.seq) {
                break;
            }
            seq = Some(self.chunk.seq + 1);
            let pays = self.chunk.pay;
            let (npay, next) = (self.chunk.npay, self.chunk.next);
            for (k, p) in pays[..npay].iter().enumerate() {
                let a = h + 1 + k as u64;
                let Some(s) = self.slot(p.ino) else { continue };
                if p.kind == P_CP || a >= end || nlive == live.len() {
                    continue;
                }
                if self.current(d, s, p.kind, p.index)? as u64 == a {
                    // The region a rewrite goes through: the double
                    // indirect block goes with the last of its children.
                    let key = match p.kind {
                        P_DATA => match region(p.index) {
                            Region::Direct => 0,
                            Region::Ind => 1,
                            Region::Child(j) => 2 + j,
                        },
                        P_IND => 1,
                        P_DCHILD => 2 + p.index,
                        _ => u64::MAX,
                    };
                    live[nlive] = (p.ino, key, p.kind, p.index, a);
                    nlive += 1;
                }
            }
            if next <= h || next >= end {
                break;
            }
            h = next;
        }
        let live = &mut live[..nlive];
        live.sort_unstable_by_key(|&(ino, key, kind, index, _)| (ino, key, kind != P_DATA, index));
        let mut i = 0;
        while i < nlive {
            let (ino, key, ..) = live[i];
            let s = self.slot(ino).ok_or(E_INVAL)?;
            let r = match key {
                0 => Region::Direct,
                1 => Region::Ind,
                u64::MAX => {
                    let dind = self.nodes[s].dind;
                    let mut j = PER_IND - 1;
                    while j > 0 && self.ptr(d, dind, j)? == 0 {
                        j -= 1;
                    }
                    Region::Child(j)
                }
                k => Region::Child(k - 2),
            };
            // Its data blocks, as many as a chunk holds; its indirect
            // blocks go with them, or alone if they are still live.
            let mut fbis = [0u64; MAX_PAYLOAD];
            let mut nd = 0;
            let mut path_live = false;
            let room = MAX_PAYLOAD - path_len(r);
            let mut k = i;
            while k < nlive && live[k].0 == ino && live[k].1 == key {
                let (_, _, kind, index, a) = live[k];
                if kind == P_DATA {
                    if nd == room {
                        break;
                    }
                    let ci = self.cached(d, a)?;
                    self.chunk.blocks[1 + nd] = self.cache[ci];
                    fbis[nd] = index;
                    nd += 1;
                } else {
                    path_live |= self.current(d, s, kind, index)? as u64 == a;
                }
                k += 1;
            }
            if nd > 0 || path_live {
                let size = self.nodes[s].size;
                self.write_blocks(d, s, &fbis[..nd], r, size, false)?;
                self.moved += nd as u64 + path_live as u64;
            }
            i = k;
        }
        self.cleaned += 1;
        Ok(())
    }

    /// Checkpoint, then clean every segment at most half live, then
    /// checkpoint again; returns how many segments were cleaned.
    pub fn compact(&mut self, d: &mut impl Disk) -> Result<u64, u64> {
        self.reserved = true;
        let before = self.cleaned;
        let r = (|| {
            self.checkpoint(d)?;
            let head = self.seg(self.head);
            for v in 0..self.segs as usize {
                if v != head && !self.is_free(v) && self.usage[v] as u64 * 2 <= SEG_BLOCKS && self.nfree >= self.cp_segs() + 2 {
                    self.clean(d, v)?;
                }
            }
            self.checkpoint(d)
        })();
        self.reserved = false;
        r.map(|_| self.cleaned - before)
    }

    /// Recount every segment's live blocks from the nodes and the
    /// checkpoint, and compare: `Err(segment)` where they differ, or where
    /// a free segment holds something.
    pub fn audit(&mut self, d: &mut impl Disk) -> Result<(), u64> {
        let mut count = [0u16; MAX_SEGS];
        let mut add = |v: &Volume, a: u64| {
            if a != 0 && v.is_block(a) {
                count[v.seg(a)] += 1;
            }
        };
        for i in 0..self.ncp {
            add(self, self.cp[i].0 as u64);
        }
        for s in 0..self.count {
            let n = self.nodes[s];
            if n.at != 0 {
                add(self, n.at >> 4);
            }
            for p in n.pointers() {
                add(self, p as u64);
            }
            for i in 0..if n.ind != 0 { PER_IND } else { 0 } {
                let e = self.ptr(d, n.ind, i)?;
                add(self, e as u64);
            }
            for j in 0..if n.dind != 0 { PER_IND } else { 0 } {
                let c = self.ptr(d, n.dind, j)?;
                if c == 0 {
                    continue;
                }
                add(self, c as u64);
                for i in 0..PER_IND {
                    let e = self.ptr(d, c, i)?;
                    add(self, e as u64);
                }
            }
        }
        for s in 0..self.segs as usize {
            if count[s] != self.usage[s] || (self.is_free(s) && count[s] != 0) {
                return Err(s as u64);
            }
        }
        Ok(())
    }

    // --- Reading -----------------------------------------------------------

    /// The node `path` names below directory `from`: names separated by
    /// `/` (an empty path is `from` itself). Fails with E_INVAL on `.`,
    /// `..` and empty names.
    pub fn walk(&self, from: u32, path: &[u8]) -> Result<u32, u64> {
        let mut at = from;
        self.node(at)?;
        if path.is_empty() {
            return Ok(at);
        }
        for name in path.split(|&c| c == b'/') {
            if !valid_name(name) {
                return Err(E_INVAL);
            }
            if self.node(at)?.kind != KIND_DIR {
                return Err(E_NOENT);
            }
            at = self.child(at, name).ok_or(E_NOENT)?;
        }
        Ok(at)
    }

    pub fn stat(&self, ino: u32) -> Result<Stat, u64> {
        let n = self.node(ino)?;
        let size = match n.kind {
            KIND_DIR => self.nodes[1..self.count].iter().filter(|c| c.parent == ino).count() as u64,
            _ => n.size,
        };
        Ok(Stat { ino, kind: n.kind, size, mtime: n.mtime })
    }

    /// Entry `index` of directory `dir`, in creation order: its name and
    /// what `stat` says about it. E_NOENT past the last one.
    pub fn entry(&self, dir: u32, index: u64) -> Result<(&[u8], Stat), u64> {
        if self.node(dir)?.kind != KIND_DIR {
            return Err(E_INVAL);
        }
        let c = self.nodes[1..self.count].iter().filter(|c| c.parent == dir).nth(index as usize).ok_or(E_NOENT)?;
        Ok((c.name(), self.stat(c.ino)?))
    }

    /// Read file `ino` from `off` into `buf`; returns the bytes read (0 at
    /// the end).
    pub fn read(&mut self, d: &mut impl Disk, ino: u32, off: u64, buf: &mut [u8]) -> Result<usize, u64> {
        let s = self.file_slot(ino)?;
        let size = self.nodes[s].size;
        if off >= size {
            return Ok(0);
        }
        let len = buf.len().min((size - off) as usize);
        let mut done = 0;
        while done < len {
            let at = off + done as u64;
            let (fbi, o) = (at / BLOCK as u64, (at % BLOCK as u64) as usize);
            let k = (len - done).min(BLOCK - o);
            match self.map(d, s, fbi)? {
                0 => buf[done..done + k].fill(0),
                a => {
                    let c = self.cached(d, a as u64)?;
                    buf[done..done + k].copy_from_slice(&self.cache[c][o..o + k]);
                }
            }
            done += k;
        }
        Ok(len)
    }

    /// Live blocks in segment `s`, as the volume counts them.
    pub fn seg_live(&self, s: usize) -> u16 {
        self.usage[s]
    }

    pub fn info(&self) -> Info {
        let nodes = &self.nodes[1..self.count];
        let files = nodes.iter().filter(|n| n.kind == KIND_FILE);
        Info {
            blocks: self.blocks,
            segs: self.segs,
            free_segs: self.nfree,
            live: self.usage[..self.segs as usize].iter().map(|&u| u as u64).sum(),
            head: self.head,
            seq: self.head_seq,
            checkpoint: self.cp_seq,
            since_checkpoint: self.head_seq - self.cp_head_seq,
            nodes: self.count as u64,
            files: files.clone().count() as u64,
            dirs: nodes.iter().filter(|n| n.kind == KIND_DIR).count() as u64,
            bytes: files.map(|n| n.size).sum(),
            next_ino: self.next_ino,
            chunks: self.chunks,
            checkpoints: self.checkpoints,
            cleaned: self.cleaned,
            moved: self.moved,
            formatted: self.formatted,
            replayed: self.replayed,
            stop: self.stop,
        }
    }
}
