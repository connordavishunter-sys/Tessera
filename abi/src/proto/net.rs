//! Net protocol, spoken by the network server (`net`): a virtio network
//! card, and IPv4 over it (smoltcp): DHCP, DNS and TCP.
//!
//! The service handle resolves names and opens connections. A connection
//! is a handle of its own, minted by the server (its badge has `SOCKET`
//! set), through which the bytes go: SEND and RECV carry up to `MSG_DATA`
//! bytes in the message, SEND_MEM and RECV_MEM up to a memory object's
//! worth. Calls that have to wait (for the network, for data, for room)
//! are answered when they can be, or when their time runs out.
//!
//! A connection lives in the server: one that restarts has none, so calls
//! on an old connection's handle fail (`E_BADHANDLE`), and nothing is
//! replayed but INFO and RESOLVE. Closing the handle doesn't close the
//! connection: CLOSE does (a server can't see a handle closed).

use super::*;

/// Line `args[0]` of the server's report in `data` (the card, the address
/// DHCP gave, the router, the DNS servers, the counters); E_NOENT past the
/// last.
pub const INFO: u64 = 1;
/// The IPv4 addresses of the host name in `data`: the reply's `args[0]` is
/// how many (at most `ADDRS`), `args[1..]` the first ones, each a `u32`
/// (`a.b.c.d` as `a << 24 | b << 16 | c << 8 | d`). E_NOENT if it has
/// none, E_TIMEOUT if no DNS server answered, E_DEAD before DHCP has
/// given the server an address.
pub const RESOLVE: u64 = 2;
/// Open a TCP connection to address `args[0]` (as in RESOLVE), port
/// `args[1]`, waiting at most `args[2]` ms (0: `CONNECT_MS`). The reply:
/// its handle in `handles[0]`; E_IO if the other end refused it,
/// E_TIMEOUT if it never answered, E_FULL if the server has no free
/// connection.
pub const CONNECT: u64 = 3;
/// Send the bytes in `data`. Waits for room in the connection's buffer;
/// the reply's `args[0]` is how many were taken (all of them, unless the
/// connection ended: E_IO).
pub const SEND: u64 = 4;
/// Up to `args[0]` bytes (1 to `MSG_DATA`) that arrived, in `data`,
/// waiting at most `args[1]` ms for some (0: forever). `len` 0: the other
/// end closed and everything it sent has been read. E_TIMEOUT if nothing
/// came in time, E_IO if the connection was reset.
pub const RECV: u64 = 5;
/// SEND of `args[1]` bytes from byte `args[0]` of the memory object in
/// `handles[0]`.
pub const SEND_MEM: u64 = 6;
/// RECV of up to `args[1]` bytes into the memory object in `handles[0]`
/// (it needs `R_MEM_WRITE`), at byte `args[0]` of it, waiting at most
/// `args[2]` ms (0: forever). The reply's `args[0]` is how many (0 at the
/// end).
pub const RECV_MEM: u64 = 7;
/// Close the connection (sending what is still buffered first) and free
/// it; the handle names nothing after.
pub const CLOSE: u64 = 8;
/// The server faults on purpose; the restarted one sets the card up and
/// asks DHCP again.
pub const CRASH: u64 = 9;

/// A connection handle's badge has this bit.
pub const SOCKET: u64 = 1 << 62;
/// The most addresses RESOLVE gives.
pub const ADDRS: usize = 3;
/// CONNECT's wait when it names none.
pub const CONNECT_MS: u64 = 10_000;

pub const PROTOCOL: Protocol = Protocol {
    name: "net",
    states: &["ready"],
    labels: &[
        ("INFO", INFO),
        ("RESOLVE", RESOLVE),
        ("CONNECT", CONNECT),
        ("SEND", SEND),
        ("RECV", RECV),
        ("SEND_MEM", SEND_MEM),
        ("RECV_MEM", RECV_MEM),
        ("CLOSE", CLOSE),
        ("CRASH", CRASH),
    ],
    rules: &[
        rule(0, INFO, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, RESOLVE, OP_CALL | OP_REPLAY, 0, 0),
        rule(0, CONNECT, OP_CALL, 0, 0),
        rule(0, SEND, OP_CALL, 0, 0),
        rule(0, RECV, OP_CALL, 0, 0),
        rule(0, SEND_MEM, OP_CALL, 0, 0),
        rule(0, RECV_MEM, OP_CALL, 0, 0),
        rule(0, CLOSE, OP_CALL, 0, 0),
        rule(0, CRASH, OP_CALL, 0, 0),
    ],
};

/// `a.b.c.d` as RESOLVE and CONNECT carry it.
pub const fn ipv4(a: u8, b: u8, c: u8, d: u8) -> u32 {
    (a as u32) << 24 | (b as u32) << 16 | (c as u32) << 8 | d as u32
}

/// An address as `a.b.c.d`.
pub struct ShowIp(pub u32);

impl core::fmt::Display for ShowIp {
    fn fmt(&self, f: &mut core::fmt::Formatter) -> core::fmt::Result {
        let b = self.0.to_be_bytes();
        write!(f, "{}.{}.{}.{}", b[0], b[1], b[2], b[3])
    }
}

/// `a.b.c.d`, if `s` is one.
pub fn parse_ip(s: &str) -> Option<u32> {
    let mut v = 0u32;
    let mut n = 0;
    for part in s.split('.') {
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        v = v << 8 | part.parse::<u8>().ok()? as u32;
        n += 1;
    }
    (n == 4).then_some(v)
}
