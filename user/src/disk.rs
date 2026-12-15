//! Disk drivers' common part: everything a driver for a whole disk does
//! that doesn't depend on how it talks to the device. The NVMe driver and
//! the virtio block driver each supply a `Device` (move blocks between the
//! disk and a page of DMA memory, and say what the device is), and this
//! does the rest: the GUID partition table, finding the kiln data
//! partition, the buffers clients lend, the report, and serving
//! `proto::disk::PROTOCOL`.
//!
//! What may be written is decided here once: the kiln data partition's
//! blocks, as a `Range` the device is handed with every write. The only
//! labels that write (the PART ones) address the partition and are refused
//! past its end, and each device checks the range again where it builds the
//! command (`abi::nvme::allowed`, `abi::virtio::blk_allowed`). A disk
//! without a kiln partition is never written.

use crate::*;
use abi::fs::PIECE;
use abi::gpt::{self, Header, Partition};
use core::fmt::Write;

pub use crate::virtio::Fail;

/// Gaps smaller than this aren't reported as free space.
const FREE_MIN_BYTES: u64 = 1 << 20;
pub const MAX_PARTS: usize = 32;
/// Pages for the partition entries (up to `gpt::MAX_ENTRIES` of 512 bytes).
const ENTRY_PAGES: u64 = (gpt::MAX_ENTRIES as u64 * 512).div_ceil(4096);
/// Clients that may have a buffer lent at once.
const MAX_LENT: usize = 4;

/// The blocks a write may touch, `first..=last` (the device's own blocks).
#[derive(Clone, Copy, Debug)]
pub struct Range {
    pub first: u64,
    pub last: u64,
}

/// A page of DMA memory: where this task sees it, and where the device does.
#[derive(Clone, Copy)]
pub struct Page {
    pub va: u64,
    pub pa: u64,
}

impl Page {
    pub fn zero(&self) {
        unsafe { core::ptr::write_bytes(self.va as *mut u8, 0, 4096) }
    }
    pub fn bytes(&self) -> &'static [u8; 4096] {
        unsafe { &*(self.va as *const [u8; 4096]) }
    }
}

/// What a disk driver knows about its device.
pub trait Device {
    /// How the driver signs what it prints: "nvme".
    const NAME: &'static str;
    /// The report's line when there is no such device: "no NVMe controller".
    const NONE: &'static str;
    /// The device's kind in the report's line when setting it up failed.
    const KIND: &'static str;
    /// Lines `head` writes, before the partition table.
    const HEAD_LINES: usize;

    /// Bytes in a logical block: 512 to 4096, a power of two.
    fn block_size(&self) -> u64;
    /// Logical blocks on the disk.
    fn blocks(&self) -> u64;
    /// Move `n` blocks from block `lba` between the disk and the memory at
    /// physical address `pa` (a write only if it lies inside `writable`),
    /// returning once the device is done: a write is then on the medium.
    fn transfer(&mut self, lba: u64, n: u32, pa: u64, write: bool, writable: Option<Range>) -> Result<(), u64>;
    /// Is `m` the device's interrupt? (Counted if so.)
    fn interrupt(&mut self, m: &Message) -> bool;
    /// What it is, for the one line at boot: "QEMU NVMe Ctrl".
    fn model(&self, out: &mut Line);
    /// Line `n` (below `HEAD_LINES`) of the report: the device, then its
    /// size. The last one is followed by what was read and written.
    fn head(&self, n: usize, out: &mut Line);
}

/// Wait up to `ms` for `f`, checking often, and yielding in between.
pub fn until(ms: u64, mut f: impl FnMut() -> bool) -> bool {
    let end = now_ns() + ms * 1_000_000;
    loop {
        for _ in 0..256 {
            if f() {
                return true;
            }
            core::hint::spin_loop();
        }
        if now_ns() > end {
            return f();
        }
        yield_now();
    }
}

type Table = (Header, [Option<Partition>; MAX_PARTS], usize);

/// A disk: its device, a page for reads and writes, and its partitions.
pub struct Disk<D: Device> {
    pub dev: D,
    buf: Page,
    /// The block in `buf`, if any.
    cached: Option<u64>,
    pub reads: u64,
    pub writes: u64,
    pub table: Result<Table, gpt::Error>,
    /// The kiln data partition, the one range writes may touch, and its
    /// number.
    pub kiln: Option<(Range, u32)>,
}

impl<D: Device> Disk<D> {
    /// Read the partition table through `dev`, with `buf` (a page of DMA
    /// memory) for its blocks, and find the first kiln data partition.
    pub fn new(dev: D, buf: Page) -> Disk<D> {
        let mut d = Disk { dev, buf, cached: None, reads: 0, writes: 0, table: Err(gpt::Error::NoSignature), kiln: None };
        d.table = d.read_table();
        if let Ok((_, parts, count)) = &d.table {
            let found = parts[..(*count).min(MAX_PARTS)].iter().flatten().find(|p| p.kind == gpt::KILN_DATA && p.first <= p.last);
            if let Some(p) = found {
                d.kiln = Some((Range { first: p.first, last: p.last }, p.number));
            }
        }
        d
    }

    /// Read block `lba` into `buf`.
    fn read_block(&mut self, lba: u64) -> u64 {
        if self.cached == Some(lba) {
            return 0;
        }
        self.cached = None;
        if lba >= self.dev.blocks() {
            return E_INVAL;
        }
        match self.dev.transfer(lba, 1, self.buf.pa, false, None) {
            Ok(()) => {
                self.reads += 1;
                self.cached = Some(lba);
                0
            }
            Err(_) => E_IO,
        }
    }

    /// Read `out.len()` bytes at byte `at`, block by block.
    fn read_bytes(&mut self, mut at: u64, out: &mut [u8]) -> u64 {
        let bs = self.dev.block_size();
        let mut done = 0;
        while done < out.len() {
            let r = self.read_block(at / bs);
            if r != 0 {
                return r;
            }
            let inner = (at % bs) as usize;
            let n = (bs as usize - inner).min(out.len() - done);
            out[done..done + n].copy_from_slice(&self.buf.bytes()[inner..inner + n]);
            done += n;
            at += n as u64;
        }
        0
    }

    /// Write the block in `buf` to `lba`, which must be in the kiln
    /// partition (the device refuses anything else).
    fn write_block(&mut self, lba: u64) -> u64 {
        let writable = self.kiln.map(|k| k.0);
        match self.dev.transfer(lba, 1, self.buf.pa, true, writable) {
            Ok(()) => {
                self.writes += 1;
                self.cached = Some(lba); // buf holds what is on the disk
                0
            }
            Err(_) => {
                self.cached = None; // who knows what the block holds now
                E_IO
            }
        }
    }

    /// The kiln partition's size in whole `proto::disk::BLOCK`s.
    fn part_blocks(&self) -> u64 {
        self.kiln.map_or(0, |(w, _)| (w.last - w.first + 1) * self.dev.block_size() / proto::disk::BLOCK as u64)
    }

    /// Move block `block` of the kiln partition between the disk and the
    /// `proto::disk::BLOCK` bytes at `mem` (a lent buffer), through `buf`: one
    /// command for the whole block, so a write lands whole or not at all.
    fn part_block(&mut self, block: u64, mem: *mut u8, write: bool) -> u64 {
        let Some((w, _)) = self.kiln else { return E_NOENT };
        if block >= self.part_blocks() {
            return E_INVAL;
        }
        let per = (proto::disk::BLOCK as u64 / self.dev.block_size()) as u32;
        let lba = w.first + block * per as u64;
        self.cached = None; // buf will hold several blocks, or a half-written one
        if write {
            unsafe { core::ptr::copy_nonoverlapping(mem, self.buf.va as *mut u8, proto::disk::BLOCK) };
        }
        match self.dev.transfer(lba, per, self.buf.pa, write, write.then_some(w)) {
            Ok(()) => {
                if write {
                    self.writes += per as u64;
                } else {
                    self.reads += per as u64;
                    unsafe { core::ptr::copy_nonoverlapping(self.buf.va as *const u8, mem, proto::disk::BLOCK) };
                }
                0
            }
            Err(_) => E_IO,
        }
    }

    /// The kiln partition's size in pieces.
    fn part_pieces(&self) -> u64 {
        self.kiln.map_or(0, |(w, _)| (w.last - w.first + 1) * self.dev.block_size() / PIECE as u64)
    }

    /// Where piece `piece` of the kiln partition is: its block, and its
    /// offset in the block.
    fn part_piece(&self, piece: u64) -> Result<(u64, usize), u64> {
        let Some((w, _)) = self.kiln else { return Err(E_NOENT) };
        if piece >= self.part_pieces() {
            return Err(E_INVAL);
        }
        let bs = self.dev.block_size();
        let at = piece * PIECE as u64;
        Ok((w.first + at / bs, (at % bs) as usize))
    }

    fn part_read(&mut self, piece: u64, out: &mut [u8; PIECE]) -> u64 {
        let (lba, off) = match self.part_piece(piece) {
            Ok(x) => x,
            Err(e) => return e,
        };
        let r = self.read_block(lba);
        if r == 0 {
            out.copy_from_slice(&self.buf.bytes()[off..off + PIECE]);
        }
        r
    }

    /// Write one piece: read its block (unless it is in `buf` already),
    /// change the piece, write the block back. A block is written whole
    /// or not at all, so the other pieces in it are never torn.
    fn part_write(&mut self, piece: u64, data: &[u8]) -> u64 {
        let (lba, off) = match self.part_piece(piece) {
            Ok(x) => x,
            Err(e) => return e,
        };
        if data.len() != PIECE {
            return E_INVAL;
        }
        let r = self.read_block(lba);
        if r != 0 {
            return r;
        }
        unsafe { core::ptr::copy_nonoverlapping(data.as_ptr(), (self.buf.va as *mut u8).add(off), PIECE) };
        self.write_block(lba)
    }

    fn read_table(&mut self) -> Result<Table, gpt::Error> {
        let bs = self.dev.block_size();
        let mut sector = [0u8; 512];
        if self.read_bytes(bs, &mut sector) != 0 {
            return Err(gpt::Error::Header);
        }
        let h = Header::parse(&sector, self.dev.blocks())?;
        let bytes = h.entries_bytes();
        let base = mem_alloc(ENTRY_PAGES);
        if is_err(base) {
            return Err(gpt::Error::Header);
        }
        let entries = unsafe { core::slice::from_raw_parts_mut(base as *mut u8, bytes) };
        let r = self.read_bytes(h.entries_lba * bs, entries);
        let checked = if r == 0 { h.check_entries(entries) } else { Err(gpt::Error::Header) };
        let mut parts = [None; MAX_PARTS];
        let mut n = 0;
        if checked.is_ok() {
            for i in 0..h.entries {
                if let Some(p) = Partition::parse(&h, entries, i) {
                    if n < MAX_PARTS {
                        parts[n] = Some(p);
                    }
                    n += 1;
                }
            }
        }
        checked.map(|_| (h, parts, n))
    }
}

/// A size in bytes, as "953.9 GiB", "256.0 MiB" or "512 bytes".
pub struct Size(pub u64);

impl core::fmt::Display for Size {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let mut s = Line::new();
        let units = [("TiB", 40), ("GiB", 30), ("MiB", 20), ("KiB", 10)];
        match units.iter().find(|u| self.0 >= 1 << u.1) {
            Some(&(name, shift)) => {
                let whole = self.0 >> shift;
                let tenth = (self.0 - (whole << shift)) * 10 >> shift;
                let _ = write!(s, "{}.{} {}", whole, tenth, name);
            }
            None => {
                let _ = write!(s, "{} bytes", self.0);
            }
        }
        f.pad(s.as_str()) // so widths like {:>10} work
    }
}

/// A line of text, at most one message's data.
pub struct Line {
    pub buf: [u8; MSG_DATA],
    pub len: usize,
}

impl Line {
    pub fn new() -> Line {
        Line { buf: [0; MSG_DATA], len: 0 }
    }
    pub fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
    }
}

impl Default for Line {
    fn default() -> Self {
        Line::new()
    }
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(MSG_DATA - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

/// A driver's state: its disk, or the device's PCI address and why it
/// couldn't be used (`NO_DEVICE` for none).
pub type State<D> = Result<Disk<D>, (u16, Fail)>;
/// The address in `State` when there is no device at all.
pub const NO_DEVICE: u16 = 0xFFFF;

const EMPTY: Partition = Partition { number: 0, kind: [0; 16], guid: [0; 16], first: 0, last: 0, attributes: 0, name: [0; 36], name_len: 0 };

/// What the driver found, in one line, to print at boot.
pub fn summary<D: Device>(state: &State<D>, out: &mut Line) {
    let c = match state {
        Ok(c) => c,
        Err(_) => {
            report(state, 0, out);
            return;
        }
    };
    let bs = c.dev.block_size();
    let _ = write!(out, "{}: ready: ", D::NAME);
    c.dev.model(out);
    let _ = write!(out, ", {}, ", Size(c.dev.blocks() * bs));
    match &c.table {
        Err(e) => {
            let _ = write!(out, "{}", e.text());
        }
        Ok((h, parts, count)) => {
            let shown = (*count).min(MAX_PARTS);
            let list = listed(&parts[..shown]);
            let mut free = 0;
            gpt::free_space(h, &list[..shown], FREE_MIN_BYTES.div_ceil(bs), |a, b| free = free.max(b - a + 1));
            let _ = write!(out, "GPT with {} partition{}, largest free space {}", count, if *count == 1 { "" } else { "s" }, Size(free * bs));
            if let Some((_, n)) = c.kiln {
                let _ = write!(out, ", kiln data on p{}", n);
            }
        }
    }
}

fn listed(shown: &[Option<Partition>]) -> [Partition; MAX_PARTS] {
    let mut list = [EMPTY; MAX_PARTS];
    for (i, p) in shown.iter().enumerate() {
        list[i] = p.unwrap();
    }
    list
}

/// Line `n` of the report; false past the end.
pub fn report<D: Device>(state: &State<D>, mut n: usize, out: &mut Line) -> bool {
    let c = match state {
        Err((bdf, f)) => {
            if n > 0 {
                return false;
            }
            if *bdf == NO_DEVICE {
                let _ = write!(out, "{}: {}", D::NAME, D::NONE);
            } else {
                let _ = write!(out, "{}: {} {}: FAILED: {}", D::NAME, abi::pci::ShowBdf(*bdf), D::KIND, f.0);
                if f.1 != 0 {
                    let _ = write!(out, " ({:#x})", f.1);
                }
            }
            return true;
        }
        Ok(c) => c,
    };
    let bs = c.dev.block_size();
    if n < D::HEAD_LINES {
        c.dev.head(n, out);
        if n == D::HEAD_LINES - 1 {
            let _ = write!(out, "; {} block{} read, ", c.reads, if c.reads == 1 { "" } else { "s" });
            let _ = match c.kiln {
                Some((_, n)) => write!(out, "{} written, all to p{} (kiln data)", c.writes, n),
                None => write!(out, "read-only (no kiln data partition)"),
            };
        }
        return true;
    }
    n -= D::HEAD_LINES;
    let (h, parts, count) = match &c.table {
        Err(e) => {
            if n > 0 {
                return false;
            }
            let _ = write!(out, "{}: {}", D::NAME, e.text());
            return true;
        }
        Ok(t) => t,
    };
    if n == 0 {
        let mut g = [0u8; 36];
        gpt::guid_text(&h.disk_guid, &mut g);
        let _ = write!(
            out,
            "{}: GPT, disk {}: {} partition{}{}",
            D::NAME,
            core::str::from_utf8(&g).unwrap_or("?"),
            count,
            if *count == 1 { "" } else { "s" },
            if *count > MAX_PARTS { " (the first ones shown)" } else { "" }
        );
        return true;
    }
    n -= 1;
    let shown: &[Option<Partition>] = &parts[..(*count).min(MAX_PARTS)];
    if let Some(Some(p)) = shown.get(n) {
        let _ = write!(
            out,
            "{}:   p{:<3} {:>10}-{:<10} {:>10}  {}",
            D::NAME,
            p.number,
            p.first,
            p.last,
            Size(p.blocks() * bs),
            gpt::kind_name(&p.kind)
        );
        if p.name_len > 0 {
            let _ = write!(out, " \"{}\"", p.name());
        }
        return true;
    }
    n -= shown.len();
    let list = listed(shown);
    let mut found = false;
    let mut k = 0;
    gpt::free_space(h, &list[..shown.len()], FREE_MIN_BYTES.div_ceil(bs), |a, b| {
        if k == n {
            let _ = write!(out, "{}:   free {:>10}-{:<10} {:>10}  (not a partition)", D::NAME, a, b, Size((b - a + 1) * bs));
            found = true;
        }
        k += 1;
    });
    found
}

/// A buffer a client lent (`proto::disk::PART_BUF`), mapped here, for its badge.
#[derive(Clone, Copy)]
struct Lent {
    badge: u64,
    va: u64,
    blocks: u64,
}

impl Lent {
    const NONE: Lent = Lent { badge: 0, va: 0, blocks: 0 };
}

/// Map the memory object in slot `h` as the buffer for `badge`'s block
/// calls, in place of the one it lent before. Returns its size in blocks.
/// Each client's buffer is its own: one client can't make another's reads
/// land in, or writes come from, memory it chose.
fn lend(lent: &mut [Lent; MAX_LENT], badge: u64, h: u64) -> u64 {
    let mut hi = HandleInfo::default();
    if h == 0 || handle_info(h, &mut hi) != 0 || hi.kind != HANDLE_MEMORY {
        return E_BADHANDLE;
    }
    if hi.rights & R_MEM_WRITE == 0 || hi.badge == 0 || hi.badge > proto::disk::BUF_PAGES {
        return E_INVAL; // reads write into it
    }
    let slot = match lent.iter().position(|l| l.va != 0 && l.badge == badge) {
        Some(i) => i,
        None => match lent.iter().position(|l| l.va == 0) {
            Some(i) => i,
            None => return E_NOSPACE,
        },
    };
    let va = mem_map(h);
    if is_err(va) {
        return va;
    }
    if lent[slot].va != 0 {
        mem_unmap(lent[slot].va);
    }
    let blocks = hi.badge * 4096 / proto::disk::BLOCK as u64;
    lent[slot] = Lent { badge, va, blocks };
    blocks
}

/// Print the one line at boot, then serve `proto::disk::PROTOCOL` on `service()` for
/// good.
pub fn serve<D: Device>(mut state: State<D>) -> ! {
    let mut line = Line::new();
    summary(&state, &mut line);
    println!("{}", line.as_str());

    let mut lent = [Lent::NONE; MAX_LENT];
    let mut m = Message::new(0);
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) {
            continue;
        }
        if r == 0 || m.badge & IRQ_BADGE != 0 {
            if let Ok(c) = state.as_mut() {
                c.dev.interrupt(&m);
            }
            continue;
        }
        // Lending maps the handle, so it comes before they are closed.
        let lent_now = (m.label == proto::disk::PART_BUF).then(|| lend(&mut lent, m.badge, m.handles[0] as u64));
        for &h in m.handles.iter().filter(|&&h| h != 0) {
            handle_close(h as u64); // a lent buffer stays mapped
        }
        m.handles = [0, 0];
        m.label = match m.label {
            proto::disk::CRASH => unsafe {
                core::ptr::read_volatile(0x10 as *const u8); // page 0 is never mapped
                0
            },
            proto::disk::LIST => {
                let mut line = Line::new();
                if report(&state, m.args[0] as usize, &mut line) {
                    m.data = line.buf;
                    m.len = line.len as u64;
                    0
                } else {
                    m.len = 0;
                    E_INVAL
                }
            }
            proto::disk::PART_INFO => match state.as_mut() {
                Err(_) => E_UNSUPPORTED,
                Ok(c) => match c.kiln {
                    None => E_NOENT,
                    Some((_, n)) => {
                        let info = proto::block::Info { pieces: c.part_pieces(), piece_size: PIECE as u64, flags: proto::block::PERSISTENT };
                        proto::disk::PartInfo { info, partition: n as u64 }.put(&mut m);
                        0
                    }
                },
            },
            proto::disk::PART_BUF => match lent_now {
                Some(r) if !is_err(r) => {
                    m.args[0] = r;
                    0
                }
                Some(e) => e,
                None => E_INVAL,
            },
            proto::disk::PART_READ_BLOCKS | proto::disk::PART_WRITE_BLOCKS => match state.as_mut() {
                Err(_) => E_UNSUPPORTED,
                Ok(c) => {
                    let write = m.label == proto::disk::PART_WRITE_BLOCKS;
                    m.len = 0;
                    match lent.iter().find(|l| l.va != 0 && l.badge == m.badge) {
                        None => E_BADHANDLE,
                        Some(l) => {
                            let [first, n, at, _] = m.args;
                            let fits = |start: u64, size: u64| start.checked_add(n).is_some_and(|end| end <= size);
                            if n == 0 || !fits(first, c.part_blocks()) || !fits(at, l.blocks) {
                                if c.kiln.is_none() { E_NOENT } else { E_INVAL }
                            } else {
                                let mut r = 0;
                                for i in 0..n {
                                    let mem = (l.va + (at + i) * proto::disk::BLOCK as u64) as *mut u8;
                                    r = c.part_block(first + i, mem, write);
                                    if r != 0 {
                                        break;
                                    }
                                }
                                r
                            }
                        }
                    }
                }
            },
            proto::disk::PART_READ => match state.as_mut() {
                Err(_) => E_UNSUPPORTED,
                Ok(c) => {
                    let mut piece = [0u8; PIECE];
                    let r = c.part_read(m.args[0], &mut piece);
                    m.len = 0;
                    if r == 0 {
                        m.set_bytes(&piece);
                    }
                    r
                }
            },
            proto::disk::PART_WRITE => match state.as_mut() {
                Err(_) => E_UNSUPPORTED,
                Ok(c) => {
                    let r = c.part_write(m.args[0], m.bytes());
                    m.len = 0;
                    r
                }
            },
            proto::disk::READ => match state.as_mut() {
                Err(_) => {
                    m.len = 0;
                    E_UNSUPPORTED
                }
                Ok(c) => {
                    let bs = c.dev.block_size();
                    let at = m.args[0];
                    let len = (m.args[1] as usize).min(MSG_DATA).min((bs - at % bs) as usize);
                    m.len = 0;
                    m.args[0] = bs;
                    if at / bs >= c.dev.blocks() {
                        E_INVAL
                    } else {
                        let mut data = [0u8; MSG_DATA];
                        let r = c.read_bytes(at, &mut data[..len]);
                        if r == 0 {
                            m.data = data;
                            m.len = len as u64;
                        }
                        r
                    }
                }
            },
            _ => E_INVAL,
        };
        reply(r, &m);
    }
}
