//! Driver for a virtio entropy device (`-device virtio-rng-pci`), the
//! first driver on `ulib::virtio`: one queue, into which the driver puts
//! buffers for the device to fill with random bytes.
//!
//! Speaks `proto::rng::PROTOCOL`. READ requests go to the device as they come, up to
//! one per queue entry; each is answered when the device's interrupt says
//! its buffer is full, so several clients' reads can be in flight at once.
//! TEST fills the whole queue at once, several rounds (more entries than
//! the ring has, so its indexes wrap), and checks what comes back. CRASH
//! faults: the kernel shuts the device off, and the restarted driver resets
//! it and sets it up again (and is given the READs that were in flight).
//! Without the device every request gets `E_UNSUPPORTED`.
#![no_std]
#![no_main]

use abi::pci::{DmaBuf, ShowBdf};
use abi::virtio::{TYPE_RNG, UsedElem};
use core::fmt::Write;
use ulib::virtio::{Buf, Device, Fail, Queue, find};
use ulib::*;

ulib::entry!(main);

/// Queue entries asked for: one request's buffer each.
const ENTRIES: u16 = 16;
/// Each entry's buffer: the most a reply carries.
const SLOT: u64 = MSG_DATA as u64;
const TEST_ROUNDS: usize = 3;

struct Rng {
    dev: Device,
    q: Queue,
    /// The buffers: entry `i` at `i * SLOT`.
    buf: DmaBuf,
    /// For each descriptor that heads a request: the caller's reply handle,
    /// the bytes it asked for, and its buffer.
    pending: [Option<(u64, u64, u16)>; ENTRIES as usize],
    /// Buffers in use.
    used: u16,
    interrupts: u64,
    /// The most reads that have been in flight at once.
    peak: u16,
}

fn setup() -> Result<Rng, Fail> {
    let (index, info) = find(TYPE_RNG, 0).ok_or(Fail("no virtio entropy device", E_UNSUPPORTED))?;
    let dev = Device::open(index, &info, service(), 0)?;
    let q = dev.queue(0, ENTRIES)?;
    let mut buf = DmaBuf::default();
    let r = dma_alloc((q.size as u64 * SLOT).div_ceil(4096), &mut buf);
    if is_err(r) {
        return Err(dev.fail("no DMA memory for its buffers", r));
    }
    dev.ready();
    Ok(Rng { dev, q, buf, pending: [None; ENTRIES as usize], used: 0, interrupts: 0, peak: 0 })
}

impl Rng {
    fn slot(&self, s: u16) -> &[u8] {
        unsafe { core::slice::from_raw_parts((self.buf.vaddr + s as u64 * SLOT) as *const u8, SLOT as usize) }
    }

    fn slot_mut(&mut self, s: u16) -> &mut [u8] {
        unsafe { core::slice::from_raw_parts_mut((self.buf.vaddr + s as u64 * SLOT) as *mut u8, SLOT as usize) }
    }

    /// A free buffer (one no request in flight is using).
    fn free_slot(&self) -> Option<u16> {
        (0..self.q.size).find(|s| self.used & 1 << s == 0)
    }

    /// Give buffer `s` (its first `n` bytes) to the device. Returns the
    /// chain's head.
    fn post(&mut self, s: u16, n: u64) -> Option<u16> {
        self.slot_mut(s).fill(0);
        let head = self.q.submit(&[Buf { addr: self.buf.paddr + s as u64 * SLOT, len: n as u32, write: true }])?;
        self.used |= 1 << s;
        Some(head)
    }

    /// The device finished `e`: answer whoever asked.
    fn done(&mut self, e: UsedElem) {
        let Some((r, n, s)) = self.pending[e.id as usize].take() else { return };
        self.used &= !(1 << s);
        let mut m = Message::new(0);
        let len = (e.len as u64).min(n);
        m.data[..len as usize].copy_from_slice(&self.slot(s)[..len as usize]);
        m.len = len;
        reply(r, &m);
    }

    fn read(&mut self, r: u64, n: u64) -> Result<(), u64> {
        if n == 0 || n > SLOT {
            return Err(E_INVAL);
        }
        let s = self.free_slot().ok_or(E_FULL)?;
        let head = self.post(s, n).ok_or(E_FULL)?;
        self.pending[head as usize] = Some((r, n, s));
        self.peak = self.peak.max(self.q.in_flight());
        self.q.notify();
        Ok(())
    }

    /// Wait for the device's interrupt (other requests that come meanwhile
    /// are told to try again: `E_FULL`).
    fn wait_irq(&mut self) -> Result<(), &'static str> {
        let mut m = Message::new(0);
        loop {
            let r = recv_timeout(service(), &mut m, 2000);
            if r == E_TIMEOUT {
                return Err("no interrupt within 2 s");
            }
            if is_err(r) {
                return Err("recv failed");
            }
            if self.dev.is_irq(&m) {
                self.interrupts += 1;
                return Ok(());
            }
            if r != 0 {
                let mut busy = Message::new(E_FULL);
                busy.len = 0;
                reply(r, &busy);
            }
        }
    }

    fn self_test(&mut self, out: &mut Report) -> Result<(), &'static str> {
        if self.q.in_flight() != 0 {
            return Err("reads are in flight");
        }
        let _ = write!(
            out,
            "virtio rng {}, features {:#x}/{:#x}; queue 0: {} entries, irq {}; ",
            ShowBdf(self.dev.bdf),
            self.dev.features,
            self.dev.offered,
            self.q.size,
            self.dev.irq
        );
        let n = self.q.size;
        let mut total = 0u64;
        let mut prev = [0u8; 16];
        let mut asked = [0u32; ENTRIES as usize];
        for _ in 0..TEST_ROUNDS {
            // Every entry at once, with one notify: sizes 1.. so each
            // buffer's length is checked.
            for s in 0..n {
                let head = self.post(s, SLOT - s as u64).ok_or("the queue had no room for a full round")?;
                self.pending[head as usize] = None;
                asked[head as usize] = (SLOT - s as u64) as u32;
            }
            if self.q.free() != 0 {
                return Err("a full round left descriptors free");
            }
            self.q.notify();
            let mut seen = 0u64;
            let mut got = 0;
            while got < n {
                while let Some(e) = self.q.take() {
                    if seen & 1 << e.id != 0 {
                        return Err("an entry came back twice");
                    }
                    if e.len != asked[e.id as usize] {
                        return Err("the device didn't fill a buffer exactly");
                    }
                    seen |= 1 << e.id;
                    total += e.len as u64;
                    got += 1;
                }
                if got < n {
                    self.wait_irq()?;
                }
            }
            if seen != (1u64 << n) - 1 {
                return Err("not every entry came back once");
            }
            if self.q.free() != n || self.q.ring.bad != 0 {
                return Err("the descriptors weren't all given back");
            }
            // What the device wrote: each buffer as long as asked, not all
            // zero, and no two buffers' first 16 bytes the same.
            for s in 0..n {
                let b = &self.slot(s)[..(SLOT - s as u64) as usize];
                if b.iter().all(|&x| x == 0) {
                    return Err("a buffer came back all zero");
                }
                if b[..16] == prev {
                    return Err("two buffers came back the same");
                }
                prev.copy_from_slice(&b[..16]);
            }
            self.used = 0;
        }
        let _ = write!(
            out,
            "{} rounds of {} reads ({} bytes), 1 notify each, {} interrupts; peak {} in flight",
            TEST_ROUNDS, n, total, self.interrupts, self.peak
        );
        Ok(())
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

fn main() {
    let mut rng = setup();
    let mut m = Message::new(0);
    loop {
        let r = recv(service(), &mut m);
        if is_err(r) {
            continue;
        }
        if let Ok(rng) = &mut rng {
            if rng.dev.is_irq(&m) {
                rng.interrupts += 1;
                while let Some(e) = rng.q.take() {
                    rng.done(e);
                }
                continue;
            }
        }
        if r == 0 {
            continue; // an interrupt nobody waited for
        }
        match m.label {
            proto::rng::CRASH => unsafe {
                core::ptr::read_volatile(0x10 as *const u8); // page 0 is never mapped
            },
            proto::rng::READ => {
                let res = match &mut rng {
                    Ok(rng) => rng.read(r, m.args[0]),
                    Err(_) => Err(E_UNSUPPORTED),
                };
                m.len = 0;
                match res {
                    Ok(()) => continue, // answered when the device is done
                    Err(e) => m.label = e,
                }
                if m.label == E_INVAL {
                    let mut out = Report { buf: [0; MSG_DATA], len: 0 };
                    let _ = write!(out, "asked for {} bytes, not 1 to {}", m.args[0], SLOT);
                    m.data = out.buf;
                    m.len = out.len as u64;
                }
            }
            proto::rng::TEST => {
                let mut out = Report { buf: [0; MSG_DATA], len: 0 };
                m.label = match &mut rng {
                    Err(Fail(why, v)) => {
                        let _ = write!(out, "{} ({})", why, err_name(*v));
                        if *v == E_UNSUPPORTED { E_UNSUPPORTED } else { E_INVAL }
                    }
                    Ok(rng) => match rng.self_test(&mut out) {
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
            _ => {
                m.label = E_INVAL;
                m.len = 0;
            }
        }
        m.handles = [0, 0];
        reply(r, &m);
    }
}
