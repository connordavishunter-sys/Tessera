//! Driver for a virtio block device (`-device virtio-blk-pci`), on
//! `ulib::virtio` and `ulib::disk`: it serves the disk as the NVMe driver
//! does (`PROTO_DISK`), so the disk fs runs on either.
//!
//! One queue; each request is a chain of three buffers (header, data,
//! status) and is waited for by watching the used ring, one at a time. The
//! device also interrupts, and the report counts those interrupts.
//!
//! It writes only the kiln data partition: `ulib::disk` asks for nothing
//! else, and `transfer` refuses any request `abi::virtio::blk_allowed`
//! doesn't let through (reads, the serial number, a flush, and writes
//! inside the partition's sectors). A write is followed by a flush when
//! the device has a write cache, so it is on the medium when the reply
//! comes, as the protocol says.
#![no_std]
#![no_main]

use abi::pci::{DmaBuf, ShowBdf};
use abi::virtio::*;
use core::fmt::Write;
use ulib::disk::{self, Disk, Fail, Line, NO_DEVICE, Page, Range, Size, serve, until};
use ulib::virtio::{Buf, Device, Queue, find};
use ulib::*;

ulib::entry!(main);

/// Entries asked for: requests are sent one at a time, three buffers each.
const ENTRIES: u16 = 16;
/// How long a request may take.
const REQUEST_MS: u64 = 5000;
/// Where things are in the request page: the header, the status byte, the
/// serial number.
const AT_HEADER: u64 = 0;
const AT_STATUS: u64 = 64;
const AT_ID: u64 = 128;

struct Vblk {
    dev: Device,
    q: Queue,
    /// The header, status and serial number of the request in flight.
    req: Page,
    sectors: u64,
    read_only: bool,
    flush: bool,
    serial: [u8; BLK_ID_BYTES as usize],
    interrupts: u64,
    flushes: u64,
}

fn setup() -> Result<Disk<Vblk>, (u16, Fail)> {
    let (index, info) = find(TYPE_BLOCK, 0).ok_or((NO_DEVICE, Fail("", 0)))?;
    let bdf = info.bdf;
    let dev = Device::open(index, &info, H_SERVICE, BLK_F_RO | BLK_F_FLUSH).map_err(|f| (bdf, f))?;
    let q = dev.queue(0, ENTRIES).map_err(|f| (bdf, f))?;
    if q.size < 4 {
        return Err((bdf, dev.fail("its queue is too small", q.size as u64)));
    }
    let sectors = dev.config::<8>(BLK_CFG_CAPACITY).map(u64::from_le_bytes).ok_or_else(|| (bdf, dev.fail("it has no capacity in its configuration", 0)))?;
    // Two pages: the request's header and status, and the data.
    let mut dma = DmaBuf::default();
    let r = dma_alloc(2, &mut dma);
    if is_err(r) {
        return Err((bdf, dev.fail("no DMA memory for its requests", r)));
    }
    let req = Page { va: dma.vaddr, pa: dma.paddr };
    let buf = Page { va: dma.vaddr + 4096, pa: dma.paddr + 4096 };
    let (read_only, flush) = (dev.features & BLK_F_RO != 0, dev.features & BLK_F_FLUSH != 0);
    dev.ready();
    let mut v = Vblk { dev, q, req, sectors, read_only, flush, serial: [0; BLK_ID_BYTES as usize], interrupts: 0, flushes: 0 };
    // The serial number, if it says (an old device may not know GET_ID).
    if v.request(BLK_T_GET_ID, 0, req.pa + AT_ID, BLK_ID_BYTES, None).is_ok() {
        let id = unsafe { core::slice::from_raw_parts((req.va + AT_ID) as *const u8, BLK_ID_BYTES as usize) };
        v.serial.copy_from_slice(id);
    }
    Ok(Disk::new(v, buf))
}

impl Vblk {
    /// Send one request (`kind` at `sector`, `len` bytes of data at `data`)
    /// and wait for it. The only place a request is built: anything
    /// `blk_allowed` refuses, with `writable` the one range writes may
    /// touch, is never sent.
    fn request(&mut self, kind: u32, sector: u64, data: u64, len: u32, writable: Option<Range>) -> Result<(), u64> {
        let h = BlkHeader { kind, reserved: 0, sector };
        if !blk_allowed(&h, len, writable.map(|w| (w.first, w.last))) {
            return Err(E_PERM); // never asked for by ulib::disk
        }
        unsafe {
            core::ptr::write_volatile((self.req.va + AT_HEADER) as *mut BlkHeader, h);
            core::ptr::write_volatile((self.req.va + AT_STATUS) as *mut u8, 0xFF);
        }
        let header = Buf { addr: self.req.pa + AT_HEADER, len: 16, write: false };
        let status = Buf { addr: self.req.pa + AT_STATUS, len: 1, write: true };
        let body = Buf { addr: data, len, write: kind != BLK_T_OUT };
        let head = if len == 0 { self.q.submit(&[header, status]) } else { self.q.submit(&[header, body, status]) };
        let head = head.ok_or(E_FULL)?;
        self.q.notify();
        let mut done = false;
        let q = &mut self.q;
        until(REQUEST_MS, || {
            while let Some(e) = q.take() {
                done |= e.id == head as u32;
            }
            done
        });
        if !done {
            return Err(E_TIMEOUT); // the chain stays the device's: its descriptors aren't reused
        }
        match unsafe { core::ptr::read_volatile((self.req.va + AT_STATUS) as *const u8) } {
            BLK_S_OK => Ok(()),
            BLK_S_UNSUPP => Err(E_UNSUPPORTED),
            _ => Err(E_IO),
        }
    }

    fn serial(&self) -> &str {
        let n = self.serial.iter().position(|&b| b == 0).unwrap_or(self.serial.len());
        core::str::from_utf8(&self.serial[..n]).unwrap_or("?")
    }
}

impl disk::Device for Vblk {
    const NAME: &'static str = "vblk";
    const NONE: &'static str = "no virtio block device";
    const KIND: &'static str = "virtio block";
    const HEAD_LINES: usize = 2;

    fn block_size(&self) -> u64 {
        SECTOR
    }

    fn blocks(&self) -> u64 {
        self.sectors
    }

    fn transfer(&mut self, lba: u64, n: u32, pa: u64, write: bool, writable: Option<Range>) -> Result<(), u64> {
        let len = n * SECTOR as u32;
        if !write {
            return self.request(BLK_T_IN, lba, pa, len, None);
        }
        if self.read_only {
            return Err(E_PERM);
        }
        self.request(BLK_T_OUT, lba, pa, len, writable)?;
        if self.flush {
            self.flushes += 1;
            self.request(BLK_T_FLUSH, 0, 0, 0, None)?;
        }
        Ok(())
    }

    fn interrupt(&mut self, m: &Message) -> bool {
        let mine = self.dev.is_irq(m);
        self.interrupts += mine as u64;
        mine
    }

    fn model(&self, out: &mut Line) {
        let _ = match self.serial() {
            "" => write!(out, "virtio disk"),
            s => write!(out, "virtio disk {}", s),
        };
    }

    fn head(&self, n: usize, out: &mut Line) {
        if n == 0 {
            let _ = write!(
                out,
                "vblk: {} virtio block, features {:#x}/{:#x}, queue of {}, {} interrupt{}",
                ShowBdf(self.dev.bdf),
                self.dev.features,
                self.dev.offered,
                self.q.size,
                self.interrupts,
                if self.interrupts == 1 { "" } else { "s" }
            );
            let _ = match (self.read_only, self.flush) {
                (true, _) => write!(out, ", read-only"),
                (false, true) => write!(out, ", {} flush{}", self.flushes, if self.flushes == 1 { "" } else { "es" }),
                (false, false) => write!(out, ", no write cache"),
            };
        } else {
            let serial = match self.serial() {
                "" => "no serial",
                s => s,
            };
            let _ = write!(out, "vblk: {}: {} sectors of 512 bytes ({})", serial, self.sectors, Size(self.sectors * SECTOR));
        }
    }
}

fn main() {
    console::set_output(H_VBLK_CONSOLE);
    serve(setup())
}
