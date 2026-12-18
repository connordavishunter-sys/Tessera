//! The network server: a virtio network card (`-device virtio-net-pci`),
//! and IPv4 over it with smoltcp: DHCP for an address, DNS for names, and
//! TCP connections, each one a handle (see `proto::net`).
//!
//! One task does it all: the card's two queues (frames in, frames out)
//! are smoltcp's `Device`, and the loop polls smoltcp, answers what can
//! be answered, and waits for a request, the card's interrupt or the
//! moment smoltcp next needs to run (a retransmission, DHCP's renewal),
//! whichever comes first. Calls that have to wait (CONNECT until the
//! connection is up, RECV until data comes, SEND until there is room,
//! RESOLVE until DNS answers) are kept, with their reply handles, and
//! answered from the loop.
//!
//! Time is the TSC, from its rate `sysinfo` gives once.
//!
//! Restarted (CRASH, or a fault), it resets the card and asks DHCP again:
//! the connections are gone, and calls on their handles fail.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt::Write;

use hw::pci::{DmaBuf, ShowBdf};
use hw::virtio::TYPE_NET;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::phy::{self, DeviceCapabilities, Medium};
use smoltcp::socket::{dhcpv4, dns, tcp};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{DnsQueryType, EthernetAddress, HardwareAddress, IpAddress, IpCidr, IpEndpoint, Ipv4Address};
use ulib::proto::net::*;
use ulib::*;
use ulib_virtio::{Buf, Device, Queue, find};

ulib::entry!(main);

/// virtio-net: the device gives its MAC address in its configuration.
const NET_F_MAC: u64 = 1 << 5;
/// The header before every frame, with VERSION_1 (and no merged buffers):
/// flags, GSO type, header length, GSO size, checksum start and offset,
/// and the buffer count. All zero going out: no offloads.
const HDR: usize = 12;
/// A frame: 1500 bytes of IP and Ethernet's 14 bytes of header.
const MTU: usize = 1514;
/// Each buffer: the header and a frame.
const SLOT: usize = 2048;
const RX_SLOTS: u16 = 64;
const TX_SLOTS: u16 = 64;

/// Connections at once, and each one's buffers.
const SOCKETS: usize = 16;
const RX_BUF: usize = 64 * 1024;
const TX_BUF: usize = 32 * 1024;
/// How long DNS gets before RESOLVE gives up.
const RESOLVE_MS: u64 = 10_000;
/// How long a closed connection gets to send what is left.
const CLOSE_MS: u64 = 10_000;

// --- Time ---------------------------------------------------------------------

/// Microseconds since boot, from the TSC.
struct Clock {
    tsc_hz: u64,
}

impl Clock {
    fn new() -> Clock {
        let mut si = SysInfo::default();
        sysinfo(&mut si);
        Clock { tsc_hz: si.tsc_hz.max(1) }
    }
    fn us(&self) -> u64 {
        (rdtsc() as u128 * 1_000_000 / self.tsc_hz as u128) as u64
    }
    fn now(&self) -> Instant {
        Instant::from_micros(self.us() as i64)
    }
}

// --- The card -------------------------------------------------------------------

/// The card's receive side: buffers the device fills.
struct Rx {
    q: Queue,
    buf: DmaBuf,
    /// For each descriptor that heads a buffer: which buffer.
    slot_of: [u16; RX_SLOTS as usize],
    frames: u64,
    bytes: u64,
    dropped: u64,
}

/// The send side: buffers the device reads, free ones in `free`.
struct Tx {
    q: Queue,
    buf: DmaBuf,
    free: Vec<u16>,
    slot_of: [u16; TX_SLOTS as usize],
    frames: u64,
    bytes: u64,
}

struct Card {
    dev: Device,
    mac: [u8; 6],
    rx: Rx,
    tx: Tx,
    interrupts: u64,
}

fn dma(pages: u64) -> Result<DmaBuf, Fail> {
    let mut b = DmaBuf::default();
    let r = dma_alloc(pages, &mut b);
    if is_err(r) { Err(Fail("no DMA memory for its buffers", r)) } else { Ok(b) }
}

impl Rx {
    fn slot(&self, s: u16) -> &[u8] {
        unsafe { core::slice::from_raw_parts((self.buf.vaddr + s as u64 * SLOT as u64) as *const u8, SLOT) }
    }

    /// Give buffer `s` to the device to fill.
    fn post(&mut self, s: u16) {
        let b = Buf { addr: self.buf.paddr + s as u64 * SLOT as u64, len: SLOT as u32, write: true };
        if let Some(head) = self.q.submit(&[b]) {
            self.slot_of[head as usize] = s;
        }
    }

    /// The next frame the device filled, copied out (its buffer goes back
    /// to the device).
    fn take(&mut self) -> Option<Vec<u8>> {
        loop {
            let e = self.q.take()?;
            let s = self.slot_of[e.id as usize];
            let len = e.len as usize;
            let frame = (len > HDR && len <= SLOT).then(|| self.slot(s)[HDR..len].to_vec());
            self.post(s);
            self.q.notify();
            match frame {
                Some(f) => {
                    self.frames += 1;
                    self.bytes += f.len() as u64;
                    return Some(f);
                }
                None => self.dropped += 1,
            }
        }
    }
}

impl Tx {
    /// Take back the buffers the device has sent.
    fn reclaim(&mut self) {
        while let Some(e) = self.q.take() {
            self.free.push(self.slot_of[e.id as usize]);
        }
    }

    /// Buffer `s`, for a frame of `len` bytes after a zeroed header.
    fn frame(&mut self, s: u16, len: usize) -> &mut [u8] {
        let at = self.buf.vaddr + s as u64 * SLOT as u64;
        let b = unsafe { core::slice::from_raw_parts_mut(at as *mut u8, SLOT) };
        b[..HDR].fill(0);
        &mut b[HDR..HDR + len]
    }

    /// Hand buffer `s`, its frame `len` bytes, to the device.
    fn send(&mut self, s: u16, len: usize) {
        let buf = Buf { addr: self.buf.paddr + s as u64 * SLOT as u64, len: (HDR + len) as u32, write: false };
        match self.q.submit(&[buf]) {
            Some(head) => {
                self.slot_of[head as usize] = s;
                self.q.notify();
                self.frames += 1;
                self.bytes += len as u64;
            }
            None => self.free.push(s),
        }
    }
}

fn setup() -> Result<Card, Fail> {
    let (index, info) = find(TYPE_NET, 0).ok_or(Fail("no virtio network card", E_UNSUPPORTED))?;
    let dev = Device::open(index, &info, service(), NET_F_MAC)?;
    if dev.features & NET_F_MAC == 0 {
        return Err(dev.fail("it gave no MAC address", dev.offered));
    }
    let mac = dev.config::<6>(0).ok_or_else(|| dev.fail("its configuration is too short", dev.device_len as u64))?;
    let rxq = dev.queue(0, RX_SLOTS)?;
    let txq = dev.queue(1, TX_SLOTS)?;
    let rx_buf = dma((rxq.size as u64 * SLOT as u64).div_ceil(4096)).map_err(|f| dev.fail(f.0, f.1))?;
    let tx_buf = dma((txq.size as u64 * SLOT as u64).div_ceil(4096)).map_err(|f| dev.fail(f.0, f.1))?;
    let tx_n = txq.size;
    let mut rx = Rx { q: rxq, buf: rx_buf, slot_of: [0; RX_SLOTS as usize], frames: 0, bytes: 0, dropped: 0 };
    for s in 0..rx.q.size {
        rx.post(s);
    }
    let tx = Tx { q: txq, buf: tx_buf, free: (0..tx_n).collect(), slot_of: [0; TX_SLOTS as usize], frames: 0, bytes: 0 };
    dev.ready();
    rx.q.notify();
    Ok(Card { dev, mac, rx, tx, interrupts: 0 })
}

struct RxToken(Vec<u8>);
struct TxToken<'a>(&'a mut Tx);

impl phy::RxToken for RxToken {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0)
    }
}

impl phy::TxToken for TxToken<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let tx = self.0;
        let len = len.min(SLOT - HDR);
        tx.reclaim();
        match tx.free.pop() {
            Some(s) => {
                let r = f(tx.frame(s, len));
                tx.send(s, len);
                r
            }
            // No buffer free: the frame is dropped, as on a busy wire.
            None => f(&mut vec![0u8; len]),
        }
    }
}

impl phy::Device for Card {
    type RxToken<'a> = RxToken;
    type TxToken<'a> = TxToken<'a>;

    fn receive(&mut self, _: Instant) -> Option<(RxToken, TxToken<'_>)> {
        let frame = self.rx.take()?;
        Some((RxToken(frame), TxToken(&mut self.tx)))
    }

    fn transmit(&mut self, _: Instant) -> Option<TxToken<'_>> {
        self.tx.reclaim();
        if self.tx.free.is_empty() { None } else { Some(TxToken(&mut self.tx)) }
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut c = DeviceCapabilities::default();
        c.medium = Medium::Ethernet;
        c.max_transmission_unit = MTU;
        c.max_burst_size = Some(TX_SLOTS as usize / 2);
        c
    }
}

// --- Connections and waiting calls ----------------------------------------------

/// A call that waits.
enum Wait {
    Connect,
    /// RECV of up to `max` bytes; with `mem`, RECV_MEM into that memory
    /// object at `off`.
    Recv { max: usize, mem: u64, off: u64 },
    /// SEND of `data`; with `mem`, SEND_MEM of `len` bytes from `off`.
    Send { data: Vec<u8>, mem: u64, off: u64, len: u64 },
}

struct Waiting {
    reply: u64,
    wait: Wait,
    /// When it gives up (µs; 0: never).
    until: u64,
}

impl Waiting {
    /// Let go of the memory object it holds, if any.
    fn release(&self) {
        match self.wait {
            Wait::Recv { mem, .. } | Wait::Send { mem, .. } if mem != 0 => {
                handle_close(mem);
            }
            _ => {}
        }
    }
}

struct Conn {
    sock: SocketHandle,
    /// Bumped each time the slot is reused, so an old handle names nothing.
    era: u64,
    waiting: Option<Waiting>,
    /// Up (CONNECT answered); not yet: still connecting.
    up: bool,
}

struct Resolving {
    reply: u64,
    query: dns::QueryHandle,
    until: u64,
}

struct Net {
    clock: Clock,
    card: Result<Card, Fail>,
    iface: Option<Interface>,
    sockets: SocketSet<'static>,
    dhcp: Option<SocketHandle>,
    dns: Option<SocketHandle>,
    /// What DHCP gave.
    addr: Option<(Ipv4Address, u8)>,
    router: Option<Ipv4Address>,
    servers: Vec<Ipv4Address>,
    dhcp_from: Option<Ipv4Address>,
    conns: Vec<Option<Conn>>,
    eras: [u64; SOCKETS],
    /// Connections being closed: smoltcp sends what is left and the FIN;
    /// each is freed when it is done, or at its deadline.
    closing: Vec<(SocketHandle, u64)>,
    resolving: Vec<Resolving>,
    /// Calls that wait for DHCP: CONNECT and RESOLVE, with their messages.
    unconfigured: VecDeque<(u64, Message, u64)>,
    opened: u64,
    next_port: u16,
}

fn badge(slot: usize, era: u64) -> u64 {
    SOCKET | (era & 0xFFFF_FFFF) << 16 | slot as u64
}

/// The memory object in a request: mapped, as a byte slice of `len` from
/// `off` (it must be writable to be written).
fn map_mem(h: u64, off: u64, len: u64, write: bool) -> Result<(u64, &'static mut [u8]), u64> {
    let mut hi = HandleInfo::default();
    if h == 0 || handle_info(h, &mut hi) != 0 || hi.kind != HANDLE_MEMORY {
        return Err(E_BADHANDLE);
    }
    if write && hi.rights & R_MEM_WRITE == 0 {
        return Err(E_PERM);
    }
    if off.checked_add(len).is_none_or(|end| end > hi.badge * 4096) {
        return Err(E_INVAL);
    }
    let va = mem_map(h);
    if is_err(va) {
        return Err(va);
    }
    Ok((va, unsafe { core::slice::from_raw_parts_mut((va + off) as *mut u8, len as usize) }))
}

fn answer(r: u64, label: u64, args: [u64; 4]) {
    let mut m = Message::new(label);
    m.args = args;
    m.len = 0;
    reply(r, &m);
}

impl Net {
    fn new() -> Net {
        let clock = Clock::new();
        let mut card = setup();
        let mut sockets = SocketSet::new(Vec::new());
        let (mut iface, mut dhcp, mut dns) = (None, None, None);
        if let Ok(c) = &mut card {
            let mut cfg = Config::new(HardwareAddress::Ethernet(EthernetAddress(c.mac)));
            cfg.random_seed = rdtsc() ^ random_u64();
            iface = Some(Interface::new(cfg, c, clock.now()));
            dhcp = Some(sockets.add(dhcpv4::Socket::new()));
            dns = Some(sockets.add(dns::Socket::new(&[], Vec::new())));
        }
        Net {
            clock,
            card,
            iface,
            sockets,
            dhcp,
            dns,
            addr: None,
            router: None,
            servers: Vec::new(),
            dhcp_from: None,
            conns: (0..SOCKETS).map(|_| None).collect(),
            eras: [0; SOCKETS],
            closing: Vec::new(),
            resolving: Vec::new(),
            unconfigured: VecDeque::new(),
            opened: 0,
            next_port: 49152 + (random_u64() % 8192) as u16,
        }
    }

    /// Run smoltcp, then see to everything waiting.
    fn poll(&mut self) {
        let (Ok(card), Some(iface)) = (&mut self.card, &mut self.iface) else { return };
        let now = self.clock.now();
        iface.poll(now, card, &mut self.sockets);
        if let Some(h) = self.dhcp {
            let event = match self.sockets.get_mut::<dhcpv4::Socket>(h).poll() {
                Some(dhcpv4::Event::Configured(c)) => {
                    Some(Some((c.address, c.router, c.server.address, c.dns_servers.iter().copied().collect::<Vec<_>>())))
                }
                Some(dhcpv4::Event::Deconfigured) => Some(None),
                None => None,
            };
            match event {
                Some(Some((address, router, server, dns_servers))) => {
                    struct C {
                        address: smoltcp::wire::Ipv4Cidr,
                        router: Option<Ipv4Address>,
                    }
                    let c = C { address, router };
                    iface.update_ip_addrs(|a| {
                        a.clear();
                        let _ = a.push(IpCidr::Ipv4(c.address));
                    });
                    iface.routes_mut().remove_default_ipv4_route();
                    if let Some(r) = c.router {
                        let _ = iface.routes_mut().add_default_ipv4_route(r);
                    }
                    self.addr = Some((c.address.address(), c.address.prefix_len()));
                    self.router = c.router;
                    self.dhcp_from = Some(server);
                    self.servers = dns_servers;
                    let servers: Vec<IpAddress> = self.servers.iter().map(|&a| IpAddress::Ipv4(a)).collect();
                    if let Some(d) = self.dns {
                        self.sockets.get_mut::<dns::Socket>(d).update_servers(&servers);
                    }
                    println!("net: {}/{} from DHCP, router {}", c.address.address(), c.address.prefix_len(), Show(c.router));
                }
                Some(None) if self.addr.is_some() => {
                    iface.update_ip_addrs(|a| a.clear());
                    iface.routes_mut().remove_default_ipv4_route();
                    self.addr = None;
                    self.router = None;
                    println!("net: lost the DHCP lease");
                }
                Some(None) | None => {}
            }
        }
        // Calls that waited for an address.
        if self.addr.is_some() {
            while let Some((r, m, until)) = self.unconfigured.pop_front() {
                let mut m = m;
                self.request(r, &mut m, until);
            }
        }
        self.see_to_waiting();
        self.reap();
    }

    /// Free the closed connections that are done.
    fn reap(&mut self) {
        let now = self.clock.us();
        let sockets = &mut self.sockets;
        self.closing.retain(|&(h, until)| {
            let s = sockets.get_mut::<tcp::Socket>(h);
            let done = matches!(s.state(), tcp::State::Closed | tcp::State::TimeWait);
            if done || now >= until {
                s.abort();
                sockets.remove(h);
                false
            } else {
                true
            }
        });
    }

    /// The µs `ms` from now (0: never).
    fn deadline(&self, ms: u64) -> u64 {
        if ms == 0 || ms == TIMEOUT_NEVER { 0 } else { self.clock.us() + ms * 1000 }
    }

    fn see_to_waiting(&mut self) {
        let now = self.clock.us();
        // Names.
        let mut i = 0;
        while i < self.resolving.len() {
            let Some(d) = self.dns else { break };
            let q = &self.resolving[i];
            let sock = self.sockets.get_mut::<dns::Socket>(d);
            let done = match sock.get_query_result(q.query) {
                Ok(addrs) => {
                    let mut args = [0u64; 4];
                    let v4: Vec<u32> = addrs.iter().filter_map(|a| match a {
                        IpAddress::Ipv4(a) => Some(u32::from_be_bytes(a.octets())),
                        #[allow(unreachable_patterns)]
                        _ => None,
                    }).collect();
                    args[0] = v4.len().min(ADDRS) as u64;
                    for (k, a) in v4.iter().take(ADDRS).enumerate() {
                        args[1 + k] = *a as u64;
                    }
                    answer(q.reply, if v4.is_empty() { E_NOENT } else { 0 }, args);
                    true
                }
                Err(dns::GetQueryResultError::Pending) if q.until != 0 && now >= q.until => {
                    sock.cancel_query(q.query);
                    answer(q.reply, E_TIMEOUT, [0; 4]);
                    true
                }
                Err(dns::GetQueryResultError::Pending) => false,
                Err(_) => {
                    answer(q.reply, E_NOENT, [0; 4]);
                    true
                }
            };
            if done {
                self.resolving.swap_remove(i);
            } else {
                i += 1;
            }
        }
        // Connections.
        for slot in 0..SOCKETS {
            let Some(c) = &mut self.conns[slot] else { continue };
            let sock = self.sockets.get_mut::<tcp::Socket>(c.sock);
            let Some(w) = &mut c.waiting else { continue };
            let timed_out = w.until != 0 && now >= w.until;
            let result: Option<(u64, [u64; 4], u64)> = match &mut w.wait {
                Wait::Connect => match sock.state() {
                    tcp::State::Established | tcp::State::CloseWait => {
                        c.up = true;
                        let h = handle_mint(service(), R_CALL | R_GRANT, badge(slot, c.era));
                        if is_err(h) { Some((h, [0; 4], 0)) } else { Some((0, [0; 4], h)) }
                    }
                    tcp::State::Closed | tcp::State::TimeWait => Some((E_IO, [0; 4], 0)),
                    _ if timed_out => Some((E_TIMEOUT, [0; 4], 0)),
                    _ => None,
                },
                Wait::Recv { max, mem, off } => {
                    if sock.can_recv() {
                        let r = if *mem != 0 {
                            match map_mem(*mem, *off, *max as u64, true) {
                                Ok((va, b)) => {
                                    let n = sock.recv_slice(b).unwrap_or(0);
                                    mem_unmap(va);
                                    Some((0, [n as u64, 0, 0, 0], 0))
                                }
                                Err(e) => Some((e, [0; 4], 0)),
                            }
                        } else {
                            let mut m = Message::new(0);
                            let n = sock.recv_slice(&mut m.data[..*max]).unwrap_or(0);
                            m.len = n as u64;
                            reply(w.reply, &m);
                            w.release();
                            c.waiting = None;
                            continue;
                        };
                        r
                    } else if !sock.may_recv() {
                        // The other end is done, and so is what it sent (or it
                        // reset the connection: Closed without our CLOSE).
                        let reset = matches!(sock.state(), tcp::State::Closed);
                        Some((if reset { E_IO } else { 0 }, [0; 4], 0))
                    } else if timed_out {
                        Some((E_TIMEOUT, [0; 4], 0))
                    } else {
                        None
                    }
                }
                Wait::Send { data, mem, off, len } => {
                    if !sock.may_send() {
                        Some((E_IO, [0; 4], 0))
                    } else if sock.can_send() {
                        let n = if *mem != 0 {
                            match map_mem(*mem, *off, *len, false) {
                                Ok((va, b)) => {
                                    let n = sock.send_slice(b).unwrap_or(0);
                                    mem_unmap(va);
                                    Ok(n)
                                }
                                Err(e) => Err(e),
                            }
                        } else {
                            Ok(sock.send_slice(data).unwrap_or(0))
                        };
                        Some(match n {
                            Ok(n) => (0, [n as u64, 0, 0, 0], 0),
                            Err(e) => (e, [0; 4], 0),
                        })
                    } else if timed_out {
                        Some((E_TIMEOUT, [0; 4], 0))
                    } else {
                        None
                    }
                }
            };
            let Some((label, args, handle)) = result else { continue };
            let w = c.waiting.take().unwrap();
            w.release();
            let connecting = matches!(w.wait, Wait::Connect);
            let mut m = Message::new(label);
            m.args = args;
            m.len = 0;
            m.handles[0] = handle as u32;
            reply(w.reply, &m);
            if handle != 0 {
                handle_close(handle); // the caller has its own copy now
            }
            if connecting && label != 0 {
                // Never up: free it.
                sock.abort();
                let h = c.sock;
                self.conns[slot] = None;
                self.sockets.remove(h);
            }
        }
    }

    /// When the loop must run again, in ms from now (None: only for a
    /// message or an interrupt).
    fn wake_in(&mut self) -> Option<u64> {
        let (Some(iface), Ok(_)) = (&mut self.iface, &self.card) else { return None };
        let now = self.clock.now();
        let mut next = iface.poll_delay(now, &self.sockets).map(|d: Duration| d.total_millis());
        let us = self.clock.us();
        let mut until = |u: u64| {
            if u != 0 {
                let ms = u.saturating_sub(us).div_ceil(1000);
                next = Some(next.map_or(ms, |n| n.min(ms)));
            }
        };
        for q in &self.resolving {
            until(q.until);
        }
        for c in self.conns.iter().flatten() {
            if let Some(w) = &c.waiting {
                until(w.until);
            }
        }
        for (_, _, u) in &self.unconfigured {
            until(*u);
        }
        for (_, u) in &self.closing {
            until(*u);
        }
        next
    }

    /// Answer what waited for DHCP too long.
    fn expire_unconfigured(&mut self) {
        let now = self.clock.us();
        self.unconfigured.retain(|(r, _, until)| {
            if *until != 0 && now >= *until {
                answer(*r, E_TIMEOUT, [0; 4]);
                false
            } else {
                true
            }
        });
    }

    fn conn(&mut self, b: u64) -> Result<usize, u64> {
        let slot = (b & 0xFFFF) as usize;
        match self.conns.get(slot) {
            Some(Some(c)) if badge(slot, c.era) == b && c.up => Ok(slot),
            _ => Err(E_BADHANDLE),
        }
    }

    /// Serve request `m` (reply handle `r`). Calls that wait are kept;
    /// the rest are answered here. `until`: for a call that waited for
    /// DHCP, its deadline.
    fn request(&mut self, r: u64, m: &mut Message, until: u64) {
        let label = m.label;
        let got = m.handles;
        m.handles = [0, 0];
        let keep_mem = matches!(label, SEND_MEM | RECV_MEM) && m.badge & SOCKET != 0;
        let res = self.serve(r, m, until, got[0] as u64);
        for (k, &h) in got.iter().enumerate() {
            // The memory object of a call that waits is kept until it is
            // answered.
            if h != 0 && !(k == 0 && keep_mem && res == Ok(false)) {
                handle_close(h as u64);
            }
        }
        match res {
            Ok(false) => {} // waits
            Ok(true) => {
                m.label = 0;
                reply(r, m);
            }
            Err(e) => answer(r, e, [0; 4]),
        }
    }

    /// Ok(true): answered in `m`; Ok(false): kept, answered later.
    fn serve(&mut self, r: u64, m: &mut Message, until: u64, mem: u64) -> Result<bool, u64> {
        if m.label == CRASH {
            unsafe { core::ptr::read_volatile(0x10 as *const u8) }; // page 0 is never mapped
        }
        if m.label == INFO {
            let mut w = Line::default();
            if !self.info_line(&mut w, m.args[0]) {
                return Err(E_NOENT);
            }
            m.args = [0; 4];
            m.set_bytes(&w.buf[..w.len]);
            return Ok(true);
        }
        if self.card.is_err() {
            return Err(E_UNSUPPORTED);
        }
        if m.badge & SOCKET != 0 {
            let slot = self.conn(m.badge)?;
            return self.on_conn(r, slot, m, mem);
        }
        match m.label {
            RESOLVE | CONNECT if self.addr.is_none() => {
                let ms = match m.label {
                    RESOLVE => RESOLVE_MS,
                    _ if m.args[2] == 0 => CONNECT_MS,
                    _ => m.args[2],
                };
                let until = if until != 0 { until } else { self.deadline(ms) };
                self.unconfigured.push_back((r, *m, until));
                Ok(false)
            }
            RESOLVE => {
                let name = core::str::from_utf8(m.bytes()).map_err(|_| E_INVAL)?;
                if let Some(ip) = parse_ip(name) {
                    m.args = [1, ip as u64, 0, 0];
                    m.len = 0;
                    return Ok(true);
                }
                let (Some(d), Some(iface)) = (self.dns, &mut self.iface) else { return Err(E_UNSUPPORTED) };
                let q = self.sockets.get_mut::<dns::Socket>(d).start_query(iface.context(), name, DnsQueryType::A).map_err(|e| match e {
                    dns::StartQueryError::NoFreeSlot => E_FULL,
                    _ => E_INVAL,
                })?;
                let until = if until != 0 { until } else { self.deadline(RESOLVE_MS) };
                self.resolving.push(Resolving { reply: r, query: q, until });
                Ok(false)
            }
            CONNECT => {
                let (ip, port) = (m.args[0], m.args[1]);
                if ip > u32::MAX as u64 || port == 0 || port > u16::MAX as u64 {
                    return Err(E_INVAL);
                }
                let slot = self.conns.iter().position(|c| c.is_none()).ok_or(E_FULL)?;
                let mut sock = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; RX_BUF]), tcp::SocketBuffer::new(vec![0; TX_BUF]));
                sock.set_keep_alive(Some(Duration::from_secs(60)));
                let remote = IpEndpoint::new(IpAddress::Ipv4(Ipv4Address::from_bits(ip as u32)), port as u16);
                let local = self.next_port;
                self.next_port = if local >= 65000 { 49152 } else { local + 1 };
                let iface = self.iface.as_mut().ok_or(E_UNSUPPORTED)?;
                sock.connect(iface.context(), remote, local).map_err(|_| E_INVAL)?;
                let h = self.sockets.add(sock);
                self.eras[slot] += 1;
                let until = if until != 0 { until } else { self.deadline(if m.args[2] == 0 { CONNECT_MS } else { m.args[2] }) };
                self.conns[slot] = Some(Conn {
                    sock: h,
                    era: self.eras[slot],
                    waiting: Some(Waiting { reply: r, wait: Wait::Connect, until }),
                    up: false,
                });
                self.opened += 1;
                Ok(false)
            }
            _ => Err(E_INVAL),
        }
    }

    fn on_conn(&mut self, r: u64, slot: usize, m: &mut Message, mem: u64) -> Result<bool, u64> {
        let c = self.conns[slot].as_mut().unwrap();
        if m.label == CLOSE {
            if let Some(w) = c.waiting.take() {
                w.release();
                answer(w.reply, E_IO, [0; 4]);
            }
            let h = c.sock;
            self.sockets.get_mut::<tcp::Socket>(h).close();
            // smoltcp finishes the close (sends what is buffered, then FIN);
            // the socket is reclaimed when it is done (`reap`).
            self.conns[slot] = None;
            let until = self.deadline(CLOSE_MS);
            self.closing.push((h, until));
            m.args = [0; 4];
            m.len = 0;
            return Ok(true);
        }
        if c.waiting.is_some() {
            return Err(E_FULL); // one call at a time per connection
        }
        let wait = match m.label {
            RECV => {
                let max = m.args[0] as usize;
                if max == 0 || max > MSG_DATA {
                    return Err(E_INVAL);
                }
                Wait::Recv { max, mem: 0, off: 0 }
            }
            RECV_MEM => {
                if m.args[1] == 0 {
                    return Err(E_INVAL);
                }
                Wait::Recv { max: m.args[1] as usize, mem, off: m.args[0] }
            }
            SEND => Wait::Send { data: m.bytes().to_vec(), mem: 0, off: 0, len: 0 },
            SEND_MEM => Wait::Send { data: Vec::new(), mem, off: m.args[0], len: m.args[1] },
            _ => return Err(E_INVAL),
        };
        let ms = match m.label {
            RECV => m.args[1],
            RECV_MEM => m.args[2],
            _ => 0,
        };
        let until = self.deadline(ms);
        let c = self.conns[slot].as_mut().unwrap();
        c.waiting = Some(Waiting { reply: r, wait, until });
        Ok(false)
    }
}

// --- The report ---------------------------------------------------------------

/// A line of the report.
struct Line {
    buf: [u8; MSG_DATA],
    len: usize,
}

impl Default for Line {
    fn default() -> Line {
        Line { buf: [0; MSG_DATA], len: 0 }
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

/// An address that may not be there.
struct Show(Option<Ipv4Address>);

impl core::fmt::Display for Show {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        match self.0 {
            Some(a) => write!(f, "{}", a),
            None => f.write_str("none"),
        }
    }
}

impl Net {
    fn info_line(&self, w: &mut Line, n: u64) -> bool {
        let card = match &self.card {
            Ok(c) => c,
            Err(Fail(why, v)) => {
                if n == 0 {
                    let _ = write!(w, "card:    none: {} ({})", why, err_name(*v));
                }
                return n == 0;
            }
        };
        let _ = match n {
            0 => {
                let m = card.mac;
                write!(
                    w,
                    "card:    virtio net {}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}, irq {}; {} + {} buffers",
                    ShowBdf(card.dev.bdf), m[0], m[1], m[2], m[3], m[4], m[5], card.dev.irq, card.rx.q.size, card.tx.q.size
                )
            }
            1 => match self.addr {
                Some((a, len)) => write!(w, "address: {}/{} from DHCP ({}), router {}", a, len, Show(self.dhcp_from), Show(self.router)),
                None => write!(w, "address: none yet (asking DHCP)"),
            },
            2 => {
                let _ = write!(w, "dns:    ");
                if self.servers.is_empty() {
                    let _ = write!(w, " none");
                }
                for s in &self.servers {
                    let _ = write!(w, " {}", s);
                }
                Ok(())
            }
            3 => write!(
                w,
                "frames:  {} in ({} bytes, {} dropped), {} out ({} bytes); {} interrupts",
                card.rx.frames, card.rx.bytes, card.rx.dropped, card.tx.frames, card.tx.bytes, card.interrupts
            ),
            4 => write!(
                w,
                "tcp:     {} open, {} closing, {} opened since start",
                self.conns.iter().flatten().count(),
                self.closing.len(),
                self.opened
            ),
            _ => return false,
        };
        true
    }
}

/// 64 random bits: RDRAND if the CPU has it, else the TSC stirred. (For
/// smoltcp's port numbers, sequence numbers and DHCP and DNS IDs: hard
/// to guess, not secret.)
fn random_u64() -> u64 {
    // CPUID leaf 1, ECX bit 30: without it (QEMU's qemu64 under TCG) RDRAND
    // is an invalid opcode.
    let has_rdrand = core::arch::x86_64::__cpuid(1).ecx & (1 << 30) != 0;
    for _ in 0..if has_rdrand { 10 } else { 0 } {
        let mut v = 0u64;
        if unsafe { core::arch::x86_64::_rdrand64_step(&mut v) } == 1 {
            return v;
        }
    }
    let t = rdtsc();
    (t ^ t.rotate_left(29)).wrapping_mul(0x9E37_79B9_7F4A_7C15)
}

fn main() {
    let mut net = Net::new();
    match &net.card {
        Ok(c) => {
            let m = c.mac;
            println!(
                "net: virtio net {}, MAC {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}; asking DHCP",
                ShowBdf(c.dev.bdf), m[0], m[1], m[2], m[3], m[4], m[5]
            );
        }
        Err(Fail(why, v)) if *v != E_UNSUPPORTED => println!("net: {} ({})", why, err_name(*v)),
        Err(_) => {}
    }
    let mut m = Message::new(0);
    loop {
        net.poll();
        net.expire_unconfigured();
        let wait = net.wake_in().map_or(TIMEOUT_NEVER, |ms| ms.max(1));
        let r = recv_timeout(service(), &mut m, wait);
        if r == E_TIMEOUT || is_err(r) {
            continue;
        }
        if let Ok(c) = &mut net.card {
            if c.dev.is_irq(&m) {
                c.interrupts += 1;
                continue; // poll takes the frames
            }
        }
        if r == 0 {
            continue;
        }
        net.request(r, &mut m, 0);
    }
}
