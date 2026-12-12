//! The kiln file system: a log-structured volume on a block device.
//!
//! The device is an array of 128-byte pieces (`PIECE`), read and written
//! one piece at a time through the `Disk` trait (the fs server implements
//! it with the block protocol, the host tests with a byte vector). Writing
//! one piece is atomic; a crash can stop a run of pieces anywhere.
//!
//! Layout:
//!
//! ```text
//! piece 0, 1   superblocks: the one with the highest valid sequence number
//!              wins; they take turns, so writing one never touches the other
//! region 0     the log (or the spare)
//! region 1     the spare (or the log)
//! ```
//!
//! The log is a run of records, each a 32-byte header and up to
//! `RECORD_DATA` bytes, padded to whole pieces. Every change to the volume
//! is one record (a large write is several): create a node, write bytes,
//! truncate, unlink. Records are appended and never changed. A record is
//! written to the disk before the change is made in memory, so whatever a
//! client was told has happened survives a crash.
//!
//! Mounting replays the log from the start of the region the superblock
//! names. It stops at the first piece that isn't a record of this region's
//! epoch (the end), at a record whose checksum fails (a write a crash cut
//! short: the "torn tail", which is erased so the next append starts
//! clean), or at a record that doesn't apply (corruption).
//!
//! When the log fills, the volume is compacted: its whole state is written
//! as fresh records into the spare region under a new epoch, and then the
//! other superblock is written to name it. Until that one-piece write, the
//! old superblock and log are untouched, so a crash during compaction loses
//! nothing. Records left in a region from an earlier epoch are never
//! replayed.
//!
//! Every node has an inode number that is never reused (the superblock
//! carries the next one across compactions), so a stale number names
//! nothing rather than someone else's file. The fs server hands these out
//! as handle badges. There are no hard links and no rename, so a child's
//! number is always above its parent's, and the inode table, kept in
//! number order, lists parents first.
//!
//! The whole volume lives in memory (`Volume`, about 1.2 MiB, all zeroes
//! when empty, so a server can use fresh pages from `mem_alloc` as one);
//! reads never touch the disk.

use crate::{E_EXIST, E_FULL, E_INVAL, E_NOENT, E_NOTEMPTY};

/// The unit of device I/O.
pub const PIECE: usize = 128;
/// Longest name, in bytes.
pub const NAME_MAX: usize = 48;
/// Nodes, the root included.
pub const MAX_INODES: usize = 256;
pub const DATA_BLOCK: usize = 512;
/// The data pool: 1 MiB.
pub const DATA_BLOCKS: usize = 2048;
/// Blocks per file: 64 KiB.
pub const FILE_BLOCKS: usize = 128;
pub const FILE_MAX: u64 = (FILE_BLOCKS * DATA_BLOCK) as u64;
/// The root directory's inode number.
pub const ROOT: u32 = 1;
pub const KIND_FILE: u8 = 1;
pub const KIND_DIR: u8 = 2;
/// Most data one record carries.
pub const RECORD_DATA: usize = 512;
pub const HEADER: usize = 32;
/// The largest record, padded.
pub const RECORD_MAX: usize = (HEADER + RECORD_DATA).div_ceil(PIECE) * PIECE;
/// Superblocks before the regions.
pub const REGION_START: u64 = 2;
/// The smallest device: two regions of 8 pieces.
pub const MIN_PIECES: u64 = REGION_START + 16;

pub const SB_MAGIC: [u8; 8] = *b"KILNFS01";
pub const SB_VERSION: u32 = 1;
pub const REC_MAGIC: u32 = u32::from_le_bytes(*b"KREC");

/// Create node `ino` named `data` in directory `a`, of kind `b`.
pub const REC_MKNOD: u8 = 1;
/// Write `data` to file `ino` at offset `b`.
pub const REC_WRITE: u8 = 2;
/// Set file `ino`'s size to `b`.
pub const REC_TRUNC: u8 = 3;
/// Remove node `ino` (an empty directory or a file).
pub const REC_UNLINK: u8 = 4;

/// A block device as the volume sees it.
pub trait Disk {
    /// Size in pieces.
    fn pieces(&mut self) -> u64;
    fn read(&mut self, piece: u64, buf: &mut [u8; PIECE]) -> Result<(), u64>;
    fn write(&mut self, piece: u64, buf: &[u8; PIECE]) -> Result<(), u64>;
}

/// CRC-32 (IEEE, as zlib), bit by bit: records are small.
pub fn crc32(data: &[u8]) -> u32 {
    let mut c = !0u32;
    for &b in data {
        c ^= b as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 { (c >> 1) ^ 0xEDB8_8320 } else { c >> 1 };
        }
    }
    !c
}

/// One change to the volume.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Record<'a> {
    pub kind: u8,
    pub ino: u32,
    pub a: u32,
    pub b: u64,
    pub data: &'a [u8],
}

/// Pieces a record with `len` bytes of data takes.
pub fn record_pieces(len: usize) -> u64 {
    (HEADER + len).div_ceil(PIECE) as u64
}

/// Encode `rec` for epoch `epoch` into `out`; returns the padded length.
///
/// Header: magic, CRC-32 of everything after it (header and data), epoch,
/// kind, 0, data length, ino, a, b.
pub fn encode(rec: &Record, epoch: u32, out: &mut [u8; RECORD_MAX]) -> usize {
    let len = rec.data.len().min(RECORD_DATA);
    out.fill(0);
    out[0..4].copy_from_slice(&REC_MAGIC.to_le_bytes());
    out[8..12].copy_from_slice(&epoch.to_le_bytes());
    out[12] = rec.kind;
    out[14..16].copy_from_slice(&(len as u16).to_le_bytes());
    out[16..20].copy_from_slice(&rec.ino.to_le_bytes());
    out[20..24].copy_from_slice(&rec.a.to_le_bytes());
    out[24..32].copy_from_slice(&rec.b.to_le_bytes());
    out[HEADER..HEADER + len].copy_from_slice(&rec.data[..len]);
    let crc = crc32(&out[8..HEADER + len]);
    out[4..8].copy_from_slice(&crc.to_le_bytes());
    record_pieces(len) as usize * PIECE
}

fn u32_at(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
}

fn u64_at(b: &[u8], o: usize) -> u64 {
    u32_at(b, o) as u64 | (u32_at(b, o + 4) as u64) << 32
}

/// A superblock: which region holds the log, under which epoch.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Super {
    /// Bumped by every compaction; the log's records carry its low 32 bits.
    pub seq: u64,
    pub region: u32,
    /// The next inode number to hand out (at the time it was written).
    pub next_ino: u32,
    /// Device size when it was written: a volume never moves to a device of
    /// another size.
    pub pieces: u64,
}

impl Super {
    /// Magic, CRC-32 of the rest of the piece, version, seq, region,
    /// next_ino, pieces.
    pub fn encode(&self) -> [u8; PIECE] {
        let mut p = [0u8; PIECE];
        p[0..8].copy_from_slice(&SB_MAGIC);
        p[12..16].copy_from_slice(&SB_VERSION.to_le_bytes());
        p[16..24].copy_from_slice(&self.seq.to_le_bytes());
        p[24..28].copy_from_slice(&self.region.to_le_bytes());
        p[28..32].copy_from_slice(&self.next_ino.to_le_bytes());
        p[32..40].copy_from_slice(&self.pieces.to_le_bytes());
        let crc = crc32(&p[12..]);
        p[8..12].copy_from_slice(&crc.to_le_bytes());
        p
    }

    pub fn decode(p: &[u8; PIECE]) -> Option<Super> {
        if p[0..8] != SB_MAGIC || u32_at(p, 8) != crc32(&p[12..]) || u32_at(p, 12) != SB_VERSION {
            return None;
        }
        let sb = Super { seq: u64_at(p, 16), region: u32_at(p, 24), next_ino: u32_at(p, 28), pieces: u64_at(p, 32) };
        (sb.region < 2 && sb.seq != 0 && sb.next_ino > ROOT).then_some(sb)
    }

    /// The superblock slot this one goes in.
    pub fn slot(&self) -> u64 {
        self.seq % 2
    }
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

#[derive(Clone, Copy)]
pub struct Inode {
    /// 0: an unused slot.
    pub ino: u32,
    pub parent: u32,
    pub kind: u8,
    pub name_len: u8,
    pub name: [u8; NAME_MAX],
    pub size: u32,
    /// Data blocks, numbered from 1 (0: none, which reads as zeroes).
    pub blocks: [u16; FILE_BLOCKS],
}

impl Inode {
    pub const EMPTY: Inode =
        Inode { ino: 0, parent: 0, kind: 0, name_len: 0, name: [0; NAME_MAX], size: 0, blocks: [0; FILE_BLOCKS] };

    pub fn name(&self) -> &[u8] {
        &self.name[..self.name_len as usize]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub ino: u32,
    pub kind: u8,
    /// Bytes (a file) or entries (a directory).
    pub size: u64,
}

/// Why the last mount's replay stopped.
pub const STOP_END: u8 = 0;
/// A record whose checksum failed: a write cut short. Erased.
pub const STOP_TORN: u8 = 1;
/// A record with a good checksum that didn't apply. Erased.
pub const STOP_BAD: u8 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub pieces: u64,
    pub region: u32,
    pub region_pieces: u64,
    /// Pieces of the region the log takes.
    pub head: u64,
    pub seq: u64,
    pub records: u64,
    pub files: u64,
    pub dirs: u64,
    pub bytes: u64,
    pub blocks_used: u64,
    pub next_ino: u32,
    /// Since mount.
    pub compactions: u64,
    /// The mount: whether it made a new volume, how many records it
    /// replayed, why it stopped and where (piece within the region).
    pub formatted: bool,
    pub replayed: u64,
    pub stop: u8,
    pub stop_at: u64,
}

pub struct Volume {
    inodes: [Inode; MAX_INODES],
    /// Slots in use, in inode number order; slot 0 is the root.
    count: usize,
    data: [[u8; DATA_BLOCK]; DATA_BLOCKS],
    used: [u64; DATA_BLOCKS / 64],
    next_ino: u32,
    sb: Super,
    region_pieces: u64,
    /// The next record goes at this piece of the region.
    head: u64,
    records: u64,
    compactions: u64,
    formatted: bool,
    replayed: u64,
    stop: u8,
    stop_at: u64,
}

impl Volume {
    /// Forget everything in memory: an empty root.
    fn reset(&mut self) {
        self.inodes[0] = Inode { ino: ROOT, kind: KIND_DIR, ..Inode::EMPTY };
        for i in &mut self.inodes[1..self.count.max(1)] {
            *i = Inode::EMPTY;
        }
        self.count = 1;
        self.used = [0; DATA_BLOCKS / 64];
        self.next_ino = ROOT + 1;
        self.head = 0;
        self.records = 0;
        self.compactions = 0;
        self.formatted = false;
        self.replayed = 0;
        self.stop = STOP_END;
        self.stop_at = 0;
    }

    fn region_base(&self, region: u32) -> u64 {
        REGION_START + region as u64 * self.region_pieces
    }

    /// Mount the volume on `d`, or make a new one if it has no valid
    /// superblock for a device of its size.
    pub fn mount(&mut self, d: &mut impl Disk) -> Result<(), u64> {
        self.reset();
        let pieces = d.pieces();
        if pieces < MIN_PIECES {
            return Err(E_INVAL);
        }
        self.region_pieces = (pieces - REGION_START) / 2;
        let mut best: Option<Super> = None;
        for slot in 0..2 {
            let mut p = [0u8; PIECE];
            d.read(slot, &mut p)?;
            if let Some(sb) = Super::decode(&p)
                && sb.pieces == pieces
                && sb.slot() == slot
                && best.is_none_or(|b| sb.seq > b.seq)
            {
                best = Some(sb);
            }
        }
        let Some(sb) = best else {
            // A new volume: an empty log in region 0. The superblock goes
            // in slot 1, so a stale slot 0 (seq 0 is never valid) can't win.
            self.sb = Super { seq: 1, region: 0, next_ino: ROOT + 1, pieces };
            self.erase(d, self.region_base(0), 1)?;
            d.write(self.sb.slot(), &self.sb.encode())?;
            self.formatted = true;
            return Ok(());
        };
        self.sb = sb;
        self.replay(d)?;
        self.next_ino = self.next_ino.max(sb.next_ino);
        Ok(())
    }

    fn erase(&mut self, d: &mut impl Disk, first: u64, n: u64) -> Result<(), u64> {
        for p in first..first + n {
            d.write(p, &[0; PIECE])?;
        }
        Ok(())
    }

    fn replay(&mut self, d: &mut impl Disk) -> Result<(), u64> {
        let base = self.region_base(self.sb.region);
        let epoch = self.sb.seq as u32;
        let mut buf = [0u8; RECORD_MAX];
        let mut pos = 0;
        while pos < self.region_pieces {
            let first: &mut [u8; PIECE] = (&mut buf[..PIECE]).try_into().unwrap();
            d.read(base + pos, first)?;
            if u32_at(&buf, 0) != REC_MAGIC || u32_at(&buf, 8) != epoch {
                break; // the end of the log
            }
            let len = u32::from_le_bytes([buf[14], buf[15], 0, 0]) as usize;
            let n = record_pieces(len.min(RECORD_DATA));
            let fits = len <= RECORD_DATA && pos + n <= self.region_pieces;
            if fits {
                for i in 1..n {
                    let p: &mut [u8; PIECE] = (&mut buf[i as usize * PIECE..][..PIECE]).try_into().unwrap();
                    d.read(base + pos + i, p)?;
                }
            }
            if !fits || u32_at(&buf, 4) != crc32(&buf[8..HEADER + len]) {
                self.stop = STOP_TORN;
            } else {
                let rec = Record {
                    kind: buf[12],
                    ino: u32_at(&buf, 16),
                    a: u32_at(&buf, 20),
                    b: u64_at(&buf, 24),
                    data: &buf[HEADER..HEADER + len],
                };
                if self.check(&rec).is_ok() {
                    self.apply(&rec);
                    pos += n;
                    self.records += 1;
                    continue;
                }
                self.stop = STOP_BAD;
            }
            // Erase the broken record, so what is appended next can't run
            // into its leftovers.
            let n = if fits { n } else { 1 };
            self.erase(d, base + pos, n)?;
            break;
        }
        self.head = pos;
        self.replayed = self.records;
        self.stop_at = pos;
        Ok(())
    }

    fn slot(&self, ino: u32) -> Option<usize> {
        self.inodes[..self.count].binary_search_by_key(&ino, |i| i.ino).ok()
    }

    fn node(&self, ino: u32) -> Result<&Inode, u64> {
        self.slot(ino).map(|s| &self.inodes[s]).ok_or(E_NOENT)
    }

    fn free_blocks(&self) -> usize {
        DATA_BLOCKS - self.used.iter().map(|w| w.count_ones() as usize).sum::<usize>()
    }

    /// Would `rec` apply? Everything `apply` relies on.
    fn check(&self, rec: &Record) -> Result<(), u64> {
        match rec.kind {
            REC_MKNOD => {
                if !valid_name(rec.data) || (rec.b != KIND_FILE as u64 && rec.b != KIND_DIR as u64) {
                    return Err(E_INVAL);
                }
                if self.node(rec.a)?.kind != KIND_DIR {
                    return Err(E_INVAL);
                }
                if self.child(rec.a, rec.data).is_some() {
                    return Err(E_EXIST);
                }
                if rec.ino <= self.inodes[self.count - 1].ino {
                    return Err(E_INVAL); // numbers only go up
                }
                if self.count == MAX_INODES {
                    return Err(E_FULL);
                }
                Ok(())
            }
            REC_WRITE => {
                let n = self.node(rec.ino)?;
                let end = rec.b.checked_add(rec.data.len() as u64).ok_or(E_INVAL)?;
                if n.kind != KIND_FILE || end > FILE_MAX {
                    return Err(E_INVAL);
                }
                if rec.data.is_empty() {
                    return Ok(());
                }
                let first = (rec.b / DATA_BLOCK as u64) as usize;
                let last = ((end - 1) / DATA_BLOCK as u64) as usize;
                let need = (first..=last).filter(|&b| n.blocks[b] == 0).count();
                if need > self.free_blocks() { Err(E_FULL) } else { Ok(()) }
            }
            REC_TRUNC => {
                let n = self.node(rec.ino)?;
                if n.kind != KIND_FILE || rec.b > FILE_MAX { Err(E_INVAL) } else { Ok(()) }
            }
            REC_UNLINK => {
                let n = self.node(rec.ino)?;
                if rec.ino == ROOT {
                    return Err(E_INVAL);
                }
                if n.kind == KIND_DIR && self.inodes[..self.count].iter().any(|c| c.parent == rec.ino) {
                    return Err(E_NOTEMPTY);
                }
                Ok(())
            }
            _ => Err(E_INVAL),
        }
    }

    fn alloc_block(&mut self) -> u16 {
        for (w, word) in self.used.iter_mut().enumerate() {
            if *word != !0 {
                let bit = (!*word).trailing_zeros() as usize;
                *word |= 1 << bit;
                let b = w * 64 + bit;
                self.data[b] = [0; DATA_BLOCK];
                return b as u16 + 1;
            }
        }
        unreachable!("checked: a free block")
    }

    fn free_block(&mut self, b: u16) {
        let i = b as usize - 1;
        self.used[i / 64] &= !(1 << (i % 64));
    }

    /// Make the change `rec` describes (`check` said it applies).
    fn apply(&mut self, rec: &Record) {
        match rec.kind {
            REC_MKNOD => {
                let mut n = Inode { ino: rec.ino, parent: rec.a, kind: rec.b as u8, ..Inode::EMPTY };
                n.name[..rec.data.len()].copy_from_slice(rec.data);
                n.name_len = rec.data.len() as u8;
                self.inodes[self.count] = n;
                self.count += 1;
                self.next_ino = self.next_ino.max(rec.ino + 1);
            }
            REC_WRITE => {
                let s = self.slot(rec.ino).unwrap();
                let mut off = rec.b as usize;
                let mut src = rec.data;
                while !src.is_empty() {
                    let bi = off / DATA_BLOCK;
                    if self.inodes[s].blocks[bi] == 0 {
                        self.inodes[s].blocks[bi] = self.alloc_block();
                    }
                    let blk = self.inodes[s].blocks[bi] as usize - 1;
                    let at = off % DATA_BLOCK;
                    let n = src.len().min(DATA_BLOCK - at);
                    self.data[blk][at..at + n].copy_from_slice(&src[..n]);
                    off += n;
                    src = &src[n..];
                }
                let size = &mut self.inodes[s].size;
                *size = (*size).max(off as u32);
            }
            REC_TRUNC => {
                let s = self.slot(rec.ino).unwrap();
                let new = rec.b as usize;
                if new < self.inodes[s].size as usize {
                    // Free the blocks past the end; zero the tail of the
                    // last one, so growing the file again reads zeroes.
                    for bi in new.div_ceil(DATA_BLOCK)..FILE_BLOCKS {
                        let b = core::mem::take(&mut self.inodes[s].blocks[bi]);
                        if b != 0 {
                            self.free_block(b);
                        }
                    }
                    let b = if new % DATA_BLOCK != 0 { self.inodes[s].blocks[new / DATA_BLOCK] } else { 0 };
                    if b != 0 {
                        self.data[b as usize - 1][new % DATA_BLOCK..].fill(0);
                    }
                }
                self.inodes[s].size = new as u32;
            }
            REC_UNLINK => {
                let s = self.slot(rec.ino).unwrap();
                for bi in 0..FILE_BLOCKS {
                    let b = self.inodes[s].blocks[bi];
                    if b != 0 {
                        self.free_block(b);
                    }
                }
                self.inodes.copy_within(s + 1..self.count, s);
                self.count -= 1;
                self.inodes[self.count] = Inode::EMPTY;
            }
            _ => unreachable!(),
        }
    }

    /// Write `rec` at the head of the log, compacting first if it doesn't
    /// fit.
    fn log(&mut self, d: &mut impl Disk, rec: &Record) -> Result<(), u64> {
        let n = record_pieces(rec.data.len());
        if self.head + n > self.region_pieces {
            self.compact(d)?;
            if self.head + n > self.region_pieces {
                return Err(E_FULL);
            }
        }
        let base = self.region_base(self.sb.region);
        let mut head = self.head;
        self.put(d, base, &mut head, self.sb.seq as u32, rec)?;
        self.head = head;
        self.records += 1;
        Ok(())
    }

    /// Check, log, apply: the change is on the disk before it is visible.
    fn commit(&mut self, d: &mut impl Disk, rec: &Record) -> Result<(), u64> {
        self.check(rec)?;
        self.log(d, rec)?;
        self.apply(rec);
        Ok(())
    }

    /// Write `rec` for epoch `epoch` at piece `*pos` of the region at
    /// `base`, if it fits; advance `*pos`.
    fn put(&self, d: &mut impl Disk, base: u64, pos: &mut u64, epoch: u32, rec: &Record) -> Result<(), u64> {
        let n = record_pieces(rec.data.len());
        if *pos + n > self.region_pieces {
            return Err(E_FULL);
        }
        let mut buf = [0u8; RECORD_MAX];
        encode(rec, epoch, &mut buf);
        for i in 0..n {
            d.write(base + *pos + i, (&buf[i as usize * PIECE..][..PIECE]).try_into().unwrap())?;
        }
        *pos += n;
        Ok(())
    }

    /// Write the whole volume into the spare region under a new epoch, then
    /// switch to it with one superblock write. Nothing changes in memory or
    /// in the live region until then, so a failure (or a crash) on the way
    /// leaves the volume as it was.
    pub fn compact(&mut self, d: &mut impl Disk) -> Result<(), u64> {
        let new = Super { seq: self.sb.seq + 1, region: 1 - self.sb.region, next_ino: self.next_ino, ..self.sb };
        let (base, epoch) = (self.region_base(new.region), new.seq as u32);
        let mut pos = 0;
        let mut records = 0;
        for i in &self.inodes[1..self.count] {
            let mknod = Record { kind: REC_MKNOD, ino: i.ino, a: i.parent, b: i.kind as u64, data: i.name() };
            self.put(d, base, &mut pos, epoch, &mknod)?;
            records += 1;
            let size = i.size as usize;
            let mut written = 0;
            for bi in 0..size.div_ceil(DATA_BLOCK) {
                if i.blocks[bi] == 0 {
                    continue; // a hole
                }
                let off = bi * DATA_BLOCK;
                let len = (size - off).min(DATA_BLOCK);
                let data = &self.data[i.blocks[bi] as usize - 1][..len];
                self.put(d, base, &mut pos, epoch, &Record { kind: REC_WRITE, ino: i.ino, a: 0, b: off as u64, data })?;
                records += 1;
                written = off + len;
            }
            if written < size {
                let trunc = Record { kind: REC_TRUNC, ino: i.ino, a: 0, b: size as u64, data: &[] };
                self.put(d, base, &mut pos, epoch, &trunc)?;
                records += 1;
            }
        }
        // The region's old records carry an older epoch and end the replay
        // anyway; a zeroed piece makes the end plain.
        if pos < self.region_pieces {
            d.write(base + pos, &[0; PIECE])?;
        }
        d.write(new.slot(), &new.encode())?;
        self.sb = new;
        self.head = pos;
        self.records = records;
        self.compactions += 1;
        Ok(())
    }

    // --- Reading -----------------------------------------------------------

    fn child(&self, dir: u32, name: &[u8]) -> Option<u32> {
        self.inodes[1..self.count].iter().find(|i| i.parent == dir && i.name() == name).map(|i| i.ino)
    }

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
            KIND_DIR => self.inodes[1..self.count].iter().filter(|c| c.parent == ino).count() as u64,
            _ => n.size as u64,
        };
        Ok(Stat { ino, kind: n.kind, size })
    }

    /// Entry `index` of directory `dir`, in creation order: its name and
    /// what `stat` says about it. E_NOENT past the last one.
    pub fn entry(&self, dir: u32, index: u64) -> Result<(&[u8], Stat), u64> {
        if self.node(dir)?.kind != KIND_DIR {
            return Err(E_INVAL);
        }
        let c = self.inodes[1..self.count].iter().filter(|c| c.parent == dir).nth(index as usize).ok_or(E_NOENT)?;
        Ok((c.name(), self.stat(c.ino)?))
    }

    /// Read file `ino` from `off` into `buf`; returns the bytes read (0 at
    /// the end).
    pub fn read(&self, ino: u32, off: u64, buf: &mut [u8]) -> Result<usize, u64> {
        let n = self.node(ino)?;
        if n.kind != KIND_FILE {
            return Err(E_INVAL);
        }
        let size = n.size as u64;
        if off >= size {
            return Ok(0);
        }
        let len = buf.len().min((size - off) as usize);
        let mut done = 0;
        while done < len {
            let at = off as usize + done;
            let (bi, o) = (at / DATA_BLOCK, at % DATA_BLOCK);
            let k = (len - done).min(DATA_BLOCK - o);
            match n.blocks[bi] {
                0 => buf[done..done + k].fill(0),
                b => buf[done..done + k].copy_from_slice(&self.data[b as usize - 1][o..o + k]),
            }
            done += k;
        }
        Ok(len)
    }

    // --- Changing ----------------------------------------------------------

    /// Make a file or directory called `name` in directory `dir`; returns
    /// its inode number.
    pub fn create(&mut self, d: &mut impl Disk, dir: u32, name: &[u8], kind: u8) -> Result<u32, u64> {
        let ino = self.next_ino;
        if ino == u32::MAX {
            return Err(E_FULL);
        }
        self.commit(d, &Record { kind: REC_MKNOD, ino, a: dir, b: kind as u64, data: name })?;
        Ok(ino)
    }

    /// Write `data` to file `ino` at `off`, in records of at most
    /// `RECORD_DATA` bytes (each one atomic, the whole not).
    pub fn write(&mut self, d: &mut impl Disk, ino: u32, off: u64, data: &[u8]) -> Result<(), u64> {
        if data.is_empty() {
            return self.check(&Record { kind: REC_WRITE, ino, a: 0, b: off, data });
        }
        for (i, chunk) in data.chunks(RECORD_DATA).enumerate() {
            let at = off.checked_add((i * RECORD_DATA) as u64).ok_or(E_INVAL)?;
            self.commit(d, &Record { kind: REC_WRITE, ino, a: 0, b: at, data: chunk })?;
        }
        Ok(())
    }

    /// Append `data` to file `ino`.
    pub fn append(&mut self, d: &mut impl Disk, ino: u32, data: &[u8]) -> Result<(), u64> {
        let size = self.node(ino)?.size as u64;
        self.write(d, ino, size, data)
    }

    pub fn truncate(&mut self, d: &mut impl Disk, ino: u32, size: u64) -> Result<(), u64> {
        self.commit(d, &Record { kind: REC_TRUNC, ino, a: 0, b: size, data: &[] })
    }

    /// Remove a file or an empty directory.
    pub fn unlink(&mut self, d: &mut impl Disk, ino: u32) -> Result<(), u64> {
        self.commit(d, &Record { kind: REC_UNLINK, ino, a: 0, b: 0, data: &[] })
    }

    pub fn info(&self) -> Info {
        let nodes = &self.inodes[1..self.count];
        let files = nodes.iter().filter(|i| i.kind == KIND_FILE);
        Info {
            pieces: self.sb.pieces,
            region: self.sb.region,
            region_pieces: self.region_pieces,
            head: self.head,
            seq: self.sb.seq,
            records: self.records,
            files: files.clone().count() as u64,
            dirs: nodes.iter().filter(|i| i.kind == KIND_DIR).count() as u64,
            bytes: files.map(|i| i.size as u64).sum(),
            blocks_used: (DATA_BLOCKS - self.free_blocks()) as u64,
            next_ino: self.next_ino,
            compactions: self.compactions,
            formatted: self.formatted,
            replayed: self.replayed,
            stop: self.stop,
            stop_at: self.stop_at,
        }
    }
}
