//! Driver for QEMU's `edu` device (`-device edu`), a teaching PCI device
//! with a few registers, MSI and a DMA engine. It shows what a user-space
//! PCI driver can do on kiln: claim the device, map its registers, get its
//! interrupts as messages and have it read and write DMA memory, all
//! without touching anything else.
//!
//! On a machine without the device it answers every request with
//! E_UNSUPPORTED. Speaks `proto::edu::PROTOCOL`:
//! - TEST runs a self-test and replies with a report;
//! - CRASH makes it fault: the kernel shuts the device off and releases
//!   it, and the restarted driver claims it again.
#![no_std]
#![no_main]

use abi::pci::*;
use core::fmt::Write;
use ulib::*;

ulib::entry!(main);

const VENDOR: u16 = 0x1234;
const DEVICE: u16 = 0x11E8;

// Registers (BAR 0).
const R_ID: usize = 0x00;
const R_LIVE: usize = 0x04;
const R_FACT: usize = 0x08;
const R_STATUS: usize = 0x20;
const R_IRQ_STATUS: usize = 0x24;
const R_IRQ_ACK: usize = 0x64;
const R_DMA_SRC: usize = 0x80;
const R_DMA_DST: usize = 0x88;
const R_DMA_COUNT: usize = 0x90;
const R_DMA_CMD: usize = 0x98;

const STATUS_FACT_IRQ: u32 = 0x80;
const IRQ_FACT: u32 = 0x01;
const IRQ_DMA: u32 = 0x100;
const DMA_START: u64 = 1;
const DMA_TO_RAM: u64 = 2;
const DMA_IRQ: u64 = 4;
/// The device's own 4 KiB buffer, as its DMA engine addresses it.
const DEV_BUF: u64 = 0x40000;
const DMA_LEN: usize = 4096;

struct Edu {
    index: u64,
    /// Offset of its MSI capability.
    msi: u64,
    regs: u64,
    irq: u64,
    dma: DmaBuf,
    /// The DMA memory came zeroed (after a restart it is the same pages,
    /// with the last test's pattern in them unless the kernel cleared them).
    zeroed: bool,
}

impl Edu {
    fn r32(&self, r: usize) -> u32 {
        unsafe { core::ptr::read_volatile((self.regs + r as u64) as *const u32) }
    }
    fn w32(&self, r: usize, v: u32) {
        unsafe { core::ptr::write_volatile((self.regs + r as u64) as *mut u32, v) }
    }
    fn w64(&self, r: usize, v: u64) {
        unsafe { core::ptr::write_volatile((self.regs + r as u64) as *mut u64, v) }
    }
}

/// A report built up in a message's data.
struct Report {
    buf: [u8; MSG_DATA],
    len: usize,
}

impl Write for Report {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(MSG_DATA - self.len);
        self.buf[self.len..self.len + n].copy_from_slice(&s.as_bytes()[..n]);
        self.len += n;
        Ok(())
    }
}

fn find() -> Option<(u64, PciInfo)> {
    let mut info = PciInfo::default();
    let mut i = 0;
    while pci_info(i, &mut info) == 0 {
        if info.vendor == VENDOR && info.device == DEVICE {
            return Some((i, info));
        }
        i += 1;
    }
    None
}

fn setup() -> Result<Edu, u64> {
    let (index, info) = find().ok_or(E_UNSUPPORTED)?;
    let check = |r: u64| if is_err(r) { Err(r) } else { Ok(r) };
    check(pci_claim(index))?;
    let regs = check(pci_map_bar(index, 0))?;
    let irq = check(pci_msi(index, service()))?;
    let mut dma = DmaBuf::default();
    check(dma_alloc(2, &mut dma))?;
    let fresh = unsafe { core::slice::from_raw_parts(dma.vaddr as *const u8, dma.size as usize) };
    let zeroed = fresh.iter().all(|&b| b == 0);
    // Memory decoding and bus mastering on: it may now reach the DMA pages.
    let cmd = pci_config_read(index, COMMAND as u64, 2);
    check(pci_config_write(index, COMMAND as u64, 2, cmd | (CMD_MEMORY | CMD_BUS_MASTER) as u64))?;
    Ok(Edu { index, msi: info.msi as u64, regs, irq, dma, zeroed })
}

/// Wait for the device's interrupt (an MSI, delivered as a message), and
/// acknowledge what it raised. Returns the interrupt status.
fn wait_irq(edu: &Edu) -> Result<u32, &'static str> {
    let mut m = Message::new(0);
    let r = recv_timeout(service(), &mut m, 2000);
    if r == E_TIMEOUT {
        return Err("no interrupt within 2 s");
    }
    if is_err(r) || m.badge != IRQ_BADGE | edu.irq {
        return Err("a message that wasn't the interrupt");
    }
    let st = edu.r32(R_IRQ_STATUS);
    edu.w32(R_IRQ_ACK, st);
    Ok(st)
}

fn self_test(edu: &Edu, out: &mut Report) -> Result<(), &'static str> {
    if !edu.zeroed {
        return Err("the DMA memory from the kernel wasn't zeroed");
    }
    let id = edu.r32(R_ID);
    if id & 0xFF != 0xED {
        return Err("the ID register doesn't read 0x..ed");
    }
    let _ = write!(out, "id {}.{}; ", id >> 24, (id >> 16) & 0xFF);

    edu.w32(R_LIVE, 0x1234_5678);
    if edu.r32(R_LIVE) != !0x1234_5678u32 {
        return Err("the liveness register doesn't invert");
    }
    let _ = write!(out, "registers ok; ");

    // 10!, computed by the device, which raises an interrupt when done.
    edu.w32(R_STATUS, STATUS_FACT_IRQ);
    edu.w32(R_FACT, 10);
    if wait_irq(edu)? & IRQ_FACT == 0 {
        return Err("the interrupt wasn't for the factorial");
    }
    let f = edu.r32(R_FACT);
    if f != 3_628_800 {
        return Err("10! came back wrong");
    }
    let _ = write!(out, "10! = {} by MSI (irq {}); ", f, edu.irq);

    // DMA: a pattern from our first page into the device, then back out
    // into our second page.
    let mem = unsafe { core::slice::from_raw_parts_mut(edu.dma.vaddr as *mut u8, 2 * DMA_LEN) };
    for (i, b) in mem[..DMA_LEN].iter_mut().enumerate() {
        *b = (i * 7 + 3) as u8;
    }
    mem[DMA_LEN..].fill(0);
    for (src, dst, dir) in [(edu.dma.paddr, DEV_BUF, 0), (DEV_BUF, edu.dma.paddr + DMA_LEN as u64, DMA_TO_RAM)] {
        edu.w64(R_DMA_SRC, src);
        edu.w64(R_DMA_DST, dst);
        edu.w64(R_DMA_COUNT, DMA_LEN as u64);
        edu.w64(R_DMA_CMD, DMA_START | dir | DMA_IRQ);
        if wait_irq(edu)? & IRQ_DMA == 0 {
            return Err("the interrupt wasn't for the DMA");
        }
    }
    let (a, b) = mem.split_at(DMA_LEN);
    if a != b {
        return Err("the DMA copy came back different");
    }
    let _ = write!(out, "DMA {} bytes there and back at {:#x}; ", DMA_LEN, edu.dma.paddr);

    // What the kernel keeps for itself.
    let bar = pci_config_write(edu.index, BAR0 as u64, 4, 0);
    let msi = pci_config_write(edu.index, edu.msi + 2, 2, 0); // MSI control: off
    let unmapped = pci_map_bar(edu.index, 6);
    if bar != E_PERM || msi != E_PERM || unmapped != E_INVAL {
        return Err("the kernel let it rewrite a BAR or its MSI, or map BAR 6");
    }
    let _ = write!(out, "BAR write {}, MSI write {}", err_name(bar), err_name(msi));
    Ok(())
}

fn main() {
    let edu = setup();
    let mut m = Message::new(0);
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) || r == 0 {
            continue; // an interrupt nobody waited for
        }
        match m.label {
            proto::edu::CRASH => unsafe {
                core::ptr::read_volatile(0x10 as *const u8); // page 0 is never mapped
            },
            proto::edu::TEST => {
                let mut out = Report { buf: [0; MSG_DATA], len: 0 };
                m.label = match &edu {
                    Err(e) => {
                        let _ = write!(out, "no edu device: {}", err_name(*e));
                        *e
                    }
                    Ok(edu) => match self_test(edu, &mut out) {
                        Ok(()) => 0,
                        Err(why) => {
                            let _ = write!(out, "FAILED: {}", why);
                            E_INVAL
                        }
                    },
                };
                m.data = out.buf;
                m.len = out.len as u64;
            }
            _ => m.label = E_INVAL,
        }
        m.handles = [0, 0];
        reply(r, &m);
    }
}
