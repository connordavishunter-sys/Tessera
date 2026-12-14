//! The NVMe driver. It resets the first NVMe controller, reads what the
//! controller and its first namespace say about themselves, and serves the
//! disk through `ulib::disk` (`PROTO_DISK`): reads of the whole disk, and
//! reads and writes of the kiln data partition, if the disk has one.
//!
//! It writes nowhere else, three times over: `ulib::disk` writes only the
//! kiln partition, through the PART labels, which are refused past its end;
//! every command goes through `submit`, which refuses anything
//! `abi::nvme::allowed` doesn't let through (Identify, the number of queues,
//! creating and deleting I/O queues, Read, and Write inside the partition's
//! blocks, which it is given as the only writable range); and the one place
//! that builds a Write is `transfer`. A disk without a kiln partition is
//! never written at all.
//!
//! Commands are waited for by watching the completion queue; the controller
//! also interrupts (MSI, or MSI-X through the kernel's table), and the
//! report counts those interrupts, which shows they arrive.
#![no_std]
#![no_main]

use abi::nvme::*;
use abi::pci::*;
use core::fmt::Write;
use core::sync::atomic::{Ordering, fence};
use ulib::disk::{Device, Disk, Fail, Line, NO_DEVICE, Page, Range, Size, State, serve, until};
use ulib::*;

ulib::entry!(main);

/// Entries in each queue (one page of submissions).
const ENTRIES: u16 = 64;
/// How long a command may take.
const COMMAND_MS: u64 = 2000;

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
}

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
}

impl Device for Ctrl {
    const NAME: &'static str = "nvme";
    const NONE: &'static str = "no NVMe controller";
    const KIND: &'static str = "NVMe";
    const HEAD_LINES: usize = 2;

    fn block_size(&self) -> u64 {
        self.ns.block_size as u64
    }

    fn blocks(&self) -> u64 {
        self.ns.blocks
    }

    /// The only place a Write is built; `submit` sends it only inside
    /// `writable`.
    fn transfer(&mut self, lba: u64, n: u32, pa: u64, write: bool, writable: Option<Range>) -> Result<(), u64> {
        let c = if write { Command::write(self.nsid, lba, n, pa, 0) } else { Command::read(self.nsid, lba, n, pa, 0) };
        let writable = writable.filter(|_| write).map(|w| Writable { nsid: self.nsid, first: w.first, last: w.last });
        Self::submit(self.regs, self.stride, &mut self.io, c, writable).map(|_| ()).map_err(|_| E_IO)
    }

    fn interrupt(&mut self, m: &Message) -> bool {
        let mine = self.irq.is_some_and(|b| m.badge == IRQ_BADGE | b);
        self.interrupts += mine as u64;
        mine
    }

    fn model(&self, out: &mut Line) {
        let _ = write!(out, "{}", self.id.model());
    }

    fn head(&self, n: usize, out: &mut Line) {
        if n == 0 {
            let _ = write!(out, "nvme: {} {}, firmware {}, NVMe {}.{}, ", ShowBdf(self.bdf), self.id.model(), self.id.firmware(), self.version.0, self.version.1);
            let _ = match self.irq {
                Some(_) => write!(out, "{}, {} interrupt{}", if self.msix { "MSI-X" } else { "MSI" }, self.interrupts, if self.interrupts == 1 { "" } else { "s" }),
                None => write!(out, "polled"),
            };
        } else {
            let _ = write!(out, "nvme: namespace {}: {} blocks of {} bytes ({})", self.nsid, self.ns.blocks, self.ns.block_size, Size(self.ns.bytes()));
        }
    }
}

fn start(index: u64, info: PciInfo) -> Result<Disk<Ctrl>, Fail> {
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
    Ok(Disk::new(c, buf))
}

fn main() {
    console::set_output(H_NVME_CONSOLE);
    let mut info = PciInfo::default();
    let mut i = 0;
    let mut state: State<Ctrl> = Err((NO_DEVICE, Fail("", 0)));
    while pci_info(i, &mut info) == 0 {
        if (info.class, info.subclass, info.progif) == (0x01, 0x08, 0x02) {
            state = start(i, info).map_err(|f| (info.bdf, f));
            break;
        }
        i += 1;
    }
    // One line at boot (the screen is small); `nvme` in glaze shows it all.
    serve(state)
}
