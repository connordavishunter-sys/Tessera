//! The NVMe driver. It resets the first NVMe controller, reads what the
//! controller and its first namespace say about themselves and the disk's
//! GUID partition table, and serves reads of the whole disk (`PROTO_DISK`),
//! and reads and writes of the kiln data partition, if the disk has one.
//!
//! It writes nowhere else, three times over: the only labels that write
//! (`DISK_PART_WRITE`) address the kiln partition in pieces and are
//! refused past its end; every command goes through `submit`, which refuses
//! anything `abi::nvme::allowed` doesn't let through (Identify, the number
//! of queues, creating and deleting I/O queues, Read, and Write inside the
//! partition's blocks, which it is given as the only writable range); and
//! the one place that builds a Write is `write_block`. A disk without a
//! kiln partition is never written at all.
//!
//! Commands are waited for by watching the completion queue; the controller
//! also interrupts (MSI, or MSI-X through the kernel's table), and the
//! report counts those interrupts, which shows they arrive.
#![no_std]
#![no_main]

use abi::fs::PIECE;
use abi::gpt::{self, Header, Partition};
use abi::nvme::*;
use abi::pci::*;
use core::fmt::Write;
use core::sync::atomic::{Ordering, fence};
use ulib::*;

ulib::entry!(main);

/// Entries in each queue (one page of submissions).
const ENTRIES: u16 = 64;
/// How long a command may take.
const COMMAND_MS: u64 = 2000;
/// Gaps smaller than this aren't reported as free space.
const FREE_MIN_BYTES: u64 = 1 << 20;
const MAX_PARTS: usize = 32;
/// Pages for the partition entries (up to `gpt::MAX_ENTRIES` of 512 bytes).
const ENTRY_PAGES: u64 = (gpt::MAX_ENTRIES as u64 * 512).div_ceil(4096);

fn rd(va: u64) -> u32 {
    unsafe { core::ptr::read_volatile(va as *const u32) }
}
fn wr(va: u64, v: u32) {
    unsafe { core::ptr::write_volatile(va as *mut u32, v) }
}
fn rd64(va: u64) -> u64 {
    rd(va) as u64 | (rd(va + 4) as u64) << 32
}
fn wr64(va: u64, v: u64) {
    wr(va, v as u32);
    wr(va + 4, (v >> 32) as u32);
}

/// Wait up to `ms` for `f`, checking often.
fn until(ms: u64, mut f: impl FnMut() -> bool) -> bool {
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

#[derive(Clone, Copy)]
struct Page {
    va: u64,
    pa: u64,
}

impl Page {
    fn zero(&self) {
        unsafe { core::ptr::write_bytes(self.va as *mut u8, 0, 4096) }
    }
    fn bytes(&self) -> &'static [u8; 4096] {
        unsafe { &*(self.va as *const [u8; 4096]) }
    }
}

/// A submission queue and its completion queue.
struct Pair {
    qid: u16,
    kind: Queue,
    sq: Page,
    cq: Page,
    tail: u16,
    head: u16,
    phase: bool,
    cid: u16,
}

impl Pair {
    fn new(qid: u16, kind: Queue, sq: Page, cq: Page) -> Pair {
        sq.zero();
        cq.zero();
        Pair { qid, kind, sq, cq, tail: 0, head: 0, phase: true, cid: 0 }
    }
}

struct Ctrl {
    bdf: u16,
    regs: u64,
    stride: usize,
    version: (u16, u8),
    admin: Pair,
    io: Pair,
    /// The interrupt's badge bits, if it has one, and how many came.
    irq: Option<u64>,
    msix: bool,
    interrupts: u64,
    id: Controller,
    nsid: u32,
    ns: Namespace,
    /// One page for Identify data and reads.
    buf: Page,
    /// The block in `buf`, if any.
    cached: Option<u64>,
    reads: u64,
    writes: u64,
    table: Result<(Header, [Option<Partition>; MAX_PARTS], usize), gpt::Error>,
    /// The kiln data partition, the one range Writes may touch, and its
    /// number.
    kiln: Option<(Writable, u32)>,
}

/// Why a controller couldn't be used.
struct Fail(&'static str, u64);

impl Ctrl {
    /// Send `c` on `q` and wait for its completion. Writes may land only
    /// in `writable`.
    fn submit(regs: u64, stride: usize, q: &mut Pair, mut c: Command, writable: Option<Writable>) -> Result<Completion, Fail> {
        if !allowed(q.kind, &c, writable) {
            // Never reached by this driver's own commands; a bug here must
            // not become a write to someone's disk.
            return Err(Fail("refused a command that may only read, or write the kiln partition", c.opcode as u64));
        }
        q.cid = q.cid.wrapping_add(1);
        c.cid = q.cid;
        let slot = q.sq.va + q.tail as u64 * SQ_ENTRY as u64;
        for (i, d) in c.dwords().iter().enumerate() {
            wr(slot + 4 * i as u64, *d);
        }
        q.tail = (q.tail + 1) % ENTRIES;
        fence(Ordering::SeqCst);
        wr(regs + sq_doorbell(q.qid, stride) as u64, q.tail as u32);
        let mut done = None;
        let ok = until(COMMAND_MS, || {
            let e = q.cq.va + q.head as u64 * CQ_ENTRY as u64;
            let d = [rd(e), rd(e + 4), rd(e + 8), rd(e + 12)];
            let cqe = Completion::decode(d);
            if cqe.phase != q.phase {
                return false;
            }
            fence(Ordering::SeqCst);
            q.head = (q.head + 1) % ENTRIES;
            if q.head == 0 {
                q.phase = !q.phase;
            }
            wr(regs + cq_doorbell(q.qid, stride) as u64, q.head as u32);
            if cqe.cid == c.cid {
                done = Some(cqe);
                return true;
            }
            false // a stale completion: keep looking
        });
        match done {
            Some(cqe) if cqe.ok() => Ok(cqe),
            Some(cqe) => Err(Fail("the controller failed a command", (cqe.sct as u64) << 8 | cqe.sc as u64)),
            None if ok => Err(Fail("lost a completion", 0)),
            None => Err(Fail("a command timed out", c.opcode as u64)),
        }
    }

    fn admin(&mut self, c: Command) -> Result<Completion, Fail> {
        Self::submit(self.regs, self.stride, &mut self.admin, c, None)
    }

    /// Read block `lba` into `buf`.
    fn read_block(&mut self, lba: u64) -> u64 {
        if self.cached == Some(lba) {
            return 0;
        }
        self.cached = None;
        if lba >= self.ns.blocks {
            return E_INVAL;
        }
        let c = Command::read(self.nsid, lba, 1, self.buf.pa, 0);
        match Self::submit(self.regs, self.stride, &mut self.io, c, None) {
            Ok(_) => {
                self.reads += 1;
                self.cached = Some(lba);
                0
            }
            Err(_) => E_IO,
        }
    }

    /// Read `out.len()` bytes at byte `at`, block by block.
    fn read_bytes(&mut self, mut at: u64, out: &mut [u8]) -> u64 {
        let bs = self.ns.block_size as u64;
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

    /// Write the block in `buf` to `lba`: the only Write this driver
    /// builds, and `submit` sends it only inside the kiln partition.
    fn write_block(&mut self, lba: u64) -> u64 {
        let writable = self.kiln.map(|k| k.0);
        let c = Command::write(self.nsid, lba, 1, self.buf.pa, 0);
        match Self::submit(self.regs, self.stride, &mut self.io, c, writable) {
            Ok(_) => {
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

    /// The kiln partition's size in whole `DISK_BLOCK`s.
    fn part_blocks(&self) -> u64 {
        self.kiln.map_or(0, |(w, _)| (w.last - w.first + 1) * self.ns.block_size as u64 / DISK_BLOCK as u64)
    }

    /// Move block `block` of the kiln partition between the disk and the
    /// `DISK_BLOCK` bytes at `mem` (a lent buffer), through `buf`: one
    /// command for the whole block, so a write lands whole or not at all.
    fn part_block(&mut self, block: u64, mem: *mut u8, write: bool) -> u64 {
        let Some((w, _)) = self.kiln else { return E_NOENT };
        if block >= self.part_blocks() {
            return E_INVAL;
        }
        let per = (DISK_BLOCK / self.ns.block_size as usize) as u32;
        let lba = w.first + block * per as u64;
        self.cached = None; // buf will hold several blocks, or a half-written one
        let r = if write {
            unsafe { core::ptr::copy_nonoverlapping(mem, self.buf.va as *mut u8, DISK_BLOCK) };
            let c = Command::write(self.nsid, lba, per, self.buf.pa, 0);
            Self::submit(self.regs, self.stride, &mut self.io, c, Some(w))
        } else {
            let c = Command::read(self.nsid, lba, per, self.buf.pa, 0);
            Self::submit(self.regs, self.stride, &mut self.io, c, None)
        };
        match r {
            Ok(_) => {
                if write {
                    self.writes += per as u64;
                } else {
                    self.reads += per as u64;
                    unsafe { core::ptr::copy_nonoverlapping(self.buf.va as *const u8, mem, DISK_BLOCK) };
                }
                0
            }
            Err(_) => E_IO,
        }
    }

    /// The kiln partition's size in pieces.
    fn part_pieces(&self) -> u64 {
        self.kiln.map_or(0, |(w, _)| (w.last - w.first + 1) * self.ns.block_size as u64 / PIECE as u64)
    }

    /// Where piece `piece` of the kiln partition is: its block, and its
    /// offset in the block.
    fn part_piece(&self, piece: u64) -> Result<(u64, usize), u64> {
        let Some((w, _)) = self.kiln else { return Err(E_NOENT) };
        if piece >= self.part_pieces() {
            return Err(E_INVAL);
        }
        let bs = self.ns.block_size as u64;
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

    fn read_table(&mut self) -> Result<(Header, [Option<Partition>; MAX_PARTS], usize), gpt::Error> {
        let bs = self.ns.block_size as u64;
        let mut sector = [0u8; 512];
        if self.read_bytes(bs, &mut sector) != 0 {
            return Err(gpt::Error::Header);
        }
        let h = Header::parse(&sector, self.ns.blocks)?;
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

fn start(index: u64, info: PciInfo) -> Result<Ctrl, Fail> {
    let ok = |r: u64, why| if is_err(r) { Err(Fail(why, r)) } else { Ok(r) };
    ok(pci_claim(index), "can't claim it")?;
    // Power it up if the firmware left it in D3.
    let status = pci_config_read(index, STATUS as u64, 2) as u16;
    if let Some(pm) = find_capability(|o| pci_config_read(index, o as u64, 1) as u8, status, 0x01) {
        let pmcsr = pci_config_read(index, pm as u64 + 4, 2);
        if pmcsr & 3 != 0 {
            pci_config_write(index, pm as u64 + 4, 2, pmcsr & !3);
            sleep(10);
        }
    }
    let cmd = pci_config_read(index, COMMAND as u64, 2);
    ok(pci_config_write(index, COMMAND as u64, 2, cmd | (CMD_MEMORY | CMD_BUS_MASTER) as u64), "can't enable it")?;
    let regs = ok(pci_map_bar(index, 0), "can't map its registers")?;

    let cap = Cap::decode(rd64(regs + REG_CAP as u64));
    if !cap.nvm {
        return Err(Fail("it doesn't speak the NVM command set", 0));
    }
    if cap.page_min > 4096 {
        return Err(Fail("its smallest page is bigger than 4 KiB", cap.page_min));
    }
    if cap.max_entries < ENTRIES as u32 {
        return Err(Fail("its queues are too small", cap.max_entries as u64));
    }
    let version = version(rd(regs + REG_VS as u64));
    let wait = cap.timeout_ms.max(500);

    // Reset: disable, wait until it says so.
    let cc = rd(regs + REG_CC as u64);
    if cc & CC_EN != 0 {
        wr(regs + REG_CC as u64, cc & !CC_EN);
    }
    if !until(wait, || rd(regs + REG_CSTS as u64) & CSTS_RDY == 0) {
        return Err(Fail("it didn't stop", rd(regs + REG_CSTS as u64) as u64));
    }

    // Memory: admin SQ and CQ, I/O SQ and CQ, a data page.
    let mut dma = DmaBuf::default();
    ok(dma_alloc(5, &mut dma), "no DMA memory for it")?;
    let page = |n: u64| Page { va: dma.vaddr + n * 4096, pa: dma.paddr + n * 4096 };
    let admin = Pair::new(0, Queue::Admin, page(0), page(1));
    let io = Pair::new(1, Queue::Io, page(2), page(3));
    let buf = page(4);

    let aqa = (ENTRIES as u32 - 1) << 16 | (ENTRIES as u32 - 1);
    wr(regs + REG_AQA as u64, aqa);
    wr64(regs + REG_ASQ as u64, admin.sq.pa);
    wr64(regs + REG_ACQ as u64, admin.cq.pa);
    wr(regs + REG_CC as u64, CC_CONFIG);
    wr(regs + REG_CC as u64, CC_CONFIG | CC_EN);
    if !until(wait, || rd(regs + REG_CSTS as u64) & (CSTS_RDY | CSTS_CFS) != 0) {
        return Err(Fail("it didn't become ready", rd(regs + REG_CSTS as u64) as u64));
    }
    if rd(regs + REG_CSTS as u64) & CSTS_CFS != 0 {
        return Err(Fail("it reported a fatal error", 0));
    }

    let irq = pci_msi(index, H_SERVICE);
    let irq = (!is_err(irq)).then_some(irq);
    let msix = irq.is_some() && info.msi == 0;

    let mut c = Ctrl {
        bdf: info.bdf,
        regs,
        stride: cap.stride,
        version,
        admin,
        io,
        irq,
        msix,
        interrupts: 0,
        id: Controller { vendor: 0, model: [0; 40], firmware: [0; 8], mdts: 0, namespaces: 0 },
        nsid: 0,
        ns: Namespace { blocks: 0, block_size: 512, metadata: 0 },
        buf,
        cached: None,
        reads: 0,
        writes: 0,
        table: Err(gpt::Error::NoSignature),
        kiln: None,
    };

    c.admin(Command::identify(CNS_CONTROLLER, 0, buf.pa))?;
    c.id = Controller::parse(buf.bytes());
    buf.zero();
    c.admin(Command::identify(CNS_ACTIVE_NS, 0, buf.pa))?;
    c.nsid = first_namespace(buf.bytes()).ok_or(Fail("it has no active namespace", 0))?;
    c.admin(Command::identify(CNS_NAMESPACE, c.nsid, buf.pa))?;
    c.ns = Namespace::parse(buf.bytes()).ok_or(Fail("its namespace has a block size this driver can't use", 0))?;
    if c.ns.block_size > 4096 || c.ns.metadata != 0 {
        return Err(Fail("its namespace has a block size this driver can't use", c.ns.block_size as u64));
    }
    c.admin(Command::set_queues(1))?;
    c.admin(Command::create_cq(1, ENTRIES, c.io.cq.pa, 0))?;
    c.admin(Command::create_sq(1, ENTRIES, c.io.sq.pa, 1))?;
    c.table = c.read_table();
    // The first kiln data partition, if there is one, is the only place
    // this driver will write.
    if let Ok((_, parts, count)) = &c.table {
        let found = parts[..(*count).min(MAX_PARTS)].iter().flatten().find(|p| p.kind == gpt::KILN_DATA && p.first <= p.last);
        if let Some(p) = found {
            c.kiln = Some((Writable { nsid: c.nsid, first: p.first, last: p.last }, p.number));
        }
    }
    Ok(c)
}

struct Bdf(u16);

impl core::fmt::Display for Bdf {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(f, "{:02x}:{:02x}.{}", self.0 >> 8, (self.0 >> 3) & 31, self.0 & 7)
    }
}

/// A size in bytes, as "953.9 GiB", "256.0 MiB" or "512 bytes".
struct Size(u64);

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

struct Line {
    buf: [u8; MSG_DATA],
    len: usize,
}

impl Line {
    fn new() -> Line {
        Line { buf: [0; MSG_DATA], len: 0 }
    }
    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.buf[..self.len]).unwrap_or("?")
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

/// What the driver found, in one line.
fn summary(state: &Result<Ctrl, (u16, Fail)>, out: &mut Line) {
    let c = match state {
        Ok(c) => c,
        Err(_) => {
            report(state, 0, out);
            return;
        }
    };
    let bs = c.ns.block_size as u64;
    let _ = write!(out, "nvme: ready: {}, {}, ", c.id.model(), Size(c.ns.bytes()));
    match &c.table {
        Err(e) => {
            let _ = write!(out, "{}", e.text());
        }
        Ok((h, parts, count)) => {
            let mut list = [EMPTY; MAX_PARTS];
            let shown = (*count).min(MAX_PARTS);
            for (i, p) in parts[..shown].iter().enumerate() {
                list[i] = p.unwrap();
            }
            let mut free = 0;
            gpt::free_space(h, &list[..shown], FREE_MIN_BYTES.div_ceil(bs), |a, b| free = free.max(b - a + 1));
            let _ = write!(out, "GPT with {} partition{}, largest free space {}", count, if *count == 1 { "" } else { "s" }, Size(free * bs));
            if let Some((_, n)) = c.kiln {
                let _ = write!(out, ", kiln data on p{}", n);
            }
        }
    }
}

const EMPTY: Partition = Partition { number: 0, kind: [0; 16], guid: [0; 16], first: 0, last: 0, attributes: 0, name: [0; 36], name_len: 0 };

/// Line `n` of the report; false past the end.
fn report(state: &Result<Ctrl, (u16, Fail)>, mut n: usize, out: &mut Line) -> bool {
    let c = match state {
        Err((bdf, f)) => {
            if n > 0 {
                return false;
            }
            if *bdf == 0xFFFF {
                let _ = write!(out, "nvme: no NVMe controller");
            } else {
                let _ = write!(out, "nvme: {} NVMe: FAILED: {}", Bdf(*bdf), f.0);
                if f.1 != 0 {
                    let _ = write!(out, " ({:#x})", f.1);
                }
            }
            return true;
        }
        Ok(c) => c,
    };
    let bs = c.ns.block_size as u64;
    if n == 0 {
        let _ = write!(out, "nvme: {} {}, firmware {}, NVMe {}.{}, ", Bdf(c.bdf), c.id.model(), c.id.firmware(), c.version.0, c.version.1);
        match c.irq {
            Some(_) => {
                let _ = write!(out, "{}, {} interrupt{}", if c.msix { "MSI-X" } else { "MSI" }, c.interrupts, if c.interrupts == 1 { "" } else { "s" });
            }
            None => {
                let _ = write!(out, "polled");
            }
        }
        return true;
    }
    if n == 1 {
        let _ = write!(
            out,
            "nvme: namespace {}: {} blocks of {} bytes ({}); {} block{} read, ",
            c.nsid,
            c.ns.blocks,
            bs,
            Size(c.ns.bytes()),
            c.reads,
            if c.reads == 1 { "" } else { "s" }
        );
        let _ = match c.kiln {
            Some((_, n)) => write!(out, "{} written, all to p{} (kiln data)", c.writes, n),
            None => write!(out, "read-only (no kiln data partition)"),
        };
        return true;
    }
    n -= 2;
    let (h, parts, count) = match &c.table {
        Err(e) => {
            if n > 0 {
                return false;
            }
            let _ = write!(out, "nvme: {}", e.text());
            return true;
        }
        Ok(t) => t,
    };
    if n == 0 {
        let mut g = [0u8; 36];
        gpt::guid_text(&h.disk_guid, &mut g);
        let _ = write!(
            out,
            "nvme: GPT, disk {}: {} partition{}{}",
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
            "nvme:   p{:<3} {:>10}-{:<10} {:>10}  {}",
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
    let mut list = [EMPTY; MAX_PARTS];
    for (i, p) in shown.iter().enumerate() {
        list[i] = p.unwrap();
    }
    let mut found = false;
    let mut k = 0;
    gpt::free_space(h, &list[..shown.len()], FREE_MIN_BYTES.div_ceil(bs), |a, b| {
        if k == n {
            let _ = write!(out, "nvme:   free {:>10}-{:<10} {:>10}  (not a partition)", a, b, Size((b - a + 1) * bs));
            found = true;
        }
        k += 1;
    });
    found
}

/// A buffer a client lent (`DISK_PART_BUF`), mapped here, for its badge.
#[derive(Clone, Copy)]
struct Lent {
    badge: u64,
    va: u64,
    blocks: u64,
}

impl Lent {
    const NONE: Lent = Lent { badge: 0, va: 0, blocks: 0 };
}

/// Clients that may have a buffer lent at once.
const MAX_LENT: usize = 4;

/// Map the memory object in slot `h` as the buffer for `badge`'s block
/// calls, in place of the one it lent before. Returns its size in blocks.
/// Each client's buffer is its own: one client can't make another's reads
/// land in, or writes come from, memory it chose.
fn lend(lent: &mut [Lent; MAX_LENT], badge: u64, h: u64) -> u64 {
    let mut hi = HandleInfo::default();
    if h == 0 || handle_info(h, &mut hi) != 0 || hi.kind != HANDLE_MEMORY {
        return E_BADHANDLE;
    }
    if hi.rights & R_MEM_WRITE == 0 || hi.badge == 0 || hi.badge > DISK_BUF_PAGES {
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
    let blocks = hi.badge * 4096 / DISK_BLOCK as u64;
    lent[slot] = Lent { badge, va, blocks };
    blocks
}

fn main() {
    console::set_output(H_NVME_CONSOLE);
    let mut info = PciInfo::default();
    let mut i = 0;
    let mut state: Result<Ctrl, (u16, Fail)> = Err((0xFFFF, Fail("", 0)));
    while pci_info(i, &mut info) == 0 {
        if (info.class, info.subclass, info.progif) == (0x01, 0x08, 0x02) {
            state = start(i, info).map_err(|f| (info.bdf, f));
            break;
        }
        i += 1;
    }
    // One line at boot (the screen is small); `nvme` in glaze shows it all.
    let mut line = Line::new();
    summary(&state, &mut line);
    println!("{}", line.as_str());

    let mut lent = [Lent::NONE; MAX_LENT];
    let mut m = Message::new(0);
    loop {
        let r = recv(H_SERVICE, &mut m);
        if is_err(r) {
            continue;
        }
        if r == 0 || m.badge & IRQ_BADGE != 0 {
            if let Ok(c) = state.as_mut() {
                if c.irq.is_some_and(|b| m.badge == IRQ_BADGE | b) {
                    c.interrupts += 1;
                }
            }
            continue;
        }
        // Lending maps the handle, so it comes before they are closed.
        let lent_now = (m.label == DISK_PART_BUF).then(|| lend(&mut lent, m.badge, m.handles[0] as u64));
        for &h in m.handles.iter().filter(|&&h| h != 0) {
            handle_close(h as u64); // a lent buffer stays mapped
        }
        m.handles = [0, 0];
        m.label = match m.label {
            DISK_CRASH => unsafe {
                core::ptr::read_volatile(0x10 as *const u8); // page 0 is never mapped
                0
            },
            DISK_LIST => {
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
            DISK_PART_INFO => match state.as_mut() {
                Err(_) => E_UNSUPPORTED,
                Ok(c) => match c.kiln {
                    None => E_NOENT,
                    Some((_, n)) => {
                        m.args = [c.part_pieces(), PIECE as u64, BLK_PERSISTENT, n as u64];
                        0
                    }
                },
            },
            DISK_PART_BUF => match lent_now {
                Some(r) if !is_err(r) => {
                    m.args[0] = r;
                    0
                }
                Some(e) => e,
                None => E_INVAL,
            },
            DISK_PART_READ_BLOCKS | DISK_PART_WRITE_BLOCKS => match state.as_mut() {
                Err(_) => E_UNSUPPORTED,
                Ok(c) => {
                    let write = m.label == DISK_PART_WRITE_BLOCKS;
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
                                    let mem = (l.va + (at + i) * DISK_BLOCK as u64) as *mut u8;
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
            DISK_PART_READ => match state.as_mut() {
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
            DISK_PART_WRITE => match state.as_mut() {
                Err(_) => E_UNSUPPORTED,
                Ok(c) => {
                    let r = c.part_write(m.args[0], m.bytes());
                    m.len = 0;
                    r
                }
            },
            DISK_READ => match state.as_mut() {
                Err(_) => {
                    m.len = 0;
                    E_UNSUPPORTED
                }
                Ok(c) => {
                    let bs = c.ns.block_size as u64;
                    let at = m.args[0];
                    let len = (m.args[1] as usize).min(MSG_DATA).min((bs - at % bs) as usize);
                    m.len = 0;
                    m.args[0] = bs;
                    if at / bs >= c.ns.blocks {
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
