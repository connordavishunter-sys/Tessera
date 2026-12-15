//! USB: a driver for xHCI host controllers, and for the keyboards and
//! pointers on their root ports.
//!
//! For each xHCI controller on the PCI bus it takes the controller from the
//! firmware (the legacy-support handoff), resets it, sets up the command
//! ring, one event ring and the device context array, and starts it. Then,
//! for each port with something connected, it resets the port, addresses
//! the device and reads its descriptors. A HID keyboard that speaks the
//! boot protocol gets its interrupt endpoint configured; every report it
//! sends (modifier keys and up to six keys held) is turned into characters
//! (US layout), with key repeat, and typed into the console with
//! `proto::console::INPUT`. A mouse (boot protocol) or another HID pointer
//! (report protocol: its report descriptor says where X, Y, the buttons
//! and the wheel are; QEMU's usb-tablet) gets the same. Every key and
//! pointer event also goes to the input server (`proto::input::FEED`).
//! Hubs and everything else are only listed.
//!
//! Interrupts come as MSI messages on its endpoint; a controller without MSI
//! is polled every few milliseconds. It prints what it found when it
//! starts, and glaze's `usb` command asks for the same report (`proto::usb::LIST`).
#![no_std]
#![no_main]

use hw::pci::*;
use core::fmt::Write;
use core::sync::atomic::{Ordering, fence};
use ulib::proto::input::{ABS_MAX, ABSOLUTE, BUTTON, Event, MOTION, WHEEL};
use ulib::*;

ulib::entry!(main);

const MAX_CTRL: usize = 4;
/// Devices per controller.
const MAX_DEV: usize = 8;
/// DMA pages each device uses: input context, output context, control
/// ring, descriptor buffer, interrupt ring, report buffers.
const DEV_PAGES: u64 = 6;
const RING_TRBS: usize = 256;
/// Key repeat: after this long held, then every REPEAT_MS.
const REPEAT_DELAY_MS: u64 = 500;
const REPEAT_MS: u64 = 33;
/// How often a controller without MSI is looked at.
const POLL_MS: u64 = 8;
const REPORT_BUFS: u64 = 8;
const REPORT_BUF_SIZE: u64 = 64;

// TRB types.
const TRB_NORMAL: u32 = 1;
const TRB_SETUP: u32 = 2;
const TRB_DATA: u32 = 3;
const TRB_STATUS: u32 = 4;
const TRB_LINK: u32 = 6;
const TRB_ENABLE_SLOT: u32 = 9;
const TRB_DISABLE_SLOT: u32 = 10;
const TRB_ADDRESS_DEVICE: u32 = 11;
const TRB_CONFIGURE_EP: u32 = 12;
const TRB_EVALUATE_CTX: u32 = 13;
const EV_TRANSFER: u32 = 32;
const EV_COMMAND: u32 = 33;
const EV_PORT: u32 = 34;
const CC_SUCCESS: u32 = 1;
const CC_SHORT_PACKET: u32 = 13;
const TRB_IOC: u32 = 1 << 5;
const TRB_IDT: u32 = 1 << 6;

// Operational registers.
const USBCMD: u64 = 0x00;
const USBSTS: u64 = 0x04;
const CRCR: u64 = 0x18;
const DCBAAP: u64 = 0x30;
const CONFIG: u64 = 0x38;
const CMD_RUN: u32 = 1 << 0;
const CMD_RESET: u32 = 1 << 1;
const CMD_INTE: u32 = 1 << 2;
const STS_HALTED: u32 = 1 << 0;
const STS_EINT: u32 = 1 << 3;
const STS_NOT_READY: u32 = 1 << 11;

// PORTSC.
const PORT_CONNECTED: u32 = 1 << 0;
const PORT_ENABLED: u32 = 1 << 1;
const PORT_RESET: u32 = 1 << 4;
const PORT_POWER: u32 = 1 << 9;
const PORT_RESET_CHANGE: u32 = 1 << 21;
/// The write-one-to-clear change bits.
const PORT_CHANGES: u32 = 0x7F << 17;
/// Bits that keep their value when written back (Linux's RO | RWS): writing
/// back anything else as read would disable the port or clear a change.
const PORT_KEEP: u32 = (1 << 0) | (1 << 3) | (0xF << 10) | (1 << 30) | (0xF << 5) | (1 << 9) | (0x3 << 14) | (0x7 << 25);

// USB requests.
const GET_DESCRIPTOR: u8 = 6;
const SET_CONFIGURATION: u8 = 9;
const HID_SET_PROTOCOL: u8 = 0x0B;

fn rd(va: u64) -> u32 {
    unsafe { core::ptr::read_volatile(va as *const u32) }
}
fn wr(va: u64, v: u32) {
    unsafe { core::ptr::write_volatile(va as *mut u32, v) }
}
fn wr64(va: u64, v: u64) {
    wr(va, v as u32);
    wr(va + 4, (v >> 32) as u32);
}
fn trb_type(t: &[u32; 4]) -> u32 {
    (t[3] >> 10) & 0x3F
}
fn completion(t: &[u32; 4]) -> u32 {
    t[2] >> 24
}
fn trb_ptr(t: &[u32; 4]) -> u64 {
    t[0] as u64 | (t[1] as u64) << 32
}
fn event_slot(t: &[u32; 4]) -> u8 {
    (t[3] >> 24) as u8
}
fn event_ep(t: &[u32; 4]) -> u32 {
    (t[3] >> 16) & 0x1F
}

/// Something that went wrong, with the xHCI completion code if there is one.
#[derive(Clone, Copy)]
struct Fail(&'static str, u32);

impl Fail {
    fn show(&self, out: &mut impl Write) {
        let _ = write!(out, "{}", self.0);
        if self.1 != 0 {
            let _ = write!(out, " (completion code {})", self.1);
        }
    }
}

type Res<T> = Result<T, Fail>;

fn fail<T>(why: &'static str) -> Res<T> {
    Err(Fail(why, 0))
}

/// Wait up to `ms` for `cond`.
fn until(ms: u64, cond: impl Fn() -> bool) -> bool {
    let end = now_ns() + ms * 1_000_000;
    loop {
        if cond() {
            return true;
        }
        if now_ns() > end {
            return false;
        }
        sleep(1);
    }
}

#[derive(Clone, Copy, Default)]
struct Page {
    va: u64,
    pa: u64,
}

impl Page {
    fn zero(&self) {
        unsafe { core::ptr::write_bytes(self.va as *mut u8, 0, 4096) };
    }
    fn at(&self, off: u64) -> Page {
        Page { va: self.va + off, pa: self.pa + off }
    }
    fn bytes(&self, len: usize) -> &'static [u8] {
        unsafe { core::slice::from_raw_parts(self.va as *const u8, len.min(4096)) }
    }
    fn w32(&self, off: u64, v: u32) {
        wr(self.va + off, v);
    }
}

/// A producer ring (commands, or one endpoint's transfers): one page of
/// TRBs, the last a link back to the first that toggles the cycle bit.
#[derive(Clone, Copy, Default)]
struct Ring {
    page: Page,
    idx: usize,
    cycle: u32,
}

impl Ring {
    fn new(page: Page) -> Ring {
        page.zero();
        let link = page.va + (RING_TRBS as u64 - 1) * 16;
        wr64(link, page.pa);
        wr(link + 12, TRB_LINK << 10 | 1 << 1); // toggle cycle; not handed over yet
        Ring { page, idx: 0, cycle: 1 }
    }
    /// The dequeue pointer the controller starts at, with its cycle state.
    fn start(&self) -> u64 {
        self.page.pa | self.cycle as u64
    }
    /// Add a TRB; returns its physical address.
    fn push(&mut self, t: [u32; 4]) -> u64 {
        let va = self.page.va + self.idx as u64 * 16;
        wr(va, t[0]);
        wr(va + 4, t[1]);
        wr(va + 8, t[2]);
        fence(Ordering::Release);
        wr(va + 12, (t[3] & !1) | self.cycle); // the cycle bit hands it over
        let pa = self.page.pa + self.idx as u64 * 16;
        self.idx += 1;
        if self.idx == RING_TRBS - 1 {
            let link = self.page.va + self.idx as u64 * 16;
            fence(Ordering::Release);
            wr(link + 12, (rd(link + 12) & !1) | self.cycle);
            self.cycle ^= 1;
            self.idx = 0;
        }
        pa
    }
    /// The first two dwords (the data pointer) of the TRB at `pa`.
    fn param(&self, pa: u64) -> Option<u64> {
        let off = pa.checked_sub(self.page.pa)?;
        (off < 4096).then(|| rd(self.page.va + off) as u64 | (rd(self.page.va + off + 4) as u64) << 32)
    }
}

/// The event ring: one segment of RING_TRBS, consumed here.
#[derive(Clone, Copy, Default)]
struct Events {
    page: Page,
    idx: usize,
    cycle: u32,
}

impl Events {
    fn next(&mut self) -> Option<[u32; 4]> {
        let va = self.page.va + self.idx as u64 * 16;
        let c = rd(va + 12);
        if c & 1 != self.cycle {
            return None;
        }
        fence(Ordering::Acquire);
        let t = [rd(va), rd(va + 4), rd(va + 8), c];
        self.idx += 1;
        if self.idx == RING_TRBS {
            self.idx = 0;
            self.cycle ^= 1;
        }
        Some(t)
    }
    fn dequeue(&self) -> u64 {
        self.page.pa + self.idx as u64 * 16
    }
}

/// A HID device the driver reads: a boot-protocol keyboard, or a pointer
/// (a boot mouse, or one whose report descriptor says where X and Y are).
#[derive(Clone, Copy, Default)]
struct Hid {
    /// A pointer's report layout; `None` for a keyboard.
    pointer: Option<hw::hid::Pointer>,
    /// The pointer's buttons in its last report.
    buttons: u32,
    dci: u32,
    ring: Ring,
    bufs: Page,
    len: u32,
    keys: [u8; 6],
    mods: u8,
    caps: bool,
    /// The key being held for repeat, and when it next repeats (ns).
    held: Option<(u8, u64)>,
    reports: u64,
}

#[derive(Clone, Copy, Default)]
struct Dev {
    slot: u8,
    port: u8,
    speed: u8,
    vid: u16,
    pid: u16,
    dev_class: u8,
    /// The first interface's class, subclass and protocol.
    iface: (u8, u8, u8),
    ep0: Ring,
    hid: Option<Hid>,
    /// Why it isn't working, if it isn't.
    error: Option<Fail>,
}

impl Dev {
    fn kind(&self) -> &'static str {
        if self.dev_class == 9 {
            return "hub (not supported yet)";
        }
        match self.iface {
            (3, 1, 1) => "keyboard",
            (3, 1, 2) => "mouse",
            (3, _, _) => "HID device",
            (1, _, _) => "audio device",
            (2, _, _) | (0x0A, _, _) => "communications device",
            (8, _, _) => "mass storage (not supported yet)",
            (9, _, _) => "hub (not supported yet)",
            (0x0E, _, _) => "camera",
            (0x0B, _, _) => "smart card reader",
            (0xE0, _, _) => "Bluetooth or other wireless controller",
            (0xFF, _, _) => "vendor-specific device",
            _ => "device",
        }
    }
}

fn speed_name(s: u8) -> &'static str {
    match s {
        1 => "full speed",
        2 => "low speed",
        3 => "high speed",
        4 => "SuperSpeed",
        5 => "SuperSpeed+",
        _ => "unknown speed",
    }
}

struct Ctrl {
    info: PciInfo,
    /// Its MSI-X table entry 0 as mapped (read-only), 0 if not on MSI-X.
    msix_entry: u64,
    op: u64,
    rt: u64,
    db: u64,
    ports: u8,
    slots: u8,
    csz: u64,
    irq: Option<u64>,
    dcbaa: Page,
    cmd: Ring,
    ev: Events,
    /// USB major version of each port (from the supported-protocol caps).
    major: [u8; 256],
    /// Per device: its DMA pages (DEV_PAGES of them), set aside at start.
    pages: [Page; MAX_DEV],
    devs: [Option<Dev>; MAX_DEV],
    /// Events that came while waiting for another (handled later).
    deferred: [[u32; 4]; 32],
    ndeferred: usize,
}

impl Ctrl {
    fn portsc(&self, port: u8) -> u64 {
        self.op + 0x400 + 0x10 * (port as u64 - 1)
    }

    fn ack_interrupt(&mut self) {
        wr64(self.rt + 0x20 + 0x18, self.ev.dequeue() | 1 << 3); // ERDP, clearing EHB
        // IMAN: clear IP, keep IE. (With MSI the controller clears IP
        // itself; polled, the event ring is read whatever IP says.)
        wr(self.rt + 0x20, 0b11);
        wr(self.op + USBSTS, STS_EINT);
    }

    /// Wait (polling, up to `ms`) for an event that `want` accepts; others
    /// are kept for later.
    fn wait(&mut self, ms: u64, want: impl Fn(&[u32; 4]) -> bool) -> Res<[u32; 4]> {
        let end = now_ns() + ms * 1_000_000;
        loop {
            while let Some(ev) = self.ev.next() {
                self.ack_interrupt();
                if want(&ev) {
                    return Ok(ev);
                }
                if self.ndeferred < self.deferred.len() {
                    self.deferred[self.ndeferred] = ev;
                    self.ndeferred += 1;
                }
            }
            if now_ns() > end {
                return fail("timed out");
            }
            sleep(1);
        }
    }

    fn command(&mut self, t: [u32; 4]) -> Res<[u32; 4]> {
        let pa = self.cmd.push(t);
        wr(self.db, 0);
        let ev = self.wait(1000, |e| trb_type(e) == EV_COMMAND && trb_ptr(e) == pa)?;
        match completion(&ev) {
            CC_SUCCESS => Ok(ev),
            cc => Err(Fail("a command failed", cc)),
        }
    }

    fn dev_page(&self, d: usize, n: u64) -> Page {
        self.pages[d].at(n * 4096)
    }

    /// A control transfer on device `d`'s endpoint 0, with up to 4 KiB of
    /// data in its descriptor buffer.
    fn control(&mut self, d: usize, req_type: u8, req: u8, value: u16, index: u16, len: u16) -> Res<&'static [u8]> {
        let data = self.dev_page(d, 3);
        let dev = self.devs[d].as_mut().unwrap();
        let input = req_type & 0x80 != 0;
        let trt = if len == 0 { 0 } else if input { 3 } else { 2 };
        dev.ep0.push([
            req_type as u32 | (req as u32) << 8 | (value as u32) << 16,
            index as u32 | (len as u32) << 16,
            8,
            TRB_SETUP << 10 | TRB_IDT | trt << 16,
        ]);
        if len > 0 {
            dev.ep0.push([data.pa as u32, (data.pa >> 32) as u32, len as u32, TRB_DATA << 10 | (input as u32) << 16]);
        }
        let status_in = len == 0 || !input;
        dev.ep0.push([0, 0, 0, TRB_STATUS << 10 | TRB_IOC | (status_in as u32) << 16]);
        let slot = dev.slot;
        wr(self.db + slot as u64 * 4, 1);
        let ev = self.wait(1000, |e| trb_type(e) == EV_TRANSFER && event_slot(e) == slot && event_ep(e) == 1)?;
        match completion(&ev) {
            CC_SUCCESS | CC_SHORT_PACKET => Ok(data.bytes(len as usize)),
            cc => Err(Fail("a control transfer failed", cc)),
        }
    }

    /// Fill in a slot context at `off` of the input context `ic`.
    fn slot_ctx(&self, ic: Page, dev: &Dev, entries: u32) {
        let off = self.csz;
        ic.w32(off, (dev.speed as u32) << 20 | entries << 27);
        ic.w32(off + 4, (dev.port as u32) << 16);
    }

    /// Endpoint 0's context in input context `ic`, with max packet `maxp`.
    fn ep0_ctx(&self, ic: Page, ring: &Ring, maxp: u32) {
        let off = 2 * self.csz;
        ic.w32(off + 4, 3 << 1 | 4 << 3 | maxp << 16); // 3 retries, control
        ic.w32(off + 8, ring.start() as u32);
        ic.w32(off + 12, (ring.start() >> 32) as u32);
        ic.w32(off + 16, 8); // average TRB length
    }

    /// Bring up the device on `port`, in device slot `d`.
    fn attach(&mut self, d: usize, port: u8) -> Res<()> {
        let psc = self.portsc(port);
        if self.major[port as usize] < 3 {
            // USB 2 ports need a reset to be enabled; USB 3 ones train the
            // link themselves.
            wr(psc, rd(psc) & PORT_KEEP | PORT_RESET);
            if !until(500, || rd(psc) & PORT_RESET_CHANGE != 0) {
                return fail("the port reset didn't finish");
            }
            wr(psc, rd(psc) & PORT_KEEP | PORT_RESET_CHANGE);
            sleep(10); // reset recovery
        } else if !until(300, || rd(psc) & PORT_ENABLED != 0) {
            return fail("the USB 3 link didn't come up");
        }
        let v = rd(psc);
        if v & PORT_ENABLED == 0 {
            return fail("the port isn't enabled after its reset");
        }
        let speed = ((v >> 10) & 0xF) as u8;
        let ev = self.command([0, 0, 0, TRB_ENABLE_SLOT << 10])?;
        let slot = event_slot(&ev);
        if slot == 0 || slot > self.slots {
            return fail("the controller gave a bad slot number");
        }
        let (ic, oc) = (self.dev_page(d, 0), self.dev_page(d, 1));
        oc.zero();
        wr64(self.dcbaa.va + slot as u64 * 8, oc.pa);
        let ep0 = Ring::new(self.dev_page(d, 2));
        let dev = Dev { slot, port, speed, ep0, ..Dev::default() };
        self.devs[d] = Some(dev);

        // Address it, endpoint 0's max packet guessed from the speed.
        let mut maxp = match speed {
            2 | 1 => 8,
            3 => 64,
            _ => 512,
        };
        ic.zero();
        ic.w32(4, 0b11); // add the slot and endpoint 0
        self.slot_ctx(ic, &dev, 1);
        self.ep0_ctx(ic, &ep0, maxp);
        self.command([ic.pa as u32, (ic.pa >> 32) as u32, 0, TRB_ADDRESS_DEVICE << 10 | (slot as u32) << 24])?;

        // A full-speed device's real max packet is in its descriptor's 8th byte.
        let first = self.control(d, 0x80, GET_DESCRIPTOR, 1 << 8, 0, 8)?;
        let real = first[7] as u32;
        if speed < 3 && real != maxp && matches!(real, 8 | 16 | 32 | 64) {
            maxp = real;
            ic.zero();
            ic.w32(4, 0b10); // evaluate endpoint 0
            self.ep0_ctx(ic, &self.devs[d].unwrap().ep0, maxp);
            self.command([ic.pa as u32, (ic.pa >> 32) as u32, 0, TRB_EVALUATE_CTX << 10 | (slot as u32) << 24])?;
        }
        let desc = self.control(d, 0x80, GET_DESCRIPTOR, 1 << 8, 0, 18)?;
        let (vid, pid, dev_class) =
            (u16::from_le_bytes([desc[8], desc[9]]), u16::from_le_bytes([desc[10], desc[11]]), desc[4]);
        {
            let dev = self.devs[d].as_mut().unwrap();
            (dev.vid, dev.pid, dev.dev_class) = (vid, pid, dev_class);
        }

        // The first configuration: its interfaces, and the interrupt
        // endpoint of a HID interface: a boot keyboard's if it has one, else
        // the first other HID one's (a mouse, a tablet).
        let head = self.control(d, 0x80, GET_DESCRIPTOR, 2 << 8, 0, 9)?;
        let total = u16::from_le_bytes([head[2], head[3]]).clamp(9, 4096);
        let config_value = head[5];
        let all = self.control(d, 0x80, GET_DESCRIPTOR, 2 << 8, 0, total)?;
        let mut first_iface = None;
        // (interface number, class triple, endpoint address, max packet,
        // interval, report descriptor length)
        let mut hid_iface: Option<(u8, (u8, u8, u8), u8, u32, u8, u16)> = None;
        let mut cur: Option<(u8, (u8, u8, u8))> = None;
        let mut report_len = 0u16;
        let mut i = 0;
        while i + 2 <= all.len() {
            let len = all[i] as usize;
            if len < 2 || i + len > all.len() {
                break;
            }
            let b = &all[i..i + len];
            match b[1] {
                4 if len >= 9 => {
                    let c = (b[5], b[6], b[7]);
                    first_iface.get_or_insert(c);
                    cur = Some((b[2], c));
                    report_len = 0;
                }
                // The HID descriptor: the report descriptor's length.
                0x21 if len >= 9 && b[6] == 0x22 => report_len = u16::from_le_bytes([b[7], b[8]]),
                5 if len >= 7 => {
                    if let Some((num, c @ (3, _, _))) = cur {
                        let better = match hid_iface {
                            None => true,
                            Some((_, had, ..)) => had != (3, 1, 1) && c == (3, 1, 1),
                        };
                        if b[2] & 0x80 != 0 && b[3] & 3 == 3 && better {
                            let mp = u16::from_le_bytes([b[4], b[5]]) & 0x7FF;
                            hid_iface = Some((num, c, b[2], mp as u32, b[6], report_len));
                        }
                    }
                }
                _ => {}
            }
            i += len;
        }
        self.devs[d].as_mut().unwrap().iface = first_iface.unwrap_or_default();
        let Some((iface, class, ep_addr, ep_maxp, interval, report_len)) = hid_iface else {
            return Ok(()); // listed, not driven
        };
        self.control(d, 0x00, SET_CONFIGURATION, config_value as u16, 0, 0)?;
        let pointer = match class {
            (3, 1, 1) | (3, 1, 2) => {
                self.control(d, 0x21, HID_SET_PROTOCOL, 0, iface as u16, 0)?; // boot protocol
                (class == (3, 1, 2)).then_some(hw::hid::Pointer::BOOT_MOUSE)
            }
            _ => {
                // Report protocol: where its report keeps X and Y.
                let desc = self.control(d, 0x81, GET_DESCRIPTOR, 0x22 << 8, iface as u16, report_len.clamp(1, 4096))?;
                match hw::hid::parse_pointer(desc) {
                    Some(p) => Some(p),
                    None => return Ok(()), // not a pointer: listed, not driven
                }
            }
        };

        // Its interrupt IN endpoint.
        let dci = (ep_addr as u32 & 0xF) * 2 + 1;
        let ring = Ring::new(self.dev_page(d, 4));
        let xinterval = if speed >= 3 {
            (interval.clamp(1, 16) - 1) as u32
        } else {
            // Full and low speed: bInterval frames of 1 ms, as a power of
            // two of 125 us microframes.
            (31 - ((interval.max(1) as u32) * 8).leading_zeros()).clamp(3, 10)
        };
        let dev = self.devs[d].unwrap();
        ic.zero();
        ic.w32(4, 1 | 1 << dci);
        self.slot_ctx(ic, &dev, dci);
        let off = (dci as u64 + 1) * self.csz;
        ic.w32(off, xinterval << 16);
        ic.w32(off + 4, 3 << 1 | 7 << 3 | ep_maxp << 16); // 3 retries, interrupt IN
        ic.w32(off + 8, ring.start() as u32);
        ic.w32(off + 12, (ring.start() >> 32) as u32);
        ic.w32(off + 16, ep_maxp | ep_maxp << 16); // average TRB length, max ESIT payload
        self.command([ic.pa as u32, (ic.pa >> 32) as u32, 0, TRB_CONFIGURE_EP << 10 | (slot as u32) << 24])?;

        let mut hid =
            Hid { pointer, dci, ring, bufs: self.dev_page(d, 5), len: ep_maxp.min(REPORT_BUF_SIZE as u32), ..Hid::default() };
        hid.bufs.zero();
        for n in 0..REPORT_BUFS {
            let buf = hid.bufs.pa + n * REPORT_BUF_SIZE;
            queue_report(&mut hid, buf);
        }
        self.devs[d].as_mut().unwrap().hid = Some(hid);
        wr(self.db + slot as u64 * 4, dci);
        Ok(())
    }

    /// Something changed on `port`: bring up a new device, or forget one
    /// that went away.
    fn port_changed(&mut self, port: u8) {
        if port == 0 || port > self.ports {
            return;
        }
        let psc = self.portsc(port);
        let v = rd(psc);
        wr(psc, v & PORT_KEEP | v & PORT_CHANGES);
        let have = self.devs.iter().position(|d| d.is_some_and(|d| d.port == port));
        match (v & PORT_CONNECTED != 0, have) {
            (true, None) => self.attach_port(port),
            (false, Some(d)) => {
                let slot = self.devs[d].unwrap().slot;
                self.devs[d] = None;
                if slot != 0 {
                    let _ = self.command([0, 0, 0, TRB_DISABLE_SLOT << 10 | (slot as u32) << 24]);
                }
                println!("usb: {} port {}: disconnected", Bdf(self.info.bdf), port);
            }
            _ => {}
        }
    }

    fn attach_port(&mut self, port: u8) {
        let Some(d) = self.devs.iter().position(|d| d.is_none()) else {
            println!("usb: {} port {}: no room for another device", Bdf(self.info.bdf), port);
            return;
        };
        self.devs[d] = Some(Dev { port, ..Dev::default() });
        if let Err(e) = self.attach(d, port) {
            let dev = self.devs[d].as_mut().unwrap();
            dev.port = port;
            dev.error = Some(e);
        }
        let mut line = Line::new();
        self.describe(d, &mut line);
        println!("{}", line.as_str());
    }

    fn describe(&self, d: usize, out: &mut Line) {
        let Some(dev) = self.devs[d] else { return };
        let _ = write!(out, "usb: {} port {}: ", Bdf(self.info.bdf), dev.port);
        if dev.vid != 0 || dev.pid != 0 {
            let _ = write!(out, "{:04x}:{:04x} {}, {}", dev.vid, dev.pid, speed_name(dev.speed), dev.kind());
        } else {
            let _ = write!(out, "{}", speed_name(dev.speed));
        }
        match dev.hid {
            Some(Hid { pointer: Some(p), reports, .. }) => {
                let what = if p.absolute { "absolute" } else { "relative" };
                let _ = write!(out, ", a pointer ({}) for the input server ({} reports)", what, reports);
            }
            Some(k) => {
                let _ = write!(out, ", typing into the console ({} reports)", k.reports);
            }
            None => {}
        }
        if let Some(e) = dev.error {
            let _ = write!(out, ": FAILED: ");
            e.show(out);
        }
    }

    /// Handle every event that has come in.
    fn service(&mut self) {
        let mut pending = [[0u32; 4]; 32];
        let n = core::mem::take(&mut self.ndeferred);
        pending[..n].copy_from_slice(&self.deferred[..n]);
        for ev in &pending[..n] {
            self.event(ev);
        }
        while let Some(ev) = self.ev.next() {
            self.event(&ev);
        }
        self.ack_interrupt();
    }

    fn event(&mut self, ev: &[u32; 4]) {
        match trb_type(ev) {
            EV_PORT => self.port_changed((ev[0] >> 24) as u8),
            EV_TRANSFER => {
                let (slot, ep) = (event_slot(ev), event_ep(ev));
                let Some(d) = self.devs.iter().position(|d| d.is_some_and(|d| d.slot == slot)) else { return };
                let Some(mut k) = self.devs[d].unwrap().hid else { return };
                if ep != k.dci {
                    return;
                }
                if let Some(buf) = k.ring.param(trb_ptr(ev)) {
                    if matches!(completion(ev), CC_SUCCESS | CC_SHORT_PACKET) {
                        let got = k.len.saturating_sub(ev[2] & 0xFF_FFFF) as usize;
                        let va = k.bufs.va + (buf - k.bufs.pa);
                        let report = unsafe { core::slice::from_raw_parts(va as *const u8, got.min(REPORT_BUF_SIZE as usize)) };
                        if let Some(p) = k.pointer {
                            if let Some(st) = p.decode(report) {
                                k.reports += 1;
                                pointer_report(&mut k, &p, st);
                            }
                        } else if report.len() >= 3 {
                            k.reports += 1;
                            keyboard_report(&mut k, &report[..report.len().min(8)]);
                        }
                    }
                    // Give the buffer back for the next report.
                    queue_report(&mut k, buf);
                    wr(self.db + slot as u64 * 4, k.dci);
                }
                self.devs[d].as_mut().unwrap().hid = Some(k);
            }
            _ => {}
        }
    }
}

fn queue_report(k: &mut Hid, buf: u64) {
    k.ring.push([buf as u32, (buf >> 32) as u32, k.len, TRB_NORMAL << 10 | TRB_IOC | 1 << 2]);
}

/// `bus:dev.fn`.
struct Bdf(u16);

impl core::fmt::Display for Bdf {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(f, "{:02x}:{:02x}.{}", self.0 >> 8, (self.0 >> 3) & 31, self.0 & 7)
    }
}

/// One line of the report, sized for a message.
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

// ---------------------------------------------------------------------------
// Keyboard reports to characters
// ---------------------------------------------------------------------------

const MOD_CTRL: u8 = 0x11;
const MOD_SHIFT: u8 = 0x22;
const KEY_CAPS_LOCK: u8 = 0x39;

/// The character for HID usage `key` (US layout), if it has one.
fn key_char(key: u8, mods: u8, caps: bool) -> Option<u8> {
    let shift = mods & MOD_SHIFT != 0;
    let c = match key {
        0x04..=0x1D => {
            let c = b'a' + (key - 0x04);
            if mods & MOD_CTRL != 0 {
                return Some(c - b'a' + 1); // ^A .. ^Z
            }
            return Some(if shift != caps { c.to_ascii_uppercase() } else { c });
        }
        0x1E..=0x27 => {
            let i = (key - 0x1E) as usize;
            if shift { b"!@#$%^&*()"[i] } else { b"1234567890"[i] }
        }
        0x28 | 0x58 => b'\n',
        0x29 => 0x1B,
        0x2A => 0x08,
        0x2B => b'\t',
        0x2C => b' ',
        0x2D..=0x38 => {
            let i = (key - 0x2D) as usize;
            let (plain, shifted) = (b"-=[]\\#;'`,./", b"_+{}|~:\"~<>?");
            if shift { shifted[i] } else { plain[i] }
        }
        0x54 => b'/',
        0x55 => b'*',
        0x56 => b'-',
        0x57 => b'+',
        0x59..=0x61 => b'1' + (key - 0x59),
        0x62 => b'0',
        0x63 => b'.',
        _ => return None,
    };
    Some(c)
}

fn type_keys(bytes: &[u8]) {
    if bytes.is_empty() {
        return;
    }
    let _ = proto::console::input(console::handle(), bytes);
}

fn keyboard_report(k: &mut Hid, r: &[u8]) {
    let mods = r[0];
    let mut keys = [0u8; 6];
    for (i, &key) in r[2..].iter().take(6).enumerate() {
        keys[i] = key;
    }
    if keys.iter().all(|&key| key == 0x01) {
        return; // too many keys at once (ErrorRollOver): nothing changed
    }
    // Every key down and up, modifiers too, for the input server.
    for i in 0..8 {
        if (mods ^ k.mods) & 1 << i != 0 {
            event(Event::key(0xE0 + i, mods & 1 << i != 0));
        }
    }
    for &key in keys.iter().filter(|&&key| key >= 4 && !k.keys.contains(&key)) {
        event(Event::key(key as u16, true));
    }
    for &key in k.keys.iter().filter(|&&key| key >= 4 && !keys.contains(&key)) {
        event(Event::key(key as u16, false));
    }
    let mut out = [0u8; 6];
    let mut n = 0;
    for &key in keys.iter().filter(|&&key| key >= 4) {
        if k.keys.contains(&key) {
            continue; // still held
        }
        if key == KEY_CAPS_LOCK {
            k.caps = !k.caps;
            continue;
        }
        if let Some(c) = key_char(key, mods, k.caps) {
            out[n] = c;
            n += 1;
            k.held = Some((key, now_ns() + REPEAT_DELAY_MS * 1_000_000));
        }
    }
    if k.held.is_some_and(|(key, _)| !keys.contains(&key)) {
        k.held = None;
    }
    k.keys = keys;
    k.mods = mods;
    type_keys(&out[..n]);
}

/// A pointer's report: motion or a position, buttons that changed, the
/// wheel, as events for the input server.
fn pointer_report(k: &mut Hid, p: &hw::hid::Pointer, st: hw::hid::State) {
    if p.absolute {
        let scale = |v: i32, f: &hw::hid::Field| {
            let span = (f.max as i64 - f.min as i64).max(1);
            ((v as i64 - f.min as i64).clamp(0, span) * ABS_MAX as i64 / span) as i32
        };
        event(Event { kind: ABSOLUTE, code: 0, value: 0, x: scale(st.x, &p.x), y: scale(st.y, &p.y) });
    } else if st.x != 0 || st.y != 0 {
        event(Event { kind: MOTION, code: 0, value: 0, x: st.x, y: st.y });
    }
    let changed = st.buttons ^ k.buttons;
    for i in 0..32 {
        if changed & 1 << i != 0 {
            event(Event { kind: BUTTON, code: i + 1, value: (st.buttons >> i & 1) as i32, x: 0, y: 0 });
        }
    }
    k.buttons = st.buttons;
    if st.wheel != 0 {
        event(Event { kind: WHEEL, code: 0, value: st.wheel, x: 0, y: 0 });
    }
}

/// Events for the input server, sent after each round of the event rings.
struct Pending(core::cell::UnsafeCell<([Event; 64], usize)>);
unsafe impl Sync for Pending {}
static PENDING: Pending = Pending(core::cell::UnsafeCell::new(([Event { kind: 0, code: 0, value: 0, x: 0, y: 0 }; 64], 0)));

fn event(e: Event) {
    let p = unsafe { &mut *PENDING.0.get() };
    if p.1 == p.0.len() {
        flush_events();
    }
    p.0[p.1] = e;
    p.1 += 1;
}

/// Feed what has gathered to the input server (if it is gone, the events
/// are lost: keys still reach the console).
fn flush_events() {
    let p = unsafe { &mut *PENDING.0.get() };
    if p.1 > 0 {
        static INPUT: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
        if INPUT.load(Ordering::Relaxed) == 0 {
            INPUT.store(handle("input"), Ordering::Relaxed);
        }
        let _ = proto::input::feed(INPUT.load(Ordering::Relaxed), &p.0[..p.1]);
        p.1 = 0;
    }
}

/// Repeat held keys that are due; returns when the next one is (ns).
fn repeat(k: &mut Hid, now: u64) -> Option<u64> {
    let (key, due) = k.held?;
    if now >= due {
        if let Some(c) = key_char(key, k.mods, k.caps) {
            type_keys(&[c]);
        }
        k.held = Some((key, now + REPEAT_MS * 1_000_000));
    }
    k.held.map(|(_, t)| t)
}

// ---------------------------------------------------------------------------
// Bringing up a controller
// ---------------------------------------------------------------------------

/// Find capability `id` of PCI device `index` (through config reads).
fn pci_cap(index: u64, id: u8) -> Option<u16> {
    let status = pci_config_read(index, STATUS as u64, 2) as u16;
    find_capability(|o| pci_config_read(index, o as u64, 1) as u8, status, id)
}

fn start(index: u64, info: PciInfo) -> Res<Ctrl> {
    let ok = |r: u64, why| if is_err(r) { Err(Fail(why, 0)) } else { Ok(r) };
    ok(pci_claim(index), "can't claim it")?;
    // In D3 (the firmware may have put it to sleep) its registers read as
    // all ones: power it up first.
    if let Some(pm) = pci_cap(index, 0x01) {
        let pmcsr = pci_config_read(index, pm as u64 + 4, 2);
        if pmcsr & 3 != 0 {
            pci_config_write(index, pm as u64 + 4, 2, pmcsr & !3);
            sleep(10);
        }
    }
    let cmd = pci_config_read(index, COMMAND as u64, 2);
    ok(pci_config_write(index, COMMAND as u64, 2, cmd | (CMD_MEMORY | CMD_BUS_MASTER) as u64), "can't enable it")?;
    let base = ok(pci_map_bar(index, 0), "can't map its registers")?;

    let caplen = rd(base) & 0xFF;
    let hcs1 = rd(base + 0x04);
    let hcs2 = rd(base + 0x08);
    let hcc1 = rd(base + 0x10);
    if caplen == 0xFF || caplen < 0x20 {
        return fail("its registers don't answer");
    }
    let op = base + caplen as u64;
    let rt = base + (rd(base + 0x18) & !0x1F) as u64;
    let db = base + (rd(base + 0x14) & !0x3) as u64;
    let slots = (hcs1 & 0xFF) as u8;
    let ports = (hcs1 >> 24) as u8;
    let csz = if hcc1 & (1 << 2) != 0 { 64 } else { 32 };
    let scratch = ((hcs2 >> 21) & 0x1F) << 5 | (hcs2 >> 27) & 0x1F;

    // Take it from the firmware (which may be using it for its own USB
    // keyboard support) and turn the firmware's SMIs off.
    let mut ext = ((hcc1 >> 16) & 0xFFFF) as u64 * 4;
    let mut major = [2u8; 256];
    let mut guard = 0;
    while ext != 0 && guard < 64 {
        guard += 1;
        let at = base + ext;
        let v = rd(at);
        match v & 0xFF {
            1 => {
                wr(at, v | 1 << 24);
                if !until(1000, || rd(at) & (1 << 16) == 0) {
                    wr(at, rd(at) & !(1 << 16)); // the firmware didn't let go: take it
                }
                let ctl = rd(at + 4);
                wr(at + 4, (ctl & ((0x7 << 1) | (0xFF << 5) | (0x7 << 17))) | (0x7 << 29));
            }
            2 => {
                let rev = (v >> 24) as u8;
                let ports2 = rd(at + 8);
                let (first, count) = ((ports2 & 0xFF) as usize, ((ports2 >> 8) & 0xFF) as usize);
                for p in first..(first + count).min(256) {
                    major[p] = rev;
                }
            }
            _ => {}
        }
        let next = ((v >> 8) & 0xFF) as u64 * 4;
        ext = if next == 0 { 0 } else { ext + next };
    }

    // Stop and reset.
    wr(op + USBCMD, rd(op + USBCMD) & !CMD_RUN);
    if !until(100, || rd(op + USBSTS) & STS_HALTED != 0) {
        return fail("it didn't stop");
    }
    wr(op + USBCMD, CMD_RESET);
    sleep(1); // some Intel controllers mustn't be touched just after a reset
    if !until(1000, || rd(op + USBCMD) & CMD_RESET == 0 && rd(op + USBSTS) & STS_NOT_READY == 0) {
        return fail("its reset didn't finish");
    }

    // Memory: the context array (+ event ring segment table), the
    // scratchpad, the command and event rings, and each device's pages.
    let pages = 4 + scratch as u64 + MAX_DEV as u64 * DEV_PAGES;
    let mut buf = DmaBuf::default();
    ok(dma_alloc(pages, &mut buf), "no DMA memory for it")?;
    let page = |n: u64| Page { va: buf.vaddr + n * 4096, pa: buf.paddr + n * 4096 };
    let dcbaa = page(0);
    let erst = dcbaa.at(2048);
    let scratch_array = page(1);
    if scratch > 0 {
        for i in 0..scratch as u64 {
            wr64(scratch_array.va + i * 8, page(4 + i).pa);
        }
        wr64(dcbaa.va, scratch_array.pa);
    }
    let cmd = Ring::new(page(2));
    let evp = page(3);
    evp.zero();
    let ev = Events { page: evp, idx: 0, cycle: 1 };
    let dev_base = 4 + scratch as u64;
    let mut dev_pages = [Page::default(); MAX_DEV];
    for (i, p) in dev_pages.iter_mut().enumerate() {
        *p = page(dev_base + i as u64 * DEV_PAGES);
    }

    wr(op + CONFIG, slots as u32);
    wr64(op + DCBAAP, dcbaa.pa);
    wr64(op + CRCR, cmd.start());
    // Interrupter 0: one event ring segment.
    wr64(erst.va, evp.pa);
    wr(erst.va + 8, RING_TRBS as u32);
    let ir = rt + 0x20;
    wr(ir + 0x08, 1); // ERSTSZ
    wr64(ir + 0x18, evp.pa); // ERDP
    wr64(ir + 0x10, erst.pa); // ERSTBA, last
    wr(ir + 0x04, 4000); // at most one interrupt per ms (250 ns units)
    let irq = pci_msi(index, service());
    let irq = (!is_err(irq)).then_some(irq);
    // Without MSI the kernel used MSI-X: find its table (in BAR 0 here, as
    // in QEMU's controller) to show the kernel's entry and for proto::usb::POKE.
    let mut msix_entry = 0;
    if irq.is_some() && info.msi == 0 && info.msix != 0 {
        let table = pci_config_read(index, info.msix as u64 + 4, 4);
        if !is_err(table) && table & 7 == 0 {
            msix_entry = base + (table & !7);
        }
    }
    wr(ir, 0b11); // IMAN: interrupts on
    wr(op + USBCMD, CMD_RUN | CMD_INTE);
    if !until(100, || rd(op + USBSTS) & STS_HALTED == 0) {
        return fail("it didn't start");
    }

    let mut c = Ctrl {
        info,
        msix_entry,
        op,
        rt,
        db,
        ports,
        slots,
        csz,
        irq,
        dcbaa,
        cmd,
        ev,
        major,
        pages: dev_pages,
        devs: [None; MAX_DEV],
        deferred: [[0; 4]; 32],
        ndeferred: 0,
    };
    // Power the ports, give devices time to connect, then bring up each.
    for p in 1..=ports {
        let psc = c.portsc(p);
        if rd(psc) & PORT_POWER == 0 {
            wr(psc, rd(psc) & PORT_KEEP | PORT_POWER);
        }
    }
    sleep(150);
    for p in 1..=ports {
        let psc = c.portsc(p);
        let v = rd(psc);
        wr(psc, v & PORT_KEEP | v & PORT_CHANGES);
        if v & PORT_CONNECTED != 0 {
            c.attach_port(p);
        }
    }
    c.ndeferred = 0; // port changes from the start-up are dealt with
    Ok(c)
}

fn summary(c: &Ctrl, out: &mut Line) {
    let _ = write!(
        out,
        "usb: {} {:04x}:{:04x} xHCI, {} ports, {}",
        Bdf(c.info.bdf),
        c.info.vendor,
        c.info.device,
        c.ports,
        if c.irq.is_none() {
            "polled (no MSI)"
        } else if c.info.msi != 0 {
            "MSI"
        } else {
            "MSI-X"
        }
    );
    if c.msix_entry != 0 {
        // What the kernel wrote: the local APIC's address, the vector.
        let (addr, data) = (rd(c.msix_entry), rd(c.msix_entry + 8));
        let _ = write!(out, " (vector {}{})", data & 0xFF, if addr >> 20 == 0xFEE { "" } else { ", BAD ADDRESS" });
    }
    let n = c.devs.iter().flatten().count();
    let _ = write!(out, ", {} device{}", n, if n == 1 { "" } else { "s" });
}

fn main() {
    let mut ctrls: [Option<Ctrl>; MAX_CTRL] = [const { None }; MAX_CTRL];
    let mut failed: [Option<(u16, Fail)>; MAX_CTRL] = [None; MAX_CTRL];
    let mut info = PciInfo::default();
    let mut i = 0;
    let mut n = 0;
    while pci_info(i, &mut info) == 0 {
        if (info.class, info.subclass, info.progif) == (0x0C, 0x03, 0x30) && n < MAX_CTRL {
            match start(i, info) {
                Ok(c) => ctrls[n] = Some(c),
                Err(e) => failed[n] = Some((info.bdf, e)),
            }
            n += 1;
        }
        i += 1;
    }
    for c in ctrls.iter().flatten() {
        let mut line = Line::new();
        summary(c, &mut line);
        println!("{}", line.as_str());
    }
    for (bdf, e) in failed.iter().flatten() {
        let mut line = Line::new();
        let _ = write!(line, "usb: {} xHCI: FAILED: ", Bdf(*bdf));
        e.show(&mut line);
        println!("{}", line.as_str());
    }
    let hids = || ctrls.iter().flatten().flat_map(|c| c.devs.iter().flatten()).filter_map(|d| d.hid);
    let keyboards = hids().filter(|h| h.pointer.is_none()).count();
    let pointers = hids().filter(|h| h.pointer.is_some()).count();
    let s = |n: usize| if n == 1 { "" } else { "s" };
    println!("usb: ready, {} controller{}, {} keyboard{}, {} pointer{}", n, s(n), keyboards, s(keyboards), pointers, s(pointers));

    let polled = ctrls.iter().flatten().any(|c| c.irq.is_none());
    let mut m = Message::new(0);
    loop {
        // Sleep until a message, a poll or a key repeat is due.
        let now = now_ns();
        let mut next = if polled { Some(now + POLL_MS * 1_000_000) } else { None };
        for c in ctrls.iter_mut().flatten() {
            for d in c.devs.iter_mut().flatten() {
                if let Some(k) = d.hid.as_mut() {
                    if let Some(t) = repeat(k, now) {
                        next = Some(next.map_or(t, |n: u64| n.min(t)));
                    }
                }
            }
        }
        let r = match next {
            Some(t) => recv_timeout(service(), &mut m, (t.saturating_sub(now) / 1_000_000).max(1)),
            None => recv(service(), &mut m),
        };
        for c in ctrls.iter_mut().flatten() {
            c.service();
        }
        flush_events();
        if is_err(r) || r == 0 || m.badge & IRQ_BADGE != 0 {
            continue;
        }
        // A call from glaze.
        m.handles = [0, 0];
        m.label = match m.label {
            proto::usb::POKE => match ctrls.iter().flatten().find(|c| c.msix_entry != 0) {
                // Aim entry 0 elsewhere: the page is read-only, so this faults.
                Some(c) => unsafe {
                    core::ptr::write_volatile((c.msix_entry + 8) as *mut u32, 0x20);
                    E_PERM // not reached unless the write went through
                },
                None => E_UNSUPPORTED,
            },
            proto::usb::LIST => {
                let mut line = Line::new();
                if report_line(&ctrls, &failed, m.args[0] as usize, &mut line) {
                    m.data = line.buf;
                    m.len = line.len as u64;
                    0
                } else {
                    m.len = 0;
                    E_INVAL
                }
            }
            _ => E_INVAL,
        };
        reply(r, &m);
    }
}

/// Line `n` of the report: each controller, then its devices; then the
/// controllers that failed.
fn report_line(ctrls: &[Option<Ctrl>], failed: &[Option<(u16, Fail)>], mut n: usize, out: &mut Line) -> bool {
    for c in ctrls.iter().flatten() {
        if n == 0 {
            summary(c, out);
            return true;
        }
        n -= 1;
        for d in 0..MAX_DEV {
            if c.devs[d].is_some() {
                if n == 0 {
                    c.describe(d, out);
                    return true;
                }
                n -= 1;
            }
        }
    }
    for (bdf, e) in failed.iter().flatten() {
        if n == 0 {
            let _ = write!(out, "usb: {} xHCI: FAILED: ", Bdf(*bdf));
            e.show(out);
            return true;
        }
        n -= 1;
    }
    false
}
